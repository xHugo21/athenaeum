use std::path::Path;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension};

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

fn columns(con: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = con.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    rows.collect()
}

pub fn migrate(con: &Connection) -> rusqlite::Result<()> {
    let vcols = columns(con, "vocabulary")?;
    if !vcols.is_empty() && !vcols.iter().any(|c| c == "book_id") {
        let legacy: Vec<[Value; 5]> = {
            let mut stmt = con.prepare(
                "SELECT word, book_title, added_at, context_before, context_after FROM vocabulary",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        con.execute_batch("DROP TABLE vocabulary")?;
        con.execute_batch(SCHEMA)?;
        let mut insert = con.prepare(
            "INSERT OR IGNORE INTO vocabulary (word, book_title, create_time, prev_context, next_context) VALUES (?,?,?,?,?)",
        )?;
        for row in &legacy {
            insert.execute(rusqlite::params![row[0], row[1], row[2], row[3], row[4]])?;
        }
    }

    let version: i64 = con.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 1 {
        let has_vocabulary: Option<i64> = con
            .query_row("SELECT 1 FROM sqlite_master WHERE name='vocabulary'", [], |r| r.get(0))
            .optional()?;
        if has_vocabulary.is_some() {
            con.execute_batch("UPDATE vocabulary SET definition=NULL WHERE definition=''")?;
        }
        con.execute_batch("PRAGMA user_version = 1")?;
    }

    let cols = columns(con, "books")?;
    let has = |name: &str| cols.iter().any(|c| c == name);

    if !has("status") {
        con.execute_batch("ALTER TABLE books ADD COLUMN status TEXT NOT NULL DEFAULT 'reading'")?;
        if !has("finished") {
            con.execute_batch("UPDATE books SET status='finished' WHERE md5 IS NULL")?;
        }
        if has("total_pages") && has("pages_read") {
            con.execute_batch(
                "UPDATE books SET status='finished' WHERE total_pages IS NOT NULL AND pages_read >= total_pages",
            )?;
        }
    }
    if has("finished") {
        con.execute_batch("UPDATE books SET status='finished' WHERE finished=1")?;
        con.execute_batch("ALTER TABLE books DROP COLUMN finished")?;
    }
    if !has("print_pages") {
        con.execute_batch("ALTER TABLE books ADD COLUMN print_pages INTEGER")?;
    }
    if !has("isbn_pages") {
        con.execute_batch("ALTER TABLE books ADD COLUMN isbn_pages INTEGER")?;
        if has("print_pages") {
            con.execute_batch("UPDATE books SET isbn_pages=print_pages, print_pages=NULL")?;
        }
        if has("total_pages") {
            con.execute_batch(
                "UPDATE books SET print_pages=total_pages WHERE md5 IS NULL AND total_pages>0",
            )?;
        }
    }
    if !has("koreader_ignored") {
        con.execute_batch("ALTER TABLE books ADD COLUMN koreader_ignored INTEGER NOT NULL DEFAULT 0")?;
    }
    if !has("cover_custom") {
        con.execute_batch("ALTER TABLE books ADD COLUMN cover_custom INTEGER NOT NULL DEFAULT 0")?;
        let ids: Vec<i64> = {
            let mut stmt = con.prepare("SELECT id FROM books")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in ids {
            if crate::config::cover_path(id).exists() {
                con.execute("UPDATE books SET cover_custom=1 WHERE id=?", [id])?;
            }
        }
    }
    if !has("source") {
        con.execute_batch("ALTER TABLE books ADD COLUMN source TEXT")?;
    }
    if !has("spine_bg") {
        con.execute_batch("ALTER TABLE books ADD COLUMN spine_bg TEXT")?;
        con.execute_batch("ALTER TABLE books ADD COLUMN spine_fg TEXT")?;
    }
    Ok(())
}

pub fn startup(path: &Path) -> rusqlite::Result<Connection> {
    let con = open_at(path)?;
    con.execute_batch(SCHEMA)?;
    migrate(&con)?;
    Ok(con)
}
