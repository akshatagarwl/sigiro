//! Per-project writers.
//!
//! **Contract (#186).** An ingest request is acknowledged only after its rows
//! are committed to the project's DuckLake catalog. A local catalog is a DuckDB
//! file with its own WAL, so a committed row survives a crash. Every request
//! either commits or gets an error its sender can retry; nothing is buffered
//! after a success response, and nothing acknowledged is dropped.
//!
//! **Group commit.** Each project has one writer thread that owns the
//! project's single DuckDB writer connection. It takes every request that is
//! queued when it wakes, up to [`GROUP_COMMIT_BYTES`], and commits them as one
//! DuckLake snapshot. Under load the groups grow; when idle each request
//! commits on its own. With DuckLake data inlining on (see
//! `pool::INLINING_ROW_LIMIT`) a small commit is a catalog row insert, not
//! a Parquet file, so there is no flush timer or row threshold to tune (#228).
//!
//! **Memory (#188).** Queued requests hold byte permits from a process-wide and
//! a per-project budget until their commit finishes. A request that cannot get
//! its permits within [`QUEUE_WAIT`] is rejected with a retryable 503, so the
//! queued, decoded Arrow data is bounded in bytes, not in messages.
//!
//! **Maintenance (#228, #223).** The writer runs `CHECKPOINT lake` (DuckLake's
//! compaction and cleanup) on its own schedule. A failed checkpoint never
//! rejects ingest: it is retried with backoff, falls back to bounded steps, and
//! is reported on `/health` and as metrics. Only the disk cap rejects ingest.
//!
//! **Lifecycle (#190, #192).** A writer with nothing to do exits, returns its
//! connection to the pool and leaves the project evictable; the next request
//! starts a new one. On the way out it runs only bounded maintenance, since
//! requests that arrive meanwhile wait for it; the full checkpoint schedule
//! carries over to the next writer (#279). Shutdown has one deadline for every writer; a writer
//! still running at the deadline is interrupted and reported.

use anyhow::{Context, Result};
use arrow::array::{Array, StringArray, UInt64Array};
use arrow::record_batch::RecordBatch;
use dashmap::DashMap;
use duckdb::Connection;
use sigiro_segments::MetricBatches;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tracing_attributes::instrument;

use crate::pool::ProjectPool;
use crate::types::{IngestMsg, SignalTable};
use sigiro_core::drain::DrainTree;

pub use crate::disk_gate::DiskCapacityState;
use crate::stall::{Activity, Step, StepLimits, Watchdog};
use crate::storage_health::HealthRefresher;
pub use crate::storage_health::StorageHealth;

/// Errors from the ingest router.
#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    /// The project's writer stopped before it committed this request.
    #[error("writer stopped for project {project_id}")]
    WriterStopped { project_id: String },
    /// Failed to open the project's DuckLake catalog.
    #[error("connection failed for project {project_id}: {source:#}")]
    ConnectionFailed {
        project_id: String,
        #[source]
        source: anyhow::Error,
    },
    /// On-disk footprint reached the configured `SIGIRO_MAX_DISK_BYTES` cap —
    /// ingest is rejected to keep the box from filling its disk. Maps to HTTP
    /// 507 / gRPC `resource_exhausted`, distinct from an internal 500.
    #[error("disk capacity exceeded — ingest rejected to protect the box")]
    DiskCapacityExceeded,
    /// The queued-bytes budget stayed full for [`QUEUE_WAIT`]: the writer is
    /// behind. Maps to HTTP 503 + `Retry-After` / gRPC `unavailable`.
    #[error("ingest queue for project {project_id} is full — retry shortly")]
    QueueFull { project_id: String },
    /// The commit failed. Nothing from this request was stored, so the sender
    /// may retry it. Maps to HTTP 503 / gRPC `unavailable`.
    #[error("commit failed for project {project_id}: {message}")]
    CommitFailed { project_id: String, message: String },
    /// The writer did not commit this request within [`COMMIT_WAIT`]. It may
    /// still commit it; a retry is then recognised by its request key and not
    /// stored twice. Maps to HTTP 503 / gRPC `unavailable`.
    #[error("project {project_id} did not commit within {waited_ms}ms; retry")]
    CommitTimedOut { project_id: String, waited_ms: u64 },
    /// Expensive work reached its process-wide concurrency budget.
    #[error(transparent)]
    Admission(#[from] crate::workload::AdmissionError),
}

/// Largest group of queued requests committed as one transaction. Bounds the
/// size of one DuckLake snapshot and of the writer's in-flight data.
const GROUP_COMMIT_BYTES: usize = 8 * 1024 * 1024;

/// How long a request waits for queued-bytes permits before it is rejected.
const QUEUE_WAIT: Duration = Duration::from_secs(2);

/// How long a queued request waits for its commit. A writer stuck in one
/// DuckDB statement used to hold every request's connection open until the
/// statement finished, eight minutes in the stall this bound came from.
const COMMIT_WAIT: Duration = Duration::from_secs(60);

/// A writer with no requests and no maintenance due for this long exits and
/// returns its connection, so the project can be evicted (#190).
const WRITER_IDLE: Duration = Duration::from_secs(60);

/// How often a request waiting for an exiting writer checks whether its
/// thread has finished. Polling keeps the wait cancel-safe: nothing is lost
/// when the request is dropped.
const WRITER_EXIT_POLL: Duration = Duration::from_millis(20);

/// How often a busy writer asks for its data-file and inlined-row counts for
/// `/health` and metrics to be read again, on the project's
/// [`HealthRefresher`] thread.
const HEALTH_REFRESH: Duration = Duration::from_secs(10);

/// Bytes per semaphore permit. Permits are counted in KiB so a budget of
/// gigabytes fits the semaphore's `u32` request size.
const PERMIT_BYTES: usize = 1024;

/// The process-wide and per-project queued-bytes budgets (#188).
#[derive(Clone)]
struct QueueBudget {
    global: Arc<Semaphore>,
    global_permits: u32,
    project_permits: u32,
}

impl QueueBudget {
    fn new(global_bytes: usize, project_bytes: usize) -> Self {
        let permits = |bytes: usize| -> u32 {
            u32::try_from((bytes / PERMIT_BYTES).max(1)).unwrap_or(u32::MAX)
        };
        let global_permits = permits(global_bytes);
        let project_permits = permits(project_bytes).min(global_permits);
        Self {
            global: Arc::new(Semaphore::new(global_permits as usize)),
            global_permits,
            project_permits,
        }
    }

    /// Permits a request of `bytes` needs. Every request costs at least one,
    /// so the message count is bounded too; a request larger than a project's
    /// whole budget takes the whole budget and runs alone.
    fn permits_for(&self, bytes: usize) -> u32 {
        let permits = u32::try_from(bytes.div_ceil(PERMIT_BYTES)).unwrap_or(u32::MAX);
        permits.clamp(1, self.project_permits)
    }

    /// Wait up to `wait` for both permits. The project's are taken first, so
    /// one busy project waits on its own share before it can hold global ones.
    async fn acquire(
        &self,
        project: &Arc<Semaphore>,
        bytes: usize,
        wait: Duration,
    ) -> Option<QueuePermit> {
        let permits = self.permits_for(bytes);
        tokio::time::timeout(wait, async {
            let project = Arc::clone(project).acquire_many_owned(permits).await.ok()?;
            let global = Arc::clone(&self.global)
                .acquire_many_owned(permits)
                .await
                .ok()?;
            Some(QueuePermit {
                _project: project,
                _global: global,
            })
        })
        .await
        .ok()
        .flatten()
    }

