use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Datelike;

use crate::config;
use crate::db;

const KEEP: usize = 2;
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const LAST: &str = "athenaeum-last.db";

pub fn dir(db: &Path) -> PathBuf {
    db.parent().unwrap_or(Path::new("")).join("backups")
}

pub fn run(db: PathBuf, dir: PathBuf) {
    tokio::spawn(async move {
        loop {
            let (db, dir) = (db.clone(), dir.clone());
            if let Ok(Err(error)) = tokio::task::spawn_blocking(move || weekly(&db, &dir)).await {
                eprintln!("backup failed: {error}");
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

pub fn weekly(db: &Path, dir: &Path) -> io::Result<()> {
    let week = config::today().iso_week();
    let stamp = format!("{:04}-W{:02}", week.year(), week.week());
    fs::create_dir_all(dir)?;
    let snapshot = dir.join(format!("athenaeum-{stamp}.db"));
    if !snapshot.exists() {
        copy_db(db, &snapshot)?;
        copy_covers(db, &dir.join(format!("covers-{stamp}")))?;
    }
    prune(dir)
}

pub fn stop(db: &Path, dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    copy_db(db, &dir.join(LAST))
}

pub fn prune(dir: &Path) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(dir) else { return Ok(()) };
    let mut items: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|entry| (entry.file_name().to_string_lossy().to_string(), entry.path()))
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    for family in ["athenaeum-", "covers-"] {
        let mut kept = 0;
        for (name, path) in &items {
            if !name.starts_with(family) || name == LAST || name.ends_with(".part") {
                continue;
            }
            kept += 1;
            if kept > KEEP {
                if path.is_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
        }
    }
    Ok(())
}

fn copy_db(db: &Path, target: &Path) -> io::Result<()> {
    let part = target.with_extension("part");
    let _ = fs::remove_file(&part);
    let escaped = part.display().to_string().replace('\'', "''");
    let con = db::open_at(db).map_err(io::Error::other)?;
    con.execute_batch(&format!("VACUUM INTO '{escaped}'"))
        .map_err(io::Error::other)?;
    drop(con);
    fs::rename(&part, target)
}

fn copy_covers(db: &Path, target: &Path) -> io::Result<()> {
    let covers = db.parent().unwrap_or(Path::new("")).join("covers");
    let Ok(entries) = fs::read_dir(&covers) else { return Ok(()) };
    fs::create_dir_all(target)?;
    for entry in entries.flatten() {
        if entry.path().is_file() {
            fs::copy(entry.path(), target.join(entry.file_name()))?;
        }
    }
    Ok(())
}
