use crate::types::TenantId;
use anyhow::{Context, Result};
use camino::Utf8Path;
use duckdb::Connection;
use nutype::nutype;
use secrecy::{ExposeSecret, SecretString};
use sigiro_core::sql::escape_sql_string;
use tracing::instrument;
use url::{Position, Url};

const EXPECTED_DUCKDB_VERSION: &str = "v2.0.1";

/// Every DuckLake attach sets AUTOMATIC_MIGRATION, so bumping this pin migrates
/// existing catalogs forward on first attach (v2.0.0 moved `1.1-dev1` to `1.1`)
/// and the previous binary can no longer read them. Back up hosted catalogs
/// before deploying a bump.
const EXPECTED_DUCKLAKE_VERSION: &str = "08089b16dc";

/// The gatekeeper build `/v1/query` is held to (`crate::query_policy`), checked
/// when a project opens. The Workers check the same version.
pub(crate) use sigiro_segments::query_policy::GATEKEEPER_VERSION as EXPECTED_GATEKEEPER_VERSION;

/// The project's DuckLake catalog: a SQLite file, so the ingest and query
/// DuckDB instances can both attach it (a DuckDB file catalog allows one).
pub(crate) const CATALOG_FILE: &str = "catalog.sqlite";

/// The DuckDB-file catalog of storage format 3 and older.
const LEGACY_CATALOG_FILE: &str = "catalog.ducklake";

/// Which of a project's two DuckDB instances is attaching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Instance {
    /// Appends telemetry, runs maintenance, owns the catalog's settings.
    Ingest,
    /// Runs `/v1/query` and the query surfaces; attaches `READ_ONLY`.
    Queries,
}

/// Attach a project's DuckLake catalog as `lake`. Tables are `lake.sigiro_*`.
///
/// Every project, self-hosted or hosted, has its own SQLite catalog at
/// `project_dir/catalog.sqlite`. Parquet goes to
/// `project_dir/catalog.sqlite.files/`, or to `s3://<bucket>/<project>/`
/// when an S3 bucket is configured. Each project has two DuckDB instances, one
/// for ingest and one for queries, each with its own memory limit, so a query
/// that runs out of memory cannot fail or invalidate ingest. Both attach the
/// catalog; the catalog runs in WAL mode so a commit does not wait for readers.
#[instrument(skip(conn, data), fields(dir = %project_dir))]
pub(crate) fn attach_project(
    conn: &Connection,
    data: &DataLocation,
    project_dir: &Utf8Path,
    project_id: &str,
    instance: Instance,
) -> Result<()> {
    std::fs::create_dir_all(project_dir)
        .with_context(|| format!("failed to create project directory: {project_dir}"))?;
    if project_dir.join(LEGACY_CATALOG_FILE).exists() {
        return Err(StorageFormatError {
            dir: project_dir.to_string(),
            found: "format 3 or older (a DuckDB-file catalog)".to_string(),
        }
        .into());
    }

    match data {
        DataLocation::LocalFilesystem => {
            load_extensions(conn, &["ducklake", "sqlite_scanner", "gatekeeper"])?
        }
        DataLocation::S3(_) => load_extensions(
            conn,
            &["ducklake", "sqlite_scanner", "gatekeeper", "httpfs"],
        )?,
    }
    verify_duckdb_stack(conn)?;
    conn.execute_batch("SET sqlite_keep_database_open = true;")
        .context("failed to keep the SQLite catalog open")?;

    let attach = project_attach_sql(data, project_dir, project_id, instance)?;
    if let Some(secret_sql) = &attach.secret_sql {
        conn.execute_batch(secret_sql).map_err(|_| {
            anyhow::anyhow!(
                "failed to configure S3 secret — verify SIGIRO_S3_* credentials and endpoint"
            )
        })?;
    }
    conn.execute_batch(&attach.attach_sql).map_err(|error| {
        let detail = error.to_string();
        if detail.to_ascii_lowercase().contains("data_path")
            || detail.to_ascii_lowercase().contains("data path")
        {
            anyhow::anyhow!(
                "the catalog in {project_dir} was created with a different DATA_PATH \
                 (storage backend) than the current config: DuckLake pins data_path at \
                 creation, so it cannot be swapped. Restore the original backend (e.g. \
                 SIGIRO_S3_BUCKET) or move the project directory aside"
            )
        } else {
            anyhow::Error::from(error).context("failed to attach DuckLake catalog")
        }
    })?;
    tracing::info!(
        project_id,
        data_path = %attach.data_path,
        ?instance,
        "DuckLake attached — catalog: SQLite"
    );
    Ok(())
}

