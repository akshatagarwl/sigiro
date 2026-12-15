use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use dashmap::DashMap;
use duckdb::Connection;
use parking_lot::{Condvar, Mutex};
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The longest a caller waits for a free reader or for the query validator.
/// Every wait in sigiro has a bound: a caller that
/// waited forever here held its query admission permit forever, so one stuck
/// statement could use up every query slot.
pub(crate) const READER_WAIT: Duration = Duration::from_secs(30);

/// The longest a caller waits for another caller to finish opening the same
/// project. Opening attaches the catalog and may migrate it, which is slower
/// than a query but still finite.
pub(crate) const PROJECT_OPEN_WAIT: Duration = Duration::from_secs(120);

/// Per-project DuckDB connection pool.
/// Each project gets its own DuckLake catalog + Parquet directory for data isolation.
/// Each project opens two in-memory DuckDB instances (just coordinators) on
/// its SQLite catalog: one for ingest (the writer) and one for queries (the
/// readers), each with its own memory limit and threads. All data lives in the
/// catalog file + Parquet files under the project directory.
pub struct ProjectPool {
    pub connections: DashMap<String, PoolEntry>,
    data_dir: Utf8PathBuf,
    max_connections: usize,
    /// Storage mode, resolved ONCE at boot and threaded in here so the pool's
    /// per-project dir selection and DuckLake attach never re-derive it from
    /// the environment.
    storage_mode: crate::storage::StorageMode,
    /// Single-flight gate for expensive DuckLake project attachment. Callers
    /// waiting here are always already on a blocking worker or startup thread.
    initializing: Mutex<HashSet<String>>,
    initialized: Condvar,
    /// Serializes the final capacity check and insertion across project IDs.
    capacity: Mutex<()>,
    /// Settings a test applies to each project before its configuration is
    /// locked, such as DuckDB's `debug_*` fault injection.
    #[cfg(test)]
    test_settings: Option<String>,
}

pub struct PoolEntry {
    /// The single writer connection while no writer thread owns it. A writer thread takes
    /// this while it runs and returns it when it stops; no DuckDB work is performed
    /// while holding this mutex.
    writer: Mutex<Option<Connection>>,
    readers: ReaderPool,
    last_access: Instant,
}

impl PoolEntry {
    fn access(
        &mut self,
        project_id: &str,
        take_writer: bool,
    ) -> Result<(ReaderPool, Option<Connection>)> {
        self.last_access = Instant::now();
        let writer = if take_writer {
            Some(self.writer.lock().take().ok_or_else(|| {
                anyhow::anyhow!("writer already owned by a writer thread for project {project_id}")
            })?)
        } else {
            None
        };
        Ok((self.readers.clone(), writer))
    }

    /// Checkpoint DuckLake before dropping so data is persisted to Parquet.
    fn shutdown(&self) {
        let writer = {
            let mut slot = self.writer.lock();
            slot.take()
        };
        if let Some(writer) = writer {
            if let Err(e) = writer.execute_batch("CHECKPOINT lake;") {
                tracing::warn!("DuckDB CHECKPOINT failed during shutdown: {e}");
            }
        } else {
            tracing::debug!("skipping pool-entry shutdown checkpoint; a writer thread owns it");
        }
    }
}

#[derive(Clone)]
pub struct ReaderPool {
    inner: Arc<ReaderPoolInner>,
}

struct ReaderPoolInner {
    available: Mutex<Vec<Connection>>,
    ready: Condvar,
    /// Checks each query before a reader runs it; see
    /// `crate::query_policy::check`. Never enforced, never handed out.
    validator: Mutex<Connection>,
}

pub struct ReaderConnection {
    conn: Option<Connection>,
    pool: Arc<ReaderPoolInner>,
}

impl ReaderPool {
    /// Readers for `base`'s instance, which `crate::query_policy::install`
    /// has already configured: every reader is enforced, so DuckDB itself
    /// refuses a statement the `/v1/query` policy denies.
    fn new(base: &Connection, size: NonZeroUsize) -> Result<Self> {
        let size = size.get();
        let mut available = Vec::with_capacity(size);
        for _ in 0..size {
            let reader = base
                .try_clone()
                .context("failed to clone DuckDB reader connection")?;
            reader
                .execute_batch(crate::query_policy::SEARCH_PATH_SQL)
                .context("failed to set reader default schema")?;
            crate::query_policy::enforce(&reader)?;
            available.push(reader);
        }
        let validator = base
            .try_clone()
            .context("failed to clone the DuckDB query validator connection")?;
        validator
            .execute_batch(crate::query_policy::SEARCH_PATH_SQL)
            .context("failed to set the query validator's default schema")?;

        Ok(Self {
            inner: Arc::new(ReaderPoolInner {
                available: Mutex::new(available),
                ready: Condvar::new(),
                validator: Mutex::new(validator),
            }),
        })
    }

