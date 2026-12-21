use anyhow::{Context, Result};
use std::num::{NonZeroU64, NonZeroUsize};
use typed_env::{Envar, EnvarDef};

/// Server ports. Default to well-known OTLP ports when unset.
pub(crate) static HTTP_PORT: Envar<u16> =
    Envar::on_startup("SIGIRO_HTTP_PORT", || EnvarDef::Default(9999));
pub(crate) static GRPC_PORT: Envar<u16> =
    Envar::on_startup("SIGIRO_GRPC_PORT", || EnvarDef::Default(4317));
pub(crate) static OTLP_HTTP_PORT: Envar<u16> =
    Envar::on_startup("SIGIRO_OTLP_HTTP_PORT", || EnvarDef::Default(4318));

/// S3 cold storage config. Empty/unset means no S3.
pub(crate) static S3_BUCKET: Envar<String> =
    Envar::on_demand("SIGIRO_S3_BUCKET", || EnvarDef::Default(String::new()));
pub(crate) static S3_REGION: Envar<String> =
    Envar::on_startup("SIGIRO_S3_REGION", || EnvarDef::Default(String::new()));
/// Absolute HTTP(S) endpoint URL, e.g.
/// `https://<account>.r2.cloudflarestorage.com` for Cloudflare R2. Required when
/// `SIGIRO_S3_BUCKET` is set — R2/most S3-compatible stores are unreachable via
/// DuckDB's default AWS endpoint resolution. The scheme determines DuckDB's
/// `USE_SSL` setting.
pub(crate) static S3_ENDPOINT: Envar<String> =
    Envar::on_demand("SIGIRO_S3_ENDPOINT", || EnvarDef::Default(String::new()));
/// S3 access key ID. Falls back to the conventional `AWS_ACCESS_KEY_ID` when unset.
pub(crate) static S3_KEY_ID: Envar<String> =
    Envar::on_demand("SIGIRO_S3_KEY_ID", || EnvarDef::Default(String::new()));
/// S3 secret access key. Falls back to the conventional `AWS_SECRET_ACCESS_KEY` when unset.
pub(crate) static S3_SECRET: Envar<String> =
    Envar::on_demand("SIGIRO_S3_SECRET", || EnvarDef::Default(String::new()));
/// Conventional AWS credential env vars — fallback source for S3_KEY_ID/S3_SECRET.
pub(crate) static AWS_ACCESS_KEY_ID: Envar<String> =
    Envar::on_demand("AWS_ACCESS_KEY_ID", || EnvarDef::Default(String::new()));
pub(crate) static AWS_SECRET_ACCESS_KEY: Envar<String> =
    Envar::on_demand("AWS_SECRET_ACCESS_KEY", || EnvarDef::Default(String::new()));

/// OTel service name for self-instrumentation.
pub(crate) static OTEL_SERVICE_NAME: Envar<String> = Envar::on_startup("OTEL_SERVICE_NAME", || {
    EnvarDef::Default("sigiro".to_string())
});

/// OTel OTLP exporter endpoint (for self-instrumentation traces).
pub(crate) static OTEL_EXPORTER_OTLP_ENDPOINT: Envar<String> =
    Envar::on_startup("OTEL_EXPORTER_OTLP_ENDPOINT", || {
        EnvarDef::Default(String::new())
    });

/// OTLP profiles endpoint for self-profiling, used as-is. Unset means
/// `OTEL_EXPORTER_OTLP_ENDPOINT` + `/v1development/profiles`, or this server.
pub(crate) static OTEL_EXPORTER_OTLP_PROFILES_ENDPOINT: Envar<String> =
    Envar::on_startup("OTEL_EXPORTER_OTLP_PROFILES_ENDPOINT", || {
        EnvarDef::Default(String::new())
    });

/// OTel auth key for self-ingestion (optional). Empty means no auth.
pub(crate) static OTEL_AUTH_KEY: Envar<String> =
    Envar::on_startup("SIGIRO_OTEL_AUTH_KEY", || EnvarDef::Default(String::new()));

/// DuckDB worker threads per shared project database. Default: host parallelism.
static DUCKDB_THREADS: Envar<usize> = Envar::on_startup("SIGIRO_DUCKDB_THREADS", || {
    EnvarDef::Default(
        std::thread::available_parallelism()
            .expect("failed to determine available parallelism")
            .get(),
    )
});