    fn queued_bytes(&self) -> usize {
        (self.global_permits as usize - self.global.available_permits()) * PERMIT_BYTES
    }
}

/// Byte permits held by one queued request until its commit finishes.
struct QueuePermit {
    _project: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
}

/// The identity of one OTLP export request: a hash of its signal and its
/// decompressed body. An exporter that retries resends the same bytes, so a
/// retry has the same key, and a committed key is not stored again (#187).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct RequestKey([u8; 16]);

impl RequestKey {
    pub fn of(signal: &str, body: &[u8]) -> Self {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(signal.as_bytes());
        hasher.update([0]);
        hasher.update(body);
        let digest = hasher.finalize();
        let mut key = [0; 16];
        key.copy_from_slice(&digest[..16]);
        Self(key)
    }

    fn hex(&self) -> String {
        hex::encode(self.0)
    }
}

/// How long a committed request key is remembered. Exporters retry within
/// minutes; a Collector's persistent queue may resend after an outage.
const REQUEST_KEY_WINDOW_HOURS: u32 = 24;
/// How often a writer forgets request keys older than the window.
const REQUEST_KEY_PRUNE_INTERVAL: Duration = Duration::from_secs(600);

/// One queued ingest request.
struct Job {
    msg: IngestMsg,
    request: Option<RequestKey>,
    bytes: usize,
    ack: oneshot::Sender<Result<(), String>>,
    _permit: QueuePermit,
}

enum WriterCommand {
    Ingest(Box<Job>),
    RetentionCleanup {
        days: u32,
        ack: oneshot::Sender<Result<(), String>>,
    },
    Stop,
}

/// The error a request gets when it was queued behind a commit that found the
/// database invalidated. Retrying it reopens the project.
const INVALIDATED: &str =
    "DuckDB invalidated the project's database; it reopens on the next request, retry";

/// Why a writer thread stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriterExit {
    Idle,
    Stopped,
    /// The writer's database cannot be used again: DuckDB invalidated it, or
    /// a failed commit's rollback kept failing. The project reopens on the
    /// next request.
    Invalidated,
}

/// A running writer, shared between the router and its thread.
struct WriterHandle {
    id: u64,
    tx: std_mpsc::Sender<WriterCommand>,
    /// False once the thread has decided to exit. Senders check it and send
    /// under the same lock, so every request sent while it is true is still
    /// in the channel when the thread drains it on the way out.
    open: parking_lot::Mutex<bool>,
    project_budget: Arc<Semaphore>,
    interrupt: Arc<duckdb::InterruptHandle>,
    thread: parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// A writer connection taken from the pool on a blocking thread. If the
/// request that asked for it is dropped before it is claimed, as when a
/// client disconnects during overload, the connection goes back to the pool
/// instead of being closed. Without this the project's pool slot stays empty
/// and every later request fails until the server restarts.
struct WriterLease {
    pool: Arc<ProjectPool>,
    project_id: String,
    conn: Option<Connection>,
}

impl WriterLease {
    fn into_connection(mut self) -> Connection {
        self.conn
            .take()
            .expect("a lease holds its connection until claimed")
    }
}

impl Drop for WriterLease {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            tracing::warn!(
                project_id = %self.project_id,
                "returning a writer connection whose request was dropped"
            );
            self.pool.return_writer(&self.project_id, conn);
        }
    }
}

impl WriterHandle {
    /// Queue a command unless the writer is exiting; returns it back if so.
    fn send(&self, command: WriterCommand) -> std::result::Result<(), WriterCommand> {
        let open = self.open.lock();
        if !*open {
            return Err(command);
        }
        self.tx.send(command).map_err(|error| error.0)
    }

    fn close(&self) {
        *self.open.lock() = false;
    }

    fn is_open(&self) -> bool {
        *self.open.lock()
    }

    /// Open and its thread still running: requests sent now get committed.
    fn is_serving(&self) -> bool {
        self.is_open() && !self.has_died()
    }

    fn take_thread(&self) -> Option<std::thread::JoinHandle<()>> {
        self.thread.lock().take()
    }

    fn has_died(&self) -> bool {
        self.is_open()
            && self
                .thread
                .lock()
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
    }
}

/// Routes ingest to per-project writers and waits for each commit.
pub struct MsgRouter {
    pool: Arc<ProjectPool>,
    writers: Arc<DashMap<String, Arc<WriterHandle>>>,
    initializers: DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    next_writer_id: AtomicU64,
    budget: QueueBudget,
    maintenance: MaintenanceSchedule,
    /// Each project's maintenance state while it has no writer, so the
    /// checkpoint schedule survives writers that go idle and restart.
    maintenance_state: Arc<DashMap<String, Maintenance>>,
    disk: Arc<DiskCapacityState>,
    health: Arc<StorageHealth>,
    workloads: crate::workload::WorkloadBudget,
    stopping: std::sync::atomic::AtomicBool,
    /// Interrupts a writer step that runs past its limit.
    watchdog: Arc<Watchdog>,
    /// How long a request waits for its commit: [`COMMIT_WAIT`] outside tests.
    commit_wait: Duration,
}

impl MsgRouter {
    /// The production router: budgets and schedule from config, and the given
    /// disk gate.
    pub fn new(pool: Arc<ProjectPool>, disk: Arc<DiskCapacityState>) -> Result<Self> {
        let budget = QueueBudget::new(
            crate::config::ingest_queue_bytes()?,
            crate::config::ingest_project_queue_bytes()?,
        );
        let maintenance = MaintenanceSchedule::from_config()?;
        Ok(Self::with_parts(pool, disk, budget, maintenance))
    }

    fn with_parts(
        pool: Arc<ProjectPool>,
        disk: Arc<DiskCapacityState>,
        budget: QueueBudget,
        maintenance: MaintenanceSchedule,
    ) -> Self {
        Self {
            pool,
            writers: Arc::new(DashMap::new()),
            initializers: DashMap::new(),
            next_writer_id: AtomicU64::new(0),
            budget,
            maintenance,
            maintenance_state: Arc::new(DashMap::new()),
            disk,
            health: StorageHealth::new(),
            workloads: crate::workload::WorkloadBudget::new(),
            stopping: std::sync::atomic::AtomicBool::new(false),
            watchdog: Watchdog::start(StepLimits::DEFAULT),
            commit_wait: COMMIT_WAIT,
        }
    }

    /// Shorter waits and step limits, so a test can stall a writer.
    #[cfg(test)]
    fn with_deadlines(mut self, commit_wait: Duration, limits: StepLimits) -> Self {
        self.commit_wait = commit_wait;
        self.watchdog = Watchdog::start(limits);
        self
    }

    /// Shared handle to the disk-capacity gate, so the storage-maintenance task
    /// can sample and trip/clear the same state the ingest gate reads.
    pub(crate) fn disk_state(&self) -> Arc<DiskCapacityState> {
        Arc::clone(&self.disk)
    }

    /// Per-project checkpoint and file state, for `/health` and metrics.
    pub(crate) fn storage_health(&self) -> Arc<StorageHealth> {
        Arc::clone(&self.health)
    }

    /// Decoded bytes waiting for a commit, all projects.
    pub(crate) fn queued_bytes(&self) -> usize {
        self.budget.queued_bytes()
    }

