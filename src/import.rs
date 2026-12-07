use axum::extract::multipart::Multipart;
use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde_json::{json, Value};

use crate::annotations::insert;
use crate::books::integer;
use crate::config;
use crate::db;
use crate::koreader::{norm, parse_koreader};
use crate::reading::{book_index, find_book, rebuild_aggregates, remember_book};

const MAX_UPLOAD: usize = 20_000_000;

fn text_of(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_string()
}

fn collapse(value: Option<&Value>) -> String {
    text_of(value).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub async fn plugin(Json(body): Json<Value>) -> Response {
    let version = body
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0");
    let parts: Vec<&str> = version.split('.').collect();
    let supported = parts.len() == 3
        && parts
            .iter()
            .map(|part| part.parse::<i64>().ok())
            .collect::<Option<Vec<i64>>>()
            .is_some_and(|parts| (parts[0], parts[1], parts[2]) >= (0, 3, 4));
    if !supported {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Unsupported plugin version, need >=0.3.4" })),
        )
            .into_response();
    }
    let annotations = body
        .get("annotations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let bad_type = annotations.values().any(|group| {
        group.as_array().is_some_and(|items| {
            items.iter().any(|ann| {
                !matches!(
                    ann.get("type").and_then(Value::as_str),
                    Some("bookmark" | "highlight" | "note")
                )
            })
        })
    });
    if bad_type {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Annotation type is required: bookmark, highlight or note" })),
        )
            .into_response();
    }

    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let mut index = match book_index(&con) {
        Ok(index) => index,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let mut created = 0;
    let books = body.get("books").and_then(Value::as_array).cloned().unwrap_or_default();
    let stats = body.get("stats").and_then(Value::as_array).cloned().unwrap_or_default();
    for book in &books {
        let md5 = text_of(book.get("md5"));
        if md5.is_empty() {
            continue;
        }
        let title = match collapse(book.get("title")) {
            title if title.is_empty() => "Untitled".to_string(),
            title => title,
        };
        let authors = text_of(book.get("authors")).replace(';', ",");
        let authors = match authors.split_whitespace().collect::<Vec<_>>().join(" ") {
            authors if authors.is_empty() => None,
            authors => Some(authors),
        };
        let found = find_book(&index, &title, authors.as_deref(), Some(&md5)).map(|entry| {
            (
                entry.id,
                entry.author.clone(),
                entry.koreader_ignored.unwrap_or(0) != 0,
            )
        });
        if found.as_ref().is_some_and(|(_, _, ignored)| *ignored) {
            continue;
        }
        let book_id = match found {
            Some((book_id, author, _)) => {
                con.execute(
                    "UPDATE books SET md5=?, title=?, author=coalesce(nullif(?, ''), author), \
                     total_seconds=max(coalesce(total_seconds,0),coalesce(?,0)), \
                     pages_read=max(coalesce(pages_read,0),coalesce(?,0)), \
                     total_pages=coalesce(?,total_pages), \
                     last_read_at=max(coalesce(last_read_at,0),coalesce(?,0)) WHERE id=?",
                    rusqlite::params![
                        md5,
                        title,
                        authors,
                        integer(book, "total_read_time"),
                        integer(book, "total_read_pages"),
                        integer(book, "pages"),
                        integer(book, "last_open"),
                        book_id
                    ],
                )
                .ok();
                remember_book(
                    &mut index,
                    book_id,
                    &title,
                    authors.as_deref().or(author.as_deref()),
                    Some(&md5),
                );
                book_id
            }
            None => {
                created += 1;
                let book_id = add_book_row(
                    &con,
                    &title,
                    authors.as_deref(),
                    &md5,
                    integer(book, "total_read_time").unwrap_or(0),
                    integer(book, "total_read_pages").unwrap_or(0),
                    integer(book, "pages"),
                    integer(book, "last_open"),
                );
                remember_book(&mut index, book_id, &title, authors.as_deref(), Some(&md5));
                book_id
            }
        };
        for row in &stats {
            if text_of(row.get("book_md5")) != md5 {
                continue;
            }
            let (Some(start_time), Some(duration)) = (integer(row, "start_time"), integer(row, "duration"))
            else {
                continue;
            };
            upsert_session(
                &con,
                book_id,
                integer(row, "page").unwrap_or(0),
                start_time,
                duration,
                integer(row, "total_pages").unwrap_or(0),
            );
        }
        if let Some(group) = annotations.get(&md5).and_then(Value::as_array) {
            for ann in group {
                insert(&con, book_id, ann);
            }
        }
    }

    let vocab = body.get("vocab").and_then(Value::as_array).cloned().unwrap_or_default();
    if !vocab.is_empty() {
        let mut by_title = std::collections::HashMap::new();
        if let Ok(mut stmt) = con.prepare("SELECT id, title FROM books") {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    let id: i64 = row.get(0).unwrap_or(0);
                    let title: String = row.get(1).unwrap_or_default();
                    by_title.insert(norm(&title), id);
                }
            }
        }
        for entry in &vocab {
            let word = collapse(entry.get("word"));
            let title = collapse(entry.get("title"));
            if word.is_empty() {
                continue;
            }
            let book_id = by_title.get(&norm(&title)).copied();
            con.execute(
                "INSERT OR IGNORE INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context) \
                 VALUES (?,?,?,?,?,?)",
                rusqlite::params![
                    word,
                    book_id,
                    if title.is_empty() { None } else { Some(title) },
                    integer(entry, "create_time"),
                    entry.get("prev_context").and_then(Value::as_str),
                    entry.get("next_context").and_then(Value::as_str)
                ],
            )
            .ok();
        }
    }
    rebuild_aggregates(&con).ok();
    mark_finished(&con);
    Json(json!({ "message": "Upload successful", "created": created })).into_response()
}