/// DuckDB memory cap for each project's query instance (`/v1/query`, MCP,
/// quack, the dashboard). Default: 400 MB — safely under a small hosted
/// container's limit, so DuckDB errors/spills instead of the OS OOM-killing
/// the whole process. Still env-overridable for larger boxes.
pub(crate) static DUCKDB_MEMORY_LIMIT: Envar<String> =
    Envar::on_startup("SIGIRO_DUCKDB_MEMORY_LIMIT", || {
        EnvarDef::Default("400MB".to_string())
    });

/// DuckDB memory cap for each project's ingest instance, which appends
/// telemetry and runs the hourly checkpoint. Separate from the query
/// instance's, so a query that runs out of memory cannot fail ingest.
pub(crate) static DUCKDB_INGEST_MEMORY_LIMIT: Envar<String> =
    Envar::on_startup("SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT", || {
        EnvarDef::Default("256MB".to_string())
    });

/// Memory all open project databases may use together. Default: half of the
/// machine's memory, or of the cgroup's `memory.max` when that is lower.
///
/// Each open project is two DuckDB databases, capped at
/// `SIGIRO_DUCKDB_MEMORY_LIMIT` and `SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT`, so the
/// per-database caps alone do not bound the process (#189). The pool therefore
/// keeps at most `total / per-project` projects open, evicting the least recently used idle
/// one to open another, and refuses to open a project when all are busy.
/// Memory outside DuckDB (decoded ingest, bounded by
/// `SIGIRO_INGEST_QUEUE_BYTES`, and query results, bounded by
/// `SIGIRO_MAX_RESULT_ROWS`) is not counted here.
static DUCKDB_TOTAL_MEMORY_LIMIT: Envar<String> =
    Envar::on_startup("SIGIRO_DUCKDB_TOTAL_MEMORY_LIMIT", || {
        EnvarDef::Default(String::new())
    });

/// Projects whose DuckDB memory limits fit inside the total budget, at least
/// one and at most `ceiling`.
pub fn max_open_projects(ceiling: usize) -> Result<usize> {
    let per_project = parse_memory_bytes(&duckdb_memory_limit()?)
        .context("invalid SIGIRO_DUCKDB_MEMORY_LIMIT")?
        + parse_memory_bytes(&duckdb_ingest_memory_limit()?)
            .context("invalid SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT")?;
    let configured = DUCKDB_TOTAL_MEMORY_LIMIT.value()?;
    let total = if configured.trim().is_empty() {
        default_total_memory().unwrap_or(per_project)
    } else {
        parse_memory_bytes(&configured).context("invalid SIGIRO_DUCKDB_TOTAL_MEMORY_LIMIT")?
    };
    Ok(open_projects_within(total, per_project, ceiling))
}

fn open_projects_within(total: u64, per_project: u64, ceiling: usize) -> usize {
    usize::try_from(total / per_project.max(1))
        .unwrap_or(usize::MAX)
        .clamp(1, ceiling.max(1))
}

/// Half of physical memory, or of the cgroup v2 limit when one is set.
fn default_total_memory() -> Option<u64> {
    // SAFETY: sysconf only reads system configuration.
    let (pages, page_size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let physical = u64::try_from(pages)
        .ok()?
        .checked_mul(u64::try_from(page_size).ok()?)?;
    let cgroup = std::fs::read_to_string("/sys/fs/cgroup/memory.max")
        .ok()
        .and_then(|max| max.trim().parse::<u64>().ok());
    Some(cgroup.map_or(physical, |limit| limit.min(physical)) / 2)
}

/// Parse a DuckDB-style memory size: a number with an optional unit, where
/// `KB`/`MB`/`GB`/`TB` are powers of 1000 and `KiB`/`MiB`/`GiB`/`TiB` powers of
/// 1024, as DuckDB reads `memory_limit`.
pub(crate) fn parse_memory_bytes(text: &str) -> Result<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number
        .parse()
        .with_context(|| format!("{text:?} does not start with a number"))?;
    let scale: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        other => anyhow::bail!("unknown memory unit {other:?} in {text:?}"),
    };
    anyhow::ensure!(number > 0.0, "{text:?} must be greater than zero");
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok((number * scale) as u64)
}

