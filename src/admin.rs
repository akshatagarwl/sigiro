use crate::declared_schema::{DeclaredTable, SqliteSchema, reconcile};
use anyhow::{Context, Result};

/// The admin database: one SQLite file per data directory, in every mode.
pub type AdminConnection = rusqlite::Connection;

const INSTANCE_STATUS: DeclaredTable = DeclaredTable {
    name: "instance_status",
    create: "CREATE TABLE {table} (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        updated_at TEXT DEFAULT (datetime('now')))",
    indexes: &[],
};

fn reconcile_sqlite(conn: &mut rusqlite::Connection) -> Result<()> {
    let tables: Vec<DeclaredTable> = std::iter::once(INSTANCE_STATUS)
        .chain(crate::alerts::SQLITE_TABLES.iter().copied())
        .chain(crate::ingest_keys::SQLITE_TABLES.iter().copied())
        .collect();
    let transaction = conn
        .transaction()
        .context("failed to start admin schema reconcile")?;
    reconcile(&mut SqliteSchema(&transaction), &tables)?;
    transaction
        .commit()
        .context("failed to commit admin schema reconcile")
}

/// Write (upsert) a single key-value pair into instance_status.
pub fn write_instance_status(conn: &mut AdminConnection, key: &str, value: &str) -> Result<()> {
    write_instance_status_batch(conn, &[(key, value)])
}

/// Write (upsert) many key-value pairs into instance_status in ONE transaction.
///
/// Boot writes 13 status keys. As individual autocommit statements that is 13
/// fsyncs (measured 6.9ms median); wrapped in one transaction it is 0.5ms. The
/// larger win is the call graph: each `write_instance_status` expands to a
/// 4-node subtree, so the repeated leaf accounted for ~11% of `run_serve`'s
/// call tree and buried the boot sequence it sits in.
pub fn write_instance_status_batch(
    conn: &mut AdminConnection,
    entries: &[(&str, &str)],
) -> Result<()> {
    let tx = conn
        .transaction()
        .context("failed to start instance_status transaction")?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO instance_status (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            )
            .context("failed to prepare instance_status upsert")?;
        for (key, value) in entries {
            stmt.execute(rusqlite::params![key, value])
                .with_context(|| format!("failed to write instance_status key={key}"))?;
        }
    }
    tx.commit()
        .context("failed to commit instance_status transaction")
}

/// Run a blocking admin operation off the async runtime.
///
/// SQLite calls block on disk I/O (and fsync on commit), so every admin call
/// reached from async code goes through here instead of stalling a runtime
/// worker. Ownership moves in and back out because the closure must be
/// `'static`.
pub async fn with_admin_blocking<T, F>(
    mut conn: AdminConnection,
    f: F,
) -> Result<(AdminConnection, T)>
where
    F: FnOnce(&mut AdminConnection) -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let value = f(&mut conn)?;
        Ok((conn, value))
    })
    .await
    .context("admin database task panicked")?
}

/// Read all instance_status rows as a HashMap.
pub fn read_all_status(
    conn: &mut AdminConnection,
) -> Result<std::collections::HashMap<String, String>> {
    let mut stmt = conn
        .prepare("SELECT key, value FROM instance_status")
        .context("failed to prepare instance_status query")?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .context("failed to query instance_status")?;
    let mut map = std::collections::HashMap::new();
    for row in rows {
        let (key, value) = row.context("failed to read instance_status row")?;
        map.insert(key, value);
    }
    Ok(map)
}

/// Open or create the admin SQLite database in `dir`.
///
/// Self-hosted and hosted mode both keep admin state (instance status, alerts,
/// ingest keys) here, next to the project catalogs.
///
/// Takes the resolved data directory rather than calling `data_dir()` again:
/// the caller has already resolved and created it, and a second resolution is
/// both a redundant filesystem probe and a way for the two answers to disagree.
pub fn open_admin_db(dir: &camino::Utf8Path) -> Result<AdminConnection> {
    std::fs::create_dir_all(dir).context("failed to create data directory")?;
    let path = dir.join("admin.sqlite");
    let mut conn = rusqlite::Connection::open(&path)
        .with_context(|| format!("failed to open admin DB at {path}"))?;

    conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))
        .context("failed to enable WAL mode")?;

    reconcile_sqlite(&mut conn)?;
    Ok(conn)
}

pub fn test_connection() -> Result<AdminConnection> {
    let mut conn =
        rusqlite::Connection::open_in_memory().context("failed to open in-memory admin DB")?;
    reconcile_sqlite(&mut conn)?;
    Ok(conn)
}
