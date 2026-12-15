//! Per-project DuckLake maintenance state for `/health` and metrics.
//!
//! The writer threads record every `CHECKPOINT lake` outcome here and refresh
//! the project's current data-file and inlined-row counts. Nothing here gates
//! ingest: a failing checkpoint is retried with backoff and reported, while
//! the rows keep committing (#228).

use crate::stall::{Step, Watchdog};
use dashmap::DashMap;
use duckdb::Connection;
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, ObservableGauge};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use utoipa::ToSchema;

/// One project's maintenance state.
#[derive(Clone, Debug, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ProjectStorage {
    /// When the last `CHECKPOINT` attempt finished, microseconds since the
    /// Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checkpoint_ts: Option<i64>,
    /// `last_checkpoint_ts` in RFC 3339 (UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checkpoint_iso: Option<String>,
    /// Whether that attempt succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checkpoint_ok: Option<bool>,
    /// Failed attempts since the last success. Ingest continues regardless.
    pub consecutive_checkpoint_failures: u32,
    /// The last failure, while `consecutive_checkpoint_failures > 0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checkpoint_error: Option<String>,
    /// Parquet data files in the current snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_files: Option<u64>,
    /// Rows stored inline in the catalog, waiting for the next checkpoint to
    /// write them to Parquet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inlined_rows: Option<u64>,
}

/// Every project's maintenance state, shared by the writers, `/health` and
/// the metric callbacks.
pub struct StorageHealth {
    projects: Arc<DashMap<String, ProjectStorage>>,
    checkpoints: Counter<u64>,
    _gauges: Vec<ObservableGauge<u64>>,
}

impl StorageHealth {
    pub fn new() -> Arc<Self> {
        let projects: Arc<DashMap<String, ProjectStorage>> = Arc::new(DashMap::new());
        let meter = opentelemetry::global::meter("sigiro.storage");
        let gauge = |name: &'static str,
                     description: &'static str,
                     read: fn(&ProjectStorage) -> Option<u64>| {
            let projects = Arc::clone(&projects);
            meter
                .u64_observable_gauge(name)
                .with_description(description)
                .with_callback(move |observer| {
                    for entry in projects.iter() {
                        if let Some(value) = read(entry.value()) {
                            observer
                                .observe(value, &[KeyValue::new("project", entry.key().clone())]);
                        }
                    }
                })
                .build()
        };
        let gauges = vec![
            gauge(
                "sigiro.storage.data_files",
                "Parquet data files in the project's current DuckLake snapshot",
                |p| p.data_files,
            ),
            gauge(
                "sigiro.storage.inlined_rows",
                "Rows inlined in the DuckLake catalog, waiting for a checkpoint",
                |p| p.inlined_rows,
            ),
            gauge(
                "sigiro.storage.checkpoint_failures",
                "Consecutive failed DuckLake CHECKPOINTs",
                |p| Some(u64::from(p.consecutive_checkpoint_failures)),
            ),
        ];
        Arc::new(Self {
            projects,
            checkpoints: meter
                .u64_counter("sigiro.storage.checkpoints")
                .with_description("DuckLake CHECKPOINT attempts by outcome")
                .build(),
            _gauges: gauges,
        })
    }

