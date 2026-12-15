use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

use athenaeum::{app, db, lifespan};

const FIRST: &str = "which book did I rate highest";
const SECOND: &str = "and how many pages";
const BROKEN: &str = "give me the rating in a column that does not exist";
const CHATTY: &str = "hello there";
const MULTI: &str = "what am I reading and what is next";
const ANSWER: &str = "Your highest rated book is Piranesi.";
const GREETING: &str = "Hello. Ask me about your library.";
const GOOD_SQL: &str = "SELECT title, rating FROM books ORDER BY rating DESC";
const BOOKS_SQL: &str = "SELECT id, title, rating FROM books";
const TBR_SQL: &str = "SELECT id, title FROM tbr";
const RECOMMEND: &str = "something like piranesi";
const PAGES: &str = "how many pages is don quixote";
const PAGES_ANSWER: &str = "The catalogue lists Don Quixote at 863 pages.";
const RECOMMENDED: &str = "Try The Fifth Season, by N. K. Jemisin.";
const NEIGHBOUR: &str = "The Fifth Season";
const PENSANDO: &str = "shelf first, then the queue";
const NOTE: &str = "Checking your shelf, then your queue.";

fn tool_call(sql: &str) -> Value {
    json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "call_1",
            "type": "function",
            "function": { "name": "query", "arguments": json!({ "sql": sql }).to_string() }
        }]
    })
}

fn catalogue_call(action: &str, book: &str) -> Value {
    json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "call_cat",
            "type": "function",
            "function": { "name": "hardcover", "arguments": json!({ "action": action, "book": book }).to_string() }
        }]
    })
}

fn offers(parsed: &Value, name: &str) -> bool {
    parsed["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"].as_str() == Some(name)))
}

fn book_api(body: &str) -> Value {
    if body.contains("search(query: $q") {
        json!({ "data": { "search": { "ids": [175280] } } })
    } else if body.contains("users_read_count") {
        json!({ "data": { "books": [{ "id": 175280, "users_read_count": 4777 }] } })
    } else if body.contains("cached_similar_book_ids") {
        json!({ "data": { "books_by_pk": { "cached_similar_book_ids": [11, 10] } } })
    } else if body.contains("books_by_pk") {
        json!({ "data": { "books_by_pk": {
            "title": "Don Quixote", "rating": 3.85, "ratings_count": 630, "release_date": "1605-01-01",
            "pages": 863, "contributions": [{ "author": { "name": "Miguel de Cervantes" } }]
        } } })
    } else {
        json!({ "data": { "books": [
            { "id": 10, "title": NEIGHBOUR, "rating": 4.32, "ratings_count": 2389, "release_date": "2015-01-01",
              "pages": 468, "contributions": [{ "author": { "name": "N. K. Jemisin" } }] },
            { "id": 11, "title": "Middlemarch", "rating": 4.22, "ratings_count": 265, "release_date": "1871-01-01",
              "pages": 880, "contributions": [{ "author": { "name": "George Eliot" } }] },
            { "id": 12, "title": "Stub", "rating": 5.0, "ratings_count": 2 }
        ] } })
    }
}