#[derive(Debug)]
pub enum DataLocation {
    LocalFilesystem,
    S3(S3Config),
}

#[nutype(
    sanitize(trim),
    validate(not_empty, regex = "^[A-Za-z0-9][A-Za-z0-9._-]*$"),
    derive(Debug, Clone, PartialEq, Eq, AsRef, Display)
)]
pub struct S3BucketName(String);

#[nutype(
    sanitize(trim),
    validate(not_empty),
    derive(Debug, Clone, PartialEq, Eq, AsRef, Display)
)]
pub struct S3Region(String);

#[derive(Debug)]
pub struct S3Config {
    bucket: S3BucketName,
    region: S3Region,
    endpoint: Url,
    key_id: SecretString,
    secret: SecretString,
}

impl S3Config {
    pub fn new(
        bucket: S3BucketName,
        region: S3Region,
        endpoint: Url,
        key_id: String,
        secret: String,
    ) -> Result<Self> {
        anyhow::ensure!(
            matches!(endpoint.scheme(), "http" | "https")
                && endpoint.host().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.path() == "/"
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "SIGIRO_S3_ENDPOINT must be an HTTP(S) origin URL without credentials, path, query, or fragment"
        );
        anyhow::ensure!(
            !key_id.is_empty(),
            "SIGIRO_S3_BUCKET is set but no S3 key ID is configured — set SIGIRO_S3_KEY_ID or AWS_ACCESS_KEY_ID"
        );
        anyhow::ensure!(
            !secret.is_empty(),
            "SIGIRO_S3_BUCKET is set but no S3 secret is configured — set SIGIRO_S3_SECRET or AWS_SECRET_ACCESS_KEY"
        );
        Ok(Self {
            bucket,
            region,
            endpoint,
            key_id: key_id.into(),
            secret: secret.into(),
        })
    }
}

/// Where this process keeps telemetry, resolved ONCE from the environment at
/// boot (see [`StorageMode::from_env`]) and threaded through startup, the
/// pool and auth.
///
/// Two independent choices, and no external catalog service in either:
/// - **layout**: self-hosted keeps projects at `<data_dir>/<project>`; hosted
///   (Better Auth configured, `SIGIRO_AUTH_*`) keeps tenants at
///   `<SIGIRO_HOSTED_DATA_DIR>/tenants/<tenant>`.
/// - **data**: local Parquet next to the catalog, or S3/R2 when
///   `SIGIRO_S3_BUCKET` is set.
#[derive(Debug)]
pub struct StorageMode {
    hosted: bool,
    data: DataLocation,
}

impl StorageMode {
    /// Self-hosted, local Parquet: the zero-config default.
    pub fn local() -> Self {
        Self {
            hosted: false,
            data: DataLocation::LocalFilesystem,
        }
    }

    pub fn new(hosted: bool, data: DataLocation) -> Self {
        Self { hosted, data }
    }

    /// Resolve the storage mode from the environment ONCE. Call at boot.
    pub fn from_env() -> Result<Self> {
        let hosted = crate::config::jwt_resource_server_config()?.is_some();
        Ok(Self::new(hosted, load_data_location()?))
    }

    /// `true` for the hosted, multi-tenant layout.
    pub fn is_hosted(&self) -> bool {
        self.hosted
    }

    pub(crate) fn data(&self) -> &DataLocation {
        &self.data
    }

