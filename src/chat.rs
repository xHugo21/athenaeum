use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::{Html, Json};
use serde::Deserialize;
use serde_json::{json, Value};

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
    let mut queries: Vec<(String, Vec<String>, Vec<Vec<Value>>)> = Vec::new();
    let mut recommended: Option<(String, String, Vec<Value>)> = None;
    let mut input = 0;
    let mut output = 0;
    for _ in 0..MAX_STEPS {
        let (message, step_in, step_out) = match chat(&messages).await {
            Ok(reply) => reply,
            Err(error) => return Json(json!({ "error": error })),
        };
        input += step_in;
        output += step_out;
        let calls = message["tool_calls"].as_array().cloned().unwrap_or_default();
        let content = message["content"].as_str().unwrap_or_default().trim().to_string();
        if calls.is_empty() {
            answer = (!content.is_empty()).then_some(content);
            break;
        }
        messages.push(json!({"role": "assistant", "content": message["content"], "tool_calls": calls}));
        for call in &calls {
            let (payload, query) = run_tool(call, &mut recommended).await;
            if let Some(query) = query {
                if queries.last().map(|last| last.0.as_str()) != Some(query.0.as_str()) {
                    queries.push(query);
                }
            }
            messages.push(json!({"role": "tool", "tool_call_id": call["id"], "content": payload}));
        }
    }

    let Some(answer) = answer else {
        return Json(json!({ "error": "The AI ran out of queries without answering. Try asking something narrower." }));
    };
    let queries: Vec<Value> = queries
        .iter()
        .map(|(sql, columns, rows)| {
            json!({ "sql": sql, "columns": columns, "rows": rows, "links": book_links(sql, columns) })
        })
        .collect();
    let catalogue = match recommended {
        Some((action, book, books)) => json!({ "action": action, "book": book, "books": books }),
        None => Value::Null,
    };
    Json(json!({
        "answer": answer,
        "queries": queries,
        "catalogue": catalogue,
        "usage": { "input": input, "output": output },
    }))
}

fn system_prompt() -> String {
    format!(
        "You answer questions about the user's reading data. You start with no data of your own: call the query tool whenever a question is about the user's library, reading or pages. Reply in the language of the question, in one or two short sentences, using only what the tool returned. Do not mention SQL. Timestamps are unix seconds, days are YYYY-MM-DD strings. When the user asks for recommendations, query `books` and `tbr` first and suggest nothing that is already in either list. When a hardcover tool is offered, use it for any book outside the user's library instead of guessing: action 'details' for edition data such as pages, action 'similar' for what to read next. Say when a number comes from the catalogue rather than from a copy the user owns, and never present your own picks as if they came from the catalogue; if it came back empty, say so and only then fall back to what you know. Rank its neighbours against the user's ratings and labels and drop the ones that do not fit, since it sorts by shelf, not by taste. Schema:\n{SCHEMA}"
    )
}

fn tools() -> Value {
    let mut list = vec![json!({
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

async fn run_tool(
    call: &Value,
    recommended: &mut Option<(String, String, Vec<Value>)>,
) -> (String, Option<(String, Vec<String>, Vec<Vec<Value>>)>) {
    let arguments = match &call["function"]["arguments"] {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        arguments => arguments.clone(),
    };
    if call["function"]["name"].as_str() == Some("hardcover") {
        return (lookup(&arguments, recommended).await, None);
    }
    let sql = arguments["sql"].as_str().unwrap_or_default().trim().to_string();
    if !is_safe_select(&sql) {
        return (json!({"error": "Not runnable here. Pass one SELECT (or WITH ... SELECT) statement, without a semicolon."}).to_string(), None);
    }
    match run_query(&sql) {
        Ok((columns, rows)) => (tool_payload(&columns, &rows).to_string(), Some((sql, columns, rows))),
        Err(error) => (json!({ "error": error.to_string() }).to_string(), None),
    }
}

async fn lookup(arguments: &Value, found: &mut Option<(String, String, Vec<Value>)>) -> String {
    if found.is_some() {
        return json!({ "error": "One catalogue lookup per answer. Work with what you already have." }).to_string();
    }
    let book = arguments["book"].as_str().unwrap_or_default().trim().to_string();
    if book.is_empty() {
        return json!({ "error": "Pass the title of the book to look up." }).to_string();
    }
    let action = arguments["action"].as_str().unwrap_or("similar").to_string();
    if action == "details" {
        return match hardcover::details(&book).await {
            Some(detail) => {
                let rows = vec![detail.clone()];
                let payload = json!({ "book": detail }).to_string();
                *found = Some((action, book, rows));
                payload
            }
            None => nothing_in_the_catalogue(),
        };
    }
    match hardcover::similar(&book).await {
        Some(books) => {
            let payload = json!({ "books": books }).to_string();
            *found = Some((action, book, books));
            payload
        }
        None => nothing_in_the_catalogue(),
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

async fn chat(messages: &[Value]) -> Result<(Value, i64, i64), String> {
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
        .map(|message| (message, tokens(&body, "prompt_tokens", "input_tokens"), tokens(&body, "completion_tokens", "output_tokens")))
        .ok_or_else(|| "The AI response did not contain an answer.".to_string())
}

fn tokens(body: &Value, first: &str, second: &str) -> i64 {
    body.pointer(&format!("/usage/{first}"))
        .or_else(|| body.pointer(&format!("/usage/{second}")))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}