    /// Record one `CHECKPOINT` attempt.
    pub(crate) fn record_checkpoint(&self, project_id: &str, error: Option<&str>) {
        let outcome = if error.is_some() { "failed" } else { "ok" };
        self.checkpoints
            .add(1, &[KeyValue::new("outcome", outcome)]);
        let mut entry = self.projects.entry(project_id.to_string()).or_default();
        let now_us = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000) as i64;
        entry.last_checkpoint_ts = Some(now_us);
        entry.last_checkpoint_iso = Some(crate::responses::iso_from_micros(now_us));
        entry.last_checkpoint_ok = Some(error.is_none());
        match error {
            None => {
                entry.consecutive_checkpoint_failures = 0;
                entry.last_checkpoint_error = None;
            }
            Some(error) => {
                entry.consecutive_checkpoint_failures += 1;
                entry.last_checkpoint_error = Some(error.to_string());
            }
        }
    }

    /// Re-read the project's data-file and inlined-row counts from its catalog.
    pub(crate) fn refresh(&self, project_id: &str, conn: &Connection) {
        match catalog_counts(conn) {
            Ok((files, inlined)) => {
                let mut entry = self.projects.entry(project_id.to_string()).or_default();
                entry.data_files = Some(files);
                entry.inlined_rows = Some(inlined);
            }
            Err(error) => {
                tracing::debug!(project_id, "could not read DuckLake file counts: {error:#}");
            }
        }
    }

    /// Consecutive checkpoint failures for a project (0 when healthy).
    pub fn consecutive_failures(&self, project_id: &str) -> u32 {
        self.projects
            .get(project_id)
            .map_or(0, |p| p.consecutive_checkpoint_failures)
    }

    /// Every project's state, by project id.
    pub fn snapshot(&self) -> BTreeMap<String, ProjectStorage> {
        self.projects
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect()
    }
}

/// Re-reads one project's catalog counts on a thread and connection of its
/// own, so a slow catalog read never holds up the writer's commits.
///
/// The writer used to read the counts itself, every 10 seconds and after
/// each checkpoint. Under heavy ingest one read took about eight minutes,
/// and every ingest request waited behind it until all the transform slots
/// were taken and sigiro stopped answering.
pub(crate) struct HealthRefresher {
    /// Requests a refresh. Holds at most one, so requests made while a refresh
    /// is queued or running become one.
    tx: Option<std::sync::mpsc::SyncSender<()>>,
    interrupt: Arc<duckdb::InterruptHandle>,
}

impl HealthRefresher {
    /// Start refreshing `project_id`'s counts from a clone of `conn`. The
    /// thread waits for requests for as long as the refresher lives: its
    /// channel closes when the refresher is dropped. The watchdog interrupts
    /// a count that passes its limit.
    pub(crate) fn start(
        project_id: &str,
        conn: &Connection,
        health: Arc<StorageHealth>,
        watchdog: &Watchdog,
    ) -> Option<Self> {
        let project = project_id.to_string();
        Self::spawn(project_id, conn, watchdog, move |conn| {
            health.refresh(&project, conn);
        })
    }

    fn spawn(
        project_id: &str,
        conn: &Connection,
        watchdog: &Watchdog,
        refresh: impl Fn(&Connection) + Send + 'static,
    ) -> Option<Self> {
        let conn = match conn.try_clone() {
            Ok(conn) => conn,
            Err(error) => {
                tracing::warn!(project_id, "storage health is not refreshed: {error}");
                return None;
            }
        };
        let interrupt = conn.interrupt_handle();
        let activity = watchdog.watch(project_id, Arc::clone(&interrupt));
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let spawned = std::thread::Builder::new()
            .name(format!("sigiro-health-{project_id}"))
            .spawn(move || {
                while rx.recv().is_ok() {
                    let _step = activity.begin(Step::HealthRefresh);
                    refresh(&conn);
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(project_id, "storage health is not refreshed: {error}");
            return None;
        }
        Some(Self {
            tx: Some(tx),
            interrupt,
        })
    }

    /// Ask for a refresh without waiting for it.
    pub(crate) fn request(&self) {
        if let Some(tx) = &self.tx {
            let _queued_or_full = tx.try_send(()).is_ok();
        }
    }
}

impl Drop for HealthRefresher {
    /// Stop the thread without waiting for it: a refresh under way is
    /// interrupted, and the thread then ends with its connection.
    fn drop(&mut self) {
        drop(self.tx.take());
        self.interrupt.interrupt();
    }
}

/// Data files in the current snapshot of `lake`, and rows inlined in its
/// catalog. Inlined rows live in one catalog table per table and schema
/// version, listed in `ducklake_inlined_data_tables`; a row is current while
/// its `_ducklake_end_snapshot` is NULL.
pub(crate) fn catalog_counts(conn: &Connection) -> anyhow::Result<(u64, u64)> {
    let files = data_file_count(conn)?;
    let mut inlined: i64 = 0;
    let metadata = "__ducklake_metadata_lake";
    let tables: Vec<String> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT table_name FROM \"{metadata}\".ducklake_inlined_data_tables"
        ))?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?
    };
    for table in tables {
        let quoted = table.replace('"', "\"\"");
        let rows: i64 = conn.query_row(
            &format!("SELECT count(*) FROM \"{metadata}\".\"{quoted}\" WHERE _ducklake_end_snapshot IS NULL"),
            [],
            |row| row.get(0),
        )?;
        inlined += rows;
    }
    Ok((files, u64::try_from(inlined).unwrap_or_default()))
}

