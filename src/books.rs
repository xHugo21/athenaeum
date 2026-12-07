use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::Html;
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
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

use axum::extract::Path as PathParam;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use rusqlite::params;

use crate::api::{clean_isbn, fetch_metadata};
use crate::covers::fetch_cover;

const BOOK_SOURCES: [&str; 2] = ["Open Library", "Google Books"];

fn sql_to_json(value: SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(n) => Value::from(n),
        SqlValue::Real(f) => Value::from(f),
        SqlValue::Text(s) => Value::from(s),
        SqlValue::Blob(b) => Value::from(b),
    }
}

pub(crate) fn rows(mut stmt: rusqlite::Statement<'_>, params: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let mut result = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = result.next()? {
        let mut map = Map::new();
        for (index, name) in columns.iter().enumerate() {
            map.insert(name.clone(), sql_to_json(row.get(index)?));
        }
        out.push(Value::Object(map));
    }
    Ok(out)
}

pub(crate) fn first_row(stmt: rusqlite::Statement<'_>, params: impl rusqlite::Params) -> rusqlite::Result<Option<Value>> {
    Ok(rows(stmt, params)?.into_iter().next())
}

pub(crate) fn number(book: &Value, key: &str) -> Option<f64> {
    book.get(key).and_then(|value| value.as_f64())
}

pub(crate) fn integer(book: &Value, key: &str) -> Option<i64> {
    book.get(key).and_then(|value| value.as_i64())
}

