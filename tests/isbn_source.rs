use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use athenaeum::api::isbn_metadata;

const ISBN: &str = "9788491813941";
const UNKNOWN: &str = "0000000000";

fn answer(request: &str) -> String {
    if request.contains("/api.hardcover.app/v1/graphql") {
        if request.contains(UNKNOWN) {
            return json!({ "data": { "editions": [] } }).to_string();
        }
        json!({ "data": { "editions": [{
            "pages": 512,
            "release_date": "2019-03-01",
            "publisher": { "name": "Alianza" },
            "image": { "url": "https://assets.hardcover.app/1.jpg" },
            "book": { "title": "El paraíso perdido (hardcover)",
                      "contributions": [{ "author": { "name": "John Milton" } }] }
        }] } })
        .to_string()
    } else {
        json!({ format!("ISBN:{ISBN}"): { "details": {
            "title": "El paraíso perdido (openlibrary)",
            "authors": [{ "name": "John Milton" }],
            "publishers": ["Alianza"],
            "publish_date": "2019",
            "number_of_pages": 499
        } } })
        .to_string()
    }
}

#[tokio::test]
async fn the_chosen_source_answers_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    let text = String::from_utf8_lossy(&buf);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .to_ascii_lowercase()
                            .lines()
                            .find_map(|line| line.split_once("content-length:").and_then(|(_, v)| v.trim().parse::<usize>().ok()))
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buf).to_string();
                let body = answer(&request);
                log.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.ok();
            });
        }
    });

    std::env::set_var("ATHENAEUM_STUB_HTTP", &base);
    std::env::set_var("ATHENAEUM_HARDCOVER_TOKEN", "hc_pat_test");

    let hardcover = isbn_metadata(ISBN, "hc").await;
    assert_eq!(hardcover["title"], "El paraíso perdido (hardcover)", "{hardcover}");
    assert_eq!(hardcover["pages"], 512);
    assert_eq!(hardcover["author"], "John Milton");
    assert_eq!(hardcover["cover"], "https://assets.hardcover.app/1.jpg");

    let openlibrary = isbn_metadata(ISBN, "ol").await;
    assert_eq!(openlibrary["title"], "El paraíso perdido (openlibrary)", "{openlibrary}");
    assert_eq!(openlibrary["pages"], 499, "the token does not make Hardcover primary");

    let missing = isbn_metadata(UNKNOWN, "hc").await;
    assert!(missing["title"].is_null(), "Hardcover had nothing, so nothing comes back: {missing}");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 3, "one call per lookup, and no second source behind the scenes");
    assert!(requests[2].contains("/api.hardcover.app/v1/graphql"), "the last call was Hardcover, not Open Library");

    std::env::set_var("ATHENAEUM_HARDCOVER_TOKEN", "");
    let unconfigured = isbn_metadata(ISBN, "hc").await;
    assert!(unconfigured["title"].is_null(), "no token means no lookup at all: {unconfigured}");
    assert_eq!(seen.lock().unwrap().len(), 3, "and nothing left the process");
}
