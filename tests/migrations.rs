use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

fn dump(path: &Path) -> Value {
    let con = Connection::open(path).unwrap();
    let user_version: i64 = con.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    let names: Vec<String> = {
        let mut stmt = con
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    let mut tables = Map::new();
    for name in names {
        let mut stmt = con.prepare(&format!("SELECT * FROM {name} ORDER BY rowid")).unwrap();
        let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
        let mut out = Vec::new();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let mut obj = Map::new();
            for (i, column) in columns.iter().enumerate() {
                obj.insert(column.clone(), as_json(row.get::<_, SqlValue>(i).unwrap()));
            }
            out.push(Value::Object(obj));
        }
        tables.insert(name, Value::Array(out));
    }
    json!({ "user_version": user_version, "tables": tables })
}

fn as_json(value: SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(i) => json!(i),
        SqlValue::Real(f) => json!(f),
        SqlValue::Text(s) => json!(s),
        SqlValue::Blob(b) => json!(b),
    }
}

fn case_dirs() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut cases = Vec::new();
    for dir in ["tests/fixtures/migrations", "tests/fixtures/migrations-local"] {
        let path = root.join(dir);
        if !path.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&path).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_dir() {
                cases.push(entry.path());
            }
        }
    }
    cases.sort();
    cases
}

#[test]
fn startup_matches_reference_dumps() {
    let cases = case_dirs();
    assert!(!cases.is_empty(), "no migration fixtures found");

    for case in cases {
        let name = case.file_name().unwrap().to_string_lossy().to_string();
        let input_sql = fs::read_to_string(case.join("input.sql")).unwrap();
        let expected: Value =
            serde_json::from_str(&fs::read_to_string(case.join("expected.json")).unwrap()).unwrap();
        let covers: Vec<i64> = expected["covers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();

        let work = std::env::temp_dir().join(format!("athenaeum-migrate-{name}"));
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(work.join("covers")).unwrap();
        for id in &covers {
            fs::write(work.join("covers").join(format!("{id}.jpg")), b"jpeg").unwrap();
        }
        let db_path = work.join("athenaeum.db");
        std::env::set_var("ATHENAEUM_DB", &db_path);

        let seed = Connection::open(&db_path).unwrap();
        seed.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        seed.execute_batch(&input_sql).unwrap();
        drop(seed);

        athenaeum::db::startup(&db_path).unwrap();

        let rerun = athenaeum::db::open_at(&db_path).unwrap();
        athenaeum::db::migrate(&rerun).unwrap();
        drop(rerun);

        let actual = dump(&db_path);
        let mut want = expected.clone();
        want.as_object_mut().unwrap().remove("covers");
        assert_eq!(actual, want, "case {name} diverged");

        fs::remove_dir_all(&work).unwrap();
    }
}
