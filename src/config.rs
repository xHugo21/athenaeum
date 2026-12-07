use std::env;
use std::path::{Path, PathBuf};

pub fn db_path() -> PathBuf {
    PathBuf::from(env::var("ATHENAEUM_DB").unwrap_or_else(|_| "athenaeum.db".into()))
}

pub fn covers_dir() -> PathBuf {
    db_path().parent().unwrap_or(Path::new("")).join("covers")
}

pub fn cover_path(book_id: i64) -> PathBuf {
    covers_dir().join(format!("{book_id}.jpg"))
}
