use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Json, Response};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc::{self, Sender};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::config;
use crate::db::{self, SCHEMA};
use crate::hardcover;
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

pub async fn ask(Json(request): Json<AskRequest>) -> Response {
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(start(request.q.trim().to_string(), request.turns, tx));
    let events = ReceiverStream::new(rx)
        .map(|event| Ok::<_, Infallible>(Event::default().data(event.to_string())));
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}

async fn start(question: String, turns: Vec<Turn>, tx: Sender<Value>) {
    if question.is_empty() {
        return stop(&tx, "Ask something first.").await;
    }
    if !config::ai_enabled() {
        return stop(&tx, "The AI endpoint is not configured. Set ATHENAEUM_AI_URL, ATHENAEUM_AI_MODEL and ATHENAEUM_AI_API_KEY, then restart.").await;
    }
    let mut messages = vec![json!({"role": "system", "content": system_prompt()})];
    let turns: Vec<&Turn> = turns.iter().rev().take(MAX_TURNS).collect::<Vec<_>>().into_iter().rev().collect();
    for turn in &turns {
        if !turn.q.is_empty() && !turn.answer.is_empty() {
            messages.push(json!({"role": "user", "content": clip(&turn.q, 300)}));
            messages.push(json!({"role": "assistant", "content": clip(&turn.answer, 500)}));
        }
    }
    messages.push(json!({"role": "user", "content": question}));

    let mut found = false;
    let mut input = 0;
    let mut output = 0;
    let mut answered = false;
    for _ in 0..MAX_STEPS {
        let (content, calls, step_in, step_out) = match streamed(&messages, &tx).await {
            Ok(reply) => reply,
            Err(error) => return stop(&tx, &error).await,
        };
        input += step_in;
        output += step_out;
        if calls.is_empty() {
            if content.trim().is_empty() {
                return stop(&tx, "The AI answered with nothing. Try asking again.").await;
            }
            answered = true;
            break;
        }
        let said = (!content.is_empty()).then(|| json!(content));
        messages.push(json!({"role": "assistant", "content": said, "tool_calls": calls}));
        for call in &calls {
            let (payload, event) = run_tool(call, &mut found).await;
            if let Some(event) = event {
                tx.send(event).await.ok();
            }
            messages.push(json!({"role": "tool", "tool_call_id": call["id"], "content": payload}));
        }
    }
    if !answered {
        return stop(&tx, "The AI ran out of queries without answering. Try asking something narrower.").await;
    }
    tx.send(json!({"type": "usage", "input": input, "output": output})).await.ok();
    tx.send(json!({"type": "done"})).await.ok();
}

async fn stop(tx: &Sender<Value>, message: &str) {
    tx.send(json!({"type": "error", "message": message})).await.ok();
}

fn system_prompt() -> String {
    "You answer questions about the user's reading. Reply in the language of the question.".to_string()
}

fn tools() -> Value {
    let mut list = vec![json!({
        "type": "function",
        "function": {
            "name": "query",
            "description": format!(
                "Run one read-only SQLite query against the reading tracker and get its rows back, at most 100. Use it for anything about the user's library instead of guessing their data. Timestamps are unix seconds, days are YYYY-MM-DD strings. Schema:\n{SCHEMA}"
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "A single SELECT (or WITH ... SELECT) statement, no semicolon." }
                },
                "required": ["sql"]
            }
        }
    })];
    if hardcover::enabled() {
        list.push(json!({
            "type": "function",
            "function": {
                "name": "hardcover",
                "description": "Look a book up in Hardcover's reader catalogue. action 'similar' returns the books its readers shelve next to it, which sorts by shelf rather than by taste; action 'details' returns its edition data: pages, year, rating and votes. Use it for any book outside the user's library instead of guessing, say when a number comes from the catalogue rather than from a copy the user owns, and if it comes back empty say so instead of inventing. Skip anything already in their library. One call per answer, at most.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["similar", "details"] },
                        "book": { "type": "string", "description": "Title of the book, with the author after it if it helps: 'Don Quixote Cervantes'." }
                    },
                    "required": ["action", "book"]
                }
            }
        }));
    }
    json!(list)
}

async fn run_tool(call: &Value, found: &mut bool) -> (String, Option<Value>) {
    let arguments = match &call["function"]["arguments"] {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        arguments => arguments.clone(),
    };
    if call["function"]["name"].as_str() == Some("hardcover") {
        return lookup(&arguments, found).await;
    }
    let sql = arguments["sql"].as_str().unwrap_or_default().trim().to_string();
    if !is_safe_select(&sql) {
        let message = "Not runnable here. Pass one SELECT (or WITH ... SELECT) statement, without a semicolon.";
        return (json!({ "error": message }).to_string(), Some(json!({"type": "query", "sql": sql, "error": message})));
    }
    match run_query(&sql) {
        Ok((columns, rows)) => {
            let payload = tool_payload(&columns, &rows).to_string();
            let links = book_links(&sql, &columns);
            (payload, Some(json!({"type": "query", "sql": sql, "columns": columns, "rows": rows, "links": links})))
        }
        Err(error) => {
            let message = error.to_string();
            (json!({ "error": message }).to_string(), Some(json!({"type": "query", "sql": sql, "error": message})))
        }
    }
}

