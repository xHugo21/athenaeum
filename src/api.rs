use std::collections::HashMap;

use axum::extract::Query;
use axum::http::header::{HeaderValue, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{self, DbError};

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

pub async fn books_json() -> Result<Response, DbError> {
    let con = db::open()?;
    let mut stmt = con.prepare(
        "SELECT id, title, author, status FROM books \
         ORDER BY COALESCE(last_read_at, added_at) DESC, id DESC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let title: String = row.get(1)?;
        let author: Option<String> = row.get(2)?;
        let status: String = row.get(3)?;
        out.push(json!({
            "id": id,
            "title": title,
            "author": author,
            "status": status,
        }));
    }
    Ok(no_store(Value::Array(out)))
}

pub async fn download_db() -> Result<Response, DbError> {
    let path = std::env::temp_dir().join(format!("athenaeum-download-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let con = db::open()?;
    con.execute(&format!("VACUUM INTO '{}'", path.display()), [])?;
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(error) => {
            return Ok((axum::http::StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response())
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
    Ok(response)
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

async fn fetch(url: &str, params: &[(&str, &str)]) -> Option<Vec<u8>> {
    let response = client().get(upstream(url)).query(params).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.bytes().await.ok().map(|bytes| bytes.to_vec())
}

pub async fn get_bytes(url: &str) -> Option<Vec<u8>> {
    fetch(url, &[]).await
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("http client")
}

#[derive(Deserialize)]
struct OlEntry {
    #[serde(default)]
    details: OlDetails,
}

#[derive(Default, Deserialize)]
struct OlDetails {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    authors: Vec<OlName>,
    #[serde(default)]
    publishers: Vec<OlName>,
    #[serde(default)]
    publish_date: Option<String>,
    #[serde(default)]
    number_of_pages: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OlName {
    Named { name: Option<String> },
    Plain(String),
}

impl OlName {
    fn text(&self) -> Option<String> {
        match self {
            OlName::Named { name } => name.clone(),
            OlName::Plain(text) => Some(text.clone()),
        }
    }
}

pub async fn fetch_metadata(isbn: &str) -> Value {
    let bibkey = format!("ISBN:{isbn}");
    let body = fetch(
        "https://openlibrary.org/api/books",
        &[("bibkeys", &bibkey), ("format", "json"), ("jscmd", "details")],
    )
    .await;
    body.map(|body| parse_metadata(&body, &bibkey))
        .unwrap_or_else(|| json!({}))
}

pub fn parse_metadata(body: &[u8], bibkey: &str) -> Value {
    let Ok(entries) = serde_json::from_slice::<HashMap<String, OlEntry>>(body) else {
        return json!({});
    };
    let Some(entry) = entries.get(bibkey) else {
        return json!({});
    };
    let details = &entry.details;
    let joined = |names: &[OlName]| {
        let joined = names
            .iter()
            .filter_map(OlName::text)
            .collect::<Vec<_>>()
            .join(", ");
        (!joined.is_empty()).then_some(joined)
    };
    let year = details.publish_date.as_deref().and_then(|value| {
        value
            .split(|c: char| !c.is_ascii_digit())
            .find(|part| part.len() == 4)
            .map(str::to_string)
    });
    json!({
        "title": details.title,
        "author": joined(&details.authors),
        "pages": details.number_of_pages,
        "publisher": joined(&details.publishers),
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

#[derive(Deserialize)]
struct OlSearch {
    #[serde(default)]
    docs: Vec<OlDoc>,
}

#[derive(Deserialize)]
struct OlDoc {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    isbn: Vec<String>,
    #[serde(default)]
    cover_i: Option<i64>,
    #[serde(default)]
    author_name: Vec<String>,
    #[serde(default)]
    number_of_pages_median: Option<i64>,
    #[serde(default)]
    first_publish_year: Option<i64>,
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
    let Some(body) = fetch("https://openlibrary.org/search.json", &params).await else {
        return Vec::new();
    };
    parse_openlibrary_search(&body)
}

pub fn parse_openlibrary_search(body: &[u8]) -> Vec<Value> {
    let Ok(search) = serde_json::from_slice::<OlSearch>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for doc in search.docs {
        let Some(title) = doc.title else {
            continue;
        };
        let isbn = doc
            .isbn
            .iter()
            .map(String::as_str)
            .map(clean_isbn)
            .find(|clean| clean.len() == 10 || clean.len() == 13)
            .unwrap_or_default();
        let cover = match doc.cover_i {
            Some(id) => format!("https://covers.openlibrary.org/b/id/{id}-M.jpg?default=false"),
            None if !isbn.is_empty() => {
                format!("https://covers.openlibrary.org/b/isbn/{isbn}-M.jpg?default=false")
            }
            None => String::new(),
        };
        let author = doc.author_name.join(", ");
        out.push(json!({
            "source": "Open Library",
            "title": title,
            "author": author,
            "isbn": isbn,
            "pages": doc.number_of_pages_median,
            "publisher": Value::Null,
            "year": doc.first_publish_year,
            "cover": cover,
        }));
    }
    out
}

#[derive(Deserialize)]
struct GbVolumes {
    #[serde(default)]
    items: Vec<GbItem>,
}

#[derive(Deserialize)]
struct GbItem {
    #[serde(default)]
    #[serde(rename = "volumeInfo")]
    volume_info: GbInfo,
}

#[derive(Default, Deserialize)]
struct GbInfo {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    #[serde(rename = "industryIdentifiers")]
    industry_identifiers: Vec<GbIdentifier>,
    #[serde(default)]
    #[serde(rename = "imageLinks")]
    image_links: GbImages,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    #[serde(rename = "publishedDate")]
    published_date: Option<String>,
    #[serde(default)]
    #[serde(rename = "pageCount")]
    page_count: Option<i64>,
    #[serde(default)]
    publisher: Option<String>,
}

#[derive(Deserialize)]
struct GbIdentifier {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    identifier: String,
}

#[derive(Default, Deserialize)]
struct GbImages {
    #[serde(default)]
    thumbnail: Option<String>,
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
    let Some(body) = fetch("https://www.googleapis.com/books/v1/volumes", &params).await else {
        return Vec::new();
    };
    parse_google_volumes(&body)
}

pub fn parse_google_volumes(body: &[u8]) -> Vec<Value> {
    let Ok(volumes) = serde_json::from_slice::<GbVolumes>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in volumes.items {
        let info = item.volume_info;
        let Some(title) = info.title else {
            continue;
        };
        let isbn = info
            .industry_identifiers
            .iter()
            .find(|identifier| identifier.kind == "ISBN_13")
            .map(|identifier| identifier.identifier.clone())
            .unwrap_or_default();
        let cover = info
            .image_links
            .thumbnail
            .unwrap_or_default()
            .replace("http://", "https://");
        let year = info
            .published_date
            .as_deref()
            .map(|value| value.chars().take(4).collect::<String>())
            .filter(|value| !value.is_empty());
        out.push(json!({
            "source": "Google Books",
            "title": title,
            "author": info.authors.join(", "),
            "isbn": isbn,
            "pages": info.page_count,
            "publisher": info.publisher,
            "year": year,
            "cover": cover,
        }));
    }
    out
}