    /// Check `sql` against the `/v1/query` policy without running it.
    /// A refusal is a [`crate::query_policy::QueryRejected`] inside the error.
    pub fn check(&self, sql: &str) -> Result<()> {
        let validator = self
            .inner
            .validator
            .try_lock_for(READER_WAIT)
            .with_context(|| {
                format!(
                    "the query validator was busy for {}s; retry",
                    READER_WAIT.as_secs()
                )
            })?;
        crate::query_policy::check(&validator, sql)?;
        Ok(())
    }

    /// A free reader, waiting up to [`READER_WAIT`] for one.
    pub fn get(&self) -> Result<ReaderConnection> {
        self.get_within(READER_WAIT)
    }

    fn get_within(&self, wait: Duration) -> Result<ReaderConnection> {
        let deadline = Instant::now() + wait;
        let mut available = self.inner.available.lock();
        loop {
            if let Some(conn) = available.pop() {
                return Ok(ReaderConnection {
                    conn: Some(conn),
                    pool: Arc::clone(&self.inner),
                });
            }
            if self
                .inner
                .ready
                .wait_until(&mut available, deadline)
                .timed_out()
                && available.is_empty()
            {
                anyhow::bail!("every reader was busy for {}ms; retry", wait.as_millis());
            }
        }
    }

    pub fn same_pool(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Deref for ReaderConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn
            .as_ref()
            .expect("reader connection missing before drop")
    }
}

impl Drop for ReaderConnection {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let mut available = self.pool.available.lock();
            available.push(conn);
            self.pool.ready.notify_one();
        }
    }
}

struct OpenedProject {
    writer: Connection,
    readers: ReaderPool,
}

struct ProjectInitialization<'a> {
    project_id: &'a str,
    initializing: &'a Mutex<HashSet<String>>,
    initialized: &'a Condvar,
}

impl Drop for ProjectInitialization<'_> {
    fn drop(&mut self) {
        let removed = self.initializing.lock().remove(self.project_id);
        debug_assert!(removed, "project initialization owner must hold the gate");
        self.initialized.notify_all();
    }
}

unsafe extern "C" {
    /// Generated into the DuckDB archive by duckdb-static (DuckDB's own
    /// static-extension loader template): registers every extension the
    /// archive links, and fails if any of them does not register.
    fn duckdb_register_static_extensions() -> i32;
}

/// Open an in-memory DuckDB. The only way to open one: clippy bans
/// `Connection::open_in_memory` everywhere else.
///
/// DuckDB 2.0's static bundle registers nothing by itself. Every extension
/// sigiro uses is compiled into the binary (the duckdb-static flake input) and
/// registered here, before the first database opens. Nothing is ever
/// downloaded or loaded from a file: the bundle does not even link DuckDB's
/// `loadable_extensions` or `httplib` capabilities.
pub fn open_duckdb() -> Result<Connection> {
    static REGISTERED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            // SAFETY: DuckDB's own C function, linked from the static bundle,
            // taking no arguments; it must run before a database opens, which
            // the OnceLock guarantees for every database this module opens.
            match unsafe { duckdb_register_static_extensions() } {
                0 => Ok(()),
                status => Err(format!(
                    "failed to register DuckDB's static extensions: status {status}"
                )),
            }
        })
        .clone()
        .map_err(anyhow::Error::msg)?;
    #[allow(clippy::disallowed_methods)]
    Connection::open_in_memory().context("failed to open in-memory DuckDB")
}

impl ProjectPool {
    pub fn new(
        data_dir: Utf8PathBuf,
        max_connections: usize,
        storage_mode: crate::storage::StorageMode,
    ) -> Self {
        Self {
            connections: DashMap::new(),
            data_dir,
            max_connections,
            storage_mode,
            initializing: Mutex::new(HashSet::new()),
            initialized: Condvar::new(),
            capacity: Mutex::new(()),
            #[cfg(test)]
            test_settings: None,
        }
    }