    /// `true` only when data files live in S3/R2. This is the gate for
    /// skipping the local-filesystem lockdown, since DuckLake needs network
    /// access to reach S3.
    pub fn uses_s3(&self) -> bool {
        matches!(self.data, DataLocation::S3(_))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ProjectAttachSql {
    pub(crate) data_path: String,
    pub secret_sql: Option<String>,
    pub attach_sql: String,
}

/// Hand-written so a debug-log of this struct can never leak credentials:
/// `secret_sql` (the S3 `CREATE SECRET` with the access key/secret) is redacted.
impl std::fmt::Debug for ProjectAttachSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectAttachSql")
            .field("data_path", &self.data_path)
            .field(
                "secret_sql",
                &self.secret_sql.as_ref().map(|_| "<redacted>"),
            )
            .field("attach_sql", &self.attach_sql)
            .finish()
    }
}

/// `"default"` is a valid tenant id — it is NOT reserved. In hosted mode every
/// tenant's project dir lives under `data_dir/tenants/<id>` (see
/// [`tenant_data_dir`]), so a tenant literally named `default` gets
/// `data_dir/tenants/default`, never `data_dir/default` (the self-hosted
/// default project dir). Its S3 data prefix (`default/`) is namespaced by the
/// same bucket-prefix scheme every other tenant gets. `"extensions"` and
/// `"tenants"` remain reserved because they name real fixed directories under
/// `data_dir` that a tenant dir would shadow.
pub fn sanitize_tenant_id(tenant_id: &str) -> Result<TenantId> {
    TenantId::try_new(tenant_id.to_owned()).map_err(|e| anyhow::anyhow!("invalid tenant id: {e}"))
}

/// Per-tenant data directory in hosted mode: `<data_dir>/tenants/<tenant_id>`.
/// Nesting under `tenants/` (rather than `<data_dir>/<tenant_id>` directly) keeps
/// per-tenant dirs from ever colliding with sibling top-level dirs (the default
/// project's `default/`, the shared `extensions/` dir).
pub fn tenant_data_dir(data_dir: &Utf8Path, tenant_id: &str) -> Result<camino::Utf8PathBuf> {
    let tenant_id = sanitize_tenant_id(tenant_id)?;
    Ok(data_dir.join("tenants").join(tenant_id.as_ref()))
}

pub(crate) fn project_attach_sql(
    data: &DataLocation,
    project_dir: &Utf8Path,
    project_id: &str,
    instance: Instance,
) -> Result<ProjectAttachSql> {
    let project_id = sanitize_tenant_id(project_id)?;
    let catalog = escape_sql_string(project_dir.join(CATALOG_FILE).as_str());
    let access = match instance {
        Instance::Ingest => "AUTOMATIC_MIGRATION true",
        Instance::Queries => "READ_ONLY",
    };
    let attach = |data_path: &str| {
        format!(
            "ATTACH 'ducklake:sqlite:{catalog}' AS lake (DATA_PATH '{}', {access}, \
             META_JOURNAL_MODE 'WAL', META_BUSY_TIMEOUT {CATALOG_BUSY_TIMEOUT_MS})",
            escape_sql_string(data_path)
        )
    };
    let (data_path, secret_sql) = match data {
        DataLocation::LocalFilesystem => {
            let data_path = format!("{project_dir}/{CATALOG_FILE}.files/");
            return Ok(ProjectAttachSql {
                attach_sql: attach(&data_path),
                data_path,
                secret_sql: None,
            });
        }
        DataLocation::S3(s3) => {
            let data_path = format!("s3://{}/{}/", s3.bucket, project_id.as_ref());
            let endpoint = &s3.endpoint[Position::BeforeHost..Position::AfterPort];
            let use_ssl = s3.endpoint.scheme() == "https";
            let secret_sql = format!(
                "CREATE OR REPLACE SECRET s3_sigiro (TYPE S3, KEY_ID '{}', SECRET '{}', REGION '{}', \
                 ENDPOINT '{}', URL_STYLE 'path', USE_SSL {}, SCOPE '{}');",
                escape_sql_string(s3.key_id.expose_secret()),
                escape_sql_string(s3.secret.expose_secret()),
                escape_sql_string(s3.region.as_ref()),
                escape_sql_string(endpoint),
                use_ssl,
                escape_sql_string(&data_path)
            );
            (data_path, secret_sql)
        }
    };
    Ok(ProjectAttachSql {
        attach_sql: attach(&data_path),
        data_path,
        secret_sql: Some(secret_sql),
    })
}

