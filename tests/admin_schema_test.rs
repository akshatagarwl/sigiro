use std::collections::BTreeMap;

use sigiro::admin::{open_admin_db, read_all_status, write_instance_status};

fn statuses(conn: &mut sigiro::admin::AdminConnection) -> BTreeMap<String, String> {
    read_all_status(conn).unwrap().into_iter().collect()
}

#[test]
fn an_older_admin_database_is_reshaped_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
    {
        let old = rusqlite::Connection::open(path.join("admin.sqlite")).unwrap();
        old.execute_batch(
            "CREATE TABLE instance_status (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO instance_status VALUES ('version', '0.1.0');
             CREATE TABLE schema_declaration (table_name TEXT PRIMARY KEY, declaration TEXT NOT NULL);
             CREATE TABLE retired_table (x TEXT);
             INSERT INTO schema_declaration VALUES ('retired_table', 'CREATE TABLE retired_table (x TEXT)');",
        )
        .unwrap();
    }

    let mut conn = open_admin_db(&path).unwrap();
    write_instance_status(&mut conn, "mode", "local").unwrap();
    assert_eq!(
        statuses(&mut conn),
        BTreeMap::from([
            ("mode".into(), "local".into()),
            ("version".into(), "0.1.0".into())
        ])
    );
    drop(conn);

    let check = rusqlite::Connection::open(path.join("admin.sqlite")).unwrap();
    let retired: i64 = check
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'retired_table'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        retired, 0,
        "an undeclared table this database once declared is dropped"
    );

    let mut reopened = open_admin_db(&path).unwrap();
    assert_eq!(
        statuses(&mut reopened).len(),
        2,
        "reopening an up-to-date database keeps every row"
    );
}