pub async fn upload(mut multipart: Multipart) -> Response {
    let mut data = Vec::new();
    while let Some(field) = multipart.next_field().await.ok().flatten() {
        if field.name() == Some("file") {
            data = field.bytes().await.map(|bytes| bytes.to_vec()).unwrap_or_default();
        }
    }
    if data.len() > MAX_UPLOAD {
        return Redirect::to("/?error=File%20too%20large").into_response();
    }
    let stats = match parse_koreader(&data) {
        Ok(stats) => stats,
        Err(error) => return Redirect::to(&format!("/?error={}", quote_url(error))).into_response(),
    };
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let mut index = match book_index(&con) {
        Ok(index) => index,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let mut created = 0;
    for stats in stats {
        let found = find_book(&index, &stats.title, stats.author.as_deref(), stats.md5.as_deref())
            .map(|entry| {
                (
                    entry.id,
                    entry.author.clone(),
                    entry.koreader_ignored.unwrap_or(0) != 0,
                )
            });
        if found.as_ref().is_some_and(|(_, _, ignored)| *ignored) {
            continue;
        }
        let book_id = match found {
            Some((book_id, author, _)) => {
                con.execute(
                    "UPDATE books SET md5=?, title=?, author=coalesce(?,author), total_seconds=?, \
                     pages_read=?, total_pages=coalesce(?,total_pages), \
                     last_read_at=coalesce(?,last_read_at) WHERE id=?",
                    rusqlite::params![
                        stats.md5,
                        stats.title,
                        stats.author,
                        stats.total_seconds,
                        stats.pages_read,
                        stats.total_pages,
                        stats.last_read_at,
                        book_id
                    ],
                )
                .ok();
                remember_book(
                    &mut index,
                    book_id,
                    &stats.title,
                    stats.author.as_deref().or(author.as_deref()),
                    stats.md5.as_deref(),
                );
                book_id
            }
            None => {
                created += 1;
                let book_id = add_book_row(
                    &con,
                    &stats.title,
                    stats.author.as_deref(),
                    stats.md5.as_deref().unwrap_or(""),
                    stats.total_seconds,
                    stats.pages_read,
                    stats.total_pages,
                    stats.last_read_at,
                );
                remember_book(
                    &mut index,
                    book_id,
                    &stats.title,
                    stats.author.as_deref(),
                    stats.md5.as_deref(),
                );
                book_id
            }
        };
        for (page, start_time, duration, total_pages) in stats.sessions {
            upsert_session(&con, book_id, page, start_time, duration, total_pages);
        }
    }
    rebuild_aggregates(&con).ok();
    mark_finished(&con);
    Redirect::to(&format!("/?imported={created}")).into_response()
}

fn add_book_row(
    con: &rusqlite::Connection,
    title: &str,
    author: Option<&str>,
    md5: &str,
    total_seconds: i64,
    pages_read: i64,
    total_pages: Option<i64>,
    last_read_at: Option<i64>,
) -> i64 {
    let status = if total_pages.is_some_and(|total| pages_read >= total) {
        "finished"
    } else {
        "reading"
    };
    con.execute(
        "INSERT INTO books (title, author, md5, total_seconds, pages_read, total_pages, last_read_at, status, added_at) \
         VALUES (?,?,?,?,?,?,?,?,?)",
        rusqlite::params![
            title,
            author,
            md5,
            total_seconds,
            pages_read,
            total_pages,
            last_read_at,
            status,
            config::now()
        ],
    )
    .ok();
    con.last_insert_rowid()
}

fn upsert_session(
    con: &rusqlite::Connection,
    book_id: i64,
    page: i64,
    start_time: i64,
    duration: i64,
    total_pages: i64,
) {
    con.execute(
        "INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES (?,?,?,?,?) \
         ON CONFLICT(book_id, page, start_time) DO UPDATE SET duration=excluded.duration, \
         total_pages=excluded.total_pages",
        rusqlite::params![book_id, page, start_time, duration, total_pages],
    )
    .ok();
}

fn mark_finished(con: &rusqlite::Connection) {
    con.execute(
        "UPDATE books SET status='finished' \
         WHERE status='reading' AND total_pages>0 AND pages_read*100 >= total_pages*95",
        [],
    )
    .ok();
}

fn quote_url(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || "_.-~:/%#?=@[]!$&'()*+,;".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