/// How long a catalog statement waits for the other instance's lock. WAL lets
/// readers and one writer run together; only two writers (a commit and a
/// maintenance step) wait, and DuckLake retries a commit that still finds the
/// catalog locked.
const CATALOG_BUSY_TIMEOUT_MS: u32 = 10_000;

/// Read the `SIGIRO_S3_*` env vars. No bucket means local Parquet; a partial
/// S3 config is an error rather than silently ignored.
pub fn load_data_location() -> Result<DataLocation> {
    use crate::config;

    let s3_bucket = config::S3_BUCKET.value().map_err(anyhow::Error::from)?;
    let s3_region = config::S3_REGION.value().map_err(anyhow::Error::from)?;
    let s3_endpoint = config::S3_ENDPOINT.value().map_err(anyhow::Error::from)?;
    let s3_key_id = config::S3_KEY_ID.value().map_err(anyhow::Error::from)?;
    let s3_secret = config::S3_SECRET.value().map_err(anyhow::Error::from)?;
    if s3_bucket.is_empty() {
        let configured = [
            ("SIGIRO_S3_REGION", &s3_region),
            ("SIGIRO_S3_ENDPOINT", &s3_endpoint),
            ("SIGIRO_S3_KEY_ID", &s3_key_id),
            ("SIGIRO_S3_SECRET", &s3_secret),
        ]
        .into_iter()
        .filter_map(|(name, value)| (!value.is_empty()).then_some(name))
        .collect::<Vec<_>>();
        anyhow::ensure!(
            configured.is_empty(),
            "{} configured without SIGIRO_S3_BUCKET",
            configured.join(", ")
        );
        return Ok(DataLocation::LocalFilesystem);
    }
    let region = S3Region::try_new(s3_region).map_err(|_| {
        anyhow::anyhow!(
            "SIGIRO_S3_BUCKET is set but SIGIRO_S3_REGION is missing — provide a valid AWS region"
        )
    })?;
    let endpoint = Url::parse(&s3_endpoint)
        .with_context(|| "SIGIRO_S3_ENDPOINT must be an absolute http:// or https:// URL")?;
    let key_id = resolve_with_aws_fallback(s3_key_id, &config::AWS_ACCESS_KEY_ID)?;
    let secret = resolve_with_aws_fallback(s3_secret, &config::AWS_SECRET_ACCESS_KEY)?;
    let bucket = S3BucketName::try_new(s3_bucket)
        .map_err(|e| anyhow::anyhow!("invalid SIGIRO_S3_BUCKET: {e}"))?;
    Ok(DataLocation::S3(S3Config::new(
        bucket, region, endpoint, key_id, secret,
    )?))
}

/// Read `primary`, falling back to `secondary` (the conventional AWS_* name)
/// when `primary` is unset/empty. Used so SIGIRO_S3_KEY_ID/SIGIRO_S3_SECRET
/// can be overridden explicitly while still picking up plain AWS_ACCESS_KEY_ID/
/// AWS_SECRET_ACCESS_KEY from the environment by default.
fn resolve_with_aws_fallback(
    primary: String,
    secondary: &typed_env::Envar<String>,
) -> Result<String> {
    if primary.is_empty() {
        secondary.value().map_err(anyhow::Error::from)
    } else {
        Ok(primary)
    }
}

pub(crate) const TABLE_PREFIX: &str = "lake.";

/// The on-disk format this build reads and writes (#100).
///
/// Before 1.0, stored telemetry is disposable across incompatible format
/// changes: there are no migrations, compatibility columns or dual writes.
/// Bump this in any release that changes what `schema::create_tables` creates
/// in a way an existing catalog cannot satisfy. A catalog with another
/// version, or with telemetry but no version, is refused before sigiro
/// accepts traffic.
pub const STORAGE_FORMAT_VERSION: i32 = 4;

/// One-row table holding the catalog's storage-format version. Its name does
/// not start with `sigiro_`, so the query surface cannot read it.
const STORAGE_FORMAT_TABLE: &str = "lake.storage_format";

