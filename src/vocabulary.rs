use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::http::header::ACCEPT;
use axum::http::{HeaderMap, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::annotations::splitlines;
use crate::app::AppState;
use crate::auth::{request_ctx, session_active};
use crate::books::{first_row, integer, rows, safe_next, text};
use crate::config;
use crate::db;
use crate::templates::render;

const SKIP_SECTIONS: [&str; 8] = [
    "conjugaci",
    "traducci",
    "referencias",
    "anagramas",
    "etimolog",
    "véase",
    "locuciones",
    "refranes",
];

const CONTEXT_KEEP: usize = 90;

pub async fn list(
    State(state): State<AppState>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Html<String> {
    let show = match params.get("show").map(String::as_str) {
        Some(value @ ("pending" | "learned" | "all")) => value,
        _ => "pending",
    };
    let q: String = params
        .get("q")
        .map(|value| value.trim().chars().take(100).collect())
        .unwrap_or_default();
    let mut where_clauses = Vec::new();
    let mut values: Vec<String> = Vec::new();
    if show != "all" {
        where_clauses.push("learned=?");
        values.push(if show == "learned" { "1" } else { "0" }.to_string());
    }
    if !q.is_empty() {
        where_clauses.push("(word LIKE ? OR book_title LIKE ?)");
        values.push(format!("%{q}%"));
        values.push(format!("%{q}%"));
    }
    let sql = format!(
        "SELECT * FROM vocabulary{}{} ORDER BY learned, create_time DESC, word",
        if where_clauses.is_empty() { "" } else { " WHERE " },
        where_clauses.join(" AND ")
    );
    let (words, pending, learned, studiable) = match db::open(&config::db_path()) {
        Ok(con) => {
            let mut words = con
                .prepare(&sql)
                .and_then(|stmt| rows(stmt, rusqlite::params_from_iter(values)))
                .unwrap_or_default();
            for word in &mut words {
                let (prev, next) = context_window(
                    text(word, "prev_context"),
                    text(word, "next_context"),
                );
                if let Some(map) = word.as_object_mut() {
                    map.insert("prev_context".to_string(), Value::from(prev));
                    map.insert("next_context".to_string(), Value::from(next));
                }
            }
            let counts = con
                .prepare("SELECT learned, COUNT(*) FROM vocabulary GROUP BY learned")
                .and_then(|stmt| rows(stmt, []))
                .unwrap_or_default();
            let count_of = |flag: i64| {
                counts
                    .iter()
                    .find(|row| integer(row, "learned") == Some(flag))
                    .and_then(|row| integer(row, "COUNT(*)"))
                    .unwrap_or(0)
            };
            let studiable = con
                .query_row(
                    "SELECT COUNT(*) FROM vocabulary WHERE learned=0 \
                     AND (definition IS NULL OR definition <> '')",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap_or(0);
            (words, count_of(0), count_of(1), studiable)
        }
        Err(_) => (Vec::new(), 0, 0, 0),
    };
    let context = json!({
        "words": words,
        "show": show,
        "q": q,
        "pending": pending,
        "learned": learned,
        "total": pending + learned,
        "studiable": studiable,
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
    });
    Html(render(&state.env, "vocabulary.html", context))
}

pub async fn study(
    State(state): State<AppState>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Html<String> {
    let word = params.get("word").cloned().unwrap_or_default();
    let side = match params.get("side").map(String::as_str) {
        Some(value @ ("word" | "definition")) => value,
        _ => "word",
    };
    let (queue, mut entry, skipped) = study_state(&word);
    if side == "definition" && !entry.is_null() && entry.get("definition").is_some_and(Value::is_null) {
        let current = text(&entry, "word").unwrap_or_default();
        if let Some(definition) = fetch_definition(&current).await {
            if let Ok(con) = db::open(&config::db_path()) {
                con.execute(
                    "UPDATE vocabulary SET definition=? WHERE word=?",
                    rusqlite::params![definition, current],
                )
                .ok();
            }
            entry = study_state(&current).1;
        }
    }
    let entry_word = text(&entry, "word");
    let pos = entry_word
        .as_ref()
        .and_then(|word| queue.iter().position(|item| item == word))
        .map_or(0, |index| index + 1);
    let has_definition = text(&entry, "definition").is_some_and(|definition| !definition.is_empty());
    let front = if side == "definition" && has_definition {
        "definition"
    } else {
        "word"
    };
    let prev_word = if pos > 1 {
        queue.get(pos - 2).cloned().unwrap_or_default()
    } else {
        String::new()
    };
    let next_word = if pos > 0 && pos < queue.len() {
        queue[pos].clone()
    } else if pos == 0 && !queue.is_empty() {
        queue[0].clone()
    } else {
        String::new()
    };
    let context = json!({
        "v": entry,
        "pending": queue.len(),
        "side": side,
        "front": front,
        "pos": pos,
        "total": queue.len(),
        "prev_word": prev_word,
        "next_word": next_word,
        "skipped": skipped,
        "session": session_active(&headers),
        "static_v": config::static_v(),
        "request": request_ctx(&uri),
    });
    Html(render(&state.env, "vocabulary_study.html", context))
}

fn study_state(word: &str) -> (Vec<String>, Value, i64) {
    let Ok(con) = db::open(&config::db_path()) else {
        return (Vec::new(), Value::Null, 0);
    };
    let queue: Vec<String> = con
        .prepare(
            "SELECT word FROM vocabulary WHERE learned=0 AND (definition IS NULL OR definition <> '') \
             ORDER BY create_time DESC, word",
        )
        .and_then(|stmt| rows(stmt, []))
        .unwrap_or_default()
        .iter()
        .filter_map(|row| text(row, "word"))
        .collect();
    let mut entry = lookup(&con, word);
    if entry.is_null() {
        if let Some(first) = queue.first() {
            entry = lookup(&con, first);
        }
    }
    let skipped = con
        .query_row(
            "SELECT COUNT(*) FROM vocabulary WHERE learned=0 AND definition=''",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0);
    (queue, entry, skipped)
}

fn lookup(con: &rusqlite::Connection, word: &str) -> Value {
    if word.is_empty() {
        return Value::Null;
    }
    con.prepare("SELECT * FROM vocabulary WHERE word=?")
        .and_then(|stmt| first_row(stmt, [word]))
        .ok()
        .flatten()
        .unwrap_or(Value::Null)
}

#[derive(Deserialize)]
pub struct LearnForm {
    pub word: String,
    #[serde(default = "default_learned")]
    pub learned: String,
    #[serde(default = "default_next")]
    pub next: String,
}

fn default_learned() -> String {
    "1".to_string()
}

fn default_next() -> String {
    "/vocabulary".to_string()
}

pub async fn learn(Form(form): Form<LearnForm>) -> Response {
    if form.word.is_empty() {
        return crate::books::validation_error("missing", "word", "Field required", Value::Null);
    }
    let flag = if form.learned.trim().is_empty() {
        1
    } else {
        match form.learned.trim().parse::<i64>() {
            Ok(value) => i64::from(value != 0),
            Err(_) => {
                return crate::books::validation_error(
                    "int_parsing",
                    "learned",
                    "Input should be a valid integer, unable to parse string as an integer",
                    Value::from(form.learned.trim()),
                )
            }
        }
    };
    if let Ok(con) = db::open(&config::db_path()) {
        con.execute(
            "UPDATE vocabulary SET learned=? WHERE word=?",
            rusqlite::params![flag, form.word],
        )
        .ok();
    }
    Redirect::to(&safe_next(&form.next)).into_response()
}

#[derive(Deserialize)]
pub struct DefineForm {
    pub word: String,
    #[serde(default = "default_next")]
    pub next: String,
}

pub async fn define(headers: HeaderMap, Form(form): Form<DefineForm>) -> Response {
    if form.word.is_empty() {
        return crate::books::validation_error("missing", "word", "Field required", Value::Null);
    }
    let definition = fetch_definition(&form.word).await;
    if let Some(definition) = &definition {
        if let Ok(con) = db::open(&config::db_path()) {
            con.execute(
                "UPDATE vocabulary SET definition=? WHERE word=?",
                rusqlite::params![definition, form.word],
            )
            .ok();
        }
    }
    let accept = headers
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if accept.contains("application/json") {
        return axum::Json(json!({ "definition": definition })).into_response();
    }
    Redirect::to(&safe_next(&form.next)).into_response()
}

fn context_window(prev: Option<String>, next: Option<String>) -> (String, String) {
    let mut prev = prev.unwrap_or_default();
    let mut next = next.unwrap_or_default();
    let prev_chars: Vec<char> = prev.chars().collect();
    if prev_chars.len() > CONTEXT_KEEP {
        let tail: String = prev_chars[prev_chars.len() - CONTEXT_KEEP..].iter().collect();
        let tail = tail.trim_start();
        prev = format!(
            "…{}",
            match tail.split_once(' ') {
                Some((_, rest)) => rest,
                None => tail,
            }
        );
    }
    let next_chars: Vec<char> = next.chars().collect();
    if next_chars.len() > CONTEXT_KEEP {
        let head: String = next_chars[..CONTEXT_KEEP].iter().collect();
        let head = head.trim_end();
        next = format!(
            "{}…",
            match head.rsplit_once(' ') {
                Some((rest, _)) => rest,
                None => head,
            }
        );
    }
    (prev, next)
}

async fn fetch_definition(word: &str) -> Option<String> {
    let mut retry = false;
    for found in [
        wikcionario_definition(word).await,
        rae_definition(word).await,
        dictionary_definition(word).await,
    ] {
        match found {
            Some(value) if !value.is_empty() => return Some(value),
            Some(_) => {}
            None => retry = true,
        }
    }
    if retry {
        None
    } else {
        Some(String::new())
    }
}

async fn fetch(url: &str, params: &[(&str, &str)], user_agent: bool) -> Option<(u16, Vec<u8>)> {
    let mut request = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?
        .get(crate::api::upstream(url))
        .query(params);
    if user_agent {
        request = request.header("User-Agent", "athenaeum");
    }
    let response = request.send().await.ok()?;
    let status = response.status().as_u16();
    let body = response.bytes().await.ok()?.to_vec();
    Some((status, body))
}

fn parse(body: &[u8]) -> Option<Value> {
    serde_json::from_slice(body).ok()
}

async fn wikcionario_definition(word: &str) -> Option<String> {
    let (status, body) = fetch(
        "https://es.wiktionary.org/w/api.php",
        &[
            ("action", "query"),
            ("prop", "extracts"),
            ("explaintext", "1"),
            ("format", "json"),
            ("titles", word),
        ],
        true,
    )
    .await?;
    if status == 404 {
        return Some(String::new());
    }
    if status != 200 {
        return None;
    }
    let json = parse(&body)?;
    let page = json.get("query")?.get("pages")?.as_object()?.values().next()?.clone();
    match page.get("extract").and_then(Value::as_str) {
        Some(extract) => Some(wikcionario_lines(extract)),
        None => Some(String::new()),
    }
}

fn wikcionario_lines(extract: &str) -> String {
    let lines = splitlines(extract);
    let mut heading = String::new();
    let mut found: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with("==") {
            let level = line.chars().take_while(|c| *c == '=').count();
            heading = if level == 4 {
                line.trim_matches(|c| c == '=' || c == ' ').to_lowercase()
            } else {
                String::new()
            };
            continue;
        }
        if heading.is_empty()
            || SKIP_SECTIONS.iter().any(|skip| heading.starts_with(skip))
            || found.len() == 3
        {
            continue;
        }
        let Some(text) = numbered_line(line.trim()) else {
            continue;
        };
        let text = if text.chars().count() <= 25 {
            lines[index + 1..]
                .iter()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .unwrap_or("")
                .to_string()
        } else {
            text
        };
        if !text.is_empty() {
            found.push(format!("{heading}: {text}"));
        }
    }
    found.join("\n")
}

fn numbered_line(line: &str) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < chars.len() && index < 2 && chars[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    if chars.get(index) == Some(&'.') {
        index += 1;
    }
    while chars.get(index).is_some_and(|c| c.is_whitespace()) {
        index += 1;
    }
    Some(chars[index..].iter().collect())
}

async fn rae_definition(word: &str) -> Option<String> {
    let (status, body) = fetch(&format!("https://rae-api.com/api/words/{}", quote(word)), &[], false).await?;
    if status == 404 {
        return Some(String::new());
    }
    if status != 200 {
        return None;
    }
    let json = parse(&body)?;
    let meanings = json.get("data")?.get("meanings")?.as_array()?.clone();
    let mut lines = Vec::new();
    for meaning in &meanings {
        let senses = meaning.get("senses").and_then(Value::as_array);
        for sense in senses.into_iter().flatten().take(1) {
            if let Some(description) = sense.get("description").and_then(Value::as_str) {
                let labels = sense
                    .get("category_labels")
                    .and_then(Value::as_array)
                    .map(|labels| {
                        labels
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                lines.push(if labels.is_empty() {
                    description.to_string()
                } else {
                    format!("{labels}: {description}")
                });
            }
        }
    }
    Some(lines.into_iter().take(3).collect::<Vec<_>>().join("\n"))
}

async fn dictionary_definition(word: &str) -> Option<String> {
    let (status, body) = fetch(
        &format!("https://api.dictionaryapi.dev/api/v2/entries/en/{}", quote(word)),
        &[],
        false,
    )
    .await?;
    if status == 404 {
        return Some(String::new());
    }
    if status != 200 {
        return None;
    }
    let json = parse(&body)?;
    let entries = json.as_array().cloned().unwrap_or_default();
    let mut lines = Vec::new();
    for entry in &entries {
        for meaning in entry.get("meanings").and_then(Value::as_array).into_iter().flatten() {
            for definition in meaning
                .get("definitions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(1)
            {
                if let Some(body) = definition.get("definition").and_then(Value::as_str) {
                    let part = meaning.get("partOfSpeech").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("{part}: {body}").trim_start_matches(|c| c == ':' || c == ' ').to_string());
                }
            }
        }
    }
    Some(lines.into_iter().take(3).collect::<Vec<_>>().join("\n"))
}

fn quote(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for byte in word.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