    /// Explicit lifecycle start. Logs activation and ensures the router is ready.
    /// Callers should invoke this once after `new()` before accepting traffic.
    pub fn start(&self) {
        tracing::info!("MsgRouter started — accepting ingest messages");
    }

    /// True if a writer thread died without exiting through its lifecycle
    /// (a panic). Its project's requests fail until the next request replaces it.
    pub(crate) fn has_dead_writers(&self) -> bool {
        self.writers.iter().any(|entry| entry.value().has_died())
    }

    pub(crate) fn workloads(&self) -> crate::workload::WorkloadBudget {
        self.workloads.clone()
    }

    pub(crate) async fn run_retention_cleanup(&self, days: u32) -> Result<()> {
        for project_id in self.pool.known_project_ids() {
            let (ack, done) = oneshot::channel();
            self.submit(&project_id, WriterCommand::RetentionCleanup { days, ack })
                .await
                .map_err(|e| anyhow::anyhow!("failed to queue retention cleanup: {e}"))?;
            match done
                .await
                .with_context(|| format!("retention writer stopped for {project_id}"))?
            {
                Ok(()) => {
                    tracing::debug!(project_id, days, "retention cleanup completed");
                }
                Err(error) => anyhow::bail!("retention cleanup failed for {project_id}: {error}"),
            }
        }
        Ok(())
    }

    /// The project's running writer, starting one if there is none. A writer
    /// that is exiting is joined first: it returns the project's connection to
    /// the pool on its way out, and the new writer takes it from there.
    async fn writer(&self, project_id: &str) -> Result<Arc<WriterHandle>, RouterError> {
        if let Some(handle) = self.writers.get(project_id).map(|e| Arc::clone(e.value()))
            && handle.is_serving()
        {
            return Ok(handle);
        }

        let initializer = self
            .initializers
            .entry(project_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _initializing = initializer.lock().await;
        if let Some(handle) = self.writers.get(project_id).map(|e| Arc::clone(e.value())) {
            if handle.is_serving() {
                return Ok(handle);
            }
            self.join_writer(project_id, &handle).await;
        }
        if self.stopping.load(Ordering::Acquire) {
            return Err(RouterError::WriterStopped {
                project_id: project_id.to_string(),
            });
        }

        let pid = project_id.to_string();
        let permit = self
            .workloads
            .try_acquire(crate::workload::WorkloadClass::ProjectInit)?;
        let pool = Arc::clone(&self.pool);
        let open_pid = pid.clone();
        let lease = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = pool.create_project_writer(&open_pid)?;
            Ok(WriterLease {
                pool,
                project_id: open_pid,
                conn: Some(conn),
            })
        })
        .await
        .map_err(|source| RouterError::ConnectionFailed {
            project_id: pid.clone(),
            source: anyhow::anyhow!("project initialization task failed: {source}"),
        })?
        .map_err(|source| RouterError::ConnectionFailed {
            project_id: pid.clone(),
            source,
        })?;

        let handle = self.spawn_writer(&pid, lease.into_connection())?;
        self.writers.insert(pid.clone(), Arc::clone(&handle));
        self.initializers.remove(&pid);
        Ok(handle)
    }

    fn spawn_writer(
        &self,
        project_id: &str,
        conn: Connection,
    ) -> Result<Arc<WriterHandle>, RouterError> {
        let (tx, rx) = std_mpsc::channel();
        let handle = Arc::new(WriterHandle {
            id: self.next_writer_id.fetch_add(1, Ordering::Relaxed),
            tx,
            open: parking_lot::Mutex::new(true),
            project_budget: Arc::new(Semaphore::new(self.budget.project_permits as usize)),
            interrupt: conn.interrupt_handle(),
            thread: parking_lot::Mutex::new(None),
        });
        let writer = Writer {
            project_id: project_id.to_string(),
            handle: Arc::clone(&handle),
            writers: Arc::clone(&self.writers),
            pool: Arc::clone(&self.pool),
            health: Arc::clone(&self.health),
            schedule: self.maintenance,
            maintenance_state: Arc::clone(&self.maintenance_state),
            activity: self
                .watchdog
                .watch(project_id, Arc::clone(&handle.interrupt)),
            watchdog: Arc::clone(&self.watchdog),
        };
        let conn_slot = Arc::new(parking_lot::Mutex::new(Some(conn)));
        let thread_conn = Arc::clone(&conn_slot);
        let thread = std::thread::Builder::new()
            .name(format!("sigiro-writer-{project_id}"))
            .spawn(move || {
                let conn = thread_conn.lock().take().expect("connection moves once");
                writer.run(conn, &rx);
            })
            .map_err(|error| {
                if let Some(conn) = conn_slot.lock().take() {
                    self.pool.return_writer(project_id, conn);
                }
                RouterError::ConnectionFailed {
                    project_id: project_id.to_string(),
                    source: anyhow::anyhow!("failed to spawn writer thread: {error}"),
                }
            })?;
        *handle.thread.lock() = Some(thread);
        tracing::info!(project_id, "writer started");
        Ok(handle)
    }

    /// Wait for an exiting writer to finish and forget it.
    ///
    /// The thread handle stays on the writer until the thread has finished.
    /// A request dropped while waiting here (a client that gives up during a
    /// slow final checkpoint) then leaves the next request to wait in its
    /// place, instead of opening a second writer while this one still holds
    /// the project's connection.
    ///
    /// A thread that panicked dropped that connection, so the project's
    /// instance is dropped too and the caller opens the project again.
    async fn join_writer(&self, project_id: &str, handle: &Arc<WriterHandle>) {
        while handle
            .thread
            .lock()
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            tokio::time::sleep(WRITER_EXIT_POLL).await;
        }
        if let Some(thread) = handle.take_thread()
            && thread.join().is_err()
        {
            tracing::error!(project_id, "writer thread panicked");
            self.pool.discard_lost_writer(project_id);
        }
        self.writers
            .remove_if(project_id, |_, current| current.id == handle.id);
    }

    /// Queue a command on the project's writer, replacing a writer that
    /// exited between lookup and send.
    async fn submit(
        &self,
        project_id: &str,
        mut command: WriterCommand,
    ) -> Result<(), RouterError> {
        for _ in 0..3 {
            let handle = self.writer(project_id).await?;
            match handle.send(command) {
                Ok(()) => return Ok(()),
                Err(returned) => command = returned,
            }
        }
        Err(RouterError::WriterStopped {
            project_id: project_id.to_string(),
        })
    }

    /// Commit one ingest request. Returns once its rows are committed, or with
    /// the reason they were not. A request whose `request` key was committed
    /// in the last day is acknowledged without storing it again.
    #[instrument(skip_all, fields(project_id = %msg.project_id()))]
    pub async fn send(
        &self,
        msg: IngestMsg,
        request: Option<RequestKey>,
    ) -> Result<(), RouterError> {
        if self.disk.is_over_cap() {
            return Err(RouterError::DiskCapacityExceeded);
        }
        let project_id = msg.project_id().to_string();

        let bytes = msg_byte_size(&msg);
        let handle = self.writer(&project_id).await?;
        let permit = self
            .budget
            .acquire(&handle.project_budget, bytes, QUEUE_WAIT)
            .await
            .ok_or_else(|| RouterError::QueueFull {
                project_id: project_id.clone(),
            })?;
        let (ack, committed) = oneshot::channel();
        let job = Box::new(Job {
            msg,
            request,
            bytes,
            ack,
            _permit: permit,
        });
        self.submit(&project_id, WriterCommand::Ingest(job)).await?;
        let Ok(committed) = tokio::time::timeout(self.commit_wait, committed).await else {
            return Err(RouterError::CommitTimedOut {
                project_id,
                waited_ms: self.commit_wait.as_millis() as u64,
            });
        };
        match committed {
            Ok(Ok(())) => {}
            Ok(Err(message)) => {
                return Err(RouterError::CommitFailed {
                    project_id,
                    message,
                });
            }
            Err(_) => return Err(RouterError::WriterStopped { project_id }),
        }
        Ok(())
    }

    /// Stop every writer within one deadline (`SIGIRO_SHUTDOWN_TIMEOUT_SECS`).
    ///
    /// Writers commit what is already queued, then return their connections.
    /// A writer still running at the deadline has its DuckDB statement
    /// interrupted; its uncommitted requests were never acknowledged, so their
    /// senders retry them. Any writer that did not stop is reported.
    pub async fn shutdown_and_wait(&self) -> Result<()> {
        self.stopping.store(true, Ordering::Release);
        let budget = Duration::from_secs(crate::config::shutdown_timeout_secs()?);
        let writers: Vec<(String, Arc<WriterHandle>)> = self
            .writers
            .iter()
            .map(|entry| (entry.key().clone(), Arc::clone(entry.value())))
            .collect();
        let failures = stop_writers(writers, budget).await;
        anyhow::ensure!(
            failures.is_empty(),
            "writer shutdown failed: {}",
            failures.join("; ")
        );
        Ok(())
    }
}

