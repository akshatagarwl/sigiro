//! The stall watchdog: every long-lived DuckDB step has a time limit.
//!
//! A writer once spent eight minutes in one catalog read. Nothing noticed,
//! every ingest request queued behind it, and sigiro stopped answering.
//! Each thread that runs such steps now marks the step it is in, and a
//! watchdog thread checks the marks once a second. A step past a quarter of
//! its limit is logged once, with its project and name; a step past its
//! limit is interrupted. An interrupted commit fails and its requests are
//! retried; an interrupted checkpoint is retried with its usual backoff.
//!
//! The watchdog never runs DuckDB itself. Interrupting only sets a flag the
//! statement checks, so the watchdog cannot be held up by what it watches.

use duckdb::InterruptHandle;
use parking_lot::Mutex;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// How often the watchdog looks at every step.
const TICK: Duration = Duration::from_secs(1);

/// The kinds of step a writer or its health refresher runs in DuckDB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// One group commit. Its requests have given up by `COMMIT_WAIT`.
    Commit,
    /// A scheduled checkpoint, or the bounded maintenance before an idle exit.
    Maintenance,
    /// Deleting data past its retention.
    Retention,
    /// Counting data files and inlined rows for `/health`.
    HealthRefresh,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Maintenance => "maintenance",
            Self::Retention => "retention",
            Self::HealthRefresh => "health refresh",
        }
    }
}

/// The longest each kind of step may run before it is interrupted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StepLimits {
    pub(crate) commit: Duration,
    pub(crate) maintenance: Duration,
    pub(crate) retention: Duration,
    pub(crate) health_refresh: Duration,
}

impl StepLimits {
    /// Production limits. A commit has 60s because its requests stop waiting
    /// then; maintenance and retention move many files and get much longer.
    pub(crate) const DEFAULT: Self = Self {
        commit: Duration::from_secs(60),
        maintenance: Duration::from_secs(900),
        retention: Duration::from_secs(1800),
        health_refresh: Duration::from_secs(60),
    };

    fn of(&self, step: Step) -> Duration {
        match step {
            Step::Commit => self.commit,
            Step::Maintenance => self.maintenance,
            Step::Retention => self.retention,
            Step::HealthRefresh => self.health_refresh,
        }
    }
}

/// One thread's DuckDB connection, as the watchdog sees it.
pub(crate) struct Activity {
    project_id: String,
    interrupt: Arc<InterruptHandle>,
    current: Mutex<Option<Running>>,
}

#[derive(Clone, Copy)]
struct Running {
    step: Step,
    started: Instant,
    warned: bool,
    interrupted: bool,
}

impl Activity {
    /// Mark `step` as running until the returned guard is dropped.
    pub(crate) fn begin(&self, step: Step) -> StepGuard<'_> {
        let previous = self.current.lock().replace(Running {
            step,
            started: Instant::now(),
            warned: false,
            interrupted: false,
        });
        debug_assert!(previous.is_none(), "steps on one connection do not nest");
        StepGuard { activity: self }
    }
}

/// Clears its step when dropped, however the step ended.
pub(crate) struct StepGuard<'a> {
    activity: &'a Activity,
}

impl Drop for StepGuard<'_> {
    fn drop(&mut self) {
        let finished = self.activity.current.lock().take();
        if let Some(running) = finished
            && (running.warned || running.interrupted)
        {
            tracing::info!(
                project_id = %self.activity.project_id,
                step = running.step.name(),
                elapsed_ms = running.started.elapsed().as_millis() as u64,
                interrupted = running.interrupted,
                "slow DuckDB step ended"
            );
        }
    }
}

/// Watches every registered [`Activity`] from one thread.
pub(crate) struct Watchdog {
    limits: StepLimits,
    activities: Mutex<Vec<Weak<Activity>>>,
}