/// Data files in the current snapshot of `lake`.
pub(crate) fn data_file_count(conn: &Connection) -> anyhow::Result<u64> {
    let files: i64 = conn.query_row(
        "SELECT coalesce(sum(file_count), 0)::BIGINT FROM ducklake_table_info('lake')",
        [],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(files).unwrap_or_default())
}

/// The soft open-files limit, read once. sigiro never raises it; maintenance
/// sizes its work to fit inside it.
pub(crate) fn open_files_limit() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one `rlimit` through a valid pointer.
    let status = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) };
    (status == 0 && limit.rlim_cur != libc::RLIM_INFINITY).then(|| {
        #[allow(clippy::useless_conversion)]
        u64::from(limit.rlim_cur)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_counts_until_the_next_success() {
        let health = StorageHealth::new();
        health.record_checkpoint("p", Some("Too many open files"));
        health.record_checkpoint("p", Some("Too many open files"));
        let p = &health.snapshot()["p"];
        assert_eq!(p.consecutive_checkpoint_failures, 2);
        assert_eq!(p.last_checkpoint_ok, Some(false));
        assert_eq!(
            p.last_checkpoint_error.as_deref(),
            Some("Too many open files")
        );
        health.record_checkpoint("p", None);
        let p = &health.snapshot()["p"];
        assert_eq!(
            (
                p.consecutive_checkpoint_failures,
                p.last_checkpoint_ok,
                p.last_checkpoint_error.clone()
            ),
            (0, Some(true), None)
        );
    }

    #[test]
    fn a_slow_refresh_runs_on_its_own_thread_and_requests_made_meanwhile_become_one() {
        let conn = crate::pool::open_duckdb().unwrap();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let watchdog = Watchdog::start(crate::stall::StepLimits::DEFAULT);
        let refresher = HealthRefresher::spawn("p", &conn, &watchdog, move |_| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
        })
        .unwrap();

        let started = std::time::Instant::now();
        for _ in 0..50 {
            refresher.request();
        }
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "asking for a refresh never waits for one"
        );
        std::thread::sleep(std::time::Duration::from_millis(900));
        let runs = runs.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            (1..=2).contains(&runs),
            "50 requests during one refresh run at most one more: {runs}"
        );
    }

    #[test]
    fn the_counts_are_read_on_the_refresher_thread() {
        let conn = crate::pool::open_duckdb().unwrap();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let watchdog = Watchdog::start(crate::stall::StepLimits::DEFAULT);
        let refresher = HealthRefresher::spawn("p", &conn, &watchdog, move |_| {
            let name = std::thread::current().name().map(str::to_owned);
            let _ignored = seen_tx.send(name).is_ok();
        })
        .unwrap();
        refresher.request();
        let name = seen_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(name.as_deref(), Some("sigiro-health-p"));
    }

    #[test]
    fn the_open_files_limit_is_readable() {
        assert!(open_files_limit().is_some_and(|limit| limit > 0));
    }
}