/// Ask every writer to stop, wait until `budget` has passed in total, then
/// interrupt the stragglers and give them one more second.
async fn stop_writers(writers: Vec<(String, Arc<WriterHandle>)>, budget: Duration) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + budget;
    let mut joins = Vec::new();
    for (project_id, handle) in writers {
        let _ignored = handle.send(WriterCommand::Stop).is_ok();
        if let Some(thread) = handle.take_thread() {
            joins.push((
                project_id,
                handle,
                tokio::task::spawn_blocking(move || thread.join()),
            ));
        }
    }
    let mut failures = Vec::new();
    for (project_id, handle, mut join) in joins {
        let joined = match tokio::time::timeout_at(deadline, &mut join).await {
            Ok(result) => Some(result),
            Err(_) => {
                handle.interrupt.interrupt();
                tokio::time::timeout(Duration::from_secs(1), &mut join)
                    .await
                    .ok()
            }
        };
        match joined {
            Some(Ok(Ok(()))) => {}
            Some(Ok(Err(_))) => failures.push(format!("{project_id}: writer thread panicked")),
            Some(Err(error)) => failures.push(format!("{project_id}: writer join failed: {error}")),
            None => failures.push(format!(
                "{project_id}: writer did not stop within {}s and ignored the interrupt; \
                 its queued requests were not acknowledged",
                budget.as_secs()
            )),
        }
    }
    failures
}

/// When a writer runs `CHECKPOINT lake`.
#[derive(Debug, Clone, Copy)]
struct MaintenanceSchedule {
    /// Routine maintenance interval (`SIGIRO_CHECKPOINT_INTERVAL_SECS`).
    interval: Duration,
    /// Data files written since the last checkpoint that trigger one early.
    /// Derived from the open-files limit, which sigiro never raises.
    file_budget: u64,
    /// Upper bound on files one fallback merge opens.
    merge_files: u64,
    /// First retry delay after a failure; doubles up to `interval`.
    first_retry: Duration,
    /// How long a writer waits for work before it exits ([`WRITER_IDLE`]).
    idle: Duration,
}

impl MaintenanceSchedule {
    fn from_config() -> Result<Self> {
        let fd_limit = crate::storage_health::open_files_limit();
        let schedule = Self::new(
            Duration::from_secs(crate::config::checkpoint_interval_secs()?),
            fd_limit,
        );
        Ok(Self {
            idle: crate::failpoint::value("writer.idle_ms")
                .map_or(schedule.idle, Duration::from_millis),
            ..schedule
        })
    }

    fn new(interval: Duration, fd_limit: Option<u64>) -> Self {
        let quarter = fd_limit.map_or(1024, |limit| (limit / 4).max(16));
        Self {
            interval,
            file_budget: quarter,
            merge_files: quarter,
            first_retry: Duration::from_secs(30).min(interval),
            idle: WRITER_IDLE,
        }
    }

    /// Delay before the next attempt after `failures` consecutive failures.
    fn retry_after(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(16);
        self.first_retry
            .saturating_mul(1 << doublings)
            .min(self.interval)
    }
}

/// The state one writer thread owns.
struct Writer {
    project_id: String,
    handle: Arc<WriterHandle>,
    writers: Arc<DashMap<String, Arc<WriterHandle>>>,
    pool: Arc<ProjectPool>,
    health: Arc<StorageHealth>,
    schedule: MaintenanceSchedule,
    maintenance_state: Arc<DashMap<String, Maintenance>>,
    /// The writer connection's steps, for the stall watchdog.
    activity: Arc<Activity>,
    watchdog: Arc<Watchdog>,
}

impl Writer {
    fn run(self, conn: Connection, rx: &std_mpsc::Receiver<WriterCommand>) {
        let project_id = self.project_id.clone();
        let inlining = InliningLimits::CATALOG;
        let mut tables = Tables::new(conn, inlining);
        let mut maintenance = self
            .maintenance_state
            .remove(&project_id)
            .map_or_else(|| Maintenance::new(self.schedule), |(_, state)| state);
        let readers = self.pool.get_project(&project_id).ok();
        let refresher = HealthRefresher::start(
            &project_id,
            &tables.conn,
            Arc::clone(&self.health),
            &self.watchdog,
        );
        let refresh_health = || {
            if let Some(refresher) = &refresher {
                refresher.request();
            }
        };
        refresh_health();
        let mut exit = self.serve(&mut tables, &mut maintenance, rx, &refresh_health);

        pause_if_asked(&project_id);
        self.handle.close();
        crate::failpoint::reach("writer.exit.closed");
        while exit != WriterExit::Invalidated
            && let Ok(command) = rx.try_recv()
        {
            if let Some(WriterExit::Invalidated) =
                self.handle_command(&mut tables, &mut maintenance, command, rx)
            {
                exit = WriterExit::Invalidated;
            }
        }
        if exit == WriterExit::Idle && maintenance.dirty() {
            let _step = self.activity.begin(Step::Maintenance);
            maintenance.before_idle_exit(&project_id, &tables.conn, &self.health);
        }
        drop(refresher);
        self.maintenance_state
            .insert(project_id.clone(), maintenance);
        if let Err(error) = tables.end_failed_transaction() {
            tracing::error!(project_id, "{error:#}");
            exit = WriterExit::Invalidated;
        }
        if exit == WriterExit::Invalidated {
            while let Ok(command) = rx.try_recv() {
                if let WriterCommand::Ingest(job) = command {
                    let _ignored = job.ack.send(Err(INVALIDATED.to_string())).is_ok();
                }
            }
            if let Some(readers) = &readers {
                self.pool.discard_invalidated(&project_id, readers);
            }
            drop(tables);
            self.writers
                .remove_if(&project_id, |_, current| current.id == self.handle.id);
            tracing::error!(project_id, ?exit, "writer stopped");
            return;
        }
        crate::failpoint::reach("writer.exit.before_return");
        self.pool
            .return_writer(&project_id, tables.into_connection());
        crate::failpoint::reach("writer.exit.after_return");

        if exit == WriterExit::Idle {
            self.writers
                .remove_if(&project_id, |_, current| current.id == self.handle.id);
        }
        tracing::info!(project_id, ?exit, "writer stopped");
    }

