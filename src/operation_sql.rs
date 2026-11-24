//! `sigiro_operation_name(span_name, span_kind, span_attributes)`: the
//! operation name from [`sigiro_core::operation`], callable from SQL.
//!
//! It runs the same Rust function ingest would, so a query grouping by it and
//! any value stored from it agree byte for byte.
//!
//! DuckDB's default NULL handling applies: a NULL argument gives a NULL result
//! without calling in here. Ingest always writes `span_attributes`, at least
//! `{}`, so stored spans never hit that.

use anyhow::{Context, Result};
use duckdb::Connection;
use duckdb::core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId};
use duckdb::ffi::duckdb_string_t;
use duckdb::types::DuckString;
use duckdb::vscalar::{ScalarFunctionSignature, VScalar};
use duckdb::vtab::arrow::WritableVector;
use serde_json::{Map, Value};

pub(crate) const FUNCTION_NAME: &str = "sigiro_operation_name";

struct OperationNameScalar;

impl VScalar for OperationNameScalar {
    type State = ();

    fn invoke(
        _: &Self::State,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let len = input.len();
        let names = input.flat_vector(0);
        let kinds = input.flat_vector(1);
        let attrs = input.flat_vector(2);
        // SAFETY: the signature fixes the column types to VARCHAR, INTEGER
        // and VARCHAR, and DuckDB hands over `len` rows of each.
        let (names, kinds, attrs) = unsafe {
            (
                names.as_slice_with_len::<duckdb_string_t>(len),
                kinds.as_slice_with_len::<i32>(len),
                attrs.as_slice_with_len::<duckdb_string_t>(len),
            )
        };
        let out = output.flat_vector();
        for row in 0..len {
            let name = DuckString::new(&mut { names[row] }).as_str().into_owned();
            let attrs = DuckString::new(&mut { attrs[row] }).as_str().into_owned();
            // A panic must not unwind across the DuckDB FFI boundary.
            let derived = std::panic::catch_unwind(|| derive(&name, kinds[row], &attrs))
                .map_err(|_| format!("{FUNCTION_NAME} panicked on span name {name:?}"))?;
            out.insert(row, derived.as_str());
        }
        Ok(())
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        vec![ScalarFunctionSignature::exact(
            vec![
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
                LogicalTypeHandle::from(LogicalTypeId::Integer),
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
            ],
            LogicalTypeHandle::from(LogicalTypeId::Varchar),
        )]
    }
}

/// Derive from the stored JSON form of `span_attributes`. Unparseable JSON
/// counts as no attributes, so the span name alone decides.
fn derive(span_name: &str, span_kind: i32, span_attributes: &str) -> String {
    let attrs: Map<String, Value> = serde_json::from_str(span_attributes).unwrap_or_default();
    sigiro_core::operation::operation_name(span_name, span_kind, |key| {
        attrs.get(key).and_then(Value::as_str)
    })
}

/// Register the function on a database. Registration is per database, so
/// every connection cloned from `conn` sees it.
pub(crate) fn register(conn: &Connection) -> Result<()> {
    conn.register_scalar_function::<OperationNameScalar>(FUNCTION_NAME)
        .with_context(|| format!("failed to register {FUNCTION_NAME}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// What ingest computes, straight from the core function.
    fn in_rust(name: &str, kind: i32, attrs: &str) -> String {
        derive(name, kind, attrs)
    }

    fn in_sql(conn: &Connection, name: &str, kind: i32, attrs: &str) -> String {
        conn.query_row(
            &format!("SELECT {FUNCTION_NAME}(?, ?, ?)"),
            duckdb::params![name, kind, attrs],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn every_connection_from_a_database_sees_the_function() {
        let conn = crate::pool::open_duckdb().unwrap();
        let clone = conn.try_clone().unwrap();
        let attrs = r#"{"http.request.method":"GET","http.route":"/users/{id}"}"#;
        assert_eq!(in_sql(&clone, "GET /users/7", 2, attrs), "GET /users/{id}");
    }

    #[test]
    fn a_vector_of_rows_matches_row_by_row() {
        // More rows than one DuckDB vector (2048), so chunking is exercised.
        let conn = crate::pool::open_duckdb().unwrap();
        let sql = format!(
            "SELECT count(*) FILTER (WHERE {FUNCTION_NAME}('GET /items/' || i, 1, '{{}}') <> 'GET /items/{{num}}')
             FROM range(5000) t(i)"
        );
        let wrong: i64 = conn.query_row(&sql, [], |row| row.get(0)).unwrap();
        assert_eq!(wrong, 0);
    }

    #[test]
    fn bad_json_and_null_arguments() {
        let conn = crate::pool::open_duckdb().unwrap();
        assert_eq!(
            in_sql(&conn, "GET /users/7", 2, "not json"),
            "GET /users/{num}"
        );
        let null: Option<String> = conn
            .query_row(
                &format!("SELECT {FUNCTION_NAME}('x', 1, NULL)"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(null, None);
    }

    fn attrs() -> impl Strategy<Value = String> {
        let key = prop_oneof![
            Just("http.route"),
            Just("http.request.method"),
            Just("url.template"),
            Just("db.query.summary"),
            Just("rpc.method"),
            Just("rpc.service"),
            Just("messaging.operation.name"),
            Just("messaging.destination.template"),
        ];
        prop::collection::btree_map(key, "[ -~]{0,30}", 0..5)
            .prop_map(|m| serde_json::to_string(&m).unwrap())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(500))]
        /// SQL and Rust give byte-identical names, so a rebuild from raw rows
        /// matches whatever ingest stored.
        #[test]
        fn sql_matches_rust(name in "\\PC{1,60}", kind in 0..6i32, attrs in attrs()) {
            let conn = crate::pool::open_duckdb().unwrap();
            prop_assert_eq!(in_sql(&conn, &name, kind, &attrs), in_rust(&name, kind, &attrs));
        }
    }
}
