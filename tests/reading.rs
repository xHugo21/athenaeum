use std::fs;
use std::path::PathBuf;

use base64::Engine;
use rusqlite::Connection;
use serde_json::{json, Value};

use athenaeum::koreader::{norm, parse_koreader, BookStats};
extern "C" {
    fn tzset();
}

use athenaeum::reading::{
    book_index, find_book, pages_read_equiv, read_pages, read_pct, rebuild_aggregates,
    remember_book,
};

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/reading")
        .join(name);
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn work_dir(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("athenaeum-reading-{name}"));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).unwrap();
    work
}

fn fresh_db(name: &str) -> (Connection, PathBuf) {
    let work = work_dir(name);
    let path = work.join("athenaeum.db");
    std::env::set_var("ATHENAEUM_DB", &path);
    let con = athenaeum::db::open_at(&path).unwrap();
    con.execute_batch(athenaeum::db::SCHEMA).unwrap();
    (con, work)
}

fn as_i64(value: &Value) -> Option<i64> {
    value.as_i64()
}

fn as_str(value: &Value) -> Option<&str> {
    value.as_str()
}

fn stats_json(stats: &[BookStats]) -> Value {
    Value::Array(
        stats
            .iter()
            .map(|s| {
                json!({
                    "title": s.title,
                    "author": s.author,
                    "total_seconds": s.total_seconds,
                    "pages_read": s.pages_read,
                    "total_pages": s.total_pages,
                    "last_read_at": s.last_read_at,
                    "md5": s.md5,
                    "sessions": s.sessions.iter().map(|x| json!([x.0, x.1, x.2, x.3])).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

#[test]
fn norm_matches_reference() {
    for case in fixture("norm.json").as_array().unwrap() {
        let input = as_str(&case["input"]).unwrap();
        assert_eq!(norm(input), as_str(&case["expected"]).unwrap(), "input {input:?}");
    }
}

#[test]
fn koreader_matches_reference() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reading/koreader");
    let mut checked = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let case = as_str(&doc["case"]).unwrap();
        let data = base64::engine::general_purpose::STANDARD
            .decode(as_str(&doc["data_b64"]).unwrap())
            .unwrap();
        match parse_koreader(&data) {
            Ok(stats) => {
                let expected = doc.get("expected").unwrap_or(&Value::Null);
                assert_eq!(stats_json(&stats), *expected, "case {case}");
            }
            Err(message) => {
                let expected = doc
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or_else(|| panic!("case {case}: unexpected error {message}"));
                assert_eq!(expected, message, "case {case}");
            }
        }
        checked += 1;
    }
    assert!(checked >= 8, "expected the koreader fixtures, got {checked}");
}

#[test]
fn read_pages_matches_reference() {
    for (index, case) in fixture("read_pages.json").as_array().unwrap().iter().enumerate() {
        let (con, work) = fresh_db(&format!("pages-{index}"));
        con.execute("INSERT INTO books (id, title, added_at) VALUES (1, 'Book', 1700000000)", [])
            .unwrap();
        for session in case["sessions"].as_array().unwrap() {
            let s = session.as_array().unwrap();
            con.execute(
                "INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES (1,?,?,?,?)",
                (as_i64(&s[0]), as_i64(&s[2]), 60, as_i64(&s[1])),
            )
            .unwrap();
        }
        let actual = read_pages(&con, 1, as_i64(&case["page_count"]).unwrap()).unwrap();
        drop(con);
        fs::remove_dir_all(&work).unwrap();
        assert_eq!(actual, as_i64(&case["expected"]).unwrap(), "case {}", case["case"]);
    }
}

#[test]
fn percentages_match_reference() {
    let doc = fixture("percentages.json");
    for case in doc["read_pct"].as_array().unwrap() {
        assert_eq!(
            read_pct(as_i64(&case["pages_read"]), as_i64(&case["page_count"])),
            as_i64(&case["expected"]),
            "read_pct({:?}, {:?})",
            case["pages_read"],
            case["page_count"]
        );
    }
    for case in doc["pages_read_equiv"].as_array().unwrap() {
        assert_eq!(
            pages_read_equiv(
                as_i64(&case["pages_read"]),
                as_i64(&case["total_pages"]),
                as_i64(&case["print_pages"])
            ),
            as_i64(&case["expected"]).unwrap(),
            "pages_read_equiv({:?}, {:?}, {:?})",
            case["pages_read"],
            case["total_pages"],
            case["print_pages"]
        );
    }
}

#[test]
fn book_index_matches_reference() {
    let doc = fixture("index.json");
    let (con, work) = fresh_db("index");
    for book in doc["books"].as_array().unwrap() {
        let b = book.as_array().unwrap();
        con.execute(
            "INSERT INTO books (id, title, author, md5, added_at) VALUES (?,?,?,?,?)",
            (as_i64(&b[0]), as_str(&b[1]), as_str(&b[2]), as_str(&b[3]), 1700000000),
        )
        .unwrap();
    }
    let mut index = book_index(&con).unwrap();
    for case in doc["queries"].as_array().unwrap() {
        if let Some(remember) = case.get("remember") {
            remember_book(
                &mut index,
                as_i64(&remember["id"]).unwrap(),
                as_str(&remember["title"]).unwrap(),
                as_str(&remember["author"]),
                as_str(&remember["md5"]),
            );
        }
        let query = &case["query"];
        let found = find_book(
            &index,
            as_str(&query["title"]).unwrap(),
            as_str(&query["author"]),
            as_str(&query["md5"]),
        );
        assert_eq!(
            found.map(|e| e.id),
            as_i64(&case["expected"]),
            "case {}",
            case["case"]
        );
    }
    drop(con);
    fs::remove_dir_all(&work).unwrap();
}

fn utc() {
    std::env::set_var("TZ", "UTC");
    unsafe { tzset() };
}

fn check_rebuild(case: &Value, index: usize) {
    {        let (con, work) = fresh_db(&format!("rebuild-{index}"));
        for book in case["books"].as_array().unwrap() {
            let b = book.as_array().unwrap();
            con.execute(
                "INSERT INTO books (id, title, total_pages, pages_read, added_at) VALUES (?,?,?,?,?)",
                (as_i64(&b[0]), format!("Book {}", b[0]), as_i64(&b[1]), as_i64(&b[2]), 1700000000),
            )
            .unwrap();
        }
        for session in case["sessions"].as_array().unwrap() {
            let s = session.as_array().unwrap();
            con.execute(
                "INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES (?,?,?,?,?)",
                (as_i64(&s[0]), as_i64(&s[1]), as_i64(&s[2]), as_i64(&s[3]), as_i64(&s[4])),
            )
            .unwrap();
        }
        rebuild_aggregates(&con).unwrap();

        let days: Vec<Value> = rows(&con, "SELECT day, seconds, pages FROM days ORDER BY day",
            &["day", "seconds", "pages"]);
        let book_days: Vec<Value> = rows(&con,
            "SELECT book_id, day, seconds, pages FROM book_days ORDER BY book_id, day",
            &["book_id", "day", "seconds", "pages"]);
        let hours: Vec<Value> = rows(&con, "SELECT hour, seconds FROM hours ORDER BY hour",
            &["hour", "seconds"]);
        let books: Vec<Value> = rows(&con, "SELECT id, pages_read FROM books ORDER BY id",
            &["id", "pages_read"]);

        drop(con);
        fs::remove_dir_all(&work).unwrap();

        let expected = &case["expected"];
        assert_eq!(Value::Array(days), expected["days"], "days in case {}", case["case"]);
        assert_eq!(Value::Array(book_days), expected["book_days"], "book_days in case {}", case["case"]);
        assert_eq!(Value::Array(hours), expected["hours"], "hours in case {}", case["case"]);
        assert_eq!(Value::Array(books), expected["books"], "books in case {}", case["case"]);
    }
}

#[test]
fn rebuild_matches_reference() {
    utc();
    for (index, case) in fixture("rebuild.json").as_array().unwrap().iter().enumerate() {
        check_rebuild(case, index);
    }
}

#[test]
fn rebuild_real_database_matches_reference() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reading-local");
    if !dir.is_dir() {
        return;
    }
    utc();
    let mut checked = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let case: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        check_rebuild(&case, checked);
        checked += 1;
    }
    assert!(checked > 0, "reading-local exists but held no cases");
}

fn rows(con: &Connection, sql: &str, columns: &[&str]) -> Vec<Value> {
    let mut stmt = con.prepare(sql).unwrap();
    let mut out = Vec::new();
    let mut results = stmt.query([]).unwrap();
    while let Some(row) = results.next().unwrap() {
        let mut object = serde_json::Map::new();
        for (index, column) in columns.iter().enumerate() {
            let value: rusqlite::types::Value = row.get(index).unwrap();
            let json = match value {
                rusqlite::types::Value::Null => Value::Null,
                rusqlite::types::Value::Integer(i) => json!(i),
                rusqlite::types::Value::Real(f) => json!(f),
                rusqlite::types::Value::Text(s) => json!(s),
                rusqlite::types::Value::Blob(b) => json!(b),
            };
            object.insert((*column).to_string(), json);
        }
        out.push(Value::Object(object));
    }
    out
}
