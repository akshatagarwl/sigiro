//! The OpenTelemetry semantic conventions as data sigiro can query.
//!
//! The data and both SQL definitions come from the
//! [`otel-semconv-registry`](https://github.com/akshatagarwl/duckdb-otel-semconv)
//! crate, the same code as the `otel_semconv` DuckDB extension. sigiro links
//! DuckDB itself and locks its filesystem, so it creates the definitions
//! instead of loading the extension.
//!
//! Stored telemetry is never renamed: it stays as the producer sent it. Each
//! project instance gets:
//!
//! - `otel_semconv`, a read-only table of every convention, with
//!   `renamed_to` and, when a rename is not a pure rename, a `caveat`
//!   (the extension's `otel_semconv()`);
//! - `otel_semconv_attr(attributes, key)`, the value of `key`, or of an older name for
//!   it when the rename kept the type and has no caveat.

use anyhow::{Context, Result};
use duckdb::{Connection, params};

use otel_semconv_registry as registry;
pub use otel_semconv_registry::{ATTR_MACRO as MACRO, REGISTRY};

/// The table agents query, in the instance's in-memory catalog.
pub const TABLE: &str = "otel_semconv";

/// Create `otel_semconv` and `otel_semconv_attr` in the connection's default
/// catalog, which must be the instance's in-memory one.
pub fn install(conn: &Connection) -> Result<()> {
    let registry = &*REGISTRY;
    let columns: Vec<String> = registry::COLUMNS
        .iter()
        .map(|column| {
            let not_null = matches!(*column, "kind" | "name" | "semconv_version");
            format!(
                "{column} VARCHAR{}",
                if not_null { " NOT NULL" } else { "" }
            )
        })
        .collect();
    conn.execute_batch(&format!(
        "CREATE OR REPLACE TABLE {TABLE} ({});",
        columns.join(", ")
    ))
    .context("failed to create otel_semconv")?;
    let mut appender = conn.appender(TABLE).context("otel_semconv appender")?;
    for e in &registry.entries {
        appender.append_row(params![
            e.kind,
            e.name,
            e.value_type,
            e.unit,
            e.instrument,
            e.stability,
            e.brief,
            e.deprecated,
            e.renamed_to,
            e.caveat,
            registry.version,
        ])?;
    }
    appender.flush().context("failed to fill otel_semconv")?;
    drop(appender);
    let [attributes, key] = registry::ATTR_PARAMS;
    conn.execute_batch(&format!(
        "CREATE OR REPLACE MACRO {MACRO}({attributes}, {key}) AS {}",
        registry.attr_macro_body()
    ))
    .context("failed to create otel_semconv_attr")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otel_attr_reads_the_current_name_then_a_safe_older_one() {
        let conn = crate::pool::open_duckdb().unwrap();
        crate::storage::load_extensions(&conn, crate::storage::LOCKDOWN_PRELOADED_EXTENSIONS)
            .unwrap();
        install(&conn).unwrap();
        let get = |json: &str, key: &str| -> Option<String> {
            conn.query_row(
                "SELECT otel_semconv_attr(?::JSON, ?)",
                params![json, key],
                |row| row.get(0),
            )
            .unwrap()
        };
        let key = "http.response.status_code";
        assert_eq!(
            get(r#"{"http.status_code": 500}"#, key).as_deref(),
            Some("500")
        );
        assert_eq!(
            get(
                r#"{"http.response.status_code": 200, "http.status_code": 500}"#,
                key
            )
            .as_deref(),
            Some("200")
        );
        assert_eq!(get("{}", key), None);
        assert_eq!(
            get(r#"{"db.statement": "select 1"}"#, "db.query.text"),
            None
        );
        assert_eq!(
            get(r#"{"custom.key": "x"}"#, "custom.key").as_deref(),
            Some("x")
        );
        let rows: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {TABLE}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows as usize, REGISTRY.entries.len());
    }
}
