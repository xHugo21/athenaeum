use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::config;
use crate::db;
use crate::templates;

#[derive(Deserialize)]
pub struct TbrForm {
    pub title: String,
    pub author: Option<String>,
}

pub async fn list(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Html<String> {
    let books = list_books().unwrap_or_default();
    let context = json!({
        "books": books,
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
    });
    Html(templates::render(&state.env, "tbr.html", context))
}

fn list_books() -> rusqlite::Result<Vec<Value>> {
    let con = db::open(&config::db_path())?;
    let mut stmt = con.prepare("SELECT * FROM tbr ORDER BY added_at DESC, id DESC")?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let title: String = row.get(1)?;
        let author: Option<String> = row.get(2)?;
        let added_at: i64 = row.get(3)?;
        out.push(json!({
            "id": id,
            "title": title,
            "author": author,
            "added_at": added_at,
        }));
    }
    Ok(out)
}

pub async fn add(Form(form): Form<TbrForm>) -> Response {
    if form.title.is_empty() {
        return crate::books::validation_error("missing", "title", "Field required", Value::Null);
    }
    let title = form.title.trim().to_string();
    if !title.is_empty() {
        let author = form
            .author
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Ok(con) = db::open(&config::db_path()) {
            con.execute(
                "INSERT INTO tbr (title, author, added_at) VALUES (?,?,?)",
                (title, author, config::now()),
            )
            .ok();
        }
    }
    Redirect::to("/tbr").into_response()
}

pub async fn delete(Path(book_id): Path<i64>) -> Response {
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute("DELETE FROM tbr WHERE id=?", [book_id]).ok();
    }
    Redirect::to("/tbr").into_response()
}
