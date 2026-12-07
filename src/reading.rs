use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use crate::koreader::norm;

pub const SKIM_PAGES: i64 = 20;

pub fn read_pages(con: &Connection, book_id: i64, page_count: i64) -> rusqlite::Result<i64> {
    let mut pages = HashSet::new();
    let mut prev = 0i64;
    let mut stmt = con.prepare(
        "SELECT page, total_pages FROM sessions WHERE book_id=? ORDER BY start_time, rowid",
    )?;
    let rows = stmt.query_map([book_id], |r| {
        Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
    })?;
    for row in rows {
        let (page, session_pages) = row?;
        let page = page.unwrap_or(0);
        let mut page = match session_pages {
            Some(sp) if sp != 0 && sp != page_count => {
                ((page - 1) * page_count).div_euclid(sp) + 1
            }
            _ => page,
        };
        page = page.min(page_count);
        if page <= 0 {
            continue;
        }
        if page - prev > 0 && page - prev <= SKIM_PAGES {
            pages.extend((prev + 1)..page);
        }
        pages.insert(page);
        prev = page;
    }
    Ok(if pages.is_empty() { 0 } else { (pages.len() as i64).min(prev) })
}

pub fn read_pct(pages_read: Option<i64>, page_count: Option<i64>) -> Option<i64> {
    let page_count = page_count.filter(|n| *n != 0)?;
    let pct = (pages_read.unwrap_or(0) * 100) as f64 / page_count as f64 + 0.5;
    Some(pct as i64)
}

pub fn pages_read_equiv(
    pages_read: Option<i64>,
    total_pages: Option<i64>,
    print_pages: Option<i64>,
) -> i64 {
    let (Some(total_pages), Some(print_pages)) = (total_pages, print_pages) else {
        return 0;
    };
    if total_pages == 0 || print_pages == 0 {
        return 0;
    }
    let frac = (pages_read.unwrap_or(0) as f64 / total_pages as f64).clamp(0.0, 1.0);
    (frac * print_pages as f64).round_ties_even() as i64
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexEntry {
    pub id: i64,
    pub title: String,
    pub author: Option<String>,
    pub md5: Option<String>,
    pub koreader_ignored: Option<i64>,
}

pub struct BookIndex {
    by_md5: HashMap<String, IndexEntry>,
    by_key: HashMap<(String, String), IndexEntry>,
}

pub fn book_index(con: &Connection) -> rusqlite::Result<BookIndex> {
    let mut by_md5 = HashMap::new();
    let mut by_key: HashMap<(String, String), IndexEntry> = HashMap::new();
    let mut stmt = con.prepare("SELECT id, title, author, md5, koreader_ignored FROM books")?;
    let rows = stmt.query_map([], |r| {
        Ok(IndexEntry {
            id: r.get(0)?,
            title: r.get(1)?,
            author: r.get(2)?,
            md5: r.get(3)?,
            koreader_ignored: r.get(4)?,
        })
    })?;
    for row in rows {
        let entry = row?;
        if let Some(md5) = entry.md5.as_deref().filter(|m| !m.is_empty()) {
            by_md5.insert(md5.to_string(), entry.clone());
        }
        by_key
            .entry((norm(&entry.title), norm(entry.author.as_deref().unwrap_or(""))))
            .or_insert(entry);
    }
    Ok(BookIndex { by_md5, by_key })
}

pub fn find_book<'a>(
    index: &'a BookIndex,
    title: &str,
    author: Option<&str>,
    md5: Option<&str>,
) -> Option<&'a IndexEntry> {
    if let Some(entry) = md5.and_then(|m| index.by_md5.get(m)) {
        return Some(entry);
    }
    index
        .by_key
        .get(&(norm(title), norm(author.unwrap_or(""))))
}

pub fn remember_book(
    index: &mut BookIndex,
    book_id: i64,
    title: &str,
    author: Option<&str>,
    md5: Option<&str>,
) {
    index.by_key.retain(|_, entry| entry.id != book_id);
    let entry = IndexEntry {
        id: book_id,
        title: title.to_string(),
        author: author.map(str::to_string),
        md5: md5.map(str::to_string),
        koreader_ignored: Some(0),
    };
    index
        .by_key
        .insert((norm(title), norm(author.unwrap_or(""))), entry.clone());
    if let Some(md5) = md5.filter(|m| !m.is_empty()) {
        index.by_md5.insert(md5.to_string(), entry);
    }
}

pub fn rebuild_aggregates(con: &Connection) -> rusqlite::Result<()> {
    con.execute("DELETE FROM days", [])?;
    con.execute("DELETE FROM book_days", [])?;
    con.execute("DELETE FROM hours", [])?;
    let books: Vec<(i64, i64)> = {
        let mut stmt = con.prepare("SELECT id, total_pages FROM books WHERE total_pages")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (book_id, page_count) in books {
        con.execute(
            "UPDATE books SET pages_read=MAX(COALESCE(pages_read,0), ?) WHERE id=?",
            (read_pages(con, book_id, page_count)?, book_id),
        )?;
    }
    con.execute_batch(
        "INSERT INTO book_days (book_id, day, seconds, pages) \
         SELECT book_id, date(start_time, 'unixepoch', 'localtime'), SUM(duration), \
         COUNT(DISTINCT page) FROM sessions GROUP BY 1, 2",
    )?;
    con.execute_batch(
        "INSERT INTO days (day, seconds, pages) SELECT day, SUM(seconds), SUM(pages) \
         FROM book_days GROUP BY 1",
    )?;
    con.execute_batch(
        "INSERT INTO hours (hour, seconds) \
         SELECT CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER), \
         SUM(duration) FROM sessions GROUP BY 1",
    )?;
    Ok(())
}