/// Per-query wall-clock timeout in seconds. DuckDB (pinned version) has no
/// `statement_timeout` setting, so this is enforced by interrupting the
/// reader connection from a watchdog once the deadline passes (see
/// `execute_sql` in server.rs). Default: 30s.
pub(crate) static QUERY_TIMEOUT_SECONDS: Envar<u64> =
    Envar::on_startup("SIGIRO_QUERY_TIMEOUT_SECONDS", || EnvarDef::Default(30));

/// Max rows a single `/v1/query` call will collect before stopping early and
/// reporting truncation. Default: 100_000 — bounds the in-memory result Vec
/// and the JSON response size for a hosted multi-tenant instance.
pub(crate) static MAX_RESULT_ROWS: Envar<usize> =
    Envar::on_startup("SIGIRO_MAX_RESULT_ROWS", || EnvarDef::Default(100_000));

/// Self-profiling: `true` sends sigiro's own CPU and heap profiles over OTLP
/// (see `src/profiling.rs`). Off by default.
pub(crate) static SELF_PROFILING: Envar<String> =
    Envar::on_startup("SIGIRO_SELF_PROFILING", || EnvarDef::Default(String::new()));

/// Routine DuckLake maintenance interval per project, in seconds. Default:
/// 3600.
///
/// Each project's writer runs `CHECKPOINT lake` (DuckLake's flush of inlined
/// rows, snapshot expiry, compaction and file cleanup) this often while it is
/// active, and once more when it goes idle. It runs sooner when the writer
/// has created more Parquet files than a quarter of the open-files limit
/// allows, and a failed checkpoint is retried after 30s, doubling up to this
/// interval. Ingest never waits for or depends on it.
///
/// There is no flush interval or row threshold: every request is committed
/// before it is acknowledged, and DuckLake inlines small commits into the
/// catalog instead of writing a Parquet file per commit (#228). The old 1s
/// flush timer wrote about 1,750 files of 9 KB an hour on a local install;
/// raising it did not help, because file count followed the arrival pattern.
static CHECKPOINT_INTERVAL_SECS: Envar<u64> =
    Envar::on_startup("SIGIRO_CHECKPOINT_INTERVAL_SECS", || {
        EnvarDef::Default(3600)
    });

pub(crate) fn checkpoint_interval_secs() -> Result<u64> {
    let secs = CHECKPOINT_INTERVAL_SECS.value()?;
    anyhow::ensure!(
        secs > 0,
        "SIGIRO_CHECKPOINT_INTERVAL_SECS must be greater than zero"
    );
    Ok(secs)
}

/// Decoded ingest bytes that may wait for a commit, across all projects.
/// Default: 134_217_728 (128 MiB). A request that cannot fit within 2s is
/// rejected with 503 and `Retry-After`, so a slow disk turns into
/// backpressure on senders instead of memory growth (#188).
static INGEST_QUEUE_BYTES: Envar<usize> = Envar::on_startup("SIGIRO_INGEST_QUEUE_BYTES", || {
    EnvarDef::Default(134_217_728)
});

/// The share of `SIGIRO_INGEST_QUEUE_BYTES` one project may hold. Default:
/// 33_554_432 (32 MiB), so one busy project cannot hold the whole budget.
static INGEST_PROJECT_QUEUE_BYTES: Envar<usize> =
    Envar::on_startup("SIGIRO_INGEST_PROJECT_QUEUE_BYTES", || {
        EnvarDef::Default(33_554_432)
    });

pub(crate) fn ingest_queue_bytes() -> Result<usize> {
    let bytes = INGEST_QUEUE_BYTES.value()?;
    anyhow::ensure!(
        bytes > 0,
        "SIGIRO_INGEST_QUEUE_BYTES must be greater than zero"
    );
    Ok(bytes)
}

pub(crate) fn ingest_project_queue_bytes() -> Result<usize> {
    let bytes = INGEST_PROJECT_QUEUE_BYTES.value()?;
    anyhow::ensure!(
        bytes > 0,
        "SIGIRO_INGEST_PROJECT_QUEUE_BYTES must be greater than zero"
    );
    Ok(bytes)
}