/// A catalog this build must not open.
#[derive(Debug, thiserror::Error)]
#[error(
    "{dir} holds telemetry in {found} storage format, but this sigiro reads and writes format \
     {STORAGE_FORMAT_VERSION}. sigiro does not migrate stored telemetry before 1.0. Stop \
     sigiro, move {dir} aside (keep it as the backup, or delete it), and start sigiro again: it \
     creates a new, empty catalog there. To keep the old data readable, run the sigiro release \
     that wrote it against the moved directory."
)]
pub struct StorageFormatError {
    dir: String,
    found: String,
}

/// Whether the attached catalog needs its format version written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StorageFormat {
    /// New, or created by an older build but holding no rows: stamp it.
    Fresh,
    /// Already stamped with [`STORAGE_FORMAT_VERSION`].
    Current,
}

/// Check the attached `lake` catalog's storage format before any table is
/// created. A catalog with sigiro tables but no version is fresh only while
/// every table is empty; that is how an empty legacy directory is told apart
/// from one holding pre-versioned telemetry.
pub(crate) fn check_storage_format(
    conn: &Connection,
    project_dir: &Utf8Path,
) -> Result<StorageFormat> {
    let tables: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT table_name FROM duckdb_tables() WHERE database_name = 'lake' \
             AND schema_name = 'main'",
        )?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?
    };
    let refuse = |found: String| StorageFormatError {
        dir: project_dir.to_string(),
        found,
    };
    if tables.iter().any(|t| t == "storage_format") {
        let version: Option<i32> = conn
            .query_row(
                &format!("SELECT max(version) FROM {STORAGE_FORMAT_TABLE}"),
                [],
                |row| row.get(0),
            )
            .context("failed to read the catalog's storage format")?;
        return match version {
            Some(STORAGE_FORMAT_VERSION) => Ok(StorageFormat::Current),
            Some(other) => Err(refuse(format!("format {other}")).into()),
            None => Err(refuse("an unreadable".to_string()).into()),
        };
    }
    for table in tables.iter().filter(|t| t.starts_with("sigiro_")) {
        let rows: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM lake.main.{table}"),
                [],
                |row| row.get(0),
            )
            .with_context(|| format!("failed to count rows in {table}"))?;
        if rows > 0 {
            return Err(refuse("an unversioned (pre-format-1)".to_string()).into());
        }
    }
    Ok(StorageFormat::Fresh)
}

/// Record [`STORAGE_FORMAT_VERSION`] in a fresh catalog.
pub(crate) fn stamp_storage_format(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {STORAGE_FORMAT_TABLE} (version INTEGER NOT NULL); \
         DELETE FROM {STORAGE_FORMAT_TABLE}; \
         INSERT INTO {STORAGE_FORMAT_TABLE} VALUES ({STORAGE_FORMAT_VERSION});"
    ))
    .context("failed to record the catalog's storage format")
}

pub fn table_prefix() -> &'static str {
    TABLE_PREFIX
}

/// Load DuckDB extensions. Every extension sigiro uses is compiled into the
/// binary and registered by `crate::pool::open_duckdb` (duckdb-static),
/// so this never downloads anything or reads an extension file.
pub(crate) fn load_extensions(conn: &Connection, names: &[&str]) -> Result<()> {
    for name in names {
        conn.execute_batch(&format!("LOAD {name};"))
            .with_context(|| format!("failed to load DuckDB extension {name}"))?;
    }
    Ok(())
}

