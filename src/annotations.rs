use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use chrono::TimeZone;
use rand::Rng;
use serde::Deserialize;
use serde_json::Value;

use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::books::{first_row, integer, rows, text};
use crate::config;
use crate::db;
use crate::templates::render;

pub async fn markdown(Path(book_id): Path<i64>) -> Response {
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let book = con
        .prepare("SELECT title, author FROM books WHERE id=?")
        .and_then(|stmt| first_row(stmt, [book_id]))
        .ok()
        .flatten();
    let Some(book) = book else {
        return Redirect::to("/").into_response();
    };
    let anns = con
        .prepare("SELECT * FROM annotations WHERE book_id=? ORDER BY pageno, datetime")
        .and_then(|stmt| rows(stmt, [book_id]))
        .unwrap_or_default();

    let title = text(&book, "title").unwrap_or_default();
    let mut out = vec![format!("# {title}"), String::new()];
    if let Some(author) = text(&book, "author") {
        if !author.is_empty() {
            out.push(format!("*{author}*"));
            out.push(String::new());
        }
    }
    let is_bookmark = |ann: &Value| text(ann, "type").as_deref() == Some("bookmark");
    let highlights: Vec<&Value> = anns.iter().filter(|ann| !is_bookmark(ann)).collect();
    if !highlights.is_empty() {
        out.push("## Highlights".to_string());
        out.push(String::new());
        for ann in highlights {
            out.push(format!("> {}", splitlines(&text(ann, "text").unwrap_or_default()).join("\n> ")));
            out.push(">".to_string());
            out.push(format!("> *— {}*", meta_bits(ann, " — ")));
            if let Some(note) = text(ann, "note").filter(|note| !note.is_empty()) {
                out.push(">".to_string());
                for (index, line) in splitlines(&note).into_iter().enumerate() {
                    out.push(if index == 0 {
                        format!("> **Note:** {line}")
                    } else {
                        format!("> {line}")
                    });
                }
            }
            out.push(String::new());
        }
    }
    let bookmarks: Vec<&Value> = anns.iter().filter(|ann| is_bookmark(ann)).collect();
    if !bookmarks.is_empty() {
        out.push("## Bookmarks".to_string());
        out.push(String::new());
        for ann in bookmarks {
            out.push(format!("- {}", meta_bits(ann, " · ")));
            if let Some(note) = text(ann, "note").filter(|note| !note.is_empty()) {
                for (index, line) in splitlines(&note).into_iter().enumerate() {
                    out.push(format!(
                        "  {}",
                        if index == 0 {
                            format!("**Note:** {line}")
                        } else {
                            line.to_string()
                        }
                    ));
                }
            }
            out.push(String::new());
        }
    }
    let body = format!("{}\n", out.join("\n").trim_end());
    (
        StatusCode::OK,
        [
            (CONTENT_TYPE, "text/markdown; charset=utf-8".to_string()),
            (
                CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}-annotations.md\"", filename(&title)),
            ),
        ],
        body,
    )
        .into_response()
}

pub async fn edit_form(
    State(state): State<AppState>,
    Path(book_id): Path<i64>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let book = con
        .prepare("SELECT * FROM books WHERE id=?")
        .and_then(|stmt| first_row(stmt, [book_id]))
        .ok()
        .flatten();
    let Some(book) = book else {
        return Redirect::to("/").into_response();
    };
    let annotation = con
        .prepare("SELECT * FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?")
        .and_then(|stmt| {
            first_row(
                stmt,
                [
                    book_id.to_string(),
                    params.get("datetime").cloned().unwrap_or_default(),
                    params.get("page_ref").cloned().unwrap_or_default(),
                ],
            )
        })
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    let context = serde_json::json!({
        "b": book,
        "a": annotation,
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
    });
    Html(render(&state.env, "annotation_edit.html", context)).into_response()
}

#[derive(Deserialize)]
pub struct SaveForm {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub pageno: String,
    #[serde(default)]
    pub chapter: String,
    #[serde(default)]
    pub datetime: String,
    #[serde(default)]
    pub page_ref: String,
}