async fn lookup(arguments: &Value, found: &mut bool) -> (String, Option<Value>) {
    if *found {
        return (json!({ "error": "One catalogue lookup per answer. Work with what you already have." }).to_string(), None);
    }
    let book = arguments["book"].as_str().unwrap_or_default().trim().to_string();
    if book.is_empty() {
        return (json!({ "error": "Pass the title of the book to look up." }).to_string(), None);
    }
    *found = true;
    let action = arguments["action"].as_str().unwrap_or("similar").to_string();
    let empty = Some(json!({"type": "catalogue", "action": action, "book": book, "error": "The catalogue has nothing for that title."}));
    if action == "details" {
        return match hardcover::details(&book).await {
            Some(detail) => {
                let books = vec![detail.clone()];
                (json!({ "book": detail }).to_string(), Some(json!({"type": "catalogue", "action": action, "book": book, "books": books})))
            }
            None => (nothing_in_the_catalogue(), empty),
        };
    }
    match hardcover::similar(&book).await {
        Some(books) => (json!({ "books": books }).to_string(), Some(json!({"type": "catalogue", "action": action, "book": book, "books": books}))),
        None => (nothing_in_the_catalogue(), empty),
    }
}

fn nothing_in_the_catalogue() -> String {
    json!({ "error": "The catalogue has nothing for that title. Answer from your own knowledge and say the catalogue came back empty." }).to_string()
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

fn book_links(sql: &str, columns: &[String]) -> Vec<String> {
    // ponytail: reads the table off the SQL text, so `from main.books` links nothing
    let flat = sql.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    let from_books = flat.contains("from books") || flat.contains("join books");
    columns
        .iter()
        .filter(|column| {
            let name = column.to_ascii_lowercase();
            name == "book_id" || (from_books && name == "id")
        })
        .cloned()
        .collect()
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

async fn streamed(messages: &[Value], tx: &Sender<Value>) -> Result<(String, Vec<Value>, i64, i64), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|error| format!("The AI endpoint is unreachable: {error}"))?;
    let mut request = client
        .post(crate::api::upstream(&config::ai_url()))
        .json(&json!({
            "model": config::ai_model(),
            "messages": messages,
            "tools": tools(),
            "stream": true,
            "stream_options": { "include_usage": true },
        }));
    let key = config::ai_api_key();
    if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    let mut response = request
        .send()
        .await
        .map_err(|error| format!("The AI endpoint is unreachable: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let message = parsed.pointer("/message")
            .or_else(|| parsed.pointer("/detail"))
            .or_else(|| parsed.pointer("/error/message"))
            .or_else(|| parsed.pointer("/error"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or(body);
        return Err(format!("The AI endpoint returned {status}: {message}"));
    }

    let mut buffer = String::new();
    let mut content = String::new();
    let mut calls: Vec<Value> = Vec::new();
    let mut input = 0;
    let mut output = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("The AI stream broke: {error}"))?
    {
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(end) = buffer.find('\n') {
            let line = buffer[..end].trim_end_matches('\r').to_string();
            buffer.drain(..=end);
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            let Ok(delta) = serde_json::from_str::<Value>(data.trim()) else { continue };
            if delta.get("usage").is_some_and(|usage| !usage.is_null()) {
                input = tokens(&delta, "prompt_tokens", "input_tokens");
                output = tokens(&delta, "completion_tokens", "output_tokens");
            }
            let delta = delta.pointer("/choices/0/delta").cloned().unwrap_or(Value::Null);
            let reasoning = delta.get("reasoning_content").or_else(|| delta.get("reasoning")).and_then(Value::as_str);
            if let Some(text) = reasoning {
                if !text.is_empty() {
                    tx.send(json!({"type": "reasoning", "text": text})).await.ok();
                }
            }
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                if !text.is_empty() {
                    content.push_str(text);
                    tx.send(json!({"type": "answer", "text": text})).await.ok();
                }
            }
            if let Some(parts) = delta.get("tool_calls").and_then(Value::as_array) {
                for part in parts {
                    merge(&mut calls, part);
                }
            }
        }
    }
    Ok((content, calls, input, output))
}

fn merge(calls: &mut Vec<Value>, part: &Value) {
    let index = part["index"].as_u64().unwrap_or(0) as usize;
    while calls.len() <= index {
        calls.push(json!({"id": "", "type": "function", "function": {"name": "", "arguments": ""}}));
    }
    let call = &mut calls[index];
    if let Some(id) = part["id"].as_str() {
        if !id.is_empty() {
            call["id"] = json!(id);
        }
    }
    if let Some(name) = part.pointer("/function/name").and_then(Value::as_str) {
        if !name.is_empty() {
            call["function"]["name"] = json!(name);
        }
    }
    if let Some(piece) = part.pointer("/function/arguments").and_then(Value::as_str) {
        let joined = format!("{}{}", call["function"]["arguments"].as_str().unwrap_or_default(), piece);
        call["function"]["arguments"] = json!(joined);
    }
}

fn tokens(body: &Value, first: &str, second: &str) -> i64 {
    body.pointer(&format!("/usage/{first}"))
        .or_else(|| body.pointer(&format!("/usage/{second}")))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}