    fn serve(
        &self,
        tables: &mut Tables,
        maintenance: &mut Maintenance,
        rx: &std_mpsc::Receiver<WriterCommand>,
        refresh_health: &dyn Fn(),
    ) -> WriterExit {
        let mut last_activity = Instant::now();
        let mut last_refresh = Instant::now();
        loop {
            let wake = maintenance
                .next_due()
                .min(last_activity + self.schedule.idle);
            match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(command) => {
                    if let Some(exit) = self.handle_command(tables, maintenance, command, rx) {
                        return exit;
                    }
                    last_activity = Instant::now();
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return WriterExit::Stopped,
            }
            let now = Instant::now();
            if maintenance.is_due(now) {
                let step = self.activity.begin(Step::Maintenance);
                maintenance.checkpoint(&self.project_id, &tables.conn, &self.health);
                drop(step);
                refresh_health();
                last_refresh = Instant::now();
            } else if now >= last_activity + self.schedule.idle {
                return WriterExit::Idle;
            } else if now >= last_refresh + HEALTH_REFRESH {
                refresh_health();
                last_refresh = now;
            }
        }
    }

    /// Handle one command. An ingest also takes every ingest queued behind
    /// it, up to [`GROUP_COMMIT_BYTES`], and commits them together. Returns
    /// `Some` when the writer must stop (a `Stop`, possibly found while
    /// grouping).
    fn handle_command(
        &self,
        tables: &mut Tables,
        maintenance: &mut Maintenance,
        command: WriterCommand,
        rx: &std_mpsc::Receiver<WriterCommand>,
    ) -> Option<WriterExit> {
        match command {
            WriterCommand::Ingest(job) => {
                let mut group = vec![*job];
                let mut bytes = group[0].bytes;
                let mut next = None;
                while bytes < GROUP_COMMIT_BYTES {
                    match rx.try_recv() {
                        Ok(WriterCommand::Ingest(job)) => {
                            bytes += job.bytes;
                            group.push(*job);
                        }
                        Ok(other) => {
                            next = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if self.commit(tables, maintenance, group) {
                    return Some(WriterExit::Invalidated);
                }
                next.and_then(|command| self.handle_command(tables, maintenance, command, rx))
            }
            WriterCommand::RetentionCleanup { days, ack } => {
                let step = self.activity.begin(Step::Retention);
                let result = tables.retention_cleanup(&self.project_id, days);
                drop(step);
                let invalidated = result.as_ref().is_err_and(crate::pool::is_invalidated);
                if invalidated {
                    self.handle.close();
                }
                if ack.send(result.map_err(|e| format!("{e:#}"))).is_err() {
                    tracing::debug!(project_id = %self.project_id, "retention cleanup receiver dropped");
                }
                invalidated.then_some(WriterExit::Invalidated)
            }
            WriterCommand::Stop => Some(WriterExit::Stopped),
        }
    }

    /// Commit a group in one transaction and acknowledge each request. If the
    /// group fails, each request is retried alone, so one bad request cannot
    /// fail the others. Returns true when DuckDB invalidated the database:
    /// every request in the group then fails, since no retry can succeed.
    /// The writer closes before any request hears so, so a request retried
    /// at once finds it closed and reopens the project instead of queueing
    /// behind the invalidated database and failing again.
    fn commit(&self, tables: &mut Tables, maintenance: &mut Maintenance, group: Vec<Job>) -> bool {
        let msgs: Vec<(&IngestMsg, Option<RequestKey>)> =
            group.iter().map(|job| (&job.msg, job.request)).collect();
        let step = self.activity.begin(Step::Commit);
        let committed =
            stall_if_asked(&self.project_id, &tables.conn).unwrap_or_else(|| tables.commit(&msgs));
        drop(step);
        match committed {
            Ok(written) => {
                if written.retries > 0 {
                    tracing::info!(
                        project_id = %self.project_id,
                        retries = written.retries,
                        "acknowledged retried requests without storing them again"
                    );
                }
                maintenance.wrote(written);
                self.pool.touch_project(&self.project_id);
                for job in group {
                    let _ignored = job.ack.send(Ok(())).is_ok();
                }
                false
            }
            Err(error) if group.len() == 1 || crate::pool::is_invalidated(&error) => {
                tracing::error!(project_id = %self.project_id, "commit failed: {error:#}");
                let invalidated = crate::pool::is_invalidated(&error);
                if invalidated {
                    self.handle.close();
                }
                for job in group {
                    let _ignored = job.ack.send(Err(format!("{error:#}"))).is_ok();
                }
                invalidated
            }
            Err(error) => {
                tracing::warn!(
                    project_id = %self.project_id,
                    requests = group.len(),
                    "group commit failed, committing each request alone: {error:#}"
                );
                let mut invalidated = false;
                for job in group {
                    if invalidated {
                        let _ignored = job.ack.send(Err(INVALIDATED.to_string())).is_ok();
                    } else {
                        invalidated = self.commit(tables, maintenance, vec![job]);
                    }
                }
                invalidated
            }
        }
    }
}

/// Projects whose next commit runs a DuckDB statement that never ends
/// instead, for tests that stall a writer the way a slow catalog read did.
#[cfg(test)]
static STALL_NEXT_COMMIT: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// Run the stall a test asked for, if it asked for one for `project_id`.
/// The statement ends only when it is interrupted.
#[cfg(test)]
fn stall_if_asked(project_id: &str, conn: &Connection) -> Option<Result<Written>> {
    let mut stalls = STALL_NEXT_COMMIT.lock();
    let at = stalls.iter().position(|stalled| stalled == project_id)?;
    stalls.swap_remove(at);
    drop(stalls);
    let stalled = conn
        .query_row("SELECT count(*) FROM range(10000000000000)", [], |row| {
            row.get::<_, i64>(0)
        })
        .context("stalled commit");
    Some(stalled.map(|_| Written::default()))
}

/// Outside tests no commit is stalled.
#[cfg(not(test))]
fn stall_if_asked(_project_id: &str, _conn: &Connection) -> Option<Result<Written>> {
    None
}

/// Projects whose writer, once it stops serving, waits half a second before
/// it closes, for tests that send a request in that window.
#[cfg(test)]
static PAUSE_BEFORE_CLOSE: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// Wait before closing, if a test asked for it for `project_id`.
#[cfg(test)]
fn pause_if_asked(project_id: &str) {
    let mut pauses = PAUSE_BEFORE_CLOSE.lock();
    let Some(at) = pauses.iter().position(|paused| paused == project_id) else {
        return;
    };
    pauses.swap_remove(at);
    drop(pauses);
    std::thread::sleep(Duration::from_millis(500));
}

#[cfg(not(test))]
fn pause_if_asked(_project_id: &str) {}

/// What one commit wrote, for scheduling maintenance.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Written {
    rows: u64,
    /// Tables whose rows went to a new Parquet file rather than inline.
    files: u64,
    /// Requests skipped because their key was already committed.
    retries: u64,
}

/// The most rows DuckLake inlines into the catalog per table and commit.
#[derive(Debug, Clone, Copy)]
struct InliningLimits {
    rows: usize,
    profiles: usize,
}

impl InliningLimits {
    const CATALOG: Self = Self {
        rows: crate::pool::INLINING_ROW_LIMIT,
        profiles: 0,
    };

    fn for_table(self, table: SignalTable) -> usize {
        if table == SignalTable::Profiles {
            self.profiles
        } else {
            self.rows
        }
    }
}

/// When the next `CHECKPOINT lake` runs, and how the last ones went.
struct Maintenance {
    schedule: MaintenanceSchedule,
    next: Instant,
    failures: u32,
    written: Written,
}

impl Maintenance {
    fn new(schedule: MaintenanceSchedule) -> Self {
        Self {
            schedule,
            next: Instant::now() + schedule.interval,
            failures: 0,
            written: Written::default(),
        }
    }

    fn wrote(&mut self, written: Written) {
        self.written.rows += written.rows;
        self.written.files += written.files;
    }

    /// Anything committed since the last successful checkpoint.
    fn dirty(&self) -> bool {
        self.written.rows > 0
    }

    /// Too many new files trigger a checkpoint early, unless one is already
    /// failing (then the backoff decides).
    fn files_due(&self) -> bool {
        self.failures == 0 && self.written.files >= self.schedule.file_budget
    }

    fn next_due(&self) -> Instant {
        if self.files_due() {
            Instant::now()
        } else {
            self.next
        }
    }

    fn is_due(&self, now: Instant) -> bool {
        self.files_due() || now >= self.next
    }

    /// Maintenance for a writer that is going idle: only the bounded steps,
    /// with the merge capped at [`IDLE_MERGE_BUDGET`]. The full checkpoint
    /// runs on its schedule while a writer is serving, where requests queue
    /// behind it instead of waiting for the writer to exit.
    fn before_idle_exit(&mut self, project_id: &str, conn: &Connection, health: &StorageHealth) {
        let started = Instant::now();
        let result = with_threads(conn, CHECKPOINT_THREADS, || {
            bounded_maintenance(conn, self.schedule.merge_files, IDLE_MERGE_BUDGET)
        });
        let elapsed_ms = started.elapsed().as_millis();
        match result {
            Ok(()) => {
                self.written = Written::default();
                tracing::info!(
                    project_id,
                    elapsed_ms,
                    "idle DuckLake maintenance completed"
                );
            }
            Err(error) => {
                health.record_checkpoint(project_id, Some(&format!("{error:#}")));
                tracing::warn!(
                    project_id,
                    elapsed_ms,
                    "idle DuckLake maintenance failed; ingest continues: {error:#}"
                );
            }
        }
    }

    fn checkpoint(&mut self, project_id: &str, conn: &Connection, health: &StorageHealth) {
        let started = Instant::now();
        let outcome = run_checkpoint(conn, self.schedule.merge_files);
        let elapsed_ms = started.elapsed().as_millis();
        match &outcome {
            CheckpointOutcome::Done => {
                self.failures = 0;
                self.next = Instant::now() + self.schedule.interval;
                self.written = Written::default();
                health.record_checkpoint(project_id, None);
                tracing::info!(project_id, elapsed_ms, "DuckLake CHECKPOINT completed");
            }
            CheckpointOutcome::Failed { error, fallback } => {
                self.failures += 1;

                let retry = if fallback.is_ok() {
                    self.schedule.first_retry
                } else {
                    self.schedule.retry_after(self.failures)
                };
                self.next = Instant::now() + retry;
                if fallback.is_ok() {
                    self.written = Written::default();
                }
                health.record_checkpoint(project_id, Some(error));
                tracing::warn!(
                    project_id,
                    elapsed_ms,
                    failures = self.failures,
                    retry_in_secs = retry.as_secs(),
                    fallback = ?fallback,
                    "DuckLake CHECKPOINT failed; ingest continues: {error}"
                );
            }
        }
    }
}

#[derive(Debug)]
enum CheckpointOutcome {
    Done,
    /// The full checkpoint failed. `fallback` is the result of the bounded
    /// steps run instead.
    Failed {
        error: String,
        fallback: std::result::Result<(), String>,
    },
}

/// Threads a checkpoint may use. DuckLake's merge buffers row groups per
/// thread, and with 4 or more threads it ran out of memory at the 400MB
/// default even with row groups capped (#223).
const CHECKPOINT_THREADS: i64 = 2;

/// How long one fallback keeps merging batches of files. Each batch is small
/// and quick; the budget bounds how long ingest waits behind it.
const FALLBACK_MERGE_BUDGET: Duration = Duration::from_secs(10);

/// How long a writer going idle keeps merging files before it returns its
/// connection. The writer has stopped taking requests by then, so requests
/// that arrive wait for it; a full `CHECKPOINT lake` here once made them wait
/// six minutes (#279).
const IDLE_MERGE_BUDGET: Duration = Duration::from_secs(10);

/// Run DuckLake's full maintenance pass. If it fails, run the steps that
/// matter for file count on their own, with the merge bounded to
/// `merge_files` files, so a lake that already holds more files than the
/// process may open still converges, one batch per attempt (#228).
fn run_checkpoint(conn: &Connection, merge_files: u64) -> CheckpointOutcome {
    let full = crate::failpoint::hit("checkpoint.before").and_then(|()| {
        with_threads(conn, CHECKPOINT_THREADS, || {
            conn.execute_batch("CHECKPOINT lake;")
                .context("DuckLake CHECKPOINT failed")
        })
    });
    let Err(error) = full else {
        crate::failpoint::reach("checkpoint.after");
        return CheckpointOutcome::Done;
    };
    let fallback = with_threads(conn, CHECKPOINT_THREADS, || {
        bounded_maintenance(conn, merge_files, FALLBACK_MERGE_BUDGET)
    })
    .map_err(|e| format!("{e:#}"));
    CheckpointOutcome::Failed {
        error: format!("{error:#}"),
        fallback,
    }
}

/// The parts of a checkpoint that bound the file count, each small enough to
/// fit the open-files limit: write inlined rows out, then merge at most
/// `merge_files` files at a time until a batch merges nothing or `budget`
/// is spent (the next attempt continues), then delete files past their grace
/// period.
fn bounded_maintenance(conn: &Connection, merge_files: u64, budget: Duration) -> Result<()> {
    let step = |sql: &str| {
        conn.execute_batch(sql)
            .with_context(|| format!("{sql} failed"))
    };
    step("CALL ducklake_flush_inlined_data('lake')")?;
    crate::failpoint::hit("maintenance.after_flush")?;
    let merge =
        format!("CALL ducklake_merge_adjacent_files('lake', max_compacted_files => {merge_files})");
    let deadline = Instant::now() + budget;
    let mut files = crate::storage_health::data_file_count(conn)?;
    loop {
        step(&merge)?;
        let after = crate::storage_health::data_file_count(conn)?;
        if after >= files || Instant::now() >= deadline {
            break;
        }
        files = after;
    }
    crate::failpoint::hit("maintenance.after_merge")?;
    step("CALL ducklake_cleanup_old_files('lake')")
}

/// Run `f` with DuckDB's thread count lowered to at most `threads`, then
/// restore it. The setting is per database, so queries running meanwhile
/// share the lower count.
fn with_threads<T>(conn: &Connection, threads: i64, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let current: i64 = conn
        .query_row("SELECT current_setting('threads')::BIGINT", [], |row| {
            row.get(0)
        })
        .context("failed to read DuckDB threads")?;
    if current <= threads {
        return f();
    }
    conn.execute_batch(&format!("SET threads = {threads};"))
        .context("failed to lower DuckDB threads")?;
    let result = f();
    if let Err(error) = conn.execute_batch(&format!("SET threads = {current};")) {
        tracing::error!("failed to restore DuckDB threads to {current}: {error}");
    }
    result
}

/// The writer's connection and the per-table state its commits need.
struct Tables {
    conn: Connection,
    table_names: BTreeMap<SignalTable, String>,
    /// `sigiro_ingest_batches`: the committed request keys.
    requests_table: String,
    next_request_prune: Instant,
    inlining: InliningLimits,
    drain: DrainTree,
    stored_values: StoredValues,
    /// A failed commit's `ROLLBACK` failed too, so the connection is still in
    /// the aborted transaction. (duckdb-rs's `is_autocommit` always says no.)
    rollback_pending: std::cell::Cell<bool>,
}

impl Tables {
    fn new(conn: Connection, inlining: InliningLimits) -> Self {
        let table_names = SignalTable::ALL
            .iter()
            .map(|s| (*s, s.table_name(ProjectPool::prefix())))
            .collect();
        Self {
            conn,
            table_names,
            requests_table: format!("{}sigiro_ingest_batches", ProjectPool::prefix()),
            next_request_prune: Instant::now(),
            inlining,
            drain: DrainTree::new(),
            stored_values: StoredValues::default(),
            rollback_pending: std::cell::Cell::new(false),
        }
    }

    /// Append every new message's rows and commit them as one transaction (one
    /// DuckLake snapshot), together with the keys of the requests they came
    /// from. A request whose key is already committed, or repeated within the
    /// group, is skipped. On failure nothing is stored.
    fn commit(&mut self, msgs: &[(&IngestMsg, Option<RequestKey>)]) -> Result<Written> {
        self.end_failed_transaction()?;
        self.prune_request_keys();
        let mut seen = self.committed_request_keys(msgs)?;
        let mut new_keys = Vec::new();
        let mut retries = 0;
        let mut batches: BTreeMap<SignalTable, Vec<RecordBatch>> = BTreeMap::new();
        let mut new_values = Vec::new();
        for (msg, key) in msgs {
            if let Some(key) = key {
                if !seen.insert(*key) {
                    retries += 1;
                    continue;
                }
                new_keys.push(*key);
            }
            match msg {
                IngestMsg::Traces { batch, values, .. } => {
                    let values = self.stored_values.keep_new(values)?;
                    if values.num_rows() > 0 {
                        new_values.push(values.clone());
                        batches
                            .entry(SignalTable::SpanValues)
                            .or_default()
                            .push(values);
                    }
                    batches
                        .entry(SignalTable::Spans)
                        .or_default()
                        .push(batch.clone());
                }
                IngestMsg::Logs { batch, .. } => {
                    let classified = self.classify_logs(batch)?;
                    batches
                        .entry(SignalTable::Logs)
                        .or_default()
                        .push(classified);
                }
                IngestMsg::Metrics {
                    batches: metrics, ..
                } => {
                    for (table, batch) in metric_tables(metrics) {
                        batches.entry(table).or_default().push(batch.clone());
                    }
                }
                IngestMsg::Profiles { batch, .. } => {
                    batches
                        .entry(SignalTable::Profiles)
                        .or_default()
                        .push(batch.clone());
                }
            }
        }
        let result = self.append_all(&batches, &new_keys);
        if result.is_err() {
            self.stored_values.forget(&new_values);
        }
        result.map(|written| Written { retries, ..written })
    }

    /// Roll back a transaction an earlier commit left open. Its `ROLLBACK` can
    /// itself fail, for example when queries hold all the memory; every later
    /// statement then fails with "Current transaction is aborted" until one
    /// succeeds, so each commit retries it first.
    fn end_failed_transaction(&self) -> Result<()> {
        if self.rollback_pending.get() {
            self.rollback()
                .context("failed to roll back an earlier failed commit")?;
        }
        Ok(())
    }

    /// Roll back the open transaction. A `ROLLBACK` that fails, for example
    /// out of memory, can still have ended the transaction; DuckDB then
    /// answers the next one with "no transaction is active", which is the
    /// state this wants.
    fn rollback(&self) -> Result<()> {
        match self.conn.execute_batch("ROLLBACK;") {
            Err(error) if !error.to_string().contains("no transaction is active") => {
                self.rollback_pending.set(true);
                Err(error.into())
            }
            _ => {
                self.rollback_pending.set(false);
                Ok(())
            }
        }
    }

    /// The keys among `msgs` committed within the window.
    fn committed_request_keys(
        &self,
        msgs: &[(&IngestMsg, Option<RequestKey>)],
    ) -> Result<std::collections::HashSet<RequestKey>> {
        let keys: std::collections::HashMap<String, RequestKey> = msgs
            .iter()
            .filter_map(|(_, key)| key.map(|key| (key.hex(), key)))
            .collect();
        if keys.is_empty() {
            return Ok(Default::default());
        }
        let list: Vec<String> = keys.keys().map(|hex| format!("'{hex}'")).collect();
        let sql = format!(
            "SELECT hash FROM {} WHERE timestamp > now() - INTERVAL {REQUEST_KEY_WINDOW_HOURS} HOUR \
             AND hash IN ({})",
            self.requests_table,
            list.join(", ")
        );
        let mut stmt = self
            .conn
            .prepare(&sql)
            .context("failed to look up request keys")?;
        let found = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .context("failed to look up request keys")?
            .collect::<Result<Vec<_>, _>>()
            .context("failed to read request keys")?;
        Ok(found
            .iter()
            .filter_map(|hex| keys.get(hex).copied())
            .collect())
    }

    /// Forget request keys older than the window, at most every few minutes.
    /// A failure only keeps old keys longer.
    fn prune_request_keys(&mut self) {
        let now = Instant::now();
        if now < self.next_request_prune {
            return;
        }
        self.next_request_prune = now + REQUEST_KEY_PRUNE_INTERVAL;
        let sql = format!(
            "DELETE FROM {} WHERE timestamp < now() - INTERVAL {REQUEST_KEY_WINDOW_HOURS} HOUR",
            self.requests_table
        );
        if let Err(error) = self.conn.execute_batch(&sql) {
            tracing::warn!("failed to forget old request keys: {error}");
        }
    }

    fn append_all(
        &self,
        batches: &BTreeMap<SignalTable, Vec<RecordBatch>>,
        new_keys: &[RequestKey],
    ) -> Result<Written> {
        if new_keys.is_empty() && batches.values().flatten().all(|b| b.num_rows() == 0) {
            return Ok(Written::default());
        }
        crate::failpoint::hit("ingest.before_begin")?;
        self.conn
            .execute_batch("BEGIN TRANSACTION;")
            .context("failed to begin the commit")?;
        let appended = (|| -> Result<Written> {
            if !new_keys.is_empty() {
                let rows: Vec<String> = new_keys
                    .iter()
                    .map(|key| format!("(now(), '{}')", key.hex()))
                    .collect();
                self.conn
                    .execute_batch(&format!(
                        "INSERT INTO {} (timestamp, hash) VALUES {};",
                        self.requests_table,
                        rows.join(", ")
                    ))
                    .context("failed to record request keys")?;
            }
            let mut written = Written::default();
            for (table, batches) in batches {
                let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
                if rows == 0 {
                    continue;
                }
                append_batches(&self.conn, &self.table_names[table], batches)?;
                written.rows += rows as u64;
                if rows > self.inlining.for_table(*table) {
                    written.files += 1;
                }
            }
            Ok(written)
        })();
        let committed = appended.and_then(|written| {
            crate::failpoint::hit("ingest.before_commit")?;
            self.conn
                .execute_batch("COMMIT;")
                .context("failed to commit")?;
            crate::failpoint::hit("ingest.after_commit")?;
            Ok(written)
        });
        if committed.is_err()
            && let Err(error) = self.rollback()
        {
            tracing::warn!(
                "rollback after a failed commit failed; the next commit retries it: {error}"
            );
        }
        committed
    }

    /// Run DRAIN on each log body and append its classification to the same row.
    #[instrument(skip_all, fields(rows = batch.num_rows()))]
    fn classify_logs(&mut self, batch: &RecordBatch) -> Result<RecordBatch> {
        let body_idx = batch
            .schema()
            .index_of("body")
            .context("sigiro_logs missing body column")?;
        let body_col = batch
            .column(body_idx)
            .as_any()
            .downcast_ref::<StringArray>()
            .ok_or_else(|| anyhow::anyhow!("body column is not StringArray"))?;

        let mut template_ids = Vec::with_capacity(batch.num_rows());
        let mut template_values = Vec::with_capacity(batch.num_rows());
        let mut template_texts = Vec::with_capacity(batch.num_rows());
        for i in 0..batch.num_rows() {
            let body = body_col.value(i);
            let (template, id, values) = self.drain.classify(body);
            template_ids.push(id);

            let values_json =
                serde_json::to_string(&values).expect("values must serialize to JSON");
            template_values.push(values_json);
            template_texts.push(template);
        }

        let mut columns = batch.columns().to_vec();
        columns.push(Arc::new(UInt64Array::from(template_ids)));
        columns.push(Arc::new(StringArray::from(template_values)));
        columns.push(Arc::new(StringArray::from(template_texts)));

        let mut fields: Vec<arrow::datatypes::Field> = batch
            .schema()
            .fields()
            .iter()
            .map(|field| field.as_ref().clone())
            .collect();
        fields.push(arrow::datatypes::Field::new(
            "template_id",
            arrow::datatypes::DataType::UInt64,
            true,
        ));
        fields.push(arrow::datatypes::Field::new(
            "template_values",
            arrow::datatypes::DataType::Utf8,
            true,
        ));
        fields.push(arrow::datatypes::Field::new(
            "template_text",
            arrow::datatypes::DataType::Utf8,
            true,
        ));
        let schema = Arc::new(arrow::datatypes::Schema::new(fields));

        RecordBatch::try_new(schema, columns).context("failed to add template columns")
    }

    #[tracing::instrument(skip_all, fields(project_id = %project_id, days))]
    fn retention_cleanup(&self, project_id: &str, days: u32) -> Result<()> {
        let cutoff_micros = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000)
            - i128::from(days) * 86_400 * 1_000_000;
        for table in self.table_names.values() {
            let sql =
                format!("DELETE FROM {table} WHERE timestamp < make_timestamptz({cutoff_micros})");
            self.conn
                .execute_batch(&sql)
                .with_context(|| format!("retention cleanup failed for {table}"))?;
        }

        tracing::info!(project_id, days, "retention cleanup completed");
        Ok(())
    }

    fn into_connection(self) -> Connection {
        self.conn
    }
}

fn metric_tables(batches: &MetricBatches) -> impl Iterator<Item = (SignalTable, &RecordBatch)> {
    [
        (SignalTable::MetricsGauge, batches.gauge.as_ref()),
        (SignalTable::MetricsSum, batches.sum.as_ref()),
        (SignalTable::MetricsHistogram, batches.histogram.as_ref()),
        (
            SignalTable::MetricsExpHistogram,
            batches.exp_histogram.as_ref(),
        ),
    ]
    .into_iter()
    .filter_map(|(table, batch)| batch.map(|batch| (table, batch)))
}

/// The `(day, hash)` of span values this writer has stored, so each distinct
/// value is written once per day. Forgotten on restart and when full; either
/// only costs a repeated row, which readers deduplicate.
#[derive(Default)]
struct StoredValues(std::collections::HashSet<(i64, u128)>);

impl StoredValues {
    const MAX_ENTRIES: usize = 1_000_000;