    /// Apply `sql` to every project this pool opens, before its configuration
    /// is locked.
    #[cfg(test)]
    pub(crate) fn with_test_settings(mut self, sql: &str) -> Self {
        self.test_settings = Some(sql.to_string());
        self
    }

    /// The storage mode this pool was built with (resolved once at boot).
    pub fn storage_mode(&self) -> &crate::storage::StorageMode {
        &self.storage_mode
    }

    /// Always returns "lake." — there is no longer a non-DuckLake path.
    pub(crate) fn prefix() -> &'static str {
        crate::storage::table_prefix()
    }

    /// Create a connection for a project (idempotent — setup operation).
    ///
    /// Expensive DuckLake attachment is single-flight per project. Concurrent
    /// callers wait for the owner and reuse its connection instead of opening
    /// duplicate catalogs, extensions, writers, and reader pools.
    #[tracing::instrument(skip(self), fields(project_id = %project_id))]
    pub fn create_project(&self, project_id: &str) -> Result<ReaderPool> {
        self.open_project(project_id, false)
            .map(|(readers, _)| readers)
    }

    /// Create a project and transfer its writer as one lifecycle operation.
    /// Eviction cannot remove the entry between initialization and writer handoff.
    pub fn create_project_writer(&self, project_id: &str) -> Result<Connection> {
        self.open_project(project_id, true)?
            .1
            .ok_or_else(|| anyhow::anyhow!("writer was not transferred for project {project_id}"))
    }

    fn existing_project(
        &self,
        project_id: &str,
        take_writer: bool,
    ) -> Result<Option<(ReaderPool, Option<Connection>)>> {
        let Some(mut entry) = self.connections.get_mut(project_id) else {
            return Ok(None);
        };
        Ok(Some(entry.access(project_id, take_writer)?))
    }

    fn open_project(
        &self,
        project_id: &str,
        take_writer: bool,
    ) -> Result<(ReaderPool, Option<Connection>)> {
        use dashmap::mapref::entry::Entry;

        if let Some(opened) = self.existing_project(project_id, take_writer)? {
            return Ok(opened);
        }

        let open_deadline = Instant::now() + PROJECT_OPEN_WAIT;
        let mut initializing = self.initializing.lock();
        loop {
            if let Some(opened) = self.existing_project(project_id, take_writer)? {
                return Ok(opened);
            }
            if initializing.insert(project_id.to_string()) {
                break;
            }
            if self
                .initialized
                .wait_until(&mut initializing, open_deadline)
                .timed_out()
            {
                anyhow::bail!(
                    "project {project_id} was still opening after {}s; retry",
                    PROJECT_OPEN_WAIT.as_secs()
                );
            }
        }
        drop(initializing);
        let _initialization = ProjectInitialization {
            project_id,
            initializing: &self.initializing,
            initialized: &self.initialized,
        };

        let project_dir = if self.storage_mode.is_hosted() {
            crate::storage::tenant_data_dir(&self.data_dir, project_id)?
        } else {
            self.data_dir.join(project_id)
        };
        let opened = self
            .open_project_connections(project_id, &project_dir)
            .with_context(|| {
                format!("failed to open DuckDB connection for project {project_id}")
            })?;

        let _capacity = self.capacity.lock();
        if let Some(existing) = self.existing_project(project_id, take_writer)? {
            return Ok(existing);
        }
        let evicted = if self.connections.len() >= self.max_connections {
            Some(self.remove_oldest_idle().ok_or_else(|| {
                anyhow::anyhow!(
                    "project capacity {} (SIGIRO_DUCKDB_TOTAL_MEMORY_LIMIT / \
                     SIGIRO_DUCKDB_MEMORY_LIMIT) is held by active projects",
                    self.max_connections
                )
            })?)
        } else {
            None
        };

        let result = match self.connections.entry(project_id.to_string()) {
            Entry::Occupied(mut entry) => entry.get_mut().access(project_id, take_writer),
            Entry::Vacant(entry) => {
                let readers = opened.readers.clone();
                let mut writer = Some(opened.writer);
                let transferred = take_writer.then(|| writer.take().expect("writer is present"));
                entry.insert(PoolEntry {
                    writer: Mutex::new(writer),
                    readers: readers.clone(),
                    last_access: Instant::now(),
                });
                tracing::info!(project_id, "opened DuckDB connection (DuckLake)");
                Ok((readers, transferred))
            }
        };
        drop(_capacity);
        if let Some((evicted_project_id, entry)) = evicted {
            entry.shutdown();
            tracing::info!(project_id = %evicted_project_id, "evicted oldest DuckDB connection");
        }
        result
    }

    /// Get the connection for a project (strict — no auto-create).
    ///
    /// Returns only an existing connection. Fails if the project was not created.
    /// Use `create_project()` first to initialize a project.
    #[tracing::instrument(skip(self), fields(project_id = %project_id))]
    pub fn get_project(&self, project_id: &str) -> Result<ReaderPool> {
        if let Some(mut entry) = self.connections.get_mut(project_id) {
            entry.last_access = Instant::now();
            Ok(entry.readers.clone())
        } else {
            Err(anyhow::anyhow!(
                "connection not found for project {project_id} — \
                 call create_project() first"
            ))
        }
    }

    /// Transfer the single writer connection to the per-project writer thread.
    #[tracing::instrument(skip(self), fields(project_id = %project_id))]
    pub fn take_writer(&self, project_id: &str) -> Result<Connection> {
        let entry = self.connections.get(project_id).ok_or_else(|| {
            anyhow::anyhow!(
                "connection not found for project {project_id} — \
                 call create_project() first"
            )
        })?;
        let mut writer = entry.writer.lock();
        writer.take().ok_or_else(|| {
            anyhow::anyhow!("writer already owned by a writer thread for project {project_id}")
        })
    }

    /// Return the writer connection when its writer thread exits.
    #[tracing::instrument(skip(self, writer), fields(project_id = %project_id))]
    pub fn return_writer(&self, project_id: &str, writer: Connection) {
        if let Some(entry) = self.connections.get(project_id) {
            let mut slot = entry.writer.lock();
            if slot.is_some() {
                tracing::warn!(
                    project_id,
                    "writer returned while idle writer already exists"
                );
                return;
            }
            *slot = Some(writer);
        } else {
            if let Err(e) = writer.execute_batch("CHECKPOINT lake;") {
                tracing::warn!(
                    project_id,
                    "DuckDB CHECKPOINT failed for removed project: {e}"
                );
            }
            tracing::debug!(project_id, "dropped writer for removed project");
        }
    }

    /// Clone a fresh connection sharing the SAME in-memory DuckDB instance
    /// (and therefore the same attached DuckLake catalog) as `project_id`'s
    /// writer/readers. Used by the quack query-surface server, which needs
    /// one long-lived dedicated connection for the life of the process —
    /// not one borrowed from, and competing with, the bounded reader pool.
    pub(crate) fn clone_connection(&self, project_id: &str) -> Result<Connection> {
        let reader = self.get_project(project_id)?.get()?;
        let conn = reader
            .try_clone()
            .context("failed to clone DuckDB connection for the quack query surface")?;
        conn.execute_batch("USE lake;")
            .context("failed to set default schema on cloned connection")?;
        Ok(conn)
    }

    pub(crate) fn project_ids(&self) -> Vec<String> {
        self.connections
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Every project that has data and therefore needs periodic maintenance,
    /// whether or not it currently holds a pooled connection.
    ///
    /// [`Self::project_ids`] returns only the live connection map, which is the
    /// wrong set for anything that must not miss a tenant. `run_evictor` drops
    /// any project idle for 300s while retention runs hourly, so a low-traffic
    /// tenant is almost never pooled at the moment retention fires. Measured on
    /// the hosted box on 2026-08-31: one tenant had accumulated 3,227 snapshots
    /// and 3,030 data files spanning nine days under a seven-day policy, and the
    /// container log showed a single retention run, for the one tenant that
    /// ingests continuously and is therefore always pooled.
    ///
    /// The durable source is the per-project directory on disk, which both
    /// layouts create and neither removes: `<data_dir>/tenants/<id>` when
    /// hosted, `<data_dir>/<id>` otherwise. Verified against production,
    /// where the hosted volume holds a `tenants/` entry per tenant even though
    /// its Parquet lives in S3.
    ///
    /// Unioned with the live map so a project created in this process is covered
    /// before anything has been flushed to disk for it.
    ///
    /// A directory that cannot be read is skipped rather than fatal: retention
    /// covering fewer projects is bad, and retention failing to start at all is
    /// worse.
    pub fn known_project_ids(&self) -> Vec<String> {
        let mut ids = self.project_ids();
        let root = if self.storage_mode.is_hosted() {
            self.data_dir.join("tenants")
        } else {
            self.data_dir.clone()
        };
        match std::fs::read_dir(&root) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                        continue;
                    }
                    let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };

                    if crate::storage::sanitize_tenant_id(&name).is_err() {
                        continue;
                    }
                    if !ids.contains(&name) {
                        ids.push(name);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    dir = %root,
                    "could not enumerate project directories; maintenance will \
                     cover only the projects currently pooled: {error}"
                );
            }
        }
        ids
    }

    /// Refresh last_access for an existing project entry so it is not evicted as idle.
    /// The writer thread calls this after each commit, so a project with no
    /// recent data becomes idle and evictable.
    #[tracing::instrument(skip(self), fields(project_id = %project_id))]
    pub(crate) fn touch_project(&self, project_id: &str) {
        if let Some(mut entry) = self.connections.get_mut(project_id) {
            entry.last_access = Instant::now();
        }
    }

    /// Set up one of a project's DuckDB instances: its temp directory, memory
    /// and threads, and the project's DuckLake catalog attached as `lake`. The
    /// ingest instance, which attaches first, also creates the sigiro tables
    /// and owns the catalog's settings; the query instance attaches read-only.
    /// Both run in the time zone queries use (#242), so a naive timestamp the
    /// ingest instance writes means what a query reads.
    fn attach_ducklake(
        &self,
        conn: &Connection,
        project_id: &str,
        project_dir: &camino::Utf8Path,
        instance: crate::storage::Instance,
    ) -> Result<()> {
        use crate::storage::Instance;

        let (temp_name, memory_limit, threads) = match instance {
            Instance::Ingest => (
                "ingest",
                crate::config::duckdb_ingest_memory_limit()?,
                crate::config::duckdb_threads()?.min(INGEST_THREADS),
            ),
            Instance::Queries => (
                "queries",
                crate::config::duckdb_memory_limit()?,
                crate::config::duckdb_threads()?,
            ),
        };
        let temp_dir = project_dir.join(".tmp").join(temp_name);
        std::fs::create_dir_all(&temp_dir)
            .with_context(|| format!("failed to create DuckDB temp directory: {temp_dir}"))?;
        let temp_dir_sql = temp_dir.as_str().replace('\'', "''");
        conn.execute_batch(&format!("SET temp_directory = '{temp_dir_sql}';"))
            .context("failed to set the DuckDB temp directory")?;
        tracing::info!(%temp_dir, "DuckDB temp directory configured");
        let memory_limit = memory_limit.replace('\'', "''");
        conn.execute_batch(&format!(
            "SET memory_limit = '{memory_limit}'; SET threads = {threads};"
        ))
        .context("failed to set DuckDB memory/threads")?;
        conn.execute_batch(&format!(
            "LOAD icu; SET GLOBAL TimeZone = '{}';",
            sigiro_segments::TIME_ZONE
        ))
        .context("failed to set the DuckDB time zone")?;

        crate::storage::attach_project(
            conn,
            self.storage_mode.data(),
            project_dir,
            project_id,
            instance,
        )?;

        if instance == Instance::Ingest {
            let format = crate::storage::check_storage_format(conn, project_dir)?;
            set_ducklake_inlining(conn, INLINING_ROW_LIMIT)?;
            crate::schema::create_tables(conn, Self::prefix())?;
            if format == crate::storage::StorageFormat::Fresh {
                crate::storage::stamp_storage_format(conn)?;
            }
            set_ducklake_catalog_policy(conn)?;
            #[cfg(test)]
            if let Some(sql) = &self.test_settings {
                conn.execute_batch(sql)
                    .context("failed to apply test settings")?;
            }
        }

        let lock_local = !self.storage_mode.uses_s3();
        if lock_local {
            if instance == Instance::Queries
                && crate::config::query_surface()? == crate::config::QuerySurface::Quack
            {
                conn.execute_batch("LOAD httpfs;").context(
                    "failed to preload httpfs (required internally by quack) before \
                     locking down filesystem access",
                )?;
                crate::quack::load_and_pin(conn).context(
                    "failed to load/pin the quack extension before locking down \
                     filesystem access",
                )?;
            }
            self.lock_filesystem(conn)?;
        }
        Ok(())
    }

    /// Local storage only: restrict DuckDB file access to sigiro's own dirs so no
    /// query (regardless of function name) can read arbitrary paths. Applied AFTER
    /// the DuckLake attach + table creation (attach/extension-load need external
    /// access on). enable_external_access=false is instance-global and irreversible
    /// at runtime, so it propagates to every try_clone'd connection and cannot be
    /// re-widened by a query. Gated on the DATA path: only skipped when data
    /// lives in S3 — DuckLake itself needs network access to
    /// reach it, which this lockdown would prevent entirely (not just for user
    /// queries). This is NOT a gap for untrusted queries in S3 mode: with
    /// `enable_external_access` left on, `/v1/query` is still held to the
    /// gatekeeper policy (`crate::query_policy`, which grants no file or network
    /// reader), and the quack query surface's authorization gate checks every
    /// query against that policy (see
    /// `crate::quack::install_authorization_gate`), whether or not this
    /// engine-level lockdown ran.
    ///
    /// `LOAD parquet; LOAD json; LOAD icu;` runs first, while access is still open:
    /// `parquet` (DuckLake's storage format), `json` (used by
    /// `resource_attributes::JSON->>...` in diagnose queries), and `icu` (all
    /// timezone arithmetic — `TIMESTAMPTZ`, `now() - INTERVAL`, `AT TIME ZONE`,
    /// `epoch(now())`, the bread-and-butter "last N hours" time-bounded
    /// observability query) are normally autoloaded on first use — but autoloading
    /// IS external access, so once `enable_external_access` is off it can never
    /// happen and every first use fails with "Loading external extensions is
    /// disabled through configuration". icu is a first-party timezone/collation
    /// extension with no filesystem or network access at query time, so pre-loading
    /// it does not widen the lockdown surface.
    ///
    /// All of them are compiled into the binary, so loading reads nothing from
    /// disk; it only has to happen before the irreversible lockdown.
    ///
    /// The names live in `storage::LOCKDOWN_PRELOADED_EXTENSIONS` so the
    /// production initialization and this batch cannot drift apart.
    fn lock_filesystem(&self, conn: &Connection) -> Result<()> {
        let data_dir = self.data_dir.as_str().replace('\'', "''");
        let preload: String = crate::storage::LOCKDOWN_PRELOADED_EXTENSIONS
            .iter()
            .map(|name| format!("LOAD {name};"))
            .collect();
        conn.execute_batch(&preload)
            .context("failed to preload DuckDB extensions before locking filesystem access")?;
        conn.execute_batch(&format!(
            "SET allowed_directories = ['{data_dir}']; SET enable_external_access = false;"
        ))
        .context("failed to lock DuckDB filesystem access")?;
        tracing::info!(data_dir = %self.data_dir, "DuckDB filesystem access locked to the data dir");
        Ok(())
    }

    #[tracing::instrument(skip(self, project_dir), fields(project_dir = %project_dir))]
    fn open_project_connections(
        &self,
        project_id: &str,
        project_dir: &camino::Utf8Path,
    ) -> Result<OpenedProject> {
        use crate::storage::Instance;

        tracing::info!("DuckDB: loading extensions during project initialization");
        let writer = open_duckdb()?;
        self.attach_ducklake(&writer, project_id, project_dir, Instance::Ingest)?;
        writer
            .execute_batch(crate::query_policy::SEARCH_PATH_SQL)
            .context("failed to set writer default schema")?;

        let base = open_duckdb()?;
        self.attach_ducklake(&base, project_id, project_dir, Instance::Queries)?;
        crate::otel_semconv::install(&base)?;
        base.execute_batch(crate::query_policy::SEARCH_PATH_SQL)
            .context("failed to set DuckDB default schema")?;
        crate::query_policy::install(&base)?;

        let reader_count = crate::config::duckdb_threads()?.max(
            NonZeroUsize::new(crate::workload::QUERIES_PER_TENANT)
                .expect("per-tenant query capacity is non-zero"),
        );
        let readers =
            ReaderPool::new(&base, reader_count).context("failed to create DuckDB reader pool")?;
        Ok(OpenedProject { writer, readers })
    }

    /// Evict connections idle longer than the given duration.
    /// Checkpoints DuckLake before dropping so data is persisted to Parquet.
    #[tracing::instrument(skip(self))]
    pub fn evict_idle(&self, max_idle: std::time::Duration) {
        let now = Instant::now();
        let before = self.connections.len();
        let idle_keys: Vec<String> = self
            .connections
            .iter()
            .filter(|entry| {
                now.duration_since(entry.last_access) >= max_idle && entry.writer.lock().is_some()
            })
            .map(|entry| entry.key().clone())
            .collect();
        for key in idle_keys {
            if let Some((_, entry)) = self
                .connections
                .remove_if(&key, |_, entry| entry.writer.lock().is_some())
            {
                entry.shutdown();
            }
        }
        let evicted = before - self.connections.len();
        if evicted > 0 {
            tracing::info!(evicted, "evicted idle DuckDB connections");
        }
    }

    /// Evict the oldest connection to make room for a new one.
    /// Checkpoints DuckLake before dropping so data is persisted to Parquet.
    #[tracing::instrument(skip(self))]
    fn remove_oldest_idle(&self) -> Option<(String, PoolEntry)> {
        let oldest = self
            .connections
            .iter()
            .filter(|entry| entry.writer.lock().is_some())
            .min_by_key(|entry| entry.last_access)
            .map(|entry| entry.key().clone())?;
        let (_, entry) = self
            .connections
            .remove_if(&oldest, |_, entry| entry.writer.lock().is_some())?;
        Some((oldest, entry))
    }

    /// Drop the project instance `readers` belongs to after DuckDB invalidated
    /// its database, so the next request opens the project again. An instance
    /// opened since then is kept. No `CHECKPOINT`: it cannot succeed on an
    /// invalidated database, and every committed row is already durable.
    pub(crate) fn discard_invalidated(&self, project_id: &str, readers: &ReaderPool) {
        if self
            .connections
            .remove_if(project_id, |_, entry| entry.readers.same_pool(readers))
            .is_some()
        {
            tracing::error!(
                project_id,
                "DuckDB invalidated the project's database; it reopens on the next request"
            );
        }
    }

    /// Drop the project instance whose writer connection was lost with a
    /// writer thread that panicked, so the next request opens the project
    /// again. An instance that still has its writer connection is kept. No
    /// `CHECKPOINT`: there is no writer connection to run it on, and every
    /// committed row is already durable.
    pub(crate) fn discard_lost_writer(&self, project_id: &str) {
        if self
            .connections
            .remove_if(project_id, |_, entry| entry.writer.lock().is_none())
            .is_some()
        {
            tracing::error!(
                project_id,
                "the project's writer connection was lost; it reopens on the next request"
            );
        }
    }

    /// Remove a project's connection (for account deletion).
    #[tracing::instrument(skip(self), fields(project_id = %project_id))]
    pub fn remove(&self, project_id: &str) {
        if let Some((_, entry)) = self.connections.remove(project_id) {
            entry.shutdown();
        }
    }
}

