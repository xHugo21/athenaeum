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
                let headers_ok = text[..body_start].to_ascii_lowercase().contains("authorization: bearer key123");
                let body = text[body_start..].to_string();
                let reply = if !headers_ok {
                    None
                } else if body.contains("Return only the query") {
                    let carries_history = !body.contains("and how many pages") || body.contains(FIRST);
                    carries_history.then_some("SELECT title, rating FROM books ORDER BY rating DESC")
                } else if body.contains("Piranesi — Susanna Clarke (finished)") {
                    Some("Your highest rated book is Piranesi.")
                } else {
                    None
                };
                let Some(content) = reply else {
                    socket.write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await.ok();
                    return;
                };
                let json = format!(
                    "{{\"choices\":[{{\"message\":{{\"role\":\"assistant\",\"content\":{}}}}}]}}",
                    serde_json::json!(content)
                );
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
async fn chat_runs_model_sql_and_keeps_the_thread() {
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
    assert_eq!(first["answer"], "Your highest rated book is Piranesi.");
    assert_eq!(first["sql"], "SELECT title, rating FROM books ORDER BY rating DESC");
    assert_eq!(first["columns"], json!(["title", "rating"]));
    assert_eq!(first["rows"], json!([["Piranesi", 4.5]]));

    let second = ask(
        &router,
        json!({
            "q": SECOND,
            "turns": [{ "q": FIRST, "sql": first["sql"], "answer": first["answer"] }],
        }),
    )
    .await;
    assert!(second["error"].is_null(), "{second}");
    assert_eq!(second["answer"], "Your highest rated book is Piranesi.");
}