    fn keys(values: &RecordBatch) -> Result<impl Iterator<Item = (i64, u128)> + '_> {
        let days = values
            .column(0)
            .as_any()
            .downcast_ref::<arrow::array::TimestampMicrosecondArray>()
            .context("span values timestamp is not a microsecond timestamp")?;
        let hashes = values
            .column(1)
            .as_any()
            .downcast_ref::<StringArray>()
            .context("span values hash is not a string")?;
        Ok((0..values.num_rows()).map(|i| {
            let hash = u128::from_str_radix(hashes.value(i), 16).unwrap_or_default();
            (days.value(i), hash)
        }))
    }

    /// The rows of `values` not seen before, each once.
    fn keep_new(&mut self, values: &RecordBatch) -> Result<RecordBatch> {
        if self.0.len() + values.num_rows() > Self::MAX_ENTRIES {
            self.0.clear();
        }
        let keep: arrow::array::BooleanArray = Self::keys(values)?
            .map(|key| Some(self.0.insert(key)))
            .collect();
        Ok(arrow::compute::filter_record_batch(values, &keep)?)
    }

    /// Values whose commit failed must be written again next time.
    fn forget(&mut self, unwritten: &[RecordBatch]) {
        for batch in unwritten {
            if let Ok(keys) = Self::keys(batch) {
                for key in keys {
                    self.0.remove(&key);
                }
            }
        }
    }
}

