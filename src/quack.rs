//! Edge query-serving surface: serves this node's DuckLake data read-only
//! over the DuckDB `quack` client-server protocol, in-process, on a
//! connection cloned from the same in-memory DuckDB instance ingest writes
//! to (a DuckDB-file catalog is one-writer-XOR-many-readers, so a separate
//! process cannot share the lock — see `pool::ProjectPool::clone_connection`).
//!
//! Two independent guards, both required:
//! - [`load_and_pin`]: refuses to serve an unpinned/unexpected quack build.
//! - [`install_authorization_gate`]: the actual security boundary — a Rust
//!   scalar UDF that asks gatekeeper ([`crate::query_policy::check`]) about
//!   every query, the same policy `/v1/query` enforces, fail-closed. Quack
//!   runs each remote session on a connection it creates itself, which
//!   `gatekeeper_enforce` never reaches, so the check is the boundary here.
use anyhow::{Context, Result};
use duckdb::Connection;
use duckdb::core::{DataChunkHandle, LogicalTypeHandle, LogicalTypeId};
use duckdb::ffi::duckdb_string_t;
use duckdb::types::DuckString;
use duckdb::vscalar::{ScalarFunctionSignature, VScalar};
use duckdb::vtab::arrow::WritableVector;
use parking_lot::Mutex;
use std::sync::Arc;

/// Pinned quack extension build. Asserted on every load (see
/// [`load_and_pin`]) so a silent quack upgrade can never change
/// authorization semantics underneath this gate without a deliberate,
/// re-verified bump here.
///
/// It is the commit DuckDB v2.0.1 pins for quack, compiled into the binary
/// (duckdb-static fails its build if the two disagree). Bump it only together
/// with DuckDB, after re-verifying the authorization gate against the new build.
pub(crate) const EXPECTED_QUACK_VERSION: &str = "3bc63c01f8";

/// Scalar UDF name installed as the quack authorization gate. Re-registered
/// from this Rust source on every server boot (see
/// [`install_authorization_gate`]) — never trusted from whatever a previous
/// run may have left in the catalog.
const AUTH_FUNCTION_NAME: &str = "sigiro_quack_authorize";

/// Optional credential shared by quack servers and federated clients.
///
/// Quack rejects tokens shorter than four bytes. Keeping that rule in a
/// non-displayable type prevents either side from carrying an unusable token
/// and avoids accidentally formatting the credential outside the SQL boundary.
#[nutype::nutype(
    validate(predicate = |token: &str| token.len() >= 4),
    derive(Clone, AsRef)
)]
pub(crate) struct QuackToken(String);

/// Load the statically linked `quack` DuckDB extension on `conn`, then
/// assert the linked build matches [`EXPECTED_QUACK_VERSION`]. Fails loud on
/// a mismatch — refuses to serve rather than trust an unpinned extension.
///
/// Works on a connection whose filesystem is already locked down (#232).
pub(crate) fn load_and_pin(conn: &Connection) -> Result<()> {
    conn.execute_batch("LOAD quack;")
        .context("failed to load the quack extension")?;

    let installed_version = linked_version()?;

    anyhow::ensure!(
        installed_version == EXPECTED_QUACK_VERSION,
        "quack extension version mismatch: installed {installed_version:?}, pinned {EXPECTED_QUACK_VERSION:?} \
         — refusing to serve the quack query surface with an unpinned/unexpected build. \
         Only bump EXPECTED_QUACK_VERSION after re-verifying the authorization gate against the new build."
    );
    tracing::info!(version = %installed_version, "quack extension loaded and version-pinned");
    Ok(())
}

/// The quack build compiled into this binary, read once per process.
///
/// `duckdb_extensions()` scans the extension directory, which fails once
/// `enable_external_access` is off, and that lockdown is instance-global. So
/// the version is read on a fresh in-memory instance that is never locked.
/// quack is statically linked, so every instance in the process runs this
/// same build.
fn linked_version() -> Result<String> {
    static VERSION: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            let read = || -> Result<String> {
                let scratch = crate::pool::open_duckdb()?;
                scratch.execute_batch("LOAD quack;")?;
                Ok(scratch.query_row(
                    "SELECT extension_version FROM duckdb_extensions() \
                     WHERE extension_name = 'quack' AND loaded",
                    [],
                    |row| row.get(0),
                )?)
            };
            read().map_err(|e| format!("{e:#}"))
        })
        .clone()
        .map_err(anyhow::Error::msg)
        .context("failed to read the linked quack extension's version")
}

