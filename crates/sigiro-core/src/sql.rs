//! SQL string helpers. What `/v1/query` may run is decided by
//! `sigiro_segments::query_policy`, shared with the Workers.

/// Escape a string for safe use inside a SQL single-quoted string literal.
pub fn escape_sql_string(s: &str) -> String {
    s.replace('\'', "''")
}