/// One deadline, in seconds, for every project's writer to stop at shutdown.
/// Default: 5.
///
/// Writers commit the requests already queued, then return their
/// connections. A writer still running at the deadline has its DuckDB
/// statement interrupted and is reported; its queued requests were never
/// acknowledged, so their senders retry them (#192).
pub(crate) static SHUTDOWN_TIMEOUT_SECS: Envar<u64> =
    Envar::on_startup("SIGIRO_SHUTDOWN_TIMEOUT_SECS", || EnvarDef::Default(5));

pub(crate) fn shutdown_timeout_secs() -> Result<u64> {
    let secs = SHUTDOWN_TIMEOUT_SECS.value()?;
    anyhow::ensure!(
        secs > 0,
        "SIGIRO_SHUTDOWN_TIMEOUT_SECS must be greater than zero"
    );
    Ok(secs)
}

pub(crate) fn duckdb_threads() -> Result<NonZeroUsize> {
    let raw = DUCKDB_THREADS.value()?;
    NonZeroUsize::new(raw)
        .ok_or_else(|| anyhow::anyhow!("SIGIRO_DUCKDB_THREADS must be greater than zero"))
}

pub(crate) fn duckdb_memory_limit() -> Result<String> {
    let memory_limit = DUCKDB_MEMORY_LIMIT.value()?;
    anyhow::ensure!(
        !memory_limit.trim().is_empty(),
        "SIGIRO_DUCKDB_MEMORY_LIMIT must not be empty"
    );
    Ok(memory_limit)
}

pub(crate) fn duckdb_ingest_memory_limit() -> Result<String> {
    let memory_limit = DUCKDB_INGEST_MEMORY_LIMIT.value()?;
    anyhow::ensure!(
        !memory_limit.trim().is_empty(),
        "SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT must not be empty"
    );
    Ok(memory_limit)
}

pub(crate) fn query_timeout_secs() -> Result<u64> {
    let secs = QUERY_TIMEOUT_SECONDS.value()?;
    anyhow::ensure!(
        secs > 0,
        "SIGIRO_QUERY_TIMEOUT_SECONDS must be greater than zero"
    );
    Ok(secs)
}

pub(crate) fn max_result_rows() -> Result<usize> {
    let rows = MAX_RESULT_ROWS.value()?;
    anyhow::ensure!(rows > 0, "SIGIRO_MAX_RESULT_ROWS must be greater than zero");
    Ok(rows)
}

/// Max ingest request body size in bytes (OTLP HTTP `DefaultBodyLimit`, and
/// the matching gRPC `max_decoding_message_size` — see `crate::ingest`).
/// Default: 8_388_608 (8 MiB). The HTTP cap applies to the DECOMPRESSED size
/// (enforced when the body is collected into `Bytes`, which happens after
/// `RequestDecompressionLayer` has already un-gzipped it), so this also
/// bounds a gzip-bomb, not just the wire size.
static MAX_INGEST_BODY_BYTES: Envar<usize> =
    Envar::on_startup("SIGIRO_MAX_INGEST_BODY_BYTES", || {
        EnvarDef::Default(8_388_608)
    });

pub(crate) fn max_ingest_body_bytes() -> Result<NonZeroUsize> {
    NonZeroUsize::new(MAX_INGEST_BODY_BYTES.value()?)
        .context("SIGIRO_MAX_INGEST_BODY_BYTES must be greater than zero")
}

