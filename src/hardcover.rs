use std::time::Duration;

use serde_json::{json, Value};

use crate::api;
use crate::config;

const MIN_READERS: i64 = 50;
const MIN_VOTES: i64 = 20;
const MAX_NEIGHBOURS: usize = 10;
const ENDPOINT: &str = "https://api.hardcover.app/v1/graphql";

const SEARCH: &str = "query ($q: String!) { search(query: $q, query_type: \"Book\", per_page: 5) { ids } }";
const CANDIDATES: &str = "query ($ids: [Int!]!) { books(where: { id: { _in: $ids } }) { id users_read_count } }";
const SEED: &str = "query ($id: Int!) { books_by_pk(id: $id) { cached_similar_book_ids } }";
const RESULTS: &str = "query ($ids: [Int!]!) { books(where: { id: { _in: $ids } }) { id title pages release_date image { url } contributions { author { name } } editions(limit: 1, order_by: { users_count: desc }) { isbn_13 isbn_10 pages release_date publisher { name } image { url } } } }";
const EDITION: &str = "query ($isbn: String!) { editions(where: { _or: [{ isbn_13: { _eq: $isbn } }, { isbn_10: { _eq: $isbn } }] }, limit: 5) { pages release_date publisher { name } image { url } book { title contributions { author { name } } } } }";
const DETAILS: &str = "query ($id: Int!) { books_by_pk(id: $id) { title rating ratings_count release_date pages contributions { author { name } } } }";
const NEIGHBOURS: &str = "query ($ids: [Int!]!) { books(where: { id: { _in: $ids } }) { id title rating ratings_count release_date pages contributions { author { name } } } }";

pub fn enabled() -> bool {
    !config::hardcover_token().is_empty()
}

pub async fn similar(book: &str) -> Option<Vec<Value>> {
    if !enabled() {
        return None;
    }
    let seed = seed_id(book).await?;
    let found = query(SEED, json!({ "id": seed })).await?;
    let ids: Vec<i64> = found.pointer("/books_by_pk/cached_similar_book_ids")?
        .as_array()?
        .iter()
        .filter_map(Value::as_i64)
        .take(MAX_NEIGHBOURS)
        .collect();
    if ids.is_empty() {
        return None;
    }
    let rows = query(NEIGHBOURS, json!({ "ids": ids })).await?;
    let picked = neighbours(&rows, &ids);
    (!picked.is_empty()).then_some(picked)
}

pub async fn search(text: &str) -> Vec<Value> {
    if !enabled() || text.trim().is_empty() {
        return Vec::new();
    }
    let Some(found) = query(SEARCH, json!({ "q": text.trim() })).await else {
        return Vec::new();
    };
    let ids: Vec<i64> = found["search"]["ids"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_i64)
        .take(15)
        .collect();
    if ids.is_empty() {
        return Vec::new();
    }
    let Some(results) = query(RESULTS, json!({ "ids": ids })).await else {
        return Vec::new();
    };
    let books = results["books"].as_array().map(Vec::as_slice).unwrap_or_default();
    ids.iter()
        .filter_map(|id| {
            let position = books.iter().position(|book| book["id"].as_i64() == Some(*id))?;
            Some(&books[position])
        })
        .map(result)
        .collect()
}

