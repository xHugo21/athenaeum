use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use athenaeum::api::isbn_metadata;

const ISBN: &str = "9788491813941";

fn answer(request: &str) -> String {
    if request.contains("/api.hardcover.app/v1/graphql") {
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
async fn the_chosen_source_wins_over_the_token() {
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
    assert_eq!(hardcover["year"], "2019");
    assert_eq!(hardcover["cover"], "https://assets.hardcover.app/1.jpg");
    assert_eq!(hardcover["isbn"], ISBN);

    let openlibrary = isbn_metadata(ISBN, "ol").await;
    assert_eq!(openlibrary["title"], "El paraíso perdido (openlibrary)", "{openlibrary}");
    assert_eq!(openlibrary["pages"], 499, "the token does not make Hardcover primary");
    assert_eq!(
        openlibrary["cover"],
        "https://covers.openlibrary.org/b/isbn/9788491813941-M.jpg?default=false"
    );

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "one call each, no double lookup");
    assert!(requests[0].contains("/api.hardcover.app/v1/graphql"), "{}", requests[0].lines().next().unwrap_or(""));
    assert!(requests[1].contains("openlibrary.org/api/books"), "{}", requests[1].lines().next().unwrap_or(""));

    std::env::set_var("ATHENAEUM_HARDCOVER_TOKEN", "");
    let without_token = isbn_metadata(ISBN, "hc").await;
    assert_eq!(without_token["title"], "El paraíso perdido (openlibrary)", "picking Hardcover without a token falls back");
    assert_eq!(seen.lock().unwrap().len(), 3, "and asks Open Library once");
}
