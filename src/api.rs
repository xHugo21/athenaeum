use std::collections::HashMap;

use axum::extract::Query;
use axum::http::header::{HeaderValue, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::config;
use crate::db;

pub fn clean_isbn(isbn: &str) -> String {
    isbn.chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
        .collect()
}

fn no_store(body: Value) -> Response {
    let mut response = axum::Json(body).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

pub async fn books_json() -> Response {
    let rows = match db::open(&config::db_path()) {
        Ok(con) => {
            let mut stmt = match con.prepare(
                "SELECT id, title, author, status FROM books \
                 ORDER BY COALESCE(last_read_at, added_at) DESC, id DESC",
            ) {
                Ok(stmt) => stmt,
                Err(error) => return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
            };
            let mut rows = stmt.query([]).unwrap();
            let mut out = Vec::new();
            while let Some(row) = rows.next().unwrap() {
                let id: i64 = row.get(0).unwrap();
                let title: String = row.get(1).unwrap();
                let author: Option<String> = row.get(2).unwrap();
                let status: String = row.get(3).unwrap();
                out.push(json!({
                    "id": id,
                    "title": title,
                    "author": author,
                    "status": status,
                }));
            }
            out
        }
        Err(error) => {
            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    no_store(Value::Array(rows))
}

pub async fn download_db() -> Response {
    let path = std::env::temp_dir().join(format!("athenaeum-download-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let result = (|| -> rusqlite::Result<()> {
        let con = db::open(&config::db_path())?;
        con.execute(&format!("VACUUM INTO '{}'", path.display()), [])?;
        Ok(())
    })();
    if let Err(error) = result {
        return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(error) => {
            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    let _ = std::fs::remove_file(&path);
    let mut response = data.into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"athenaeum.db\""),
    );
    response
}

pub async fn search(Query(params): Query<HashMap<String, String>>) -> Response {
    let get = |key: &str| params.get(key).cloned().unwrap_or_default();
    let q = get("q").trim().to_string();
    if q.is_empty() {
        return axum::Json(Value::Array(Vec::new())).into_response();
    }
    let lang = get("lang");
    let source = get("source");
    let text = get("text");
    let isbn = clean_isbn(&q);
    let stripped: String = q.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    let isbn_query = text.is_empty()
        && (isbn.len() == 10 || isbn.len() == 13)
        && stripped.to_lowercase() == isbn.to_lowercase();

    let results = if source == "gb" {
        let query = if isbn_query { format!("isbn:{isbn}") } else { q.clone() };
        google_books_search(&query, &lang).await
    } else if isbn_query {
        openlibrary_isbn(&isbn).await
    } else {
        openlibrary_search(&q, &lang).await
    };
    let trimmed: Vec<Value> = results.into_iter().take(15).collect();
    no_store(Value::Array(trimmed))
}

pub fn upstream(url: &str) -> String {
    match std::env::var("ATHENAEUM_STUB_HTTP") {
        Ok(base) if !base.is_empty() => format!(
            "{}/{}",
            base.trim_end_matches('/'),
            url.trim_start_matches("https://").trim_start_matches("http://")
        ),
        _ => url.to_string(),
    }
}

pub async fn get_bytes(url: &str) -> Option<Vec<u8>> {
    let response = client().get(upstream(url)).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.bytes().await.ok().map(|bytes| bytes.to_vec())
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("http client")
}

async fn get_json(url: &str, params: &[(&str, &str)]) -> Option<Value> {
    let response = client().get(upstream(url)).query(params).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

pub async fn fetch_metadata(isbn: &str) -> Value {
    let bibkey = format!("ISBN:{isbn}");
    let Some(body) = get_json(
        "https://openlibrary.org/api/books",
        &[("bibkeys", &bibkey), ("format", "json"), ("jscmd", "details")],
    )
    .await
    else {
        return json!({});
    };
    let details = body
        .get(&bibkey)
        .and_then(|entry| entry.get("details"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let authors = details
        .get("authors")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(|name| name.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|value| !value.is_empty());
    let publishers = details
        .get("publishers")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|value| !value.is_empty());
    let year = details
        .get("publish_date")
        .and_then(|value| value.as_str())
        .and_then(|value| {
            value
                .split(|c: char| !c.is_ascii_digit())
                .find(|part| part.len() == 4)
                .map(|part| part.to_string())
        });
    json!({
        "title": details.get("title").cloned().unwrap_or(Value::Null),
        "author": authors,
        "pages": details.get("number_of_pages").cloned().unwrap_or(Value::Null),
        "publisher": publishers,
        "year": year,
    })
}

async fn openlibrary_isbn(isbn: &str) -> Vec<Value> {
    let meta = fetch_metadata(isbn).await;
    if meta.get("title").map(|title| title.is_null()).unwrap_or(true) {
        return Vec::new();
    }
    vec![json!({
        "source": "Open Library",
        "isbn": isbn,
        "cover": format!("https://covers.openlibrary.org/b/isbn/{isbn}-M.jpg?default=false"),
        "title": meta["title"],
        "author": meta["author"],
        "pages": meta["pages"],
        "publisher": meta["publisher"],
        "year": meta["year"],
    })]
}

async fn openlibrary_search(query: &str, lang: &str) -> Vec<Value> {
    let language = match lang {
        "" => "",
        "en" => "eng",
        "es" => "spa",
        "fr" => "fre",
        "de" => "ger",
        "it" => "ita",
        "pt" => "por",
        "ca" => "cat",
        other => other,
    };
    let mut params = vec![
        ("q", query),
        ("limit", "15"),
        ("fields", "title,author_name,first_publish_year,number_of_pages_median,isbn,cover_i"),
    ];
    if !language.is_empty() {
        params.push(("language", language));
    }
    let Some(body) = get_json("https://openlibrary.org/search.json", &params).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for doc in body
        .get("docs")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default()
    {
        let Some(title) = doc.get("title").and_then(|value| value.as_str()) else {
            continue;
        };
        let isbn = doc
            .get("isbn")
            .and_then(|value| value.as_array())
            .and_then(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(clean_isbn)
                    .find(|clean| clean.len() == 10 || clean.len() == 13)
            })
            .unwrap_or_default();
        let cover = match doc.get("cover_i").and_then(|value| value.as_i64()) {
            Some(id) => format!("https://covers.openlibrary.org/b/id/{id}-M.jpg?default=false"),
            None if !isbn.is_empty() => {
                format!("https://covers.openlibrary.org/b/isbn/{isbn}-M.jpg?default=false")
            }
            None => String::new(),
        };
        let author = doc
            .get("author_name")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        out.push(json!({
            "source": "Open Library",
            "title": title,
            "author": author,
            "isbn": isbn,
            "pages": doc.get("number_of_pages_median").cloned().unwrap_or(Value::Null),
            "publisher": Value::Null,
            "year": doc.get("first_publish_year").cloned().unwrap_or(Value::Null),
            "cover": cover,
        }));
    }
    out
}

pub async fn google_books_search(query: &str, lang: &str) -> Vec<Value> {
    let key = std::env::var("GOOGLE_BOOKS_API_KEY").unwrap_or_default();
    let mut params = vec![("q", query), ("maxResults", "15")];
    if !key.is_empty() {
        params.push(("key", key.as_str()));
    }
    if !lang.is_empty() {
        params.push(("langRestrict", lang));
    }
    let Some(body) = get_json("https://www.googleapis.com/books/v1/volumes", &params).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in body
        .get("items")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default()
    {
        let info = item.get("volumeInfo").cloned().unwrap_or_else(|| json!({}));
        let Some(title) = info.get("title").and_then(|value| value.as_str()) else {
            continue;
        };
        let isbn = info
            .get("industryIdentifiers")
            .and_then(|value| value.as_array())
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("type").and_then(|t| t.as_str()) == Some("ISBN_13"))
                    .and_then(|item| item.get("identifier").and_then(|i| i.as_str()))
            })
            .unwrap_or("")
            .to_string();
        let cover = info
            .get("imageLinks")
            .and_then(|value| value.get("thumbnail"))
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .replace("http://", "https://");
        let author = info
            .get("authors")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let year = info
            .get("publishedDate")
            .and_then(|value| value.as_str())
            .map(|value| value.chars().take(4).collect::<String>())
            .filter(|value| !value.is_empty());
        out.push(json!({
            "source": "Google Books",
            "title": title,
            "author": author,
            "isbn": isbn,
            "pages": info.get("pageCount").cloned().unwrap_or(Value::Null),
            "publisher": info.get("publisher").cloned().unwrap_or(Value::Null),
            "year": year,
            "cover": cover,
        }));
    }
    out
}