fn result(book: &Value) -> Value {
    let edition = &book["editions"][0];
    let pick = |key: &str| {
        let from_edition = &edition[key];
        if from_edition.is_null() { book[key].clone() } else { from_edition.clone() }
    };
    let isbn = [&edition["isbn_13"], &edition["isbn_10"]]
        .into_iter()
        .find_map(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    json!({
        "isbn": isbn,
        "title": book["title"],
        "author": authors(book),
        "pages": pick("pages"),
        "publisher": edition["publisher"]["name"],
        "year": pick("release_date").as_str().map(|date| date.chars().take(4).collect::<String>()),
        "cover": pick("image")["url"],
    })
}

pub async fn details(book: &str) -> Option<Value> {
    if !enabled() {
        return None;
    }
    let seed = seed_id(book).await?;
    let found = query(DETAILS, json!({ "id": seed })).await?;
    let entry = found.get("books_by_pk")?;
    (!entry.is_null()).then(|| record(entry))
}

pub async fn by_isbn(isbn: &str) -> Option<Value> {
    if !enabled() || isbn.is_empty() {
        return None;
    }
    let found = query(EDITION, json!({ "isbn": isbn })).await?;
    let editions = found["editions"].as_array()?;
    let edition = editions
        .iter()
        .find(|edition| edition["pages"].as_i64().is_some())
        .or_else(|| editions.first())?;
    Some(metadata(edition, isbn))
}

pub fn metadata(edition: &Value, isbn: &str) -> Value {
    let year = edition["release_date"]
        .as_str()
        .map(|date| date.chars().take(4).collect::<String>());
    json!({
        "isbn": isbn,
        "title": edition["book"]["title"],
        "author": authors(&edition["book"]),
        "pages": edition["pages"],
        "publisher": edition["publisher"]["name"],
        "year": year,
        "cover": edition["image"]["url"],
    })
}

async fn seed_id(book: &str) -> Option<i64> {
    let once = without_author(book);
    let twice = without_author(&once);
    let mut attempts = vec![book.trim().to_string(), once, twice];
    attempts.dedup();
    for attempt in attempts {
        if attempt.is_empty() {
            continue;
        }
        let found = query(SEARCH, json!({ "q": attempt })).await?;
        let ids: Vec<i64> = found.pointer("/search/ids")?
            .as_array()?
            .iter()
            .filter_map(Value::as_i64)
            .take(5)
            .collect();
        if ids.is_empty() {
            continue;
        }
        let candidates = query(CANDIDATES, json!({ "ids": ids })).await?;
        if let Some(id) = pick(candidates.pointer("/books").unwrap_or(&Value::Null)) {
            return Some(id);
        }
    }
    None
}

async fn query(statement: &str, variables: Value) -> Option<Value> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let response = client
        .post(api::upstream(ENDPOINT))
        .bearer_auth(config::hardcover_token())
        .json(&json!({ "query": statement, "variables": variables }))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    if body.get("errors").is_some() {
        return None;
    }
    body.get("data").cloned()
}

pub fn pick(books: &Value) -> Option<i64> {
    books
        .as_array()?
        .iter()
        .filter(|book| book["users_read_count"].as_i64().unwrap_or(0) >= MIN_READERS)
        .max_by_key(|book| book["users_read_count"].as_i64().unwrap_or(0))
        .and_then(|book| book["id"].as_i64())
}

pub fn neighbours(found: &Value, ids: &[i64]) -> Vec<Value> {
    let books = found["books"].as_array().map(Vec::as_slice).unwrap_or_default();
    ids.iter()
        .filter_map(|id| books.iter().find(|book| book["id"].as_i64() == Some(*id)))
        .filter(|book| book["ratings_count"].as_i64().unwrap_or(0) >= MIN_VOTES)
        .map(record)
        .collect()
}

fn record(book: &Value) -> Value {
    json!({
        "title": book["title"],
        "author": authors(book),
        "rating": book["rating"],
        "votes": book["ratings_count"],
        "year": book["release_date"],
        "pages": book["pages"],
    })
}

fn authors(book: &Value) -> String {
    book["contributions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|contribution| contribution["author"]["name"].as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

// ponytail: drops one trailing word, so seed_id chains it up to three times
pub fn without_author(book: &str) -> String {
    let trimmed = book.trim().trim_end_matches(['.', ',']);
    match trimmed.rsplit_once(' ') {
        Some((rest, _)) if !rest.trim().is_empty() => rest.trim().to_string(),
        _ => String::new(),
    }
}