fn verify_duckdb_stack(conn: &Connection) -> Result<()> {
    let (duckdb_version, ducklake_version): (String, String) = conn
        .query_row(
            "SELECT version(), extension_version FROM duckdb_extensions() \
             WHERE extension_name = 'ducklake'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .context("failed to read DuckDB/DuckLake versions")?;
    anyhow::ensure!(
        duckdb_version == EXPECTED_DUCKDB_VERSION,
        "DuckDB version mismatch: linked {duckdb_version:?}, expected {EXPECTED_DUCKDB_VERSION:?}"
    );

    anyhow::ensure!(
        ducklake_version == EXPECTED_DUCKLAKE_VERSION,
        "DuckLake version mismatch: loaded {ducklake_version:?}, expected \
         {EXPECTED_DUCKLAKE_VERSION:?}"
    );

    let gatekeeper_version: String = conn
        .query_row(
            "SELECT extension_version FROM duckdb_extensions() \
             WHERE extension_name = 'gatekeeper' AND loaded",
            [],
            |row| row.get(0),
        )
        .context("failed to read the gatekeeper version")?;
    anyhow::ensure!(
        gatekeeper_version == EXPECTED_GATEKEEPER_VERSION,
        "gatekeeper version mismatch: loaded {gatekeeper_version:?}, expected \
         {EXPECTED_GATEKEEPER_VERSION:?}"
    );
    Ok(())
}

/// The extensions [`crate::pool::Pool::lock_filesystem`] `LOAD`s immediately
/// before it turns `enable_external_access` off for good.
///
/// This list and that `LOAD` batch must agree: anything named there but not
/// satisfiable at that moment fails the connection, and because the lockdown is
/// irreversible and instance-global there is no recovery.
pub(crate) const LOCKDOWN_PRELOADED_EXTENSIONS: &[&str] = &["parquet", "json", "icu"];

#[cfg(test)]
mod storage_format_tests {
    use super::*;
    use crate::pool::ProjectPool;

    fn pool(dir: &tempfile::TempDir) -> ProjectPool {
        let data = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        ProjectPool::new(data, 4, StorageMode::local())
    }

    /// Run `sql` on project `p` with its writer, in a pool that is then closed.
    fn with_writer(dir: &tempfile::TempDir, sql: &str) {
        let pool = pool(dir);
        let writer = pool.create_project_writer("p").unwrap();
        writer.execute_batch(sql).unwrap();
    }

    fn open_error(dir: &tempfile::TempDir) -> Option<String> {
        let error = pool(dir).create_project("p").err()?;
        assert!(
            error.downcast_ref::<StorageFormatError>().is_some(),
            "not a format error: {error:#}"
        );
        Some(format!("{error:#}"))
    }

    #[test]
    fn a_new_catalog_is_stamped_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        with_writer(&dir, "SELECT 1");
        let pool = pool(&dir);
        let writer = pool.create_project_writer("p").unwrap();
        let version: i32 = writer
            .query_row("SELECT version FROM lake.storage_format", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, STORAGE_FORMAT_VERSION);
    }

    /// A directory with a format-3 DuckDB-file catalog is refused rather than
    /// given a new, empty SQLite catalog next to the old data.
    #[test]
    fn a_duckdb_file_catalog_is_refused_with_reset_instructions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("p")).unwrap();
        std::fs::write(dir.path().join("p").join(LEGACY_CATALOG_FILE), b"").unwrap();
        let error = open_error(&dir).expect("a DuckDB-file catalog is refused");
        assert!(error.contains("format 3 or older"), "{error}");
        assert!(error.contains("move"), "{error}");
        assert!(
            !dir.path().join("p").join(CATALOG_FILE).exists(),
            "no SQLite catalog is created next to it"
        );
    }

    #[test]
    fn another_format_is_refused_with_reset_instructions() {
        let dir = tempfile::tempdir().unwrap();
        with_writer(&dir, "UPDATE lake.storage_format SET version = 99");
        let error = open_error(&dir).expect("format 99 is refused");
        assert!(error.contains("format 99"), "{error}");
        assert!(error.contains("move"), "{error}");
        assert!(error.contains(dir.path().to_str().unwrap()), "{error}");
    }

    #[test]
    fn unversioned_telemetry_is_refused_but_an_unversioned_empty_catalog_is_adopted() {
        let dir = tempfile::tempdir().unwrap();
        with_writer(&dir, "DROP TABLE lake.storage_format");
        assert_eq!(open_error(&dir), None, "empty legacy catalog is adopted");

        with_writer(
            &dir,
            "DROP TABLE lake.storage_format; \
             INSERT INTO lake.sigiro_logs (timestamp, observed_timestamp, service_name, severity_number, severity_text, body) \
             VALUES (TIMESTAMP '2026-11-26 00:00:00', TIMESTAMP '2026-11-26 00:00:00', 'legacy', 9, 'INFO', 'old row')",
        );
        let error = open_error(&dir).expect("legacy telemetry is refused");
        assert!(error.contains("unversioned"), "{error}");
    }
}