/// Hard cap on total bytes under `SIGIRO_DATA_DIR`. 0 = disabled (default).
/// When a periodic sample of the on-disk footprint reaches this, ingest is
/// rejected (HTTP 507 / gRPC `resource_exhausted`) until retention/cleanup
/// brings usage back under 90% of the cap (hysteresis). This is the backstop
/// that keeps a runaway box from filling its disk and crashing the host. In S3 mode it caps only the LOCAL catalog/inline/temp footprint, not
/// cold Parquet in the bucket. Raw bytes; `0` disables the gate.
///
/// This is a SAMPLED SOFT cap, not an instantaneous hard limit: the gate only
/// blocks NEW `send()` enqueues, so after a breach the already-queued backlog
/// still drains to disk. Post-breach overshoot is roughly one sampling window
/// of ingest (`sample_interval × ingest_rate`) plus the full queued backlog —
/// and that backlog scales with the number of active tenants, NOT a fixed
/// amount: each project has its own `PROJECT_CHANNEL_CAPACITY`-deep channel of
/// messages up to `SIGIRO_MAX_INGEST_BODY_BYTES` each, plus in-flush buffers.
/// SET THE CAP BELOW PHYSICAL DISK WITH ENOUGH HEADROOM TO ABSORB THAT. For the
/// single-tenant / few-project self-host-edge deployments this serves today the
/// backlog is small against a multi-GB margin (and DuckLake compresses on write,
/// so on-disk overshoot is well under the raw queued bytes); a many-tenant box
/// must size headroom to its project count. Do not set it at the disk's true
/// limit.
///
/// ponytail: soft cap sized by headroom is right for single/few-tenant edges.
/// A large multi-tenant deployment wants a per-tenant cap or a global
/// buffered-bytes gate to bound the backlog directly — add with the hosted
/// multi-tenant track, not before it exists.
pub(crate) static MAX_DISK_BYTES: Envar<u64> =
    Envar::on_startup("SIGIRO_MAX_DISK_BYTES", || EnvarDef::Default(0));

/// How often the storage-maintenance task samples the `SIGIRO_DATA_DIR`
/// on-disk byte size for the disk cap. Default: 30s.
static DISK_SAMPLE_SECONDS: Envar<u64> =
    Envar::on_startup("SIGIRO_DISK_SAMPLE_SECONDS", || EnvarDef::Default(30));

pub fn max_disk_bytes() -> Result<u64> {
    MAX_DISK_BYTES.value().map_err(anyhow::Error::from)
}

pub(crate) fn disk_sample_seconds() -> Result<NonZeroU64> {
    NonZeroU64::new(DISK_SAMPLE_SECONDS.value()?)
        .context("SIGIRO_DISK_SAMPLE_SECONDS must be greater than zero")
}

/// A static build of the dashboard on disk (`dashboard/dist`, the directory
/// holding `dashboard/`). An open-mode server serves the dashboard built into
/// the binary at `/dashboard/`; set this to serve a different build instead,
/// for example while developing the dashboard.
pub(crate) static DASHBOARD_DIR: Envar<String> =
    Envar::on_startup("SIGIRO_DASHBOARD_DIR", || EnvarDef::Unset);

/// A static export of the docs on disk (`www/dist-binary`, the directory
/// holding the docs' `index.html`). Every server serves the docs built into the
/// binary at `/docs/`; set this to serve a different export instead, for
/// example while editing the docs.
pub(crate) static DOCS_DIR: Envar<String> =
    Envar::on_startup("SIGIRO_DOCS_DIR", || EnvarDef::Unset);

/// Data directory for sigiro (holds DuckDB files, extensions, binaries).
/// Defaults to the platform data dir (~/.local/share/sigiro on Unix, %LOCALAPPDATA%\sigiro on Windows).
pub(crate) static DATA_DIR: Envar<String> =
    Envar::on_startup("SIGIRO_DATA_DIR", || EnvarDef::Unset);

/// Persistent hosted telemetry filesystem. Hosted mode never uses the local
/// platform data directory: this path holds the admin database and one
/// DuckLake file catalog (plus local Parquet, unless S3 is configured) per
/// tenant.
pub(crate) static HOSTED_DATA_DIR: Envar<String> =
    Envar::on_startup("SIGIRO_HOSTED_DATA_DIR", || {
        EnvarDef::Default("/var/lib/sigiro/telemetry".to_string())
    });

pub fn hosted_data_dir() -> Result<camino::Utf8PathBuf> {
    Ok(camino::Utf8PathBuf::from(HOSTED_DATA_DIR.value()?))
}

/// Server URL for CLI client and admin commands. An empty value selects the
/// hosted endpoint after OAuth login and localhost otherwise.
pub static ENDPOINT: Envar<String> =
    Envar::on_startup("SIGIRO_ENDPOINT", || EnvarDef::Default(String::new()));

