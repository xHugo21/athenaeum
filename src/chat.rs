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
const MAX_PROMPT_ROWS: usize = 30;
const MAX_TURNS: usize = 6;
const MAX_STEPS: usize = 4;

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
    answer: String,
}

pub async fn page(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Html<String> {
    let context = json!({
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
    });
    Html(templates::render(&state.env, "chat.html", context))
}

pub async fn ask(Json(request): Json<AskRequest>) -> Json<Value> {
    let question = request.q.trim().to_string();
    if question.is_empty() {
        return Json(json!({ "error": "Ask something first." }));
    }
    if !config::ai_enabled() {
        return Json(json!({ "error": "The AI endpoint is not configured. Set ATHENAEUM_AI_URL, ATHENAEUM_AI_MODEL and ATHENAEUM_AI_API_KEY, then restart." }));
    }
    let turns: Vec<&Turn> = request.turns.iter().rev().take(MAX_TURNS).collect::<Vec<_>>().into_iter().rev().collect();

    let mut messages = vec![json!({"role": "system", "content": system_prompt()})];
    for turn in &turns {
        if !turn.q.is_empty() && !turn.answer.is_empty() {
            messages.push(json!({"role": "user", "content": clip(&turn.q, 300)}));
            messages.push(json!({"role": "assistant", "content": clip(&turn.answer, 500)}));
        }
    }
    messages.push(json!({"role": "user", "content": question}));

    let mut answer = None;
    let mut ran = None;
    for _ in 0..MAX_STEPS {
        let message = match chat(&messages).await {
            Ok(message) => message,
            Err(error) => return Json(json!({ "error": error })),
        };
        let calls = message["tool_calls"].as_array().cloned().unwrap_or_default();
        let content = message["content"].as_str().unwrap_or_default().trim().to_string();
        if calls.is_empty() {
            answer = (!content.is_empty()).then_some(content);
            break;
        }
        messages.push(json!({"role": "assistant", "content": message["content"], "tool_calls": calls}));
        for call in &calls {
            let (payload, query) = run_tool(call);
            if query.is_some() {
                ran = query;
            }
            messages.push(json!({"role": "tool", "tool_call_id": call["id"], "content": payload}));
        }
    }

    let Some(answer) = answer else {
        return Json(json!({ "error": "The AI ran out of queries without answering. Try asking something narrower." }));
    };
    let (sql, columns, rows) = match ran {
        Some((sql, columns, rows)) => (json!(sql), json!(columns), json!(rows)),
        None => (Value::Null, json!([]), json!([])),
    };
    Json(json!({
        "answer": answer,
        "sql": sql,
        "columns": columns,
        "rows": rows,
    }))
}

fn system_prompt() -> String {
    format!(
        "You answer questions about the user's reading data. Call the query tool when you need numbers or rows; skip it when the answer is already here. Reply in the language of the question, in one or two short sentences, using only what you got back. Do not mention SQL. Timestamps are unix seconds, days are YYYY-MM-DD strings. When the user asks for recommendations, query `books` and `tbr` first and suggest nothing that is already in either list. Schema:\n{SCHEMA}\nThe user's books:\n{}",
        library()
    )
}

fn tools() -> Value {
    json!([{
        "type": "function",
        "function": {
            "name": "query",
            "description": "Run one read-only SQLite query against the reading tracker and get its rows back.",
            "parameters": {
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "A single SELECT (or WITH ... SELECT) statement, no semicolon." }
                },
                "required": ["sql"]
            }
        }
    }])
}

fn run_tool(call: &Value) -> (String, Option<(String, Vec<String>, Vec<Vec<Value>>)>) {
    let arguments = match &call["function"]["arguments"] {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        arguments => arguments.clone(),
    };
    let sql = arguments["sql"].as_str().unwrap_or_default().trim().to_string();
    if !is_safe_select(&sql) {
        return (json!({"error": "Not runnable here. Pass one SELECT (or WITH ... SELECT) statement, without a semicolon."}).to_string(), None);
    }
    match run_query(&sql) {
        Ok((columns, rows)) => (tool_payload(&columns, &rows).to_string(), Some((sql, columns, rows))),
        Err(error) => (json!({ "error": error.to_string() }).to_string(), None),
    }
}

fn tool_payload(columns: &[String], rows: &[Vec<Value>]) -> Value {
    let shown: Vec<Value> = rows
        .iter()
        .take(MAX_PROMPT_ROWS)
        .map(|row| json!(row.iter().map(cell).collect::<Vec<_>>()))
        .collect();
    let mut payload = json!({ "columns": columns, "rows": shown });
    if rows.len() >= MAX_ROWS {
        payload["note"] = json!("only the first 100 rows came back; aggregate in SQL for totals");
    } else if rows.len() > MAX_PROMPT_ROWS {
        payload["note"] = json!(format!("only {MAX_PROMPT_ROWS} of {} rows are shown", rows.len()));
    }
    payload
}

fn cell(value: &Value) -> Value {
    match value.as_str() {
        Some(text) if text.chars().count() > 200 => json!(format!("{}…", clip(text, 200))),
        _ => value.clone(),
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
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

async fn chat(messages: &[Value]) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|error| format!("The AI endpoint is unreachable: {error}"))?;
    let mut request = client
        .post(crate::api::upstream(&config::ai_url()))
        .json(&json!({"model": config::ai_model(), "messages": messages, "tools": tools()}));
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
    body.pointer("/choices/0/message")
        .cloned()
        .ok_or_else(|| "The AI response did not contain an answer.".to_string())
}
