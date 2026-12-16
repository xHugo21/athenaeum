use std::path::Path;

use rusqlite::{Connection, OptionalExtension};

use crate::config;
use crate::covers;
use crate::db;
use crate::reading;

pub fn run(path: &Path) -> rusqlite::Result<Connection> {
    let con = db::startup(path)?;
    covers::shrink_all();

    let ids: Vec<i64> = {
        let mut stmt = con.prepare("SELECT id FROM books WHERE spine_bg IS NULL")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in ids {
        let cover = config::cover_path(id);
        if cover.exists() {
            let (background, foreground) = covers::spine_colors(&cover);
            if !background.is_empty() {
                con.execute(
                    "UPDATE books SET spine_bg=?, spine_fg=? WHERE id=?",
                    (background, foreground, id),
                )?;
            }
        }
    }

    let has_sessions: Option<i64> = con
        .query_row("SELECT 1 FROM sessions LIMIT 1", [], |r| r.get(0))
        .optional()?;
    if has_sessions.is_some() {
        reading::rebuild_aggregates(&con)?;
    }
    Ok(con)
}
