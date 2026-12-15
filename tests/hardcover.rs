use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use athenaeum::hardcover::{by_isbn, details, metadata, neighbours, pick, similar, without_author};

#[test]
fn without_author_drops_the_last_word() {
    assert_eq!(without_author("the left hand of darkness le guin"), "the left hand of darkness le");
    assert_eq!(without_author(&without_author("the left hand of darkness le guin")), "the left hand of darkness");
    assert_eq!(without_author("  piranesi  "), "", "a one-word title has nothing to drop");
    assert_eq!(without_author("piranesi."), "", "punctuation goes first, then nothing is left");
    assert_eq!(without_author(""), "");
}

#[test]
fn pick_takes_the_most_read_record_and_ignores_stubs() {
    let books = json!([
        { "id": 984550, "users_read_count": 8 },
        { "id": 175280, "users_read_count": 4777 },
        { "id": 5, "users_read_count": 60 },
        { "id": 6, "users_read_count": null },
    ]);
    assert_eq!(pick(&books), Some(175280));

    let stubs = json!([{ "id": 1, "users_read_count": 3 }, { "id": 2 }]);
    assert_eq!(pick(&stubs), None);
    assert_eq!(pick(&json!([])), None);
}

#[test]
fn neighbours_keep_the_catalogue_order_and_drop_thin_votes() {
    let found = json!({ "books": [
        { "id": 1, "title": "Middlemarch", "rating": 4.22, "ratings_count": 265, "release_date": "1871-01-01", "pages": 880,
          "contributions": [{ "author": { "name": "George Eliot" } }] },
        { "id": 2, "title": "Obscure Thing", "rating": 4.9, "ratings_count": 3 },
        { "id": 3, "title": "Gilead", "rating": 3.88, "ratings_count": 245, "release_date": "2004-01-01", "pages": 247,
          "contributions": [{ "author": { "name": "Marilynne Robinson" } }, { "author": { "name": "Otro" } }] }
    ]});

    let out = neighbours(&found, &[3, 1, 2, 99]);
    assert_eq!(out.len(), 2, "3 votes is noise and 99 never came back");
    assert_eq!(out[0]["title"], "Gilead", "the catalogue ranks, not the rating");
    assert_eq!(out[0]["author"], "Marilynne Robinson, Otro");
    assert_eq!(out[0]["pages"], 247);
    assert_eq!(out[1]["title"], "Middlemarch");
    assert_eq!(out[1]["author"], "George Eliot");
    assert_eq!(out[1]["year"], "1871-01-01");
}

#[test]
fn metadata_maps_an_edition_and_survives_missing_fields() {
    let edition = json!({
        "pages": 863,
        "release_date": "1605-01-01",
        "publisher": { "name": "Juan de la Cuesta" },
        "image": { "url": "https://assets.hardcover.app/quijote.jpg" },
        "book": { "title": "Don Quixote",
                  "contributions": [{ "author": { "name": "Miguel de Cervantes" } },
                                    { "author": { "name": "Otro" } }] }
    });
    let meta = metadata(&edition, "9788491813941");
    assert_eq!(meta["title"], "Don Quixote");
    assert_eq!(meta["author"], "Miguel de Cervantes, Otro");
    assert_eq!(meta["year"], "1605");
    assert_eq!(meta["pages"], 863);

    let bare = metadata(&json!({ "book": { "title": "Sin nada" } }), "0000000000");
    assert_eq!(bare["title"], "Sin nada");
    assert!(bare["pages"].is_null());
    assert!(bare["year"].is_null());
    assert!(bare["cover"].is_null());
}

