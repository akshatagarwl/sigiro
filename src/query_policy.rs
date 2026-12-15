//! What `/v1/query` may run, decided by DuckDB itself.
//!
//! The policy is the [gatekeeper](https://github.com/nozzle/duckdb-gatekeeper)
//! DuckDB extension, compiled into the binary (duckdb-static), configured by
//! [`sigiro_segments::query_policy`], which the Workers share. It parses and
//! binds a statement, then checks what it resolved to: one read-only statement
//! (`SELECT`, `WITH`, `DESCRIBE`, `SUMMARIZE`, `PIVOT`), only the `sigiro_*`
//! tables, and only functions on gatekeeper's reviewed list of about 920
//! side-effect-free defaults, plus textplot's text charts. Readers of files, settings, secrets, the
//! environment, the catalog or remote databases are not on it, and SQL that
//! runs other SQL (`query`, `quack_query`) can never be granted.
//!
//! A project's DuckDB instance is set up once, by [`install`]: the policy is
//! configured and the configuration locked. Every reader connection is then
//! enforced ([`enforce`]): DuckDB refuses anything the policy denies, with a
//! `Permission Error`. Each query is also checked first, by [`check`] on a
//! separate, unenforced connection, because DuckDB evaluates `PRAGMA`
//! arguments while parsing, before an enforced connection can refuse the
//! statement (gatekeeper's documented residual). [`check`] passes the text as
//! a bound parameter, so it is never parsed as a statement.
//!
//! The policy is not a resource limit: a recursive CTE can run until the query
//! timeout (`SIGIRO_QUERY_TIMEOUT_SECS`) interrupts it. It filters no rows or
//! columns either; a project's tables are the project's own.
//!
//! The quack edge (`crate::quack`) runs each remote session on a connection
//! quack creates itself, which [`enforce`] never reaches, so its authorization
//! function calls [`check`] on every query instead: one policy for both.

use anyhow::{Context, Result};
use duckdb::Connection;
use sigiro_segments::query_policy;

/// Settings sigiro still changes after the configuration is locked: the writer
/// lowers `threads` around a checkpoint, and the quack edge installs its
/// authorization function. Enforced connections cannot run `SET` at all.
const SETTINGS_CHANGED_AFTER_LOCK: &[&str] =
    &["threads", "quack_authorization_function", "search_path"];

/// The semantic conventions table and `otel_semconv_attr` macro, in the instance's
/// in-memory catalog (`crate::otel_semconv`).
const REFERENCE: query_policy::Reference = query_policy::Reference {
    tables: &[("memory", crate::otel_semconv::TABLE)],
    macros: &[("memory", crate::otel_semconv::MACRO)],
    functions: TEXTPLOT_FUNCTIONS,
};

/// The text charts of the textplot extension (compiled in by duckdb-static,
/// with its QR code function and telemetry removed): bars, density plots and
/// sparklines drawn as text, so an answer over `/v1/query` or MCP can carry a
/// chart. They compute on their arguments only.
const TEXTPLOT_FUNCTIONS: &[(&str, &str)] = &[
    ("tp_bar", "scalar"),
    ("tp_density", "scalar"),
    ("tp_sparkline", "scalar"),
    ("tp_sparkline_agg", "aggregate"),
];

/// Name resolution for every connection: telemetry in `lake`, then the
/// reference table and `otel_semconv_attr` in `memory`.
pub(crate) const SEARCH_PATH_SQL: &str = "USE lake; SET search_path = 'lake,memory';";

/// A statement the policy refused, or one DuckDB could not parse or bind.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct QueryRejected {
    /// gatekeeper's decision: `forbidden`, `unsupported`, `parser`, `binding`
    /// or `invalid_input`.
    pub code: String,
    /// The violated rules, or DuckDB's own error for `parser` and `binding`.
    pub detail: String,
}

