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
    PathBuf::from("static")
}

pub fn templates_dir() -> PathBuf {
    PathBuf::from("templates")
}

pub fn password() -> String {
    env::var("ATHENAEUM_PASSWORD").unwrap_or_default()
}

pub fn plugin_token() -> String {
    env::var("ATHENAEUM_PLUGIN_TOKEN").unwrap_or_default()
}

pub fn ai_url() -> String {
    env::var("ATHENAEUM_AI_URL").unwrap_or_default()
}

pub fn ai_model() -> String {
    env::var("ATHENAEUM_AI_MODEL").unwrap_or_default()
}

pub fn ai_api_key() -> String {
    env::var("ATHENAEUM_AI_API_KEY").unwrap_or_default()
}

pub fn hardcover_token() -> String {
    env::var("ATHENAEUM_HARDCOVER_TOKEN").unwrap_or_default()
}

pub fn ai_enabled() -> bool {
    !ai_url().is_empty() && !ai_model().is_empty() && !ai_api_key().is_empty()
}

pub fn static_v() -> i64 {
    static CACHE: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(static_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "css" || ext == "js"))
            .filter_map(|path| {
                let name = path.file_name()?.to_string_lossy().to_string();
                Some((name, fs::read(&path).ok()?))
            })
            .collect();
        files.sort();
        let mut digest = Sha256::new();
        for (name, bytes) in &files {
            digest.update(name.as_bytes());
            digest.update(bytes);
        }
        let hash = digest.finalize();
        i64::from(u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]))
    })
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
