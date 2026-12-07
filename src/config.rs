use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const SESSION_COOKIE: &str = "athenaeum_session";

pub fn db_path() -> PathBuf {
    PathBuf::from(env::var("ATHENAEUM_DB").unwrap_or_else(|_| "athenaeum.db".into()))
}

pub fn covers_dir() -> PathBuf {
    db_path().parent().unwrap_or(Path::new("")).join("covers")
}

pub fn cover_path(book_id: i64) -> PathBuf {
    covers_dir().join(format!("{book_id}.jpg"))
}

pub fn static_dir() -> PathBuf {
    PathBuf::from("app/static")
}

pub fn templates_dir() -> PathBuf {
    PathBuf::from("app/templates")
}

pub fn password() -> String {
    env::var("ATHENAEUM_PASSWORD").unwrap_or_default()
}

pub fn plugin_token() -> String {
    env::var("ATHENAEUM_PLUGIN_TOKEN").unwrap_or_default()
}

pub fn static_v() -> i64 {
    if let Some(value) = env::var("ATHENAEUM_STATIC_V").ok().and_then(|v| v.parse().ok()) {
        return value;
    }
    let mut newest = 0;
    if let Ok(entries) = fs::read_dir(static_dir()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".css") || name.ends_with(".js") {
                if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                    if let Ok(epoch) = modified.duration_since(UNIX_EPOCH) {
                        newest = newest.max(epoch.as_secs() as i64);
                    }
                }
            }
        }
    }
    newest
}

pub fn today() -> chrono::NaiveDate {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(now(), 0)
        .single()
        .map(|stamp| stamp.date_naive())
        .unwrap_or_default()
}

pub fn now() -> i64 {
    if let Some(pinned) = env::var("ATHENAEUM_NOW").ok().and_then(|v| v.parse().ok()) {
        return pinned;
    }
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