/// Append a table's batches via a DuckLake catalog-qualified appender, inside
/// the caller's transaction.
fn append_batches(conn: &Connection, table: &str, batches: &[RecordBatch]) -> Result<()> {
    let bare_table = table.strip_prefix("lake.").unwrap_or(table);
    let mut appender = conn
        .appender_to_catalog_and_db(bare_table, "lake", "main")
        .with_context(|| format!("failed to create {table} appender"))?;
    for batch in batches {
        if batch.num_rows() > 0 {
            appender
                .append_record_batch(batch.clone())
                .with_context(|| format!("failed to append {table} batch"))?;
        }
    }
    appender
        .flush()
        .with_context(|| format!("failed to flush {table} appender"))
}

/// Approximate decoded size of an ingest request.
fn msg_byte_size(msg: &IngestMsg) -> usize {
    match msg {
        IngestMsg::Traces { batch, values, .. } => batch_byte_size(batch) + batch_byte_size(values),
        IngestMsg::Logs { batch, .. } | IngestMsg::Profiles { batch, .. } => batch_byte_size(batch),
        IngestMsg::Metrics { batches, .. } => metric_tables(batches)
            .map(|(_, batch)| batch_byte_size(batch))
            .sum(),
    }
}

/// Approximate in-memory byte size of an Arrow RecordBatch.
/// Sums the buffer sizes of all arrays (data + validity + offsets).
fn batch_byte_size(batch: &RecordBatch) -> usize {
    batch
        .columns()
        .iter()
        .map(|col| array_byte_size(col.as_ref()))
        .sum()
}

fn array_byte_size(array: &dyn Array) -> usize {
    let data = array.to_data();
    let mut total = data
        .buffers()
        .iter()
        .map(arrow::buffer::Buffer::len)
        .sum::<usize>();
    if let Some(nulls) = data.nulls() {
        total += nulls.buffer().len();
    }
    total
}

#[cfg(test)]
mod writer_tests;