fn reply(body: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    if !parsed["tools"].as_array()?.iter().any(|tool| tool["function"]["name"].as_str() == Some("query")) {
        return None;
    }
    let messages = parsed["messages"].as_array()?;
    let said = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if said.contains(SECOND) && !(said.contains(FIRST) && said.contains(ANSWER)) {
        return None;
    }
    let question = messages
        .iter()
        .rev()
        .find(|message| message["role"].as_str() == Some("user"))
        .and_then(|message| message["content"].as_str())
        .unwrap_or_default();
    let last = messages.last()?;
    if last["role"].as_str() == Some("tool") {
        let payload = last["content"].as_str().unwrap_or_default();
        if payload.contains("\"error\"") {
            return Some(tool_call(GOOD_SQL));
        }
        if question == MULTI && payload.contains("rating") {
            return Some(tool_call(TBR_SQL));
        }
        if question == RECOMMEND && payload.contains(NEIGHBOUR) {
            return Some(json!({ "role": "assistant", "content": RECOMMENDED }));
        }
        if question == PAGES && payload.contains("863") {
            return Some(json!({ "role": "assistant", "content": PAGES_ANSWER }));
        }
        return Some(json!({ "role": "assistant", "content": ANSWER }));
    }
    if question == BROKEN {
        return Some(tool_call("SELECT nope FROM books"));
    }
    if question == CHATTY {
        return Some(json!({ "role": "assistant", "content": GREETING }));
    }
    if question == MULTI {
        let mut call = tool_call(BOOKS_SQL);
        call["content"] = json!(NOTE);
        call["reasoning"] = json!(PENSANDO);
        return Some(call);
    }
    if question == RECOMMEND {
        if !offers(&parsed, "hardcover") {
            return None;
        }
        return Some(catalogue_call("similar", "piranesi susanna clarke"));
    }
    if question == PAGES {
        if !offers(&parsed, "hardcover") {
            return None;
        }
        return Some(catalogue_call("details", "don quixote cervantes"));
    }
    Some(tool_call(GOOD_SQL))
}

fn halves(text: &str) -> (&str, &str) {
    let mut cut = text.len() / 2;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.split_at(cut)
}

fn stream_of(message: &Value, usage: Value) -> String {
    let mut chunks: Vec<Value> = Vec::new();
    if let Some(reasoning) = message["reasoning"].as_str() {
        chunks.push(json!({ "choices": [{ "delta": { "reasoning_content": reasoning } }] }));
    }
    if let Some(content) = message["content"].as_str() {
        let (head, tail) = halves(content);
        for piece in [head, tail] {
            chunks.push(json!({ "choices": [{ "delta": { "content": piece } }] }));
        }
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        for (index, call) in calls.iter().enumerate() {
            chunks.push(json!({ "choices": [{ "delta": { "tool_calls": [{
                "index": index,
                "id": call["id"],
                "type": "function",
                "function": { "name": call["function"]["name"], "arguments": "" }
            }] } }] }));
            let arguments = call["function"]["arguments"].as_str().unwrap_or_default();
            let (head, tail) = halves(arguments);
            for piece in [head, tail] {
                chunks.push(json!({ "choices": [{ "delta": { "tool_calls": [{
                    "index": index,
                    "function": { "arguments": piece }
                }] } }] }));
            }
        }
    }
    chunks.push(json!({ "choices": [], "usage": usage }));
    let mut body = String::new();
    for chunk in chunks {
        body.push_str(&format!("data: {chunk}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    body
}

async fn spawn_ai() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let body_start = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    let text = String::from_utf8_lossy(&buf);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .to_ascii_lowercase()
                            .lines()
                            .find_map(|line| {
                                line.split_once("content-length:")
                                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + length {
                            break end + 4;
                        }
                    }
                };
                let text = String::from_utf8_lossy(&buf).to_string();
                if text.to_ascii_lowercase().contains("/api.hardcover.app/v1/graphql") {
                    let answer = book_api(&text[body_start..]).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        answer.len(),
                        answer
                    );
                    socket.write_all(response.as_bytes()).await.ok();
                    return;
                }
                let headers_ok = text[..body_start].to_ascii_lowercase().contains("authorization: bearer key123");
                let body = text[body_start..].to_string();
                let message = if headers_ok { reply(&body) } else { None };
                let Some(message) = message else {
                    socket.write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await.ok();
                    return;
                };
                let usage = if message["tool_calls"].is_array() {
                    json!({ "prompt_tokens": 100, "completion_tokens": 10 })
                } else {
                    json!({ "prompt_tokens": 200, "completion_tokens": 20 })
                };
                let stream = stream_of(&message, usage);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    stream.len(),
                    stream
                );
                socket.write_all(response.as_bytes()).await.ok();
            });
        }
    });
    format!("http://{addr}")
}

