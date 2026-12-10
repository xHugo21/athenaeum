use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::{Html, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::config;
use crate::db::{self, SCHEMA};
use crate::templates;

const MAX_ROWS: usize = 100;
const MAX_TURNS: usize = 6;

#[derive(Deserialize)]
pub struct AskRequest {
    #[serde(default)]
    q: String,
    #[serde(default)]
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
struct Turn {
    #[serde(default)]
    q: String,
    #[serde(default)]
    sql: String,
    #[serde(default)]
    answer: String,
}

pub async fn page(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Html<String> {
    let context = json!({
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
        "configured": configured(),
    });
    Html(templates::render(&state.env, "chat.html", context))
}

pub async fn ask(Json(request): Json<AskRequest>) -> Json<Value> {
    let question = request.q.trim().to_string();
    if question.is_empty() {
        return Json(json!({ "error": "Ask something first." }));
    }
    if !configured() {
        return Json(json!({ "error": "The AI endpoint is not configured. Set ATHENAEUM_AI_URL and ATHENAEUM_AI_MODEL, then restart." }));
    }
    let turns: Vec<&Turn> = request.turns.iter().rev().take(MAX_TURNS).collect::<Vec<_>>().into_iter().rev().collect();

    let mut messages = vec![json!({"role": "system", "content": format!("You turn questions about a reading tracker into one SQLite query. Return only the query: a single SELECT (or WITH ... SELECT), no markdown, no explanation, no semicolon. Timestamps are unix seconds, days are YYYY-MM-DD strings. Schema:\n{SCHEMA}")})];
    for turn in &turns {
        if !turn.q.is_empty() {
            messages.push(json!({"role": "user", "content": clip(&turn.q, 300)}));
        }
        if !turn.sql.is_empty() {
            messages.push(json!({"role": "assistant", "content": clip(&turn.sql, 600)}));
        }
    }
    messages.push(json!({"role": "user", "content": question}));
    let reply = match chat(messages).await {
        Ok(reply) => reply,
        Err(error) => return Json(json!({ "error": error })),
    };
    let sql = extract_sql(&reply);
    if !is_safe_select(&sql) {
        return Json(json!({ "error": "The AI did not return a query I am allowed to run." }));
    }
    let (columns, rows) = match run_query(&sql) {
        Ok(result) => result,
        Err(error) => return Json(json!({ "error": format!("The query failed: {error}") })),
    };

    let mut prose = vec![json!({"role": "system", "content": format!("You answer questions about the user's reading data. Answer in the language of the question, in one or two short sentences, using only the rows provided. Do not mention SQL. The user's books (never recommend a book from this list; prefer their tbr queue or something new):\n{}", library())})];
    for turn in &turns {
        if !turn.q.is_empty() && !turn.answer.is_empty() {
            prose.push(json!({"role": "user", "content": clip(&turn.q, 300)}));
            prose.push(json!({"role": "assistant", "content": clip(&turn.answer, 500)}));
        }
    }
    prose.push(json!({"role": "user", "content": format!("{question}\n\nRows:\n{}", Value::Array(prompt_rows(&rows)))}));
    let answer = chat(prose).await.ok();

    Json(json!({
        "answer": answer,
        "sql": sql,
        "columns": columns,
        "rows": rows,
    }))
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn configured() -> bool {
    !config::ai_url().is_empty() && !config::ai_model().is_empty()
}

pub fn extract_sql(text: &str) -> String {
    let body = match text.split_once("```") {
        Some((_, rest)) => rest.split("```").next().unwrap_or(rest),
        None => text,
    };
    let mut sql = body.trim().to_string();
    let lower = sql.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("sql") {
        if rest.starts_with('\n') || rest.starts_with('\r') {
            sql = sql[3..].trim().to_string();
        }
    }
    sql.trim_end_matches(';').trim().to_string()
}

pub fn is_safe_select(sql: &str) -> bool {
    if sql.contains(';') {
        return false;
    }
    let lower = sql.trim_start().to_ascii_lowercase();
    lower.starts_with("select") || lower.starts_with("with")
}

pub fn run_query(sql: &str) -> rusqlite::Result<(Vec<String>, Vec<Vec<Value>>)> {
    let con = db::open()?;
    con.execute_batch("PRAGMA query_only=ON")?;
    let mut stmt = con.prepare(sql)?;
    let columns: Vec<String> = stmt.column_names().iter().map(|name| name.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(columns.len());
        for i in 0..columns.len() {
            cells.push(match row.get_ref(i)? {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(n) => json!(n),
                rusqlite::types::ValueRef::Real(n) => json!(n),
                rusqlite::types::ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                rusqlite::types::ValueRef::Blob(bytes) => json!(format!("{} bytes", bytes.len())),
            });
        }
        out.push(cells);
        if out.len() >= MAX_ROWS {
            break;
        }
    }
    Ok((columns, out))
}

pub fn library() -> String {
    let Ok(con) = db::open() else {
        return String::new();
    };
    let Ok(mut stmt) = con.prepare("SELECT title, COALESCE(author, ''), status FROM books ORDER BY last_read_at DESC") else {
        return String::new();
    };
    let Ok(lines) = stmt.query_map([], |row| {
        let title: String = row.get(0)?;
        let author: String = row.get(1)?;
        let status: String = row.get(2)?;
        Ok(if author.is_empty() {
            format!("- {title} ({status})")
        } else {
            format!("- {title} — {author} ({status})")
        })
    }) else {
        return String::new();
    };
    let mut lines: Vec<String> = lines.flatten().collect();
    let hidden = lines.len().saturating_sub(500);
    lines.truncate(500);
    if hidden > 0 {
        lines.push(format!("- … and {hidden} more"));
    }
    lines.join("\n")
}

fn prompt_rows(rows: &[Vec<Value>]) -> Vec<Value> {
    rows.iter()
        .take(30)
        .map(|row| {
            Value::Array(
                row.iter()
                    .map(|value| match value.as_str() {
                        Some(text) if text.chars().count() > 200 => {
                            json!(text.chars().take(200).collect::<String>())
                        }
                        _ => value.clone(),
                    })
                    .collect(),
            )
        })
        .collect()
}

async fn chat(messages: Vec<Value>) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|error| format!("The AI endpoint is unreachable: {error}"))?;
    let mut request = client
        .post(crate::api::upstream(&config::ai_url()))
        .json(&json!({"model": config::ai_model(), "messages": messages}));
    let key = config::ai_api_key();
    if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("The AI endpoint is unreachable: {error}"))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|error| format!("The AI endpoint returned invalid JSON: {error}"))?;
    if !status.is_success() {
        let message = body.pointer("/message")
            .or_else(|| body.pointer("/detail"))
            .or_else(|| body.pointer("/error/message"))
            .or_else(|| body.pointer("/error"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| body.to_string());
        return Err(format!("The AI endpoint returned {status}: {message}"));
    }
    body.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "The AI response did not contain an answer.".to_string())
}