/// The sops-encrypted file that holds the CLI's hosted login. Empty selects
/// `~/.config/sigiro/credentials.sops.json` (under `$XDG_CONFIG_HOME` when set).
pub(crate) static CREDENTIALS_FILE: Envar<String> =
    Envar::on_demand("SIGIRO_CREDENTIALS_FILE", || {
        EnvarDef::Default(String::new())
    });

/// Comma-separated age recipients the hosted login is encrypted to. Empty
/// falls back to sops' `SOPS_AGE_RECIPIENTS`, then to the public keys of the
/// identities sops decrypts with.
pub(crate) static SOPS_AGE_RECIPIENTS: Envar<String> =
    Envar::on_demand("SIGIRO_SOPS_AGE_RECIPIENTS", || {
        EnvarDef::Default(String::new())
    });

/// sops' own settings, read only to find the age key the login is encrypted to.
pub(crate) static SOPS_OWN_AGE_RECIPIENTS: Envar<String> =
    Envar::on_demand("SOPS_AGE_RECIPIENTS", || EnvarDef::Default(String::new()));
pub(crate) static SOPS_AGE_KEY_FILE: Envar<String> =
    Envar::on_demand("SOPS_AGE_KEY_FILE", || EnvarDef::Default(String::new()));
pub(crate) static XDG_CONFIG_HOME: Envar<String> =
    Envar::on_demand("XDG_CONFIG_HOME", || EnvarDef::Default(String::new()));

/// Bearer token for a hosted JWT endpoint. Client-only: it is sent
/// as a bearer token by `client::try_build_client` and never configures
/// server-side authentication.
///
/// `on_demand`, not `on_startup`, because `main.rs` writes this variable from
/// the `--token` flag after startup and a cached read would miss it. Empty string
/// rather than `Unset` so the caller keeps its "no token means no auth" shape
/// without an error path.
pub(crate) static ACCESS_TOKEN: Envar<String> =
    Envar::on_demand("SIGIRO_ACCESS_TOKEN", || EnvarDef::Default(String::new()));

/// Better Auth OAuth issuer, protected-resource audience, and JWKS endpoint.
/// Set all three to make Sigiro a hosted JWT resource server; leave all three
/// unset for an Open self-hosted or edge node.
pub(crate) static AUTH_ISSUER: Envar<String> =
    Envar::on_demand("SIGIRO_AUTH_ISSUER", || EnvarDef::Default(String::new()));
pub(crate) static AUTH_AUDIENCE: Envar<String> =
    Envar::on_demand("SIGIRO_AUTH_AUDIENCE", || EnvarDef::Default(String::new()));
pub(crate) static AUTH_JWKS_URL: Envar<String> =
    Envar::on_demand("SIGIRO_AUTH_JWKS_URL", || EnvarDef::Default(String::new()));

pub(crate) fn jwt_resource_server_config() -> Result<Option<(String, String, String)>> {
    let issuer = AUTH_ISSUER.value()?;
    let audience = AUTH_AUDIENCE.value()?;
    let jwks_url = AUTH_JWKS_URL.value()?;
    if issuer.is_empty() && audience.is_empty() && jwks_url.is_empty() {
        return Ok(None);
    }
    anyhow::ensure!(
        !issuer.is_empty() && !audience.is_empty() && !jwks_url.is_empty(),
        "SIGIRO_AUTH_ISSUER, SIGIRO_AUTH_AUDIENCE, and SIGIRO_AUTH_JWKS_URL must be set together"
    );
    Ok(Some((issuer, audience, jwks_url)))
}

/// Path to the direct-ingest TLS certificate PEM file (ports 4317 and 4318).
/// The main HTTP API stays plaintext for a TLS-terminating reverse proxy.
pub(crate) static TLS_CERT: Envar<String> =
    Envar::on_startup("SIGIRO_TLS_CERT", || EnvarDef::Unset);
/// Path to the direct-ingest TLS private key PEM file. Unset = no TLS.
pub(crate) static TLS_KEY: Envar<String> = Envar::on_startup("SIGIRO_TLS_KEY", || EnvarDef::Unset);