/// Whether `error` says DuckDB invalidated the database. After a fatal error
/// (an out-of-memory rollback, a failed catalog checkpoint) every later
/// statement on that instance fails with "... has been invalidated ...", so
/// the instance must be dropped and opened again.
pub(crate) fn is_invalidated(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains("has been invalidated")
}

/// Rows per table and commit that DuckLake stores in a local catalog instead
/// of writing a Parquet file.
///
/// Without inlining, every commit writes one small Parquet file per table:
/// about 1,750 files of 9 KB an hour on a local install, which the hourly
/// `CHECKPOINT` then had to open at once (#228). Inlined rows are stored in the
/// catalog file and are queryable at once; `CHECKPOINT` writes them out as one
/// file per table. Larger commits still go straight to Parquet, as files of a
/// useful size.
pub(crate) const INLINING_ROW_LIMIT: usize = 1_000;

/// Threads for a project's ingest instance: appends need few, and the
/// hourly checkpoint uses at most 2 (`crate::inserter::CHECKPOINT_THREADS`).
const INGEST_THREADS: NonZeroUsize = NonZeroUsize::new(2).expect("non-zero");

/// Set DuckLake's data inlining limit for the whole catalog. Must run before
/// any table is created.
///
/// Catalog-wide rather than per-table: `set_ducklake_catalog_policy` keeps
/// `sigiro_profiles` at 0 in every catalog, because profile inlining has not
/// been shown safe alongside concurrent retention deletes.
pub(crate) fn set_ducklake_inlining(conn: &Connection, rows: usize) -> Result<()> {
    conn.execute_batch(&format!(
        "CALL lake.set_option('data_inlining_row_limit', {rows});"
    ))
    .context("failed to set the DuckLake data inlining limit")
}