pub(crate) fn text(book: &Value, key: &str) -> Option<String> {
    book.get(key)
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn snap_rating(rating: f64) -> f64 {
    (rating * 2.0).round() / 2.0
}

fn clean_source(value: &str, fallback: Option<String>) -> Option<String> {
    if BOOK_SOURCES.contains(&value) {
        Some(value.to_string())
    } else {
        fallback
    }
}

fn clean_label(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn safe_next(next: &str) -> String {
    if next.starts_with('/') && !next.starts_with("//") {
        next.to_string()
    } else {
        "/".to_string()
    }
}

fn drop_cover(book_id: i64) {
    let path = config::cover_path(book_id);
    if path.exists() {
        std::fs::remove_file(&path).ok();
    }
}

fn cover_mtime(book_id: i64) -> i64 {
    std::fs::metadata(config::cover_path(book_id))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn validation_error(kind: &str, field: &str, message: &str, input: Value) -> Response {
    let body = serde_json::json!({
        "detail": [{ "type": kind, "loc": ["body", field], "msg": message, "input": input }],
    });
    (StatusCode::UNPROCESSABLE_ENTITY, axum::Json(body)).into_response()
}

pub async fn detail(
    State(state): State<AppState>,
    PathParam(book_id): PathParam<i64>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    match build_detail(book_id, &headers, &uri) {
        Ok(Some(context)) => Html(templates::render(&state.env, "book.html", context)).into_response(),
        Ok(None) => Redirect::to("/").into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

fn build_detail(
    book_id: i64,
    headers: &HeaderMap,
    uri: &Uri,
) -> rusqlite::Result<Option<Value>> {
    let con = db::open(&config::db_path())?;
    let Some(book) = first_row(con.prepare("SELECT * FROM books WHERE id=?")?, [book_id])? else {
        return Ok(None);
    };
    let agg = first_row(
        con.prepare(
            "SELECT COUNT(*) n, SUM(seconds) secs, MIN(day) first_day, MAX(day) last_day \
             FROM book_days WHERE book_id=?",
        )?,
        [book_id],
    )?
    .unwrap_or(Value::Null);
    let sessions_n: i64 = con
        .query_row("SELECT COUNT(*) FROM sessions WHERE book_id=?", [book_id], |row| row.get(0))
        .unwrap_or(0);
    let speed = first_row(
        con.prepare(
            "SELECT SUM(duration) secs, COUNT(DISTINCT page) pages FROM sessions WHERE book_id=?",
        )?,
        [book_id],
    )?
    .unwrap_or(Value::Null);
    let pace: Option<f64> = con
        .query_row(
            "SELECT SUM(seconds)/14.0 FROM book_days WHERE book_id=? AND day>=date('now','-14 day')",
            [book_id],
            |row| row.get(0),
        )
        .unwrap_or(None);
    let best = first_row(
        con.prepare(
            "SELECT day, seconds FROM book_days WHERE book_id=? ORDER BY seconds DESC LIMIT 1",
        )?,
        [book_id],
    )?;
    let anns = rows(
        con.prepare("SELECT * FROM annotations WHERE book_id=? ORDER BY pageno, datetime")?,
        [book_id],
    )?;
    let labels: Vec<String> = rows(
        con.prepare(
            "SELECT l.name AS name FROM labels l JOIN book_labels bl ON bl.label_id=l.id \
             WHERE bl.book_id=? ORDER BY l.name COLLATE NOCASE",
        )?,
        [book_id],
    )?
    .into_iter()
    .filter_map(|row| text(&row, "name"))
    .collect();

    let speed_secs = number(&speed, "secs");
    let speed_pages = integer(&speed, "pages").unwrap_or(0);
    let secs_per_page = match speed_secs {
        Some(secs) if speed_pages >= 2 => Some(secs / speed_pages as f64),
        _ => None,
    };
    let pct = read_pct(integer(&book, "pages_read"), integer(&book, "total_pages"));
    let left = if text(&book, "status").as_deref() == Some("reading") {
        (integer(&book, "total_pages").unwrap_or(0) - integer(&book, "pages_read").unwrap_or(0)).max(0)
    } else {
        0
    };
    let time_left = match (secs_per_page, left) {
        (Some(per_page), left) if left > 0 => Some(left as f64 * per_page),
        _ => None,
    };
    let days_left = match (time_left, pace) {
        (Some(time_left), Some(pace)) if pace > 0.0 => Some((time_left / pace).round_ties_even()),
        _ => None,
    };
    let eta = match days_left {
        Some(days) if days <= 120.0 => {
            let today = chrono::Local::now().date_naive();
            let target = today + chrono::Duration::days(days as i64);
            Some(format!("{} {}", target.format("%-d"), target.format("%b")))
        }
        _ => None,
    };
    let quotes: Vec<Value> = anns
        .iter()
        .filter(|ann| text(ann, "type").as_deref() != Some("bookmark"))
        .filter(|ann| text(ann, "text").map(|value| !value.trim().is_empty()).unwrap_or(false))
        .map(|ann| {
            serde_json::json!({
                "text": ann.get("text").cloned().unwrap_or(Value::Null),
                "page": ann.get("pageno").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();

    let custom_cover = integer(&book, "cover_custom").unwrap_or(0) != 0;
    let context = serde_json::json!({
        "b": book,
        "pct": pct,
        "agg": agg,
        "sessions_n": sessions_n,
        "best": best,
        "anns": anns,
        "quotes": quotes,
        "labels": labels,
        "pph": secs_per_page.map(|per_page| (3600.0 / per_page).round_ties_even() as i64),
        "time_left": time_left,
        "eta": eta,
        "custom_cover": custom_cover,
        "cover_ts": cover_mtime(book_id),
        "session": session_active(headers),
        "static_v": config::static_v(),
        "request": request_ctx(uri),
    });
    Ok(Some(context))
}

pub async fn edit_form(
    State(state): State<AppState>,
    PathParam(book_id): PathParam<i64>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let book = match first_row(con.prepare("SELECT * FROM books WHERE id=?").unwrap(), [book_id]) {
        Ok(Some(book)) => book,
        Ok(None) => return Redirect::to("/").into_response(),
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let context = serde_json::json!({
        "b": book,
        "cover_ts": cover_mtime(book_id),
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
    });
    Html(templates::render(&state.env, "book_edit.html", context)).into_response()
}

#[derive(Deserialize)]
pub struct AddForm {
    pub title: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub pages: String,
    #[serde(default)]
    pub rating: String,
    #[serde(default)]
    pub review: String,
}

pub async fn add(Form(form): Form<AddForm>) -> Response {
    if form.title.as_deref().unwrap_or_default().is_empty() {
        return validation_error("missing", "title", "Field required", Value::Null);
    }
    let raw_title = form.title.clone().unwrap_or_default();
    let rating = match form.rating.trim() {
        "" => 0.0,
        value => match value.parse::<f64>() {
            Ok(parsed) => snap_rating(parsed),
            Err(_) => {
                return validation_error(
                    "float_parsing",
                    "rating",
                    "Input should be a valid number, unable to parse string as a number",
                    Value::from(value),
                )
            }
        },
    };
    let isbn = clean_isbn(&form.isbn);
    let source = clean_source(&form.source, None);
    let meta = if isbn.is_empty() {
        Value::Null
    } else {
        fetch_metadata(&isbn).await
    };
    let meta_pages = meta.get("pages").and_then(|value| value.as_i64());
    let pages = form.pages.trim().parse::<i64>().unwrap_or(0);
    let book_pages = if pages != 0 { Some(pages) } else { meta_pages };
    let title = if raw_title.is_empty() {
        meta.get("title").and_then(|value| value.as_str()).unwrap_or("").to_string()
    } else {
        raw_title
    };
    let author = if form.author.trim().is_empty() {
        meta.get("author").and_then(|value| value.as_str()).map(str::to_string)
    } else {
        Some(form.author.trim().to_string())
    };
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let inserted = con.execute(
        "INSERT INTO books (title, author, isbn, source, pages_read, total_pages, print_pages, \
         isbn_pages, rating, review, status, added_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            title,
            author,
            if isbn.is_empty() { None } else { Some(isbn.clone()) },
            source,
            book_pages.unwrap_or(0),
            book_pages,
            if pages != 0 { Some(pages) } else { None },
            meta_pages,
            if rating != 0.0 { Some(rating) } else { None },
            if form.review.is_empty() { None } else { Some(form.review.clone()) },
            "finished",
            config::now(),
        ],
    );
    let book_id = match inserted {
        Ok(_) => con.last_insert_rowid(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    if !isbn.is_empty() {
        fetch_cover(book_id, &isbn).await;
    }
    Redirect::to("/?added=1").into_response()
}

#[derive(Deserialize)]
pub struct RateForm {
    #[serde(default)]
    pub rating: String,
    #[serde(default)]
    pub review: String,
}

pub async fn rate(PathParam(book_id): PathParam<i64>, Form(form): Form<RateForm>) -> Response {
    let rating = match form.rating.trim() {
        "" => 0.0,
        value => match value.parse::<f64>() {
            Ok(parsed) => snap_rating(parsed),
            Err(_) => {
                return validation_error(
                    "float_parsing",
                    "rating",
                    "Input should be a valid number, unable to parse string as a number",
                    Value::from(value),
                )
            }
        },
    };
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute(
            "UPDATE books SET rating=?, review=? WHERE id=?",
            params![
                if rating == 0.0 { None } else { Some(rating) },
                if form.review.is_empty() { None } else { Some(form.review.clone()) },
                book_id
            ],
        )
        .ok();
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}

#[derive(Deserialize)]
pub struct EditForm {
    pub title: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub pages_read: String,
    #[serde(default)]
    pub total_pages: String,
    #[serde(default)]
    pub print_pages: String,
}

pub async fn edit(PathParam(book_id): PathParam<i64>, Form(form): Form<EditForm>) -> Response {
    if form.title.as_deref().unwrap_or_default().is_empty() {
        return validation_error("missing", "title", "Field required", Value::Null);
    }
    let raw_title = form.title.clone().unwrap_or_default();
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let row = first_row(con.prepare("SELECT * FROM books WHERE id=?").unwrap(), [book_id]);
    let Ok(Some(book)) = row else {
        return Redirect::to("/").into_response();
    };
    let isbn = clean_isbn(&form.isbn);
    let previous_isbn = text(&book, "isbn");
    let isbn_changed = !isbn.is_empty() && Some(isbn.clone()) != previous_isbn;
    let new_source = if isbn_changed {
        clean_source(&form.source, None)
    } else {
        clean_source(&form.source, text(&book, "source"))
    };
    let isbn_pages_known = integer(&book, "isbn_pages");
    let meta = if !isbn.is_empty() && (isbn_changed || isbn_pages_known.is_none()) {
        fetch_metadata(&isbn).await
    } else {
        Value::Null
    };
    let isbn_pages = if Some(isbn.clone()) == previous_isbn {
        isbn_pages_known
    } else {
        None
    }
    .or_else(|| meta.get("pages").and_then(|value| value.as_i64()));
    let manual = integer(&book, "print_pages");
    let effective = manual.or(isbn_pages_known).unwrap_or(0);
    let print_pages = form.print_pages.trim().parse::<i64>().unwrap_or(0);
    let manual = if print_pages.max(0) != effective {
        Some(print_pages.max(0)).filter(|value| *value != 0)
    } else {
        manual
    };
    let total_pages = form.total_pages.trim().parse::<i64>().unwrap_or(0);
    let new_total = if total_pages != 0 {
        Some(total_pages)
    } else {
        meta.get("pages").and_then(|value| value.as_i64())
    };
    let mut pages_read = form.pages_read.trim().parse::<i64>().unwrap_or(0);
    if new_total.is_some()
        && integer(&book, "total_seconds").unwrap_or(0) == 0
        && pages_read == 0
    {
        pages_read = new_total.unwrap_or(0);
    }
    let keep_cover = integer(&book, "cover_custom").unwrap_or(0) != 0;
    if isbn_changed {
        if !keep_cover {
            drop_cover(book_id);
        }
        con.execute("UPDATE books SET cover_failed=0 WHERE id=?", [book_id]).ok();
    }
    con.execute(
        "UPDATE books SET title=?, author=?, isbn=?, source=?, pages_read=?, total_pages=?, \
         print_pages=?, isbn_pages=? WHERE id=?",
        params![
            if raw_title.trim().is_empty() { None } else { Some(raw_title.trim().to_string()) },
            if form.author.trim().is_empty() { None } else { Some(form.author.trim().to_string()) },
            if isbn.is_empty() { None } else { Some(isbn.clone()) },
            new_source,
            pages_read.max(0),
            new_total,
            manual,
            isbn_pages,
            book_id,
        ],
    )
    .ok();
    if !isbn.is_empty() && !keep_cover {
        fetch_cover(book_id, &isbn).await;
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}

#[derive(Deserialize)]
pub struct StatusForm {
    #[serde(default)]
    pub status: String,
}

pub async fn set_status(PathParam(book_id): PathParam<i64>, Form(form): Form<StatusForm>) -> Response {
    let status = match form.status.as_str() {
        value @ ("reading" | "finished" | "abandoned") => value,
        _ => "reading",
    };
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute("UPDATE books SET status=? WHERE id=?", (status, book_id)).ok();
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}

pub async fn clear_stats(PathParam(book_id): PathParam<i64>) -> Response {
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute("DELETE FROM sessions WHERE book_id=?", [book_id]).ok();
        con.execute(
            "UPDATE books SET koreader_ignored=1, total_seconds=0, pages_read=0, total_pages=NULL, \
             last_read_at=NULL WHERE id=?",
            [book_id],
        )
        .ok();
        crate::reading::rebuild_aggregates(&con).ok();
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}

pub async fn count_koreader(PathParam(book_id): PathParam<i64>) -> Response {
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute("UPDATE books SET koreader_ignored=0 WHERE id=?", [book_id]).ok();
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}

pub async fn delete_book(PathParam(book_id): PathParam<i64>) -> Response {
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute("DELETE FROM books WHERE id=?", [book_id]).ok();
    }
    drop_cover(book_id);
    Redirect::to("/").into_response()
}

fn attach_label(con: &Connection, name: &str, book_ids: &[i64]) {
    con.execute("INSERT INTO labels (name) VALUES (?) ON CONFLICT(name) DO NOTHING", [name])
        .ok();
    if book_ids.is_empty() {
        return;
    }
    let placeholders = vec!["?"; book_ids.len()].join(",");
    let sql = format!(
        "INSERT OR IGNORE INTO book_labels (book_id, label_id) \
         SELECT id, (SELECT id FROM labels WHERE name=?) FROM books WHERE id IN ({placeholders})"
    );
    let mut values: Vec<rusqlite::types::Value> = vec![rusqlite::types::Value::from(name.to_string())];
    values.extend(book_ids.iter().map(|id| rusqlite::types::Value::from(*id)));
    con.execute(&sql, rusqlite::params_from_iter(values)).ok();
}

#[derive(Deserialize)]
pub struct LabelsForm {
    #[serde(default)]
    pub labels: String,
}

pub async fn set_labels(PathParam(book_id): PathParam<i64>, Form(form): Form<LabelsForm>) -> Response {
    let mut names: Vec<String> = Vec::new();
    for raw in form.labels.split(',') {
        let name = clean_label(raw);
        if name.is_empty() {
            continue;
        }
        if !names.iter().any(|existing| existing.to_lowercase() == name.to_lowercase()) {
            names.push(name);
        }
    }
    if let Ok(con) = db::open(&config::db_path()) {
        let exists: Option<i64> = con
            .query_row("SELECT 1 FROM books WHERE id=?", [book_id], |row| row.get(0))
            .ok();
        if exists.is_none() {
            return Redirect::to("/").into_response();
        }
        con.execute("DELETE FROM book_labels WHERE book_id=?", [book_id]).ok();
        for name in &names {
            attach_label(&con, name, &[book_id]);
        }
        con.execute("DELETE FROM labels WHERE id NOT IN (SELECT label_id FROM book_labels)", [])
            .ok();
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}

#[derive(Deserialize)]
pub struct BulkForm {
    #[serde(default)]
    pub ids: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub next: String,
}

pub async fn bulk(Form(form): Form<BulkForm>) -> Response {
    let mut book_ids: Vec<i64> = Vec::new();
    for raw in form.ids.split(',') {
        let trimmed = raw.trim();
        if let Ok(id) = trimmed.parse::<i64>() {
            if !book_ids.contains(&id) {
                book_ids.push(id);
            }
        }
    }
    book_ids.truncate(500);
    let target = safe_next(if form.next.is_empty() { "/" } else { &form.next });
    if !book_ids.is_empty() {
        if let Ok(con) = db::open(&config::db_path()) {
            match form.action.as_str() {
                "label" => {
                    let name = clean_label(&form.label);
                    if !name.is_empty() {
                        attach_label(&con, &name, &book_ids);
                    }
                }
                action @ ("reading" | "finished" | "abandoned") => {
                    let placeholders = vec!["?"; book_ids.len()].join(",");
                    let sql = format!("UPDATE books SET status=? WHERE id IN ({placeholders})");
                    let mut values: Vec<rusqlite::types::Value> =
                        vec![rusqlite::types::Value::from(action.to_string())];
                    values.extend(book_ids.iter().map(|id| rusqlite::types::Value::from(*id)));
                    con.execute(&sql, rusqlite::params_from_iter(values)).ok();
                }
                "delete" => {
                    let placeholders = vec!["?"; book_ids.len()].join(",");
                    let sql = format!("DELETE FROM books WHERE id IN ({placeholders})");
                    let values: Vec<rusqlite::types::Value> =
                        book_ids.iter().map(|id| rusqlite::types::Value::from(*id)).collect();
                    con.execute(&sql, rusqlite::params_from_iter(values)).ok();
                    con.execute("DELETE FROM labels WHERE id NOT IN (SELECT label_id FROM book_labels)", [])
                        .ok();
                }
                _ => {}
            }
        }
        if form.action == "delete" {
            for book_id in &book_ids {
                drop_cover(*book_id);
            }
        }
    }
    Redirect::to(&target).into_response()
}

#[derive(Deserialize)]
pub struct RenameForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub next: String,
}

pub async fn rename_label(PathParam(label_id): PathParam<i64>, Form(form): Form<RenameForm>) -> Response {
    let name = clean_label(&form.name);
    if !name.is_empty() {
        if let Ok(con) = db::open(&config::db_path()) {
            let old: Option<i64> = con
                .query_row("SELECT id FROM labels WHERE id=?", [label_id], |row| row.get(0))
                .ok();
            let existing: Option<i64> = con
                .query_row("SELECT id FROM labels WHERE name=? AND id<>?", (name.clone(), label_id), |row| row.get(0))
                .ok();
            match (old, existing) {
                (Some(_), Some(existing_id)) => {
                    con.execute(
                        "INSERT OR IGNORE INTO book_labels (book_id, label_id) \
                         SELECT book_id, ? FROM book_labels WHERE label_id=?",
                        (existing_id, label_id),
                    )
                    .ok();
                    con.execute("DELETE FROM labels WHERE id=?", [label_id]).ok();
                    con.execute("UPDATE labels SET name=? WHERE id=?", (name.clone(), existing_id)).ok();
                }
                (Some(_), None) => {
                    con.execute("UPDATE labels SET name=? WHERE id=?", (name.clone(), label_id)).ok();
                }
                _ => {}
            }
        }
    }
    Redirect::to(&safe_next(if form.next.is_empty() { "/" } else { &form.next })).into_response()
}

pub async fn delete_label(PathParam(label_id): PathParam<i64>, Form(form): Form<RenameForm>) -> Response {
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute("DELETE FROM labels WHERE id=?", [label_id]).ok();
    }
    Redirect::to(&safe_next(if form.next.is_empty() { "/" } else { &form.next })).into_response()
}
