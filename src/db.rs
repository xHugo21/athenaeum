use std::path::Path;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::Connection;

pub const SCHEMA: &str = include_str!("schema.sql");

pub struct DbError(pub rusqlite::Error);

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        DbError(error)
    }
}

impl IntoResponse for DbError {
    fn into_response(self) -> Response {
        (StatusCode::INTERNAL_SERVER_ERROR, self.0.to_string()).into_response()
    }
}

pub fn open() -> rusqlite::Result<Connection> {
    open_at(&crate::config::db_path())
}

pub fn open_at(path: &Path) -> rusqlite::Result<Connection> {
    let con = Connection::open(path)?;
    con.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    con.execute_batch(
        "PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
    )?;
    Ok(con)
}

pub fn migrate(con: &Connection) -> rusqlite::Result<()> {
    let version: i64 = con.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 2 {
        let legacy: i64 = con.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('books') WHERE name='source'",
            [],
            |row| row.get(0),
        )?;
        if legacy > 0 {
            con.execute_batch("ALTER TABLE books DROP COLUMN source")?;
        }
        con.execute_batch("PRAGMA user_version = 2")?;
    }
    Ok(())
}

pub fn startup(path: &Path) -> rusqlite::Result<Connection> {
    let con = open_at(path)?;
    con.execute_batch(SCHEMA)?;
    migrate(&con)?;
    Ok(con)
}
