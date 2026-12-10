use athenaeum::chat::{extract_sql, is_safe_select, run_query};
use athenaeum::db;

#[test]
fn extract_sql_strips_fences_language_tags_and_semicolons() {
    assert_eq!(extract_sql("```sql\nSELECT 1\n```"), "SELECT 1");
    assert_eq!(extract_sql("```\nSELECT 1\n```"), "SELECT 1");
    assert_eq!(extract_sql("SELECT 1;"), "SELECT 1");
    assert_eq!(extract_sql("  SELECT 1  "), "SELECT 1");
}

#[test]
fn only_a_single_select_or_with_is_allowed() {
    assert!(is_safe_select("SELECT 1"));
    assert!(is_safe_select("  with x as (select 1) select * from x"));
    assert!(!is_safe_select("SELECT 1; DELETE FROM books"));
    assert!(!is_safe_select("DELETE FROM books"));
    assert!(!is_safe_select("ATTACH 'x' AS y"));
    assert!(!is_safe_select("PRAGMA query_only=OFF"));
}

#[test]
fn run_query_reads_rows_and_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("athenaeum.db");
    std::env::set_var("ATHENAEUM_DB", &path);
    {
        let con = db::startup(&path).unwrap();
        con.execute(
            "INSERT INTO books (title, author, rating, status, added_at) VALUES ('Piranesi', 'Susanna Clarke', 4.5, 'finished', 1700000000)",
            [],
        )
        .unwrap();
    }
    let (columns, rows) = run_query("SELECT title, rating FROM books").unwrap();
    assert_eq!(columns, vec!["title".to_string(), "rating".to_string()]);
    assert_eq!(rows[0][0], serde_json::json!("Piranesi"));
    assert_eq!(rows[0][1], serde_json::json!(4.5));
    assert!(run_query("DELETE FROM books").is_err());
    let library = athenaeum::chat::library();
    assert!(library.contains("Piranesi — Susanna Clarke (finished)"), "{library}");
}