fn events(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .split("\n\n")
        .filter_map(|record| {
            record
                .trim()
                .strip_prefix("data:")
                .and_then(|data| serde_json::from_str(data.trim()).ok())
        })
        .collect()
}

async fn ask(router: &axum::Router, body: Value) -> Vec<Value> {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let kind = response.headers()[header::CONTENT_TYPE].to_str().unwrap().to_string();
    assert!(kind.starts_with("text/event-stream"), "the answer streams: {kind}");
    events(&response.into_body().collect().await.unwrap().to_bytes())
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| event["type"] == kind).collect()
}

fn answer(events: &[Value]) -> String {
    of_type(events, "answer")
        .iter()
        .filter_map(|event| event["text"].as_str())
        .collect()
}

fn shape(events: &[Value]) -> Vec<String> {
    let mut kinds: Vec<String> = Vec::new();
    for event in events {
        let kind = event["type"].as_str().unwrap_or("?").to_string();
        if !(kind == "answer" || kind == "reasoning") || kinds.last() != Some(&kind) {
            kinds.push(kind);
        }
    }
    kinds
}

fn usage(events: &[Value]) -> (i64, i64) {
    of_type(events, "usage")
        .iter()
        .map(|event| (event["input"].as_i64().unwrap_or(0), event["output"].as_i64().unwrap_or(0)))
        .fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
}