/// Configure the query policy on a project's DuckDB instance and lock the
/// configuration. Runs once, after DuckLake is attached and the filesystem
/// locked down, before any reader connection is handed out. The tables are
/// matched by their resolved identity in the DuckLake catalog, whichever name
/// the query used (`sigiro_spans`, `lake.sigiro_spans`, `main.sigiro_spans`).
pub(crate) fn install(conn: &Connection) -> Result<()> {
    crate::storage::load_extensions(conn, crate::storage::LOCKDOWN_PRELOADED_EXTENSIONS)?;
    conn.execute_batch(&query_policy::install_sql(
        "lake",
        SETTINGS_CHANGED_AFTER_LOCK,
        &REFERENCE,
    ))
    .context("failed to install the /v1/query policy")
}

/// Make `conn` refuse every statement the policy denies, for good. `conn` must
/// be a fresh connection outside a transaction.
pub(crate) fn enforce(conn: &Connection) -> Result<()> {
    conn.execute_batch(query_policy::ENFORCE_SQL)
        .context("failed to enforce the /v1/query policy on a reader connection")
}

/// Check `sql` against the policy without running it. `validator` is a
/// connection of the same instance, with the same default catalog as the
/// connection that will run it, that is not enforced (an enforced connection
/// may not call `gatekeeper_validate`).
pub(crate) fn check(validator: &Connection, sql: &str) -> Result<(), QueryRejected> {
    let decision = validator.query_row(query_policy::VALIDATE_SQL, [sql], |row| {
        Ok((
            row.get::<_, bool>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    });
    match decision {
        Ok((true, code, _, _)) if code == "ok" => Ok(()),
        Ok((_, code, error, violations)) => {
            let detail = [violations, error]
                .into_iter()
                .flatten()
                .find(|text| !text.is_empty())
                .unwrap_or_else(|| "denied".to_string());
            Err(QueryRejected { code, detail })
        }

        Err(error) => Err(QueryRejected {
            code: "invalid_input".to_string(),
            detail: error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use crate::pool::{ProjectPool, ReaderPool};
    use crate::storage::StorageMode;

    /// A local project opened as `sigiro serve` opens it, holding two logs and
    /// a table and a sequence outside the policy, in the query instance's own
    /// in-memory catalog.
    fn project() -> (tempfile::TempDir, ProjectPool, ReaderPool) {
        let dir = tempfile::tempdir().unwrap();
        let data = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let pool = ProjectPool::new(data, 4, StorageMode::local());
        let writer = pool.create_project_writer("p").unwrap();
        writer
            .execute_batch(
                "INSERT INTO lake.sigiro_logs (timestamp, observed_timestamp, service_name, \
                     severity_number, severity_text, body, log_attributes) VALUES \
                 (TIMESTAMP '2026-11-26 00:00:00', TIMESTAMP '2026-11-26 00:00:00', 'api', 9, 'INFO', 'ok', '{\"k\": \"a\"}'), \
                 (TIMESTAMP '2026-11-26 00:00:01', TIMESTAMP '2026-11-26 00:00:01', 'api', 17, 'ERROR', 'not json', '{\"k\": \"b\"}');",
            )
            .unwrap();
        pool.return_writer("p", writer);
        let readers = pool.create_project("p").unwrap();
        pool.clone_connection("p")
            .unwrap()
            .execute_batch(
                "CREATE TABLE memory.main.secrets AS SELECT 'hunter2' AS token; \
                 CREATE SEQUENCE memory.main.s;",
            )
            .unwrap();
        (dir, pool, readers)
    }

    /// Check `sql`, then run it on a reader; the first column of each row.
    fn query(readers: &ReaderPool, sql: &str) -> Result<Vec<String>, String> {
        readers.check(sql).map_err(|e| e.to_string())?;
        let reader = readers.get().map_err(|e| e.to_string())?;
        let mut stmt = reader.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, duckdb::types::Value>(0))
            .map_err(|e| e.to_string())?;
        rows.map(|value| value.map(|v| format!("{v:?}")).map_err(|e| e.to_string()))
            .collect()
    }

    #[test]
    fn issue_227_queries_run() {
        let (_dir, _pool, readers) = project();
        let qualified = [
            "SELECT quantile_cont(severity_number, 0.9) FROM lake.sigiro_logs",
            "SELECT list_filter([1, 2, 3], lambda x: x > 1) FROM main.sigiro_logs",
        ];
        for sql in allowed().iter().map(String::as_str).chain(qualified) {
            assert!(
                query(&readers, sql).is_ok_and(|rows| !rows.is_empty()),
                "{sql}: {:?}",
                query(&readers, sql)
            );
        }

        assert_eq!(
            query(
                &readers,
                "SELECT row_number() OVER (ORDER BY timestamp) FROM sigiro_logs ORDER BY 1"
            )
            .unwrap(),
            ["BigInt(1)", "BigInt(2)"]
        );
        assert_eq!(
            query(&readers, "SELECT lag(body, 1, 'none') OVER (ORDER BY timestamp) FROM sigiro_logs ORDER BY timestamp").unwrap(),
            ["Text(\"none\")", "Text(\"ok\")"]
        );

        assert_eq!(
            query(&readers, "SELECT count(*) FROM sigiro_logs WHERE timestamp >= TIMESTAMP '2026-11-26 00:00:00'").unwrap(),
            ["BigInt(2)"]
        );
    }

    /// The semantic conventions table and `otel_semconv_attr` are readable by name,
    /// the table cannot be changed, and the instance's other in-memory tables
    /// stay refused now that `memory` is on the search path.
    #[test]
    fn semantic_conventions_are_readable_and_nothing_else_in_memory_is() {
        let (_dir, _pool, readers) = project();
        assert_eq!(
            query(
                &readers,
                "SELECT renamed_to FROM otel_semconv WHERE kind = 'attribute' AND name = 'http.status_code'"
            )
            .unwrap(),
            ["Text(\"http.response.status_code\")"]
        );
        assert_eq!(
            query(
                &readers,
                "SELECT otel_semconv_attr('{\"http.status_code\": 404}'::JSON, 'http.response.status_code')"
            )
            .unwrap(),
            ["Text(\"404\")"]
        );
        assert_eq!(
            query(
                &readers,
                "SELECT otel_semconv_attr(log_attributes, 'k') FROM sigiro_logs ORDER BY timestamp"
            )
            .unwrap(),
            ["Text(\"a\")", "Text(\"b\")"]
        );
        for sql in [
            "DELETE FROM otel_semconv",
            "SELECT token FROM secrets",
            "SELECT token FROM memory.secrets",
        ] {
            assert!(readers.check(sql).is_err(), "{sql} was allowed");
        }
    }

    /// textplot's charts run, so an answer can carry one.
    #[test]
    fn text_charts_run() {
        let (_dir, _pool, readers) = project();
        assert_eq!(
            query(
                &readers,
                "SELECT tp_bar(5, min := 0, max := 10, width := 4)"
            )
            .unwrap(),
            ["Text(\"🟥🟥⬜⬜\")"]
        );
        for sql in [
            "SELECT tp_sparkline([1, 2, 3])",
            "SELECT tp_density([1.0, 2.0, 2.5, 3.0])",
            "SELECT tp_sparkline_agg(severity_number ORDER BY timestamp) FROM sigiro_logs",
        ] {
            assert!(
                query(&readers, sql).is_ok_and(|rows| rows.len() == 1),
                "{sql}: {:?}",
                query(&readers, sql)
            );
        }
    }

    #[test]
    fn everything_outside_the_telemetry_tables_is_refused() {
        let (_dir, _pool, readers) = project();
        for sql in refused() {
            assert!(readers.check(&sql).is_err(), "{sql} was allowed");
        }
    }

    /// What `/v1/query` refuses, also refused over quack and by the Workers
    /// (tests/cloud/query-policy.test.ts reads the same file). The first: a
    /// CTE named like an allowed table must not unlock another table.
    fn refused() -> Vec<String> {
        serde_json::from_str(include_str!(
            "../crates/segments/tests/refused-queries.json"
        ))
        .unwrap()
    }

    /// What `/v1/query` runs, also run by the Workers (the same test reads
    /// it): #227's CTEs, DESCRIBE and SUMMARIZE, and window functions.
    fn allowed() -> Vec<String> {
        serde_json::from_str(include_str!(
            "../crates/segments/tests/allowed-queries.json"
        ))
        .unwrap()
    }

    #[test]
    fn a_pragma_is_refused_before_duckdb_evaluates_its_arguments() {
        let (_dir, pool, readers) = project();
        assert!(
            readers
                .check("PRAGMA version_x(nextval('memory.main.s'))")
                .is_err()
        );
        let next: i64 = pool
            .clone_connection("p")
            .unwrap()
            .query_row("SELECT nextval('memory.main.s')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(next, 1, "the refused PRAGMA advanced the sequence");
    }

    #[test]
    fn a_reader_refuses_a_denied_query_by_itself() {
        let (_dir, _pool, readers) = project();
        let reader = readers.get().unwrap();
        let error = reader
            .query_row("SELECT token FROM memory.main.secrets", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap_err()
            .to_string();
        assert!(error.contains("Permission Error"), "{error}");
    }

    /// The federated `sigiro query` path: an edge serves its locked instance
    /// over quack, and its authorization gate refuses what `/v1/query` refuses.
    #[test]
    fn a_locked_project_still_serves_quack() {
        let (_dir, pool, _readers) = project();
        let edge = pool.clone_connection("p").unwrap();
        edge.execute_batch("LOAD httpfs;").unwrap();

        crate::quack::load_and_pin(&edge).unwrap();
        crate::quack::install_authorization_gate(&edge).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let uri = crate::quack::QuackUri::new([127, 0, 0, 1].into(), port);
        let token = crate::quack::QuackToken::try_new("test-token".to_string()).unwrap();
        crate::quack::start_server(&edge, &uri, Some(&token)).unwrap();

        let client = crate::pool::open_duckdb().unwrap();
        client.execute_batch("LOAD httpfs; LOAD quack;").unwrap();
        let remote = |sql: &str| {
            let sql = sql.replace('\'', "''");
            client.query_row(
                &format!("SELECT * FROM quack_query('quack://127.0.0.1:{port}', '{sql}', token := 'test-token')"),
                [],
                |r| r.get::<_, duckdb::types::Value>(0),
            )
        };
        let served = remote("WITH l AS (SELECT * FROM lake.sigiro_logs) SELECT count(*) FROM l");
        let refused: Vec<_> = refused()
            .into_iter()
            .map(|sql| {
                let outcome = remote(&sql);
                (sql, outcome)
            })
            .collect();
        crate::quack::stop_server(&edge, &uri).unwrap();
        assert_eq!(served.unwrap(), duckdb::types::Value::BigInt(2));
        for (sql, outcome) in refused {
            let error = outcome.expect_err(&sql).to_string();
            assert!(error.contains("uthoriz"), "{sql}: {error}");
        }
    }

    /// #242: on a host outside UTC, every connection still runs in UTC, so a
    /// naive literal, `now()` and `date_trunc` mean the same as in the Workers.
    #[test]
    fn every_connection_runs_in_utc_whatever_the_host_zone() {
        let conn = crate::pool::open_duckdb().unwrap();
        crate::storage::load_extensions(&conn, crate::storage::LOCKDOWN_PRELOADED_EXTENSIONS)
            .unwrap();
        conn.execute_batch("LOAD gatekeeper; SET GLOBAL TimeZone = 'Asia/Kolkata';")
            .unwrap();
        conn.execute_batch(&sigiro_segments::query_policy::install_sql(
            "memory",
            &[],
            &Default::default(),
        ))
        .unwrap();
        let reader = conn.try_clone().unwrap();
        let now_us = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000;
        let row: (String, String, bool, bool) = reader
            .query_row(
                &format!(
                    "SELECT current_setting('TimeZone'), \
                     date_trunc('hour', make_timestamptz(1796010057317000))::VARCHAR, \
                     TIMESTAMP '2026-11-30 03:00:00' = make_timestamptz(1796007600000000), \
                     make_timestamptz({}) > now() - INTERVAL 2 HOUR",
                    now_us - 60_000_000
                ),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            ("UTC".into(), "2026-11-30 03:00:00+00".into(), true, true)
        );
    }
}