/// Data retention days. 0 = disabled (no automatic cleanup). Default 7 —
/// retention is ON by default so an unattended box reclaims disk instead of
/// filling up. A DELETE writes only delete-files and frees no bytes on its
/// own; the hourly DuckLake `CHECKPOINT` rewrites and cleans the files.
/// Snapshots expire on their own schedule (`pool::SNAPSHOT_EXPIRY`), not
/// with the data.
pub(crate) static RETENTION_DAYS: Envar<u32> =
    Envar::on_startup("SIGIRO_RETENTION_DAYS", || EnvarDef::Default(7));

/// Coding-agent session logs. "on" (default): an open-mode `sigiro serve`
/// reads pi and Claude Code session logs from the home directory and stores
/// each finished run as a trace (`crate::agent_logs`). "off": it does not.
pub(crate) static AGENT_LOGS: Envar<String> =
    Envar::on_startup("SIGIRO_AGENT_LOGS", || EnvarDef::Default("on".to_string()));

/// What of a coding-agent session is kept. "on" (default): the user's prompts,
/// the model's replies and each tool call's input and output, redacted with
/// Atuin's credential patterns and held to 64 KiB each, as Atuin Threads keeps
/// them (`crate::agent_logs`). "off": names, timings, token counts and ids only.
pub(crate) static AGENT_LOGS_CONTENT: Envar<String> =
    Envar::on_startup("SIGIRO_AGENT_LOGS_CONTENT", || {
        EnvarDef::Default("on".to_string())
    });

/// Host metrics. "on" (default): `sigiro serve` samples the machine it runs on
/// every minute (CPU, memory, swap, disks, network, processes, uptime, and on
/// macOS the launchd jobs of the user's gui and user domains) and stores them
/// in the `default` project (`crate::host_metrics`). "off": it does not.
pub(crate) static HOST_METRICS: Envar<String> = Envar::on_startup("SIGIRO_HOST_METRICS", || {
    EnvarDef::Default("on".to_string())
});

/// Telemetry sources. Unset (default): none run. Set to the path of an OTAP
/// dataflow engine configuration (`otel_dataflow/v1` YAML): `sigiro serve`
/// runs its pipelines in-process, and their `urn:sigiro:exporter:store`
/// nodes store what they receive (`crate::sources`). Needs a build with the
/// `sources` cargo feature; other builds refuse to start when it is set. The file must belong to the user
/// running sigiro and must not be writable by group or others, because its
/// receivers read files and open ports as that user.
pub(crate) static SOURCES: Envar<String> = Envar::on_startup("SIGIRO_SOURCES", || EnvarDef::Unset);

/// Debug builds only. "on": telemetry sources skip checking the listen
/// addresses in their configuration, so the check of the running process's
/// listeners can be seen refusing one (`scripts/smoke-sources.sh`). Release
/// builds do not have this setting.
#[cfg(all(debug_assertions, feature = "sources"))]
pub(crate) static DEBUG_UNCHECKED_SOURCE_ADDRESSES: Envar<String> =
    Envar::on_startup("SIGIRO_DEBUG_UNCHECKED_SOURCE_ADDRESSES", || {
        EnvarDef::Default("off".to_string())
    });

/// Which cross-project query surface (if any) this node exposes.
/// - "none" (default): no cross-project query surface.
/// - "quack": the DuckDB `quack` extension serves this node's DuckLake data
///   for external ATTACH. Inert until the query-surface feature lands.
pub(crate) static QUERY_SURFACE: Envar<String> = Envar::on_startup("SIGIRO_QUERY_SURFACE", || {
    EnvarDef::Default("none".to_string())
});

/// Parsed form of `QUERY_SURFACE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuerySurface {
    None,
    Quack,
}

pub fn query_surface() -> Result<QuerySurface> {
    match QUERY_SURFACE.value()?.as_str() {
        "none" => Ok(QuerySurface::None),
        "quack" => Ok(QuerySurface::Quack),
        other => anyhow::bail!("unknown SIGIRO_QUERY_SURFACE: {other}. Expected 'none' or 'quack'"),
    }
}