/// Fail-closed Rust scalar UDF backing `quack_authorization_function`.
///
/// Signature: `sigiro_quack_authorize(connection_id VARCHAR, query VARCHAR) ->
/// BOOLEAN` — matches quack's authorization-callback contract exactly.
/// `connection_id` is ignored: sigiro's guard is per-query, not
/// per-connection. Returns `true` iff [`crate::query_policy::check`] accepts
/// `query` on [`QuackValidator`]'s connection: the `/v1/query` policy.
///
/// Fails closed on every edge:
/// - a NULL `query` is denied. DuckDB's default null handling returns NULL for
///   the row without calling `invoke` (this crate's `VScalar` cannot opt out),
///   and quack authorizes only the literal `TRUE`; the `row_is_null` branch
///   below is defense in depth;
/// - `DuckString::as_str` lossily replaces invalid UTF-8; the mangled text
///   fails to parse, and gatekeeper refuses what it cannot parse;
/// - the check is wrapped in `catch_unwind` — a panic must never unwind across
///   the DuckDB FFI boundary (undefined behavior), so one is a denial.
struct QuackAuthorizeScalar;

/// The connection the gate checks queries on: a fresh, unenforced clone of the
/// served instance (an enforced connection may not call `gatekeeper_validate`).
/// It has no `USE lake`, like the connections quack creates for each session,
/// so a name resolves in the check exactly as it does when the query runs.
#[derive(Clone)]
struct QuackValidator(Arc<Mutex<Connection>>);

impl VScalar for QuackAuthorizeScalar {
    type State = QuackValidator;

    fn invoke(
        validator: &Self::State,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let len = input.len();
        // Param 0 is `connection_id` (ignored); param 1 is `query`.
        let query_col = input.flat_vector(1);
        let query_ptrs = unsafe { query_col.as_slice_with_len::<duckdb_string_t>(len) };

        let mut output_vec = output.flat_vector();
        let out_slice = unsafe { output_vec.as_mut_slice::<bool>() };
        for (i, ptr) in query_ptrs.iter().enumerate().take(len) {
            out_slice[i] = if query_col.row_is_null(i as u64) {
                false
            } else {
                let query = DuckString::new(&mut { *ptr }).as_str().to_string();
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::query_policy::check(&validator.0.lock(), &query).is_ok()
                }))
                .unwrap_or(false)
            };
        }
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        vec![ScalarFunctionSignature::exact(
            vec![
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
            ],
            LogicalTypeHandle::from(LogicalTypeId::Boolean),
        )]
    }
}

/// Boot-time self-test: invoke the just-registered gate by its SQL name (not
/// over the quack wire — quack isn't serving yet) with known-good and
/// known-bad queries, and refuse to serve if any misbehaves. This catches a
/// registration mistake (wrong resolvable name, wrong signature) before quack
/// binds a port, rather than as a silent "Authorization failed" on every
/// request.
///
/// `connection_id` is a non-NULL placeholder: with DuckDB's default null
/// handling a NULL argument makes the whole row NULL without calling the UDF.
fn self_test_authorization_gate(conn: &Connection) -> Result<()> {
    for (query, expected) in [
        ("SELECT 1 FROM lake.sigiro_spans LIMIT 1", true),
        ("DROP TABLE lake.sigiro_spans", false),
        ("SELECT getenv('AWS_SECRET_ACCESS_KEY')", false),
        ("SELECT current_setting('extension_directory')", false),
    ] {
        let allowed: bool = conn
            .query_row(
                &format!("SELECT {AUTH_FUNCTION_NAME}('self-test', ?)"),
                [query],
                |row| row.get(0),
            )
            .with_context(|| {
                format!("authorization gate self-test: failed to invoke the gate on {query:?}")
            })?;
        anyhow::ensure!(
            allowed == expected,
            "authorization gate self-test FAILED: {query:?} was {} — refusing to serve the \
             quack query surface",
            if allowed { "ALLOWED" } else { "DENIED" }
        );
    }
    Ok(())
}