#[tokio::test]
async fn similar_walks_search_seed_and_neighbours_over_the_stub() {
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
                let head_end = loop {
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
                            break end + 4;
                        }
                    }
                };
                let text = String::from_utf8_lossy(&buf).to_string();
                let request = text.clone();
                log.lock().unwrap().push(request);
                let body = text[head_end..].to_string();
                let answer = if body.contains("search(query: $q") {
                    json!({ "data": { "search": { "ids": [984550, 175280] } } })
                } else if body.contains("users_read_count") {
                    json!({ "data": { "books": [
                        { "id": 984550, "users_read_count": 8 },
                        { "id": 175280, "users_read_count": 4777 }
                    ] } })
                } else if body.contains("cached_similar_book_ids") {
                    json!({ "data": { "books_by_pk": { "cached_similar_book_ids": [10, 11] } } })
                } else if body.contains("editions(where") {
                    json!({ "data": { "editions": [
                        { "pages": null, "release_date": null, "publisher": null, "image": null,
                          "book": { "title": "Edición sin datos" } },
                        { "pages": 512, "release_date": "2019-03-01", "publisher": { "name": "Alianza" },
                          "image": { "url": "https://assets.hardcover.app/1.jpg" },
                          "book": { "title": "El paraíso perdido",
                                    "contributions": [{ "author": { "name": "John Milton" } }] } }
                    ] } })
                } else if body.contains("books_by_pk") {
                    json!({ "data": { "books_by_pk": {
                        "title": "Don Quixote", "rating": 3.85, "ratings_count": 630,
                        "release_date": "1605-01-01", "pages": 863,
                        "contributions": [{ "author": { "name": "Miguel de Cervantes" } }]
                    } } })
                } else {
                    json!({ "data": { "books": [
                        { "id": 10, "title": "The Fifth Season", "rating": 4.32, "ratings_count": 2389,
                          "release_date": "2015-01-01", "pages": 468,
                          "contributions": [{ "author": { "name": "N. K. Jemisin" } }] },
                        { "id": 11, "title": "Stub", "rating": 5.0, "ratings_count": 2 }
                    ] } })
                };
                let answer = answer.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    answer.len(),
                    answer
                );
                socket.write_all(response.as_bytes()).await.ok();
            });
        }
    });

    std::env::set_var("ATHENAEUM_HARDCOVER_TOKEN", "hc_pat_test");
    std::env::set_var("ATHENAEUM_STUB_HTTP", &base);

    let books = similar("piranesi susanna clarke").await.expect("the stub answers the whole walk");
    assert_eq!(books.len(), 1, "the 2-vote neighbour is dropped");
    assert_eq!(books[0]["title"], "The Fifth Season");
    assert_eq!(books[0]["author"], "N. K. Jemisin");
    assert_eq!(books[0]["pages"], 468);

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 4, "search, candidates, seed, neighbours");
    assert!(requests[0].contains("authorization: bearer hc_pat_test") || requests[0].contains("authorization: Bearer hc_pat_test"));
    assert!(requests[0].starts_with("POST /api.hardcover.app/v1/graphql"), "goes through api::upstream: {}", requests[0].lines().next().unwrap_or(""));
    assert!(requests[3].contains("contributions"), "neighbours ask for authors");

    let edition = by_isbn("9788491813941").await.expect("the stub answers an ISBN lookup");
    assert_eq!(edition["title"], "El paraíso perdido");
    assert_eq!(edition["pages"], 512, "the edition with pages wins over the empty one");
    assert_eq!(edition["author"], "John Milton");
    assert_eq!(edition["publisher"], "Alianza");
    assert_eq!(edition["year"], "2019");
    assert_eq!(edition["cover"], "https://assets.hardcover.app/1.jpg");
    assert_eq!(edition["isbn"], "9788491813941");

    let book = details("don quixote cervantes").await.expect("the stub answers the details walk");
    assert_eq!(book["title"], "Don Quixote");
    assert_eq!(book["pages"], 863);
    assert_eq!(book["author"], "Miguel de Cervantes");
    assert_eq!(seen.lock().unwrap().len(), 8, "four for similar, three for details, one for the ISBN");

    std::env::set_var("ATHENAEUM_HARDCOVER_TOKEN", "");
    assert!(similar("piranesi").await.is_none(), "no token, no request, no recommendations");
    assert_eq!(seen.lock().unwrap().len(), 8, "and nothing left the process");
}


