use std::fs;
use std::path::{Path, PathBuf};

use athenaeum::{backups, db};

fn entries(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect()
}

fn family(dir: &Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = entries(dir)
        .into_iter()
        .filter(|name| name.starts_with(prefix) && name != "athenaeum-last.db")
        .collect();
    names.sort();
    names
}

fn add(db: &Path, title: &str) {
    db::open_at(db)
        .unwrap()
        .execute(
            "INSERT INTO books (title, author, status, added_at) VALUES (?, 'someone', 'finished', 1700000000)",
            [title],
        )
        .unwrap();
}

fn titles(db: &Path) -> Vec<String> {
    let con = db::open_at(db).unwrap();
    let mut stmt = con.prepare("SELECT title FROM books ORDER BY title").unwrap();
    let rows = stmt.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

#[test]
fn a_weekly_copy_per_week_kept_twice_and_a_fresh_one_on_stop() {
    let holder = tempfile::tempdir().unwrap();
    let path: PathBuf = holder.path().join("athenaeum.db");
    {
        let con = db::startup(&path).unwrap();
        con.execute(
            "INSERT INTO books (title, author, status, added_at) VALUES ('Piranesi', 'Susanna Clarke', 'finished', 1700000000)",
            [],
        )
        .unwrap();
    }
    fs::create_dir_all(holder.path().join("covers")).unwrap();
    fs::write(holder.path().join("covers/7.jpg"), b"cover bytes").unwrap();

    let copies = backups::dir(&path);
    assert_eq!(copies, holder.path().join("backups"));

    backups::weekly(&path, &copies).unwrap();
    let dbs = family(&copies, "athenaeum-");
    let shelves = family(&copies, "covers-");
    assert_eq!(dbs.len(), 1, "{dbs:?}");
    assert_eq!(shelves.len(), 1, "{shelves:?}");
    assert_eq!(titles(&copies.join(&dbs[0])), ["Piranesi"], "the copy opens as a database");
    assert_eq!(
        entries(&copies.join(&shelves[0])),
        ["7.jpg"],
        "the covers come along, since they are not inside the database"
    );
    assert!(family(&copies, "athenaeum-").iter().all(|name| name.ends_with(".db")));
    assert!(!copies.join("athenaeum-last.db").exists(), "stopping has not happened yet");

    add(&path, "Middlemarch");
    backups::weekly(&path, &copies).unwrap();
    assert_eq!(
        titles(&copies.join(&dbs[0])),
        ["Piranesi"],
        "the week already has its copy, so nothing is rewritten"
    );

    for week in ["2020-W01", "2020-W02", "2020-W03"] {
        fs::write(copies.join(format!("athenaeum-{week}.db")), b"old").unwrap();
        fs::create_dir_all(copies.join(format!("covers-{week}"))).unwrap();
    }
    backups::weekly(&path, &copies).unwrap();
    let dbs = family(&copies, "athenaeum-");
    let shelves = family(&copies, "covers-");
    assert_eq!(dbs.len(), 2, "two copies at most: {dbs:?}");
    assert_eq!(shelves.len(), 2, "two cover sets at most: {shelves:?}");
    assert!(
        !dbs.iter().any(|name| name.contains("2020-W01") || name.contains("2020-W02")),
        "the two oldest go: {dbs:?}"
    );

    backups::stop(&path, &copies).unwrap();
    let latest = copies.join("athenaeum-last.db");
    assert_eq!(titles(&latest), ["Middlemarch", "Piranesi"]);

    add(&path, "The Fifth Season");
    backups::stop(&path, &copies).unwrap();
    assert_eq!(
        titles(&latest),
        ["Middlemarch", "Piranesi", "The Fifth Season"],
        "every stop replaces the single latest copy with what the library looks like now"
    );
    assert_eq!(family(&copies, "athenaeum-").len(), 2, "stopping does not eat the weekly pair");
}

#[test]
fn a_library_without_covers_leaves_no_empty_set_behind() {
    let holder = tempfile::tempdir().unwrap();
    let path = holder.path().join("athenaeum.db");
    db::startup(&path).unwrap();
    let copies = holder.path().join("backups");

    backups::weekly(&path, &copies).unwrap();
    backups::weekly(&path, &copies).unwrap();
    assert_eq!(family(&copies, "athenaeum-").len(), 1);
    assert_eq!(family(&copies, "covers-").len(), 0, "nothing to copy, no empty folder");
}