#[tokio::test]
async fn chat_queries_through_a_tool_and_keeps_the_thread() {
    let base = spawn_ai().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("athenaeum.db");
    std::env::set_var("ATHENAEUM_DB", &path);
    std::env::set_var("ATHENAEUM_PASSWORD", "");
    std::env::set_var("ATHENAEUM_PLUGIN_TOKEN", "k3y");
    std::env::set_var("ATHENAEUM_AI_URL", "https://api.test/v1/chat/completions");
    std::env::set_var("ATHENAEUM_AI_MODEL", "test-model");
    std::env::set_var("ATHENAEUM_AI_API_KEY", "key123");
    std::env::set_var("ATHENAEUM_STUB_HTTP", &base);
    std::env::set_var("ATHENAEUM_HARDCOVER_TOKEN", "hc_pat_test");
    lifespan::run(&path).unwrap();
    {
        let con = db::open_at(&path).unwrap();
        con.execute(
            "INSERT INTO books (title, author, rating, status, added_at) VALUES ('Piranesi', 'Susanna Clarke', 4.5, 'finished', 1700000000)",
            [],
        )
        .unwrap();
    }
    let router = app::router();

    let page = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/chat")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let page = String::from_utf8_lossy(&page.into_body().collect().await.unwrap().to_bytes()).to_string();
    assert!(page.contains("href=\"/chat\""), "nav shows chat once the three vars are set");
    assert!(!page.contains("AI endpoint is not configured"));

    let first = ask(&router, json!({ "q": FIRST })).await;
    assert!(of_type(&first, "error").is_empty(), "{first:?}");
    assert_eq!(answer(&first), ANSWER, "the answer arrives as content deltas");
    assert_eq!(shape(&first), ["query", "answer", "usage", "done"], "{first:?}");
    let ran = of_type(&first, "query");
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0]["sql"], GOOD_SQL);
    assert_eq!(ran[0]["columns"], json!(["title", "rating"]));
    assert_eq!(ran[0]["rows"], json!([["Piranesi", 4.5]]));
    assert_eq!(ran[0]["links"], json!([]));
    assert_eq!(usage(&first), (300, 30), "two calls: the tool round and the answer");

    let broken = ask(&router, json!({ "q": BROKEN })).await;
    assert!(of_type(&broken, "error").is_empty(), "{broken:?}");
    assert_eq!(answer(&broken), ANSWER);
    let tried = of_type(&broken, "query");
    assert_eq!(tried.len(), 2, "both the failed query and the retry reach the client");
    assert_eq!(tried[0]["sql"], "SELECT nope FROM books");
    assert!(tried[0]["error"].as_str().is_some_and(|message| message.contains("nope")), "{broken:?}");
    assert_eq!(tried[1]["sql"], GOOD_SQL, "the model retries after the query error comes back");
    assert_eq!(shape(&broken), ["query", "query", "answer", "usage", "done"]);

    let multi = ask(&router, json!({ "q": MULTI })).await;
    assert!(of_type(&multi, "error").is_empty(), "{multi:?}");
    assert_eq!(
        shape(&multi),
        ["reasoning", "answer", "query", "query", "answer", "usage", "done"],
        "reasoning first, then the words it wrote, then each query in the order it ran, then the rest of the answer"
    );
    assert_eq!(multi[0]["text"], PENSANDO);
    let ran = of_type(&multi, "query");
    assert_eq!(ran.len(), 2, "every query it ran, not just the last");
    assert_eq!(ran[0]["sql"], BOOKS_SQL);
    assert_eq!(ran[0]["links"], json!(["id"]), "books rows link to the book page");
    assert_eq!(ran[1]["sql"], TBR_SQL);
    assert_eq!(ran[1]["links"], json!([]), "a tbr id is not a book id");
    assert_eq!(answer(&multi), format!("{NOTE}{ANSWER}"), "text before and after the tools both land");

    let recommend = ask(&router, json!({ "q": RECOMMEND })).await;
    assert!(of_type(&recommend, "error").is_empty(), "{recommend:?}");
    assert_eq!(answer(&recommend), RECOMMENDED);
    assert!(of_type(&recommend, "query").is_empty(), "a recommendation is not SQL");
    let looked = of_type(&recommend, "catalogue");
    assert_eq!(looked.len(), 1);
    assert_eq!(looked[0]["action"], "similar");
    assert_eq!(looked[0]["book"], "piranesi susanna clarke");
    assert_eq!(looked[0]["books"][0]["title"], "Middlemarch", "the catalogue order wins: 11 came first");
    assert_eq!(looked[0]["books"][1]["title"], NEIGHBOUR);
    assert_eq!(looked[0]["books"][1]["author"], "N. K. Jemisin");
    assert_eq!(looked[0]["books"].as_array().unwrap().len(), 2, "the 2-vote stub is dropped");
    assert_eq!(shape(&recommend), ["catalogue", "answer", "usage", "done"]);

    let pages = ask(&router, json!({ "q": PAGES })).await;
    assert!(of_type(&pages, "error").is_empty(), "{pages:?}");
    assert_eq!(answer(&pages), PAGES_ANSWER);
    assert_eq!(of_type(&pages, "catalogue")[0]["action"], "details");
    assert_eq!(of_type(&pages, "catalogue")[0]["books"][0]["pages"], 863);
    assert_eq!(of_type(&pages, "catalogue")[0]["books"][0]["author"], "Miguel de Cervantes");

    let chatty = ask(&router, json!({ "q": CHATTY })).await;
    assert!(of_type(&chatty, "error").is_empty(), "{chatty:?}");
    assert_eq!(answer(&chatty), GREETING);
    assert!(of_type(&chatty, "query").is_empty(), "no query when the model answers directly");
    assert_eq!(shape(&chatty), ["answer", "usage", "done"]);
    assert_eq!(usage(&chatty), (200, 20), "one call, no tool round");

    let second = ask(
        &router,
        json!({
            "q": SECOND,
            "turns": [{ "q": FIRST, "answer": answer(&first) }],
        }),
    )
    .await;
    assert!(of_type(&second, "error").is_empty(), "{second:?}");
    assert_eq!(answer(&second), ANSWER);
}
