use athenaeum::api::{parse_metadata, parse_openlibrary_search};

#[test]
fn openlibrary_metadata_maps_the_fields() {
    let body = r#"{
        "ISBN:9780441472398": {"details": {
            "title": "The Left Hand of Darkness",
            "authors": [{"name": "Ursula K. Le Guin"}],
            "publishers": ["Ace Books"],
            "publish_date": "March 1969",
            "number_of_pages": 304
        }},
        "ISBN:other": {"details": {"title": "Unrelated"}}
    }"#;
    let meta = parse_metadata(body.as_bytes(), "ISBN:9780441472398");
    assert_eq!(meta["title"], "The Left Hand of Darkness");
    assert_eq!(meta["author"], "Ursula K. Le Guin");
    assert_eq!(meta["pages"], 304);
    assert_eq!(meta["publisher"], "Ace Books");
    assert_eq!(meta["year"], "1969");

    assert!(parse_metadata(br#"{"ISBN:x": {"details": {}}}"#, "ISBN:missing")["title"].is_null());
    assert!(parse_metadata(b"not json", "ISBN:x")["title"].is_null());
}

#[test]
fn openlibrary_search_keeps_docs_with_a_title() {
    let body = r#"{"docs": [
        {"title": "The Left Hand of Darkness", "author_name": ["Ursula K. Le Guin"],
         "isbn": ["garbage", "9780441472398"], "cover_i": 8225155,
         "number_of_pages_median": 304, "first_publish_year": 1969},
        {"author_name": ["No Title Here"]}
    ]}"#;
    let results = parse_openlibrary_search(body.as_bytes());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["isbn"], "9780441472398");
    assert_eq!(results[0]["cover"], "https://covers.openlibrary.org/b/id/8225155-M.jpg?default=false");
    assert_eq!(results[0]["author"], "Ursula K. Le Guin");
    assert_eq!(results[0]["pages"], 304);
    assert_eq!(results[0]["year"], 1969);

    let isbn_only = br#"{"docs": [{"title": "T", "isbn": ["0441472396"]}]}"#;
    let results = parse_openlibrary_search(isbn_only);
    assert_eq!(results[0]["cover"], "https://covers.openlibrary.org/b/isbn/0441472396-M.jpg?default=false");
    assert!(results[0]["pages"].is_null());
    assert!(results[0]["year"].is_null());
}

