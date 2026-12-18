#![recursion_limit = "512"]

use std::fs;

use serde_json::json;

use athenaeum::templates;

fn context() -> serde_json::Value {
    json!({
        "static_v": config_hash(),
        "session": false,
        "request": {"url": {"path": "/", "query": ""}},
        "b": {
            "id": 1, "title": "A Title", "author": "An Author", "isbn": "9780441478125",
            "status": "reading", "rating": 4.0, "review": "A review.", "md5": "abc",
            "pages_read": 100, "total_pages": 200, "print_pages": 220, "isbn_pages": null,
            "total_seconds": 3600, "added_at": 1_700_000_000, "last_read_at": 1_767_096_000,
            "cover_custom": 0, "spine_bg": "#334455", "spine_fg": "#ffffff",
            "pct": 50, "labels": [],
        },
        "a": {
            "datetime": "2025-12-30T10:00:00", "page_ref": "12", "type": "highlight",
            "text": "A line.", "note": "A note.", "chapter": "Ch", "pageno": 12,
        },
        "books": [], "labels": [], "missing": [], "words": [], "top": [],
        "weeks": [], "recent_weeks": [], "recent_months": [], "month_bars": [], "wd_bars": [], "hour_bars": [],
        "selected_books": [], "events": [], "cells": [],
        "totals": {"n": 0, "secs": 0, "avg_rating": null},
        "years": [2025], "year": null, "secs": 0, "span": "in 2025", "streak_label": "current streak",
        "pages_total": 0, "koreader_pages": 0, "max_month": 1, "max_wd": 1, "max_hour": 1,
        "month_avg": 0, "month_avg_pct": 0.0, "month_avg_label": "",
        "peak_x": 0.0, "peak_y": 0.0, "peak_tip": "", "today": "2025-12-30",
        "profile_line": "", "profile_area": "", "cur_streak": 0, "best_streak": 0,
        "pending": 0, "learned": 0, "total": 0, "studiable": 0, "show": "pending", "q": "",
        "v": {
            "word": "heliotrope", "book_id": 1, "book_title": "A Title",
            "create_time": 1_767_096_000, "prev_context": "the ", "next_context": " grew",
            "learned": 0, "definition": "A flower.",
        },
    })
}

fn config_hash() -> i64 {
    i64::from(u32::from_be_bytes([0x5a, 0x5a, 0x5a, 0x5a]))
}

#[test]
fn every_template_compiles_and_renders() {
    let env = templates::environment();
    let mut names: Vec<String> = fs::read_dir("templates")
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(".html"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 18, "expected the template set, got {names:?}");

    for name in names {
        let template = env
            .get_template(&name)
            .unwrap_or_else(|error| panic!("{name} does not compile: {error}"));
        let rendered = template
            .render(context())
            .unwrap_or_else(|error| panic!("{name} does not render: {error}"));
        assert!(!rendered.contains("template error"), "{name} rendered an error:\n{rendered}");
    }
}

#[test]
fn a_full_page_needs_its_context() {
    let env = templates::environment();
    let template = env.get_template("login.html").unwrap();
    let rendered = template.render(context()).unwrap();
    assert!(rendered.starts_with("<!doctype html>"), "login.html extends base.html");
    assert!(rendered.contains("/static/app.css?v=1515870810"), "assets carry the cache buster");
    assert!(rendered.contains("action=\"/login\""), "the form posts to /login");
}
