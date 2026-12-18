use std::sync::{Mutex, MutexGuard};

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use base64::Engine;
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use tower::ServiceExt;

use athenaeum::{app, auth, config, db, lifespan, reading};

const NOW: i64 = 1_767_225_600;

static LOCK: Mutex<()> = Mutex::new(());

fn setup(password: &str, seed: impl FnOnce(&Connection)) -> (MutexGuard<'static, ()>, tempfile::TempDir, Router) {
    let guard = LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("athenaeum.db");
    std::env::set_var("ATHENAEUM_DB", &path);
    std::env::set_var("ATHENAEUM_NOW", NOW.to_string());
    std::env::set_var("ATHENAEUM_PASSWORD", password);
    std::env::set_var("ATHENAEUM_PLUGIN_TOKEN", "k3y");
    std::env::remove_var("ATHENAEUM_STUB_HTTP");
    lifespan::run(&path).unwrap();
    {
        let con = db::open_at(&path).unwrap();
        seed(&con);
        reading::rebuild_aggregates(&con).unwrap();
    }
    (guard, dir, app::router())
}

fn seed(con: &Connection) {
    con.execute_batch(
        "INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, \
         print_pages, last_read_at, rating, review, status, added_at) VALUES \
         (1, 'The Left Hand of Darkness', 'Ursula K. Le Guin', '9780441478125', 'abc', 3600, 152, 304, 400, \
          1767096000, 4.5, 'A bleak, generous book.', 'reading', 1700000000), \
         (2, 'Piranesi', 'Susanna Clarke', NULL, 'def', 0, 0, 245, NULL, NULL, 3.0, NULL, 'finished', 1700000100), \
         (3, 'Ficciones', 'Jorge Luis Borges', NULL, NULL, 0, 0, NULL, NULL, NULL, NULL, NULL, 'reading', 1700000200), \
         (4, 'Rayuela & <Co>', NULL, NULL, NULL, 0, 0, NULL, NULL, NULL, NULL, NULL, 'abandoned', 1700000300); \
         INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES \
         (1, 1, 1767096000, 600, 304), (1, 2, 1767096000, 600, 304), (1, 3, 1767096000, 600, 304); \
         INSERT INTO annotations (book_id, datetime, page_ref, type, text, note, chapter, pageno) VALUES \
         (1, '2025-12-30T10:00:00', '12', 'highlight', 'A line worth keeping.', 'My thought.', 'Ch', 12), \
         (1, '2025-12-30T10:05:00', '5', 'bookmark', NULL, 'Stopped here.', NULL, 5); \
         INSERT INTO labels (id, name) VALUES (1, 'essays'); \
         INSERT INTO book_labels (book_id, label_id) VALUES (1, 1); \
         INSERT INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context, learned) VALUES \
         ('heliotrope', 1, 'The Left Hand of Darkness', 1767096000, 'the ', ' grew', 0), \
         ('zymurgy', NULL, NULL, 1767096000, NULL, NULL, 1); \
         INSERT INTO tbr (id, title, author, added_at) VALUES (1, 'Queued Book', 'Someone', 1700000000);",
    )
    .unwrap();
}

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn get_as(uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn post_form(uri: &str, pairs: &[(&str, &str)]) -> Request<Body> {
    let body = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap()
}

fn post_json(uri: &str, body: &Value, key: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        builder = builder.header("x-api-key", key);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

fn post_multipart(uri: &str, field: &str, filename: &str, content_type: &str, data: &[u8]) -> Request<Body> {
    let boundary = "----athenaeum-test";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\n").as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

fn header_value(headers: &HeaderMap, name: header::HeaderName) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn count(sql: &str) -> i64 {
    db::open()
        .unwrap()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn index_lists_filters_and_sorts() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, get("/")).await;
    assert_eq!(status, StatusCode::OK);
    for title in ["The Left Hand of Darkness", "Piranesi", "Ficciones"] {
        assert!(body.contains(title), "missing {title}");
    }
    assert!(body.contains("Rayuela &amp; &lt;Co&gt;"), "titles must be escaped");
    assert!(!body.contains("<Co>"), "raw markup leaked into the page");

    let (_, _, body) = send(&router, get("/?sort=title&dir=asc")).await;
    let position = |needle: &str| body.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
    assert!(position("Ficciones") < position("Piranesi"));
    assert!(position("Piranesi") < position("The Left Hand of Darkness"));

    let (_, _, body) = send(&router, get("/?progress=finished")).await;
    assert!(body.contains("progress: \"finished\""), "the filter travels to the page state");

    let (_, _, body) = send(&router, get("/?q=%20%20Left%20%20")).await;
    assert!(body.contains("q: \"left\""), "search is trimmed and lowercased");

    let (_, _, body) = send(&router, get("/?label=essays")).await;
    assert!(body.contains("label: \"essays\""));

    let (_, _, body) = send(&router, get("/?sort=nope&dir=nope&progress=nope&rating=9")).await;
    assert!(body.contains("progress: \"all\""), "an unknown filter falls back to all");
    assert!(body.contains("rating: \"any\""));
}

#[tokio::test]
async fn book_page_reports_speed_and_time_left() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, get("/books/1")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("The Left Hand of Darkness"));
    assert!(body.contains("<div class=\"v num\">6</div>"), "pages per hour");
    assert!(body.contains("25h 20min"), "time left");

    let (status, headers, _) = send(&router, get("/books/999")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/");
}

#[tokio::test]
async fn book_mutations_land() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, headers, _) = send(
        &router,
        post_form("/books/2/rate", &[("rating", "4"), ("review", "Loved it")]),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/books/2");
    let con = db::open().unwrap();
    let (rating, review): (f64, String) = con
        .query_row("SELECT rating, review FROM books WHERE id=2", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(rating, 4.0);
    assert_eq!(review, "Loved it");

    let (status, _, _) = send(&router, post_form("/books/2/status", &[("status", "abandoned")])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(count("SELECT COUNT(*) FROM books WHERE status='abandoned' AND id=2"), 1);

    let (status, _, body) = send(&router, post_form("/books/1/rate", &[("rating", "abc")])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("rating must be a number"), "{body}");

    let (status, headers, _) = send(
        &router,
        post_form("/books/3/labels", &[("labels", "essays, sci-fi")]),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/books/3");
    assert_eq!(count("SELECT COUNT(*) FROM book_labels WHERE book_id=3"), 2);
    assert_eq!(count("SELECT COUNT(*) FROM labels WHERE name='sci-fi'"), 1);

    let (status, _, _) = send(
        &router,
        post_form("/books/bulk", &[("ids", "2,3"), ("action", "finished")]),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(count("SELECT COUNT(*) FROM books WHERE status='finished' AND id IN (2,3)"), 2);

    let (_, headers, _) = send(
        &router,
        post_form("/books/bulk", &[("ids", "2"), ("action", "delete"), ("next", "https://evil.example")]),
    )
    .await;
    assert_eq!(header_value(&headers, header::LOCATION), "/");
    assert_eq!(count("SELECT COUNT(*) FROM books WHERE id=2"), 0);
}

#[tokio::test]
async fn add_book_validates_and_creates() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, post_form("/books", &[("title", ""), ("author", "X")])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("title is required"), "{body}");

    let (status, headers, _) = send(
        &router,
        post_form("/books", &[("title", "Rayuela"), ("author", "Julio Cortazar"), ("pages", "600")]),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/?added=1");
    let con = db::open().unwrap();
    let (title, pages, status): (String, i64, String) = con
        .query_row(
            "SELECT title, total_pages, status FROM books WHERE title='Rayuela'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((title.as_str(), pages, status.as_str()), ("Rayuela", 600, "finished"));
}

#[tokio::test]
async fn pace_reads_recent_days_and_projects_a_finish_date() {
    let (_guard, _dir, router) = setup("", |con| {
        seed(con);
        let recent = chrono::Local::now().timestamp() - 86_400;
        con.execute(
            "UPDATE sessions SET start_time=? WHERE book_id=1",
            [recent],
        )
        .unwrap();
        con.execute("UPDATE books SET pages_read=300 WHERE id=1", [])
            .unwrap();
    });

    let (status, _, body) = send(&router, get("/books/1")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("at this pace"), "a recent pace projects a finish date");
    assert!(body.contains("Time left"));
}

#[tokio::test]
async fn stats_and_calendar_render_their_numbers() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, get("/stats")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Stats</h1>") && body.contains("KOReader only"), "the caveat is a subtitle");
    assert!(body.contains("Longest day"));
    assert!(body.contains("<span data-count=\"200\" data-fmt=\"comma\">200</span>"), "print pages read");
    assert!(body.contains("<span data-count=\"152\" data-fmt=\"comma\">152</span>"), "KOReader pages read");
    assert!(body.contains("1 book not counted"), "missing print page counts");
    assert!(body.contains("in the last twelve months"));
    assert!(body.contains("data-tip=\"Dec 2025 · 30min"), "a month bar names its month and time");
    assert!(body.contains("average across 1 day\""), "a weekday bar says what it averages");
    assert!(body.contains("data-tip=\"30 Dec 2025 · 30 min"), "a heatmap day states its time");
    assert!(body.contains("/calendar?month=2025-12&day=2025-12-30"), "a heatmap day links to the calendar");
    assert!(body.contains("class=\"cv\"") && body.contains(".jpg?v="), "top books show their covers");
    assert!(body.contains("4.5 out of 5"), "top books show their rating");
    assert!(body.contains("class=\"heat-weeks\""), "the phone heatmap is a strip of the recent weeks");

    let (_, _, body) = send(&router, get("/stats?year=2025")).await;
    assert!(body.contains("in 2025"));
    assert!(!body.contains("in the last twelve months"));

    let (_, _, body) = send(&router, get("/stats?year=1999")).await;
    assert!(body.contains("in the last twelve months"), "unknown year falls back");

    let (status, _, body) = send(&router, get("/calendar?month=2025-12")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("December 2025"));
    assert!(body.contains("30m"), "the day cell rounds 1800s up to 30 minutes");
    assert!(body.contains("cal-book"));

    let (_, _, body) = send(&router, get("/calendar?month=nope")).await;
    assert!(body.contains("January 2026"), "a bad month falls back to this one");

    let (_, _, body) = send(&router, get("/calendar?month=2025-12&partial=1")).await;
    assert!(body.contains("cal-panel"));
    assert!(!body.contains("<!doctype html>"), "the partial is just the panel");
}

#[tokio::test]
async fn annotations_export_and_edit() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, headers, body) = send(&router, get("/books/1/annotations.md")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_value(&headers, header::CONTENT_TYPE), "text/markdown; charset=utf-8");
    assert_eq!(
        header_value(&headers, header::CONTENT_DISPOSITION),
        "attachment; filename=\"The_Left_Hand_of_Darkness-annotations.md\""
    );
    for expected in [
        "# The Left Hand of Darkness",
        "## Highlights",
        "> A line worth keeping.",
        "> *— Ch — p. 12*",
        "## Bookmarks",
        "- p. 5",
    ] {
        assert!(body.contains(expected), "missing {expected} in\n{body}");
    }

    let (status, headers, _) = send(
        &router,
        post_form(
            "/books/1/annotations/edit",
            &[
                ("text", "Rewritten."),
                ("note", "A different thought."),
                ("pageno", "12"),
                ("datetime", "2025-12-30T10:00:00"),
                ("page_ref", "12"),
            ],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1#highlights");
    assert_eq!(count("SELECT COUNT(*) FROM annotations WHERE text='Rewritten.'"), 1);

    let (_, headers, _) = send(
        &router,
        post_form(
            "/books/1/annotations/edit",
            &[
                ("text", "Ignored for bookmarks."),
                ("note", "Kept note."),
                ("datetime", "2025-12-30T10:05:00"),
                ("page_ref", "5"),
            ],
        ),
    )
    .await;
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1#bookmarks");
    assert_eq!(
        count("SELECT COUNT(*) FROM annotations WHERE page_ref='5' AND text IS NULL AND note='Kept note.'"),
        1,
        "a bookmark keeps its text empty"
    );

    let (_, headers, _) = send(
        &router,
        post_form(
            "/books/1/annotations/edit",
            &[("text", "Typed by hand."), ("note", ""), ("pageno", ""), ("datetime", ""), ("page_ref", "")],
        ),
    )
    .await;
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1#highlights");
    assert_eq!(count("SELECT COUNT(*) FROM annotations WHERE page_ref LIKE 'm:%'"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM annotations WHERE type='highlight' AND text='Typed by hand.'"), 1);

    let (status, headers, _) = send(
        &router,
        post_form(
            "/books/1/annotations/delete",
            &[("datetime", "2025-12-30T10:00:00"), ("page_ref", "12")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1#highlights");
    assert_eq!(count("SELECT COUNT(*) FROM annotations WHERE page_ref='12'"), 0);

    let (status, _, _) = send(
        &router,
        post_form("/books/1/annotations/delete", &[("datetime", "2025-12-30T10:00:00")]),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn vocabulary_list_study_and_learn() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, get("/vocabulary")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("heliotrope"));
    assert!(!body.contains("zymurgy"), "pending is the default filter");
    assert!(body.contains("the heliotrope grew"), "context sentence");

    let (_, _, body) = send(&router, get("/vocabulary?show=learned")).await;
    assert!(body.contains("zymurgy"));
    assert!(!body.contains("heliotrope"));

    let (_, _, body) = send(&router, get("/vocabulary?q=helio")).await;
    assert!(body.contains("heliotrope"));

    let (_, _, body) = send(&router, get("/vocabulary/study")).await;
    assert!(body.contains("flashcard-word"), "{body}");
    assert!(body.contains("heliotrope"));

    let (status, headers, _) = send(
        &router,
        post_form(
            "/vocabulary/learn",
            &[("word", "heliotrope"), ("learned", "1"), ("next", "/vocabulary?show=all")],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/vocabulary?show=all");
    assert_eq!(count("SELECT COUNT(*) FROM vocabulary WHERE word='heliotrope' AND learned=1"), 1);

    let (_, headers, _) = send(
        &router,
        post_form(
            "/vocabulary/learn",
            &[("word", "zymurgy"), ("learned", "0"), ("next", "https://evil.example")],
        ),
    )
    .await;
    assert_eq!(header_value(&headers, header::LOCATION), "/", "an unsafe next is dropped");

    let (status, _, _) = send(&router, post_form("/vocabulary/learn", &[("word", "")])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tbr_adds_trims_and_validates() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, get("/tbr")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Queued Book"));

    let (status, headers, _) = send(&router, post_form("/tbr", &[("title", "  New Book  ")])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/tbr");
    assert_eq!(count("SELECT COUNT(*) FROM tbr WHERE title='New Book'"), 1);

    let (status, _, _) = send(&router, post_form("/tbr", &[("title", "")])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = send(&router, post_form("/tbr/1/delete", &[])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(count("SELECT COUNT(*) FROM tbr WHERE id=1"), 0);
}

#[tokio::test]
async fn covers_are_served_and_uploaded() {
    let (_guard, _dir, router) = setup("", seed);
    let covers = config::covers_dir();
    std::fs::create_dir_all(&covers).unwrap();
    std::fs::write(covers.join("1.jpg"), b"\xff\xd8\xff\xe0not-really-a-jpeg").unwrap();

    let (status, headers, _) = send(&router, get("/covers/1.jpg?v=7")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_value(&headers, header::CONTENT_TYPE), "image/jpeg");

    let (status, _, _) = send(&router, get("/covers/9.jpg")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, headers, _) = send(
        &router,
        post_multipart("/books/1/cover", "cover", "cover.jpg", "image/jpeg", b"\xff\xd8\xff\xe0data"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1");
    assert_eq!(count("SELECT cover_custom FROM books WHERE id=1"), 1);

    let big = {
        let photo = image::RgbImage::from_fn(2400, 3200, |x, y| {
            image::Rgb([(x * 255 / 2400) as u8, (y * 255 / 3200) as u8, 128])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(photo)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let (status, _, _) = send(
        &router,
        post_multipart("/books/1/cover", "cover", "cover.png", "image/png", &big),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let stored = std::fs::read(covers.join("1.jpg")).unwrap();
    assert_eq!(&stored[..3], b"\xff\xd8\xff", "a big upload is stored as a JPEG");
    let (width, height) = image::image_dimensions(covers.join("1.jpg")).unwrap();
    assert!(width <= 1200 && height <= 1800, "{width}x{height}");

    let (_, headers, _) = send(
        &router,
        post_multipart("/books/1/cover", "cover", "cover.txt", "text/plain", b"nope"),
    )
    .await;
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1?error=Not+an+image");

    let (status, _, _) = send(&router, post_form("/books/1/cover/remove", &[])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(!covers.join("1.jpg").exists());
}

#[tokio::test]
async fn count_koreader_and_clear_stats() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, _) = send(&router, post_form("/books/1/clear-stats", &[])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(count("SELECT COUNT(*) FROM sessions WHERE book_id=1"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM days"), 0);

    let (status, headers, _) = send(&router, post_form("/books/1/count-koreader", &[])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/books/1");
    assert_eq!(count("SELECT pages_read FROM books WHERE id=1"), 0);
}

#[tokio::test]
async fn json_api_and_database_download() {
    let (_guard, _dir, router) = setup("", seed);

    let (status, headers, body) = send(&router, get("/api/books.json")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_value(&headers, header::CACHE_CONTROL), "private, no-store");
    let books: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(books.as_array().unwrap().len(), 4);
    assert_eq!(books[0]["title"], "The Left Hand of Darkness", "newest reading activity first");
    assert_eq!(books[0]["status"], "reading");

    let (status, _, body) = send(&router, get("/api/search?q=")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "[]");

    let (status, headers, body) = send(&router, get("/db/download")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_value(&headers, header::CONTENT_DISPOSITION), "attachment; filename=\"athenaeum.db\"");
    assert!(body.starts_with("SQLite format 3"), "the download is a database");
}

#[tokio::test]
async fn plugin_import_writes_books_sessions_annotations_and_words() {
    let (_guard, _dir, router) = setup("", seed);

    let payload = json!({
        "version": "0.3.4",
        "books": [{
            "md5": "ffff",
            "title": "  Moby   Dick ",
            "authors": "Herman;Melville",
            "pages": 720,
            "total_read_time": 5400,
            "total_read_pages": 120,
            "last_open": 1767096000
        }],
        "stats": [{"book_md5": "ffff", "page": 3, "start_time": 1767096000, "duration": 600, "total_pages": 720}],
        "annotations": {"ffff": [
            {"datetime": "2025-12-30T10:00:00", "page": "3", "type": "highlight", "text": "Synced line.", "pageno": 3}
        ]},
        "vocab": [{"word": "harpoon", "title": "Moby Dick", "create_time": 1767096000, "prev_context": "the ", "next_context": " flew"}]
    });

    let (status, _, body) = send(&router, post_json("/api/plugin/import", &payload, Some("k3y"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"message":"Upload successful","created":1}"#);
    let con = db::open().unwrap();
    let (title, author, status): (String, String, String) = con
        .query_row(
            "SELECT title, author, status FROM books WHERE md5='ffff'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((title.as_str(), author.as_str(), status.as_str()), ("Moby Dick", "Herman,Melville", "reading"));
    assert_eq!(
        count("SELECT COUNT(*) FROM sessions WHERE book_id=(SELECT id FROM books WHERE md5='ffff')"),
        1
    );
    assert_eq!(count("SELECT COUNT(*) FROM annotations WHERE text='Synced line.'"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM vocabulary WHERE word='harpoon' AND book_id IS NOT NULL"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM days"), 1, "aggregates are rebuilt after the import");

    let old = json!({"version": "0.3.3"});
    let (status, _, body) = send(&router, post_json("/api/plugin/import", &old, Some("k3y"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("need >=0.3.4"));

    let bad_type = json!({"version": "0.3.4", "annotations": {"x": [{"type": "scribble"}]}});
    let (status, _, body) = send(&router, post_json("/api/plugin/import", &bad_type, Some("k3y"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Annotation type is required"));

    let (status, _, _) = send(&router, post_json("/api/plugin/import", &payload, Some("wrong"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn koreader_upload_imports_and_rejects_garbage() {
    let (_guard, _dir, router) = setup("", seed);
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string("tests/fixtures/reading/koreader/basic.json").unwrap(),
    )
    .unwrap();
    let data = base64::engine::general_purpose::STANDARD
        .decode(fixture["data_b64"].as_str().unwrap())
        .unwrap();

    let (status, headers, _) = send(
        &router,
        post_multipart("/import", "file", "statistics.sqlite3", "application/octet-stream", &data),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/?imported=1");
    assert_eq!(count("SELECT COUNT(*) FROM books WHERE title='The Hobbit'"), 1);
    assert_eq!(
        count("SELECT COUNT(*) FROM sessions WHERE book_id=(SELECT id FROM books WHERE title='The Hobbit')"),
        2
    );

    let (status, headers, _) = send(
        &router,
        post_multipart("/import", "file", "statistics.sqlite3", "application/octet-stream", b"not a database"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/?error=not-a-database");
}

#[tokio::test]
async fn password_gate_redirects_and_logs_in() {
    let (_guard, _dir, router) = setup("hunter2", seed);

    let (status, headers, _) = send(&router, get("/")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/login");

    let (status, _, _) = send(&router, get("/login")).await;
    assert_eq!(status, StatusCode::OK);

    let (status, headers, _) = send(&router, post_form("/login", &[("password", "nope")])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/login?error=Wrong+password");

    let (status, headers, _) = send(&router, post_form("/login", &[("password", "hunter2")])).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = header_value(&headers, header::SET_COOKIE);
    let session = cookie.split(';').next().unwrap().to_string();
    assert!(session.starts_with("athenaeum_session="), "{cookie}");

    let (status, _, body) = send(&router, get_as("/", &session)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("The Left Hand of Darkness"));

    let token = auth::make_token("hunter2", "abc", NOW + 3600);
    let stale = format!("athenaeum_session={token}");
    let (status, _, _) = send(&router, get_as("/", &stale)).await;
    assert_eq!(status, StatusCode::OK);

    let (status, headers, _) = send(
        &router,
        Request::builder()
            .method("POST")
            .uri("/logout")
            .header(header::COOKIE, &session)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/login");
    assert!(header_value(&headers, header::SET_COOKIE).contains("Max-Age=0"));

    let (status, headers, _) = send(&router, get_as("/", "athenaeum_session=1|abc|deadbeef")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(header_value(&headers, header::LOCATION), "/login");
}

#[tokio::test]
async fn chat_page_shows_setup_hint_and_validates_questions() {
    std::env::remove_var("ATHENAEUM_AI_URL");
    std::env::remove_var("ATHENAEUM_AI_MODEL");
    let (_guard, _dir, router) = setup("", seed);

    let (status, _, body) = send(&router, get("/chat")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("ATHENAEUM_AI_URL"));
    assert!(body.contains("id=\"chat-log\""));

    let (_, _, library) = send(&router, get("/")).await;
    assert!(!library.contains("href=\"/chat\""), "nav hides chat until the three vars are set");

    let (status, _, body) = send(&router, post_json("/chat", &json!({"q": "which author do I read the most?"}), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("not configured"), "{body}");

    let (status, _, body) = send(&router, post_json("/chat", &json!({"q": "  "}), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Ask something first"), "{body}");
}
