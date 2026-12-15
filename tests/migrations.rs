use athenaeum::db;

fn columns(con: &rusqlite::Connection) -> Vec<String> {
    con.prepare("SELECT name FROM pragma_table_info('books')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn version(con: &rusqlite::Connection) -> i64 {
    con.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap()
}

#[test]
fn a_fresh_database_starts_without_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("athenaeum.db");
    let con = db::startup(&path).unwrap();
    assert!(!columns(&con).contains(&"source".to_string()), "the column is gone from schema.sql");
    assert_eq!(version(&con), 2);
}

#[test]
fn migration_drops_a_legacy_source_column_and_keeps_the_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("athenaeum.db");
    {
        let con = db::startup(&path).unwrap();
        con.execute_batch("ALTER TABLE books ADD COLUMN source TEXT; PRAGMA user_version = 1;")
            .unwrap();
        con.execute(
            "INSERT INTO books (title, author, isbn, source, added_at) \
             VALUES ('El paraíso perdido', 'Milton', '9788491813941', 'Google Books', 1700000000)",
            [],
        )
        .unwrap();
    }

    let con = db::startup(&path).unwrap();
    assert!(!columns(&con).contains(&"source".to_string()), "a v1 database loses the column");
    assert_eq!(version(&con), 2, "and is stamped as migrated");
    let (title, isbn): (String, String) = con
        .query_row("SELECT title, isbn FROM books", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    assert_eq!(title, "El paraíso perdido");
    assert_eq!(isbn, "9788491813941");
}

#[test]
fn running_the_migration_twice_is_harmless() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("athenaeum.db");
    db::startup(&path).unwrap();
    let con = db::startup(&path).unwrap();
    assert_eq!(version(&con), 2);
}
