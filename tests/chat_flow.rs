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
        return Some(tool_call(BOOKS_SQL));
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
                let json = json!({ "choices": [{ "message": message }], "usage": usage }).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    json.len(),
                    json
                );
                socket.write_all(response.as_bytes()).await.ok();
            });
        }
    });
    format!("http://{addr}")
}

async fn ask(router: &axum::Router, body: Value) -> Value {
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
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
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
    assert!(first["error"].is_null(), "{first}");
    assert_eq!(first["answer"], ANSWER);
    assert_eq!(
        first["queries"],
        json!([{ "sql": GOOD_SQL, "columns": ["title", "rating"], "rows": [["Piranesi", 4.5]], "links": [] }])
    );
    assert!(first["catalogue"].is_null(), "no lookup when the answer came from SQL");
    assert_eq!(first["usage"]["input"], 300, "two calls: the tool round and the answer");
    assert_eq!(first["usage"]["output"], 30);

    let fixed = ask(&router, json!({ "q": BROKEN })).await;
    assert!(fixed["error"].is_null(), "{fixed}");
    assert_eq!(fixed["answer"], ANSWER);
    assert_eq!(fixed["queries"][0]["sql"], GOOD_SQL, "the model retries after the query error comes back");

    let multi = ask(&router, json!({ "q": MULTI })).await;
    assert!(multi["error"].is_null(), "{multi}");
    assert_eq!(multi["queries"].as_array().unwrap().len(), 2, "every query it ran, not just the last");
    assert_eq!(multi["queries"][0]["sql"], BOOKS_SQL);
    assert_eq!(multi["queries"][0]["links"], json!(["id"]), "books rows link to the book page");
    assert_eq!(multi["queries"][1]["sql"], TBR_SQL);
    assert_eq!(multi["queries"][1]["links"], json!([]), "a tbr id is not a book id");

    let recommend = ask(&router, json!({ "q": RECOMMEND })).await;
    assert!(recommend["error"].is_null(), "{recommend}");
    assert_eq!(recommend["answer"], RECOMMENDED);
    assert_eq!(recommend["queries"], json!([]), "a recommendation is not SQL");
    assert_eq!(recommend["catalogue"]["action"], "similar");
    assert_eq!(recommend["catalogue"]["book"], "piranesi susanna clarke");
    assert_eq!(recommend["catalogue"]["books"][0]["title"], "Middlemarch", "the catalogue order wins: 11 came first");
    assert_eq!(recommend["catalogue"]["books"][1]["title"], NEIGHBOUR);
    assert_eq!(recommend["catalogue"]["books"][1]["author"], "N. K. Jemisin");
    assert_eq!(recommend["catalogue"]["books"].as_array().unwrap().len(), 2, "the 2-vote stub is dropped");

    let pages = ask(&router, json!({ "q": PAGES })).await;
    assert!(pages["error"].is_null(), "{pages}");
    assert_eq!(pages["answer"], PAGES_ANSWER);
    assert_eq!(pages["catalogue"]["action"], "details");
    assert_eq!(pages["catalogue"]["books"][0]["pages"], 863);
    assert_eq!(pages["catalogue"]["books"][0]["author"], "Miguel de Cervantes");

    let chatty = ask(&router, json!({ "q": CHATTY })).await;
    assert!(chatty["error"].is_null(), "{chatty}");
    assert_eq!(chatty["answer"], GREETING);
    assert_eq!(chatty["queries"], json!([]), "no query when the model answers directly");
    assert_eq!(chatty["usage"]["input"], 200, "one call, no tool round");

    let second = ask(
        &router,
        json!({
            "q": SECOND,
            "turns": [{ "q": FIRST, "answer": first["answer"] }],
        }),
    )
    .await;
    assert!(second["error"].is_null(), "{second}");
    assert_eq!(second["answer"], ANSWER);
}