impl Watchdog {
    /// Start the watchdog thread. Its loop runs for the life of the
    /// watchdog: each tick upgrades a weak reference, and the thread ends
    /// once the watchdog is dropped.
    pub(crate) fn start(limits: StepLimits) -> Arc<Self> {
        let watchdog = Arc::new(Self {
            limits,
            activities: Mutex::new(Vec::new()),
        });
        let watched = Arc::downgrade(&watchdog);
        let spawned = std::thread::Builder::new()
            .name("sigiro-stall-watchdog".into())
            .spawn(move || {
                while let Some(watchdog) = watched.upgrade() {
                    watchdog.check(Instant::now());
                    drop(watchdog);
                    std::thread::sleep(TICK);
                }
            });
        if let Err(error) = spawned {
            tracing::error!("the stall watchdog did not start: {error}");
        }
        watchdog
    }

    /// Watch a connection. The watchdog forgets it once every `Arc` is gone.
    pub(crate) fn watch(&self, project_id: &str, interrupt: Arc<InterruptHandle>) -> Arc<Activity> {
        let activity = Arc::new(Activity {
            project_id: project_id.to_string(),
            interrupt,
            current: Mutex::new(None),
        });
        let mut activities = self.activities.lock();
        activities.retain(|weak| weak.strong_count() > 0);
        activities.push(Arc::downgrade(&activity));
        activity
    }

    fn check(&self, now: Instant) {
        let activities: Vec<Arc<Activity>> = self
            .activities
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for activity in activities {
            self.check_one(&activity, now);
        }
    }

    fn check_one(&self, activity: &Activity, now: Instant) {
        let mut current = activity.current.lock();
        let Some(running) = current.as_mut() else {
            return;
        };
        let limit = self.limits.of(running.step);
        let elapsed = now.saturating_duration_since(running.started);
        if elapsed >= limit {
            if !running.interrupted {
                running.interrupted = true;
                activity.interrupt.interrupt();
                tracing::error!(
                    project_id = %activity.project_id,
                    step = running.step.name(),
                    elapsed_ms = elapsed.as_millis() as u64,
                    limit_ms = limit.as_millis() as u64,
                    "DuckDB step passed its time limit; interrupted it"
                );
            }
        } else if elapsed >= limit / 4 && !running.warned {
            running.warned = true;
            tracing::warn!(
                project_id = %activity.project_id,
                step = running.step.name(),
                elapsed_ms = elapsed.as_millis() as u64,
                limit_ms = limit.as_millis() as u64,
                "DuckDB step is slow"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(each: Duration) -> StepLimits {
        StepLimits {
            commit: each,
            maintenance: each,
            retention: each,
            health_refresh: each,
        }
    }

    #[test]
    fn a_step_past_its_limit_is_interrupted() {
        let watchdog = Watchdog::start(limits(Duration::from_millis(1500)));
        let conn = crate::pool::open_duckdb().unwrap();
        let activity = watchdog.watch("p", conn.interrupt_handle());

        let started = Instant::now();
        let result = {
            let _step = activity.begin(Step::Commit);
            conn.query_row("SELECT count(*) FROM range(10000000000000)", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        let error = result.expect_err("the watchdog interrupted the statement");
        assert!(error.to_string().contains("INTERRUPT"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "interrupted within one tick of its limit: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_step_within_its_limit_is_left_alone() {
        let watchdog = Watchdog::start(limits(Duration::from_secs(60)));
        let conn = crate::pool::open_duckdb().unwrap();
        let activity = watchdog.watch("p", conn.interrupt_handle());
        let _step = activity.begin(Step::Maintenance);
        watchdog.check(Instant::now() + Duration::from_secs(59));
        let count: i64 = conn
            .query_row("SELECT count(*) FROM range(1000)", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1000);
        let running = activity.current.lock().unwrap();
        assert!(running.warned, "past a quarter of the limit it is logged");
        assert!(!running.interrupted);
    }

    #[test]
    fn a_dropped_activity_is_forgotten() {
        let watchdog = Watchdog::start(limits(Duration::from_secs(60)));
        let conn = crate::pool::open_duckdb().unwrap();
        drop(watchdog.watch("p", conn.interrupt_handle()));
        let _kept = watchdog.watch("q", conn.interrupt_handle());
        assert_eq!(watchdog.activities.lock().len(), 1);
    }
}