/// How long DuckLake keeps a snapshot after a newer one. Every DuckLake
/// transaction looks up the latest snapshot with
/// `WHERE snapshot_id = (SELECT MAX(snapshot_id) FROM ducklake_snapshot)`,
/// which DuckDB's SQLite scanner runs as a full scan of the snapshot table.
/// Each commit adds a snapshot (about 23,000 a day under coding agents), so
/// tying expiry to data retention (7 days) let every query, commit and health
/// count scan 115,000 rows, and retention 0 let the table grow forever.
/// sigiro never reads an old snapshot; one hour outlives any query, and the
/// files a snapshot used stay on disk for `delete_older_than`.
pub(crate) const SNAPSHOT_EXPIRY: &str = "1 hour";

/// Persist the policy consumed by DuckLake's native `CHECKPOINT` maintenance.
///
/// DuckLake checkpoints already run the full sequence: flush inlined data,
/// expire snapshots, compact adjacent files, rewrite files with enough deleted
/// rows, clean unreferenced files, and delete storage orphans. The writer calls
/// `CHECKPOINT lake` hourly, so these options are the scheduler and
/// bounds. Do not duplicate that sequence in sigiro.
///
/// `parquet_row_group_size_bytes` caps the memory the Parquet writer holds for
/// one row group. Without it a merge of large string values buffers the whole
/// table (default 122,880 rows) and runs out of memory under the 400MB default
/// (#223). DuckLake honours the cap during merges from DuckDB v2.0.1.
///
/// Snapshots expire after [`SNAPSHOT_EXPIRY`], whatever the data retention.
pub(crate) fn set_ducklake_catalog_policy(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "CALL lake.set_option('parquet_compression', 'zstd'); \
         CALL lake.set_option('parquet_version', '2'); \
         CALL lake.set_option('auto_compact', true); \
         CALL lake.set_option('target_file_size', '32MB'); \
         CALL lake.set_option('parquet_row_group_size_bytes', '16MB'); \
         CALL lake.set_option('rewrite_delete_threshold', 0.2); \
         CALL lake.set_option('expire_older_than', '{SNAPSHOT_EXPIRY}'); \
         CALL lake.set_option('delete_older_than', '2 days'); \
         CALL lake.set_option('data_inlining_row_limit', 0, table_name => 'sigiro_profiles');"
    ))
    .context("failed to set DuckLake catalog policy")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local project's readers, all but one held by the returned guards.
    fn readers_with_one_free() -> (tempfile::TempDir, ReaderPool, Vec<ReaderConnection>) {
        let dir = tempfile::tempdir().unwrap();
        let data = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let pool = ProjectPool::new(data, 8, crate::storage::StorageMode::local());
        let readers = pool.create_project("p").unwrap();
        let mut held = Vec::new();
        while let Ok(reader) = readers.get_within(Duration::ZERO) {
            held.push(reader);
        }
        assert!(!held.is_empty());
        drop(held.pop());
        (dir, readers, held)
    }

    /// Snapshots expire within the hour, not with the data, so the snapshot
    /// table every DuckLake transaction scans stays small.
    #[test]
    fn a_project_expires_its_snapshots_within_the_hour() {
        let (dir, _readers, _held_but_one) = readers_with_one_free();
        let data = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let catalog = data.join("p").join(crate::storage::CATALOG_FILE);
        let conn = open_duckdb().unwrap();
        conn.execute_batch(&format!(
            "ATTACH '{catalog}' AS meta (TYPE sqlite, READ_ONLY)"
        ))
        .unwrap();
        let expiry: String = conn
            .query_row(
                "SELECT value FROM meta.ducklake_metadata \
                 WHERE key = 'expire_older_than' AND scope IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(expiry, SNAPSHOT_EXPIRY);
    }

    #[test]
    fn a_caller_waiting_for_a_reader_gives_up_at_its_deadline() {
        let (_dir, readers, _held_but_one) = readers_with_one_free();
        let _held = readers.get().unwrap();

        let started = Instant::now();
        let error = readers
            .get_within(Duration::from_millis(100))
            .err()
            .expect("no reader is free");
        assert!(
            error.to_string().contains("every reader was busy"),
            "{error:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_reader_returned_before_the_deadline_is_handed_to_the_waiter() {
        let (_dir, readers, _held_but_one) = readers_with_one_free();
        let held = readers.get().unwrap();
        let waiter = {
            let readers = readers.clone();
            std::thread::spawn(move || readers.get_within(Duration::from_secs(5)).map(|_| ()))
        };
        std::thread::sleep(Duration::from_millis(50));
        drop(held);
        waiter.join().unwrap().unwrap();
    }
}
