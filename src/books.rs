use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::Html;
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::config;
use crate::db;
use crate::reading::{pages_read_equiv, read_pct};
use crate::templates;

const PAGE_EQUIV: &str =
    "COALESCE(print_pages, isbn_pages) * MIN(1.0, pages_read * 1.0 / NULLIF(total_pages, 0))";

#[derive(Serialize)]
struct LabelCount {
    id: i64,
    name: String,
    n: i64,
}

#[derive(Serialize)]
struct IndexCtx {
    books: Vec<Value>,
    pages_total: i64,
    missing: Vec<Value>,
    sort: String,
    dir: String,
    search: String,
    progress: String,
    rating: String,
    imported: Option<String>,
    added: Option<String>,
    error: Option<String>,
    cover_ts: HashMap<String, i64>,
    labels: Vec<LabelCount>,
    active_label: Option<String>,
    session: bool,
    static_v: i64,
    request: crate::auth::RequestCtx,
}

pub async fn index(
    State(state): State<AppState>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Html<String> {
    match build_index(&params, &headers, &uri) {
        Ok(context) => Html(templates::render(&state.env, "index.html", context)),
        Err(error) => Html(format!("database error: {error}")),
    }
}

fn build_index(
    params: &HashMap<String, String>,
    headers: &HeaderMap,
    uri: &Uri,
) -> rusqlite::Result<IndexCtx> {
    let get = |key: &str, fallback: &str| {
        params
            .get(key)
            .cloned()
            .unwrap_or_else(|| fallback.to_string())
    };
    let sort = get("sort", "recent");
    let mut dir = get("dir", "desc");
    if dir != "asc" && dir != "desc" {
        dir = "desc".to_string();
    }
    let label = get("label", "");
    let search = params
        .get("q")
        .map(|q| q.trim().chars().take(200).collect::<String>().to_lowercase())
        .unwrap_or_default();
    let mut progress = get("progress", "all");
    if !matches!(progress.as_str(), "all" | "reading" | "finished" | "abandoned") {
        progress = "all".to_string();
    }
    let mut rating = get("rating", "any");
    if !matches!(rating.as_str(), "any" | "none" | "1" | "2" | "3" | "4" | "5") {
        rating = "any".to_string();
    }

    let con = db::open(&config::db_path())?;

    let mut books = select_books(&con, &sort_sql(&sort, &dir))?;
    let (labels, book_labels) = select_labels(&con)?;

    for book in &mut books {
        let id = int(book, "id").unwrap_or(0);
        let pct = read_pct(int(book, "pages_read"), int(book, "total_pages"));
        let names = book_labels.get(&id).cloned().unwrap_or_default();
        let object = book.as_object_mut().expect("row map");
        object.insert(
            "labels".to_string(),
            Value::Array(names.into_iter().map(Value::from).collect()),
        );
        object.insert(
            "pct".to_string(),
            pct.map(Value::from).unwrap_or(Value::Null),
        );
    }

    let pages_total = books.iter().map(progress_pages).sum();
    let missing = books
        .iter()
        .filter(|book| truthy(int(book, "pages_read")).is_some() && print_or_isbn(book).is_none())
        .map(|book| {
            serde_json::json!({
                "id": book.get("id").cloned().unwrap_or(Value::Null),
                "title": book.get("title").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    let active_label = labels
        .iter()
        .find(|label_count| label_count.name.to_lowercase() == label.to_lowercase())
        .map(|label_count| label_count.name.clone());

    Ok(IndexCtx {
        books,
        pages_total,
        missing,
        sort,
        dir,
        search,
        progress,
        rating,
        imported: params.get("imported").cloned(),
        added: params.get("added").cloned(),
        error: params.get("error").cloned(),
        cover_ts: cover_mtimes(),
        labels,
        active_label,
        session: session_active(headers),
        static_v: config::static_v(),
        request: request_ctx(uri),
    })
}

fn sort_sql(sort: &str, dir: &str) -> String {
    let pages = |direction: &str| format!("({PAGE_EQUIV}) IS NULL, ({PAGE_EQUIV}) {direction}");
    match (sort, dir) {
        ("recent", "asc") => "COALESCE(last_read_at, added_at) ASC".to_string(),
        ("title", "asc") => "title COLLATE NOCASE ASC".to_string(),
        ("title", "desc") => "title COLLATE NOCASE DESC".to_string(),
        ("author", "asc") => "author IS NULL, author COLLATE NOCASE ASC".to_string(),
        ("author", "desc") => "author IS NULL, author COLLATE NOCASE DESC".to_string(),
        ("rating", "asc") => "rating IS NULL, rating ASC".to_string(),
        ("rating", "desc") => "rating DESC".to_string(),
        ("time", "asc") => "total_seconds ASC".to_string(),
        ("time", "desc") => "total_seconds DESC".to_string(),
        ("pages", "asc") => pages("ASC"),
        ("pages", "desc") => pages("DESC"),
        ("added", "asc") => "added_at ASC".to_string(),
        ("added", "desc") => "added_at DESC".to_string(),
        _ => "COALESCE(last_read_at, added_at) DESC".to_string(),
    }
}

fn select_books(con: &Connection, order: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = con.prepare(&format!("SELECT * FROM books ORDER BY {order}"))?;
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut map = Map::new();
        for (index, name) in columns.iter().enumerate() {
            let value: SqlValue = row.get(index)?;
            let json = match value {
                SqlValue::Null => Value::Null,
                SqlValue::Integer(n) => Value::from(n),
                SqlValue::Real(f) => Value::from(f),
                SqlValue::Text(s) => Value::from(s),
                SqlValue::Blob(b) => Value::from(b),
            };
            map.insert(name.clone(), json);
        }
        out.push(Value::Object(map));
    }
    Ok(out)
}

fn select_labels(
    con: &Connection,
) -> rusqlite::Result<(Vec<LabelCount>, HashMap<i64, Vec<String>>)> {
    let mut stmt = con.prepare(
        "SELECT bl.book_id, l.id, l.name FROM book_labels bl JOIN labels l ON l.id=bl.label_id \
         ORDER BY l.name COLLATE NOCASE",
    )?;
    let mut rows = stmt.query([])?;
    let mut labels: Vec<LabelCount> = Vec::new();
    let mut book_labels: HashMap<i64, Vec<String>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let book_id: i64 = row.get(0)?;
        let id: i64 = row.get(1)?;
        let name: String = row.get(2)?;
        book_labels.entry(book_id).or_default().push(name.clone());
        match labels.iter_mut().find(|label| label.name == name) {
            Some(existing) => existing.n += 1,
            None => labels.push(LabelCount { id, name, n: 1 }),
        }
    }
    Ok((labels, book_labels))
}

fn cover_mtimes() -> HashMap<String, i64> {
    let mut out = HashMap::new();
    let Ok(entries) = std::fs::read_dir(config::covers_dir()) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".jpg") else {
            continue;
        };
        if !stem.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
            if let Ok(epoch) = modified.duration_since(std::time::UNIX_EPOCH) {
                out.insert(stem.to_string(), epoch.as_secs() as i64);
            }
        }
    }
    out
}

fn int(book: &Value, key: &str) -> Option<i64> {
    book.get(key).and_then(|value| value.as_i64())
}

fn truthy(value: Option<i64>) -> Option<i64> {
    value.filter(|n| *n != 0)
}

fn print_or_isbn(book: &Value) -> Option<i64> {
    truthy(int(book, "print_pages")).or_else(|| int(book, "isbn_pages"))
}

fn progress_pages(book: &Value) -> i64 {
    pages_read_equiv(
        int(book, "pages_read"),
        int(book, "total_pages"),
        print_or_isbn(book),
    )
}
