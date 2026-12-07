use std::collections::HashMap;

use rusqlite::Connection;

pub const NOT_SQLITE: &str = "Not a KOReader statistics database (no SQLite header)";
pub const UNEXPECTED: &str = "Not a KOReader statistics database (unexpected schema)";

pub fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

#[derive(Debug, Clone)]
pub struct BookStats {
    pub title: String,
    pub author: Option<String>,
    pub total_seconds: i64,
    pub pages_read: i64,
    pub total_pages: Option<i64>,
    pub last_read_at: Option<i64>,
    pub md5: Option<String>,
    pub sessions: Vec<(i64, i64, i64, i64)>,
}

pub fn parse_koreader(data: &[u8]) -> Result<Vec<BookStats>, &'static str> {
    if data.len() < 20 || !data.starts_with(b"SQLite format 3\0") {
        return Err(NOT_SQLITE);
    }
    let mut bytes = data.to_vec();
    if bytes[18] == 2 {
        bytes[18] = 1;
        bytes[19] = 1;
    }

    let mut con = Connection::open_in_memory().map_err(|_| UNEXPECTED)?;
    con.deserialize_read_exact("main", &bytes[..], bytes.len(), true)
        .map_err(|_| UNEXPECTED)?;

    type BookRow = (
        i64,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
    );
    let books: Vec<BookRow> = {
        let mut stmt = con
            .prepare(
                "SELECT id, title, authors, pages, total_read_time, total_read_pages, last_open, md5 FROM book",
            )
            .map_err(|_| UNEXPECTED)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })
            .map_err(|_| UNEXPECTED)?;
        rows.collect::<rusqlite::Result<_>>().map_err(|_| UNEXPECTED)?
    };
    let stats: Vec<(Option<i64>, Option<i64>, Option<i64>, Option<i64>, Option<i64>)> = {
        let mut stmt = con
            .prepare("SELECT id_book, page, start_time, duration, total_pages FROM page_stat_data")
            .map_err(|_| UNEXPECTED)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(|_| UNEXPECTED)?;
        rows.collect::<rusqlite::Result<_>>().map_err(|_| UNEXPECTED)?
    };
    drop(con);

    let mut merged: Vec<BookStats> = Vec::new();
    let mut by_key: HashMap<(String, String), usize> = HashMap::new();
    let mut id_to_key: HashMap<i64, (String, String)> = HashMap::new();

    for (id, title, authors, pages, seconds, pages_read, last_open, md5) in books {
        let title = collapse(title.as_deref().unwrap_or(""));
        let title = if title.is_empty() { "Untitled".to_string() } else { title };
        let author = authors
            .as_deref()
            .map(collapse)
            .filter(|a| !a.is_empty())
            .map(|a| a.trim_matches(|c| c == ';' || c == ',').to_string());
        let key = (norm(&title), norm(author.as_deref().unwrap_or("")));
        id_to_key.insert(id, key.clone());

        let index = *by_key.entry(key).or_insert_with(|| {
            merged.push(BookStats {
                title: title.clone(),
                author: author.clone(),
                total_seconds: 0,
                pages_read: 0,
                total_pages: None,
                last_read_at: None,
                md5: None,
                sessions: Vec::new(),
            });
            merged.len() - 1
        });
        let entry = &mut merged[index];
        if entry.md5.as_deref().unwrap_or("").is_empty() {
            entry.md5 = md5;
        }
        entry.total_seconds += seconds.unwrap_or(0);
        entry.pages_read += pages_read.unwrap_or(0);
        entry.total_pages = Some(entry.total_pages.unwrap_or(0).max(pages.unwrap_or(0)))
            .filter(|n| *n != 0);
        entry.last_read_at = Some(entry.last_read_at.unwrap_or(0).max(last_open.unwrap_or(0)))
            .filter(|n| *n != 0);
    }

    for (id_book, page, start, duration, total_pages) in stats {
        let Some(key) = id_book.and_then(|id| id_to_key.get(&id).cloned()) else {
            continue;
        };
        let (start, duration) = (start.unwrap_or(0), duration.unwrap_or(0));
        if start == 0 || duration == 0 {
            continue;
        }
        if let Some(&index) = by_key.get(&key) {
            merged[index]
                .sessions
                .push((page.unwrap_or(0), start, duration, total_pages.unwrap_or(0)));
        }
    }
    Ok(merged)
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