/// Install the read-only authorization gate and point quack at it.
///
/// (Re)registered on every server boot from this Rust source — never trusted
/// from anything a previous run may have left behind, so a stale/tampered
/// definition can never survive a restart.
pub(crate) fn install_authorization_gate(conn: &Connection) -> Result<()> {
    let validator = conn
        .try_clone()
        .context("failed to clone the quack authorization gate's validator connection")?;
    conn.register_scalar_function_with_state::<QuackAuthorizeScalar>(
        AUTH_FUNCTION_NAME,
        &QuackValidator(Arc::new(Mutex::new(validator))),
    )
    .context("failed to register the quack authorization scalar UDF")?;

    self_test_authorization_gate(conn)
        .context("quack authorization gate self-test failed immediately after registration")?;

    // Quack's authorization callback runs in a fresh, transient server-side
    // connection per call (per quack's own docs) — NOT the connection this
    // gate is installed from. A Rust-registered scalar UDF resolves there by
    // its UNQUALIFIED name; `memory.main.<name>` does NOT resolve for a UDF
    // (only for a macro), so qualifying it would break every check.
    conn.execute_batch(&format!(
        "SET GLOBAL quack_authorization_function = '{AUTH_FUNCTION_NAME}';"
    ))
    .context("failed to install quack_authorization_function")?;

    tracing::info!(
        function = AUTH_FUNCTION_NAME,
        "quack authorization gate installed — gatekeeper checks every query, fail-closed, \
         self-tested"
    );
    Ok(())
}

/// The `quack://host:port` address a server is served on and stopped by.
///
/// A newtype rather than a `(&str, u16)` pair because `quack_stop` is addressed
/// by this exact string: stopping the server means handing quack back the same
/// URI that started it, and the two used to be derived independently — one
/// `format!` in `start_server`, an identical one in `stop_server`. Nothing tied
/// them together, so a change to either spelling would have compiled fine and
/// silently stopped nothing. The failure that follows is not a warning: the
/// module docs on `stop_server` record that dropping a live quack-served
/// connection without stopping it first aborts the process. Deriving the string
/// once and passing it to both makes that coupling the type system's problem.
pub(crate) struct QuackUri(String);

impl QuackUri {
    pub(crate) fn new(bind_addr: std::net::IpAddr, port: u16) -> Self {
        Self(format!(
            "quack://{}",
            std::net::SocketAddr::new(bind_addr, port)
        ))
    }
}

/// Result of starting the quack server: what it reports listening on.
pub(crate) struct QuackListen {
    pub(crate) listen_uri: String,
}

/// Start the quack server on `conn`, bound to `uri`. `conn` must stay alive for
/// as long as the server should keep listening — quack's server lifetime is
/// tied to the DuckDB session/connection, not to this one SQL call
/// (`quack_serve` streams back its listen info immediately; the listener itself
/// is owned by the extension state on `conn`).
///
/// `disable_ssl` is always passed: quack has no working TLS of its own (see
/// module docs) — a network perimeter (e.g. Tailscale) is the operator's
/// responsibility. `allow_other_hostname` is always passed too: the operator
/// already made an explicit, non-default choice by setting
/// `SIGIRO_QUACK_BIND` to anything other than loopback (never `0.0.0.0`,
/// enforced by the caller), so there is no additional guard this flag would
/// add beyond what the bind-address check already provides.
pub(crate) fn start_server(
    conn: &Connection,
    uri: &QuackUri,
    token: Option<&QuackToken>,
) -> Result<QuackListen> {
    let mut sql = format!(
        "SELECT listen_uri FROM quack_serve('{}'",
        sigiro_core::sql::escape_sql_string(&uri.0)
    );
    if let Some(t) = token {
        sql.push_str(&format!(
            ", token := '{}'",
            sigiro_core::sql::escape_sql_string(t.as_ref())
        ));
    }
    sql.push_str(", allow_other_hostname := true, disable_ssl := true);");

    let listen_uri = conn
        .query_row(&sql, [], |row| row.get::<_, String>(0))
        .context("failed to start quack_serve")?;

    Ok(QuackListen { listen_uri })
}

/// Stop the quack server [`start_server`] started on the same [`QuackUri`].
/// Called before dropping `conn` on shutdown — dropping a live quack-served
/// connection without stopping the server first aborts the process (observed
/// directly: `libc++abi: terminating`).
pub(crate) fn stop_server(conn: &Connection, uri: &QuackUri) -> Result<()> {
    conn.execute_batch(&format!(
        "CALL quack_stop('{}');",
        sigiro_core::sql::escape_sql_string(&uri.0)
    ))
    .context("failed to stop the quack server cleanly")?;
    Ok(())
}