/// Bind address for the quack read-only query-serving surface (only used
/// when `SIGIRO_QUERY_SURFACE=quack`). NEVER default to `0.0.0.0` — quack
/// speaks plain HTTP with no working TLS of its own, so binding every
/// interface by default would put an unauthenticated-by-default protocol
/// straight on the open network. Operators opt into a wider bind explicitly
/// (e.g. a Tailscale interface IP) and own the network perimeter themselves.
pub(crate) static QUACK_BIND: Envar<String> = Envar::on_startup("SIGIRO_QUACK_BIND", || {
    EnvarDef::Default("127.0.0.1".to_string())
});

/// Bind address for the HTTP, OTLP-HTTP and gRPC listeners outside quack mode.
/// Unset binds loopback in open mode, or every interface in hosted mode (the ingress sits on the
/// Docker network).
pub(crate) static BIND: Envar<String> = Envar::on_startup("SIGIRO_BIND", || EnvarDef::Unset);

/// Port for the quack query-serving surface.
pub(crate) static QUACK_PORT: Envar<u16> =
    Envar::on_startup("SIGIRO_QUACK_PORT", || EnvarDef::Default(7777));

/// Optional bearer token quack clients must present. Empty (the default)
/// means no token — an acceptable choice only because the bind address
/// above defaults to loopback and any wider exposure is the operator's own,
/// explicit choice.
static QUACK_TOKEN: Envar<String> =
    Envar::on_demand("SIGIRO_QUACK_TOKEN", || EnvarDef::Default(String::new()));

pub(crate) fn quack_token() -> Result<Option<crate::quack::QuackToken>> {
    let raw = QUACK_TOKEN.value()?;
    if raw.is_empty() {
        return Ok(None);
    }
    crate::quack::QuackToken::try_new(raw)
        .map(Some)
        .map_err(|error| anyhow::anyhow!("invalid SIGIRO_QUACK_TOKEN: {error}"))
}

/// Federated query coordinator (`sigiro query`) edges: comma-separated
/// `name=host:port` entries, used verbatim together with any `--edge` flags.
pub(crate) static EDGES: Envar<String> =
    Envar::on_demand("SIGIRO_EDGES", || EnvarDef::Default(String::new()));

/// Row-count safety cap enforced on every per-edge partial query result in
/// the federated query coordinator. Protects against a query with no
/// prunable time bound (or a non-selective one) pulling unbounded rows
/// across the network from a single edge. Default: 1_000_000.
pub(crate) static QUERY_ROW_CAP: Envar<usize> =
    Envar::on_startup("SIGIRO_QUERY_ROW_CAP", || EnvarDef::Default(1_000_000));

pub(crate) fn query_row_cap() -> Result<usize> {
    let cap = QUERY_ROW_CAP.value()?;
    anyhow::ensure!(cap > 0, "SIGIRO_QUERY_ROW_CAP must be greater than zero");
    Ok(cap)
}

/// Admin bearer token for hosted tenant/key provisioning endpoints.
/// Unset disables those mutation endpoints.
pub(crate) static ADMIN_TOKEN: Envar<String> =
    Envar::on_startup("SIGIRO_ADMIN_TOKEN", || EnvarDef::Unset);

#[cfg(test)]
mod memory_budget_tests {
    use super::*;

    #[test]
    fn memory_sizes_parse_like_duckdb() {
        assert_eq!(parse_memory_bytes("400MB").unwrap(), 400_000_000);
        assert_eq!(parse_memory_bytes("1GiB").unwrap(), 1 << 30);
        assert_eq!(parse_memory_bytes(" 2 GB ").unwrap(), 2_000_000_000);
        assert_eq!(parse_memory_bytes("1.5GB").unwrap(), 1_500_000_000);
        assert_eq!(parse_memory_bytes("4096").unwrap(), 4096);
        assert!(parse_memory_bytes("lots").is_err());
        assert!(parse_memory_bytes("1PB").is_err());
        assert!(parse_memory_bytes("0MB").is_err());
    }

    #[test]
    fn open_projects_fit_the_total_budget() {
        let mb = 1_000_000;
        assert_eq!(open_projects_within(4_000 * mb, 400 * mb, 100), 10);
        assert_eq!(
            open_projects_within(100 * mb, 400 * mb, 100),
            1,
            "always one"
        );
        assert_eq!(open_projects_within(u64::MAX, 400 * mb, 100), 100, "capped");
        assert!(default_total_memory().is_some_and(|bytes| bytes > 0));
    }
}