pub async fn save(Path(book_id): Path<i64>, Form(form): Form<SaveForm>) -> Response {
    let text_value = trimmed(&form.text);
    let note = trimmed(&form.note);
    let chapter = trimmed(&form.chapter);
    let pageno = if form.pageno.trim().chars().all(|c| c.is_ascii_digit()) && !form.pageno.trim().is_empty() {
        form.pageno.trim().parse::<i64>().ok()
    } else {
        None
    };
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let anchor = if !form.datetime.is_empty() && !form.page_ref.is_empty() {
        let row = con
            .prepare("SELECT type, text FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?")
            .and_then(|stmt| {
                first_row(
                    stmt,
                    [book_id.to_string(), form.datetime.clone(), form.page_ref.clone()],
                )
            })
            .ok()
            .flatten();
        let Some(row) = row else {
            return Redirect::to(&format!("/books/{book_id}#highlights")).into_response();
        };
        let bookmark = text(&row, "type").as_deref() == Some("bookmark");
        let value = if bookmark { text(&row, "text") } else { text_value.clone() };
        con.execute(
            "UPDATE annotations SET text=?, note=?, chapter=?, pageno=? \
             WHERE book_id=? AND datetime=? AND page_ref=?",
            rusqlite::params![
                value,
                note,
                chapter,
                pageno,
                book_id,
                form.datetime,
                form.page_ref
            ],
        )
        .ok();
        if bookmark {
            "bookmarks"
        } else {
            "highlights"
        }
    } else {
        let kind = manual_type(&text_value, &note);
        let mut token = [0u8; 6];
        rand::thread_rng().fill(&mut token);
        let stamp = chrono::Local
            .timestamp_opt(config::now(), 0)
            .single()
            .map(|stamp| stamp.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        insert(
            &con,
            book_id,
            &serde_json::json!({
                "datetime": stamp,
                "page": format!("m:{}", hex::encode(token)),
                "type": kind,
                "text": text_value,
                "note": note,
                "chapter": chapter,
                "pageno": pageno,
            }),
        );
        if kind == "bookmark" {
            "bookmarks"
        } else {
            "highlights"
        }
    };
    Redirect::to(&format!("/books/{book_id}#{anchor}")).into_response()
}

#[derive(Deserialize)]
pub struct DeleteForm {
    pub datetime: String,
    pub page_ref: String,
}

pub async fn delete(Path(book_id): Path<i64>, Form(form): Form<DeleteForm>) -> Response {
    for (field, value) in [("datetime", &form.datetime), ("page_ref", &form.page_ref)] {
        if value.is_empty() {
            return crate::books::validation_error("missing", field, "Field required", Value::Null);
        }
    }
    let con = match db::open(&config::db_path()) {
        Ok(con) => con,
        Err(error) => return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    };
    let kind = con
        .prepare("SELECT type FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?")
        .and_then(|stmt| {
            first_row(
                stmt,
                [book_id.to_string(), form.datetime.clone(), form.page_ref.clone()],
            )
        })
        .ok()
        .flatten()
        .and_then(|row| text(&row, "type"));
    con.execute(
        "DELETE FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?",
        [book_id.to_string(), form.datetime, form.page_ref],
    )
    .ok();
    let anchor = if kind.as_deref() == Some("bookmark") {
        "bookmarks"
    } else {
        "highlights"
    };
    Redirect::to(&format!("/books/{book_id}#{anchor}")).into_response()
}

pub(crate) fn insert(con: &rusqlite::Connection, book_id: i64, ann: &Value) {
    let page_ref = match ann.get("page") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => (if *flag { "True" } else { "False" }).to_string(),
        _ => "None".to_string(),
    };
    con.execute(
        "INSERT INTO annotations (book_id, datetime, page_ref, type, text, note, chapter, pageno, total_pages, color) \
         VALUES (?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(book_id, datetime, page_ref) DO UPDATE SET \
         type=excluded.type, text=excluded.text, note=excluded.note, chapter=excluded.chapter, color=excluded.color",
        rusqlite::params![
            book_id,
            text(ann, "datetime"),
            page_ref,
            text(ann, "type").unwrap_or_default(),
            text(ann, "text"),
            text(ann, "note"),
            text(ann, "chapter"),
            integer(ann, "pageno"),
            integer(ann, "total_pages"),
            text(ann, "color")
        ],
    )
    .ok();
}

fn trimmed(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn manual_type(text_value: &Option<String>, note: &Option<String>) -> &'static str {
    if text_value.is_none() && note.is_none() {
        "bookmark"
    } else if note.is_some() {
        "note"
    } else {
        "highlight"
    }
}

fn meta_bits(ann: &Value, separator: &str) -> String {
    let mut bits = Vec::new();
    if let Some(chapter) = text(ann, "chapter").filter(|chapter| !chapter.is_empty()) {
        bits.push(chapter);
    }
    bits.push(format!(
        "p. {}",
        integer(ann, "pageno").map_or_else(|| "?".to_string(), |page| page.to_string())
    ));
    bits.join(separator)
}

pub(crate) fn splitlines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                out.push(&text[start..index]);
                index += 1;
                start = index;
            }
            b'\r' => {
                out.push(&text[start..index]);
                index += if bytes.get(index + 1) == Some(&b'\n') { 2 } else { 1 };
                start = index;
            }
            _ => index += 1,
        }
    }
    if start < bytes.len() {
        out.push(&text[start..]);
    }
    if out.is_empty() {
        out.push("");
    }
    out
}

fn filename(title: &str) -> String {
    let mut out = String::new();
    let mut separator = false;
    for c in title.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            if separator && !out.is_empty() {
                out.push('_');
            }
            separator = false;
            out.push(c);
        } else {
            separator = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "annotations".to_string()
    } else {
        trimmed.to_string()
    }
}
