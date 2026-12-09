//! What `/v1/query` may run, in `sigiro serve` and in the Workers alike.
//!
//! Both run DuckDB with the [gatekeeper](https://github.com/nozzle/duckdb-gatekeeper)
//! extension compiled in, and both configure it with [`install_sql`]: queries
//! may read only the [`ALLOWED_TABLES`] in one catalog and call only
//! gatekeeper's reviewed default functions; the configuration is then locked.
//! Each connection that runs a query is enforced with [`ENFORCE_SQL`].

/// The raw telemetry tables sigiro creates (src/schema.rs): all a query may
/// read.
pub const ALLOWED_TABLES: &[&str] = &[
    "sigiro_spans",
    "sigiro_logs",
    "sigiro_metrics_gauge",
    "sigiro_metrics_sum",
    "sigiro_metrics_histogram",
    "sigiro_metrics_exp_histogram",
    "sigiro_profiles",
    "sigiro_span_values",
];

/// The gatekeeper release both builds compile in. A bump can change which
/// functions are allowed, so each build checks the loaded version against it.
pub const GATEKEEPER_VERSION: &str = "v0.4.5";

/// Makes the connection it runs on refuse every statement the policy denies,
/// for good. Run it on a fresh connection, outside a transaction.
pub const ENFORCE_SQL: &str = "CALL gatekeeper_enforce();";

/// Configure the policy on a DuckDB instance and lock its configuration.
///
/// `catalog` is where the [`ALLOWED_TABLES`] are, in its schema `main`;
/// gatekeeper matches a table by its resolved identity, whatever name the
/// query used. `settable` lists the settings the host still changes after the
/// lock (an enforced connection can't run `SET` at all).
///
/// Every connection's time zone is [`crate::TIME_ZONE`], whatever the host's:
/// stored points in time are `TIMESTAMPTZ`, so filters on them are right in
/// any zone, but `date_trunc`, `time_bucket` and text output use the session
/// zone, and must not differ between hosts.
///
/// `reference` adds what the host defines beside the telemetry, such as the
/// native server's semantic conventions table and `otel_attr` macro, and the
/// functions of extensions it links.
pub fn install_sql(catalog: &str, settable: &[&str], reference: &Reference) -> String {
    let tables: Vec<String> = ALLOWED_TABLES
        .iter()
        .map(|table| (catalog, *table))
        .chain(reference.tables.iter().copied())
        .map(|(catalog, table)| {
            format!("{{catalog: '{catalog}', schema_path: ['main'], 'table': '{table}'}}")
        })
        .collect();
    let macros = reference
        .macros
        .iter()
        .map(|(catalog, name)| (*catalog, *name, "macro"));
    let functions = reference
        .functions
        .iter()
        .map(|(name, kind)| ("system", *name, *kind));
    let grants: Vec<String> = macros
        .chain(functions)
        .map(|(catalog, name, kind)| {
            format!(
                "{{catalog: '{catalog}', schema_path: ['main'], name: '{name}', type: '{kind}'}}"
            )
        })
        .collect();
    let settable: Vec<String> = settable.iter().map(|name| format!("'{name}'")).collect();
    format!(
        "SET autoload_known_extensions = false;
         SET autoinstall_known_extensions = false;
         SET GLOBAL TimeZone = '{}';
         CALL gatekeeper_configure(allowed_tables := [{}], allowed_functions := [{}]::STRUCT(catalog VARCHAR, schema_path VARCHAR[], name VARCHAR, type VARCHAR)[]);
         SET allowed_configs = [{}];
         SET lock_configuration = true;",
        crate::TIME_ZONE,
        tables.join(", "),
        grants.join(", "),
        settable.join(", ")
    )
}

/// Tables and macros the host defines beside the telemetry, as
/// `(catalog, name)` in schema `main`. Readable or callable as they are; what a
/// macro body reads is the macro's own.
#[derive(Debug, Default)]
pub struct Reference<'a> {
    pub tables: &'a [(&'a str, &'a str)],
    pub macros: &'a [(&'a str, &'a str)],
    /// Functions of extensions the host links, beyond gatekeeper's reviewed
    /// defaults, as `(name, type)` (`scalar`, `aggregate` or `table`).
    pub functions: &'a [(&'a str, &'a str)],
}

/// The decision for one statement, from `gatekeeper_validate`, bound as the
/// one parameter so the text is never parsed as a statement of its own: one
/// row of `allowed`, `code`, `error_message` and `detail`, the violated rules
/// joined into one line. Run it on an unenforced connection that resolves names like
/// the connection that will run the query.
pub const VALIDATE_SQL: &str = "SELECT allowed, code, error_message, \
     array_to_string(list_transform(violations, lambda v: \
         v.rule || ': ' || v.message || \
         CASE WHEN v.\"table\" <> '' \
              THEN ' (' || array_to_string(list_append(v.schema_path, v.\"table\"), '.') || ')' \
              ELSE '' END), '; ') AS detail \
     FROM gatekeeper_validate(?)";
