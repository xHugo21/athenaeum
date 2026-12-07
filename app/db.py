import os
import sqlite3
from contextlib import contextmanager

from .config import DB_PATH, cover_path


@contextmanager
def db():
    con = sqlite3.connect(DB_PATH, timeout=5)
    con.row_factory = sqlite3.Row
    con.execute("PRAGMA journal_mode=WAL")
    con.execute("PRAGMA busy_timeout=5000")
    con.execute("PRAGMA synchronous=NORMAL")
    con.execute("PRAGMA foreign_keys=ON")
    try:
        yield con
        con.commit()
    except BaseException:
        con.rollback()
        raise
    finally:
        con.close()


SCHEMA = """
CREATE TABLE IF NOT EXISTS books (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    author TEXT,
    isbn TEXT,
    source TEXT,
    md5 TEXT,
    koreader_ignored INTEGER NOT NULL DEFAULT 0,
    total_seconds INTEGER NOT NULL DEFAULT 0,
    pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER,
    print_pages INTEGER,
    isbn_pages INTEGER,
    last_read_at INTEGER,
    rating REAL,
    review TEXT,
    cover_failed INTEGER NOT NULL DEFAULT 0,
    cover_custom INTEGER NOT NULL DEFAULT 0,
    spine_bg TEXT,
    spine_fg TEXT,
    status TEXT NOT NULL DEFAULT 'reading',
    added_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    page INTEGER NOT NULL,
    start_time INTEGER NOT NULL,
    duration INTEGER NOT NULL,
    total_pages INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (book_id, page, start_time)
);
CREATE TABLE IF NOT EXISTS days (
    day TEXT PRIMARY KEY,
    seconds INTEGER NOT NULL,
    pages INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hours (
    hour INTEGER PRIMARY KEY,
    seconds INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS book_days (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    day TEXT NOT NULL,
    seconds INTEGER NOT NULL,
    pages INTEGER NOT NULL,
    PRIMARY KEY (book_id, day)
);
CREATE TABLE IF NOT EXISTS annotations (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    datetime TEXT NOT NULL,
    page_ref TEXT NOT NULL,
    type TEXT NOT NULL,
    text TEXT,
    note TEXT,
    chapter TEXT,
    pageno INTEGER,
    total_pages INTEGER,
    color TEXT,
    PRIMARY KEY (book_id, datetime, page_ref)
);
CREATE TABLE IF NOT EXISTS tbr (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    author TEXT,
    added_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS labels (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);
CREATE TABLE IF NOT EXISTS book_labels (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (book_id, label_id)
);
CREATE TABLE IF NOT EXISTS vocabulary (
    word TEXT PRIMARY KEY,
    book_id INTEGER REFERENCES books(id) ON DELETE SET NULL,
    book_title TEXT,
    create_time INTEGER,
    prev_context TEXT,
    next_context TEXT,
    learned INTEGER NOT NULL DEFAULT 0,
    definition TEXT
);
CREATE INDEX IF NOT EXISTS idx_books_md5 ON books(md5);
CREATE INDEX IF NOT EXISTS idx_book_days_day ON book_days(day);
CREATE INDEX IF NOT EXISTS idx_book_labels_label ON book_labels(label_id);
"""


def migrate(con):
    vcols = {r[1] for r in con.execute("PRAGMA table_info(vocabulary)")}
    if vcols and "book_id" not in vcols:
        legacy = con.execute(
            "SELECT word, book_title, added_at, context_before, context_after FROM vocabulary"
        ).fetchall()
        con.execute("DROP TABLE vocabulary")
        con.executescript(SCHEMA)
        con.executemany(
            "INSERT OR IGNORE INTO vocabulary (word, book_title, create_time, prev_context, next_context)"
            " VALUES (?,?,?,?,?)",
            legacy,
        )
    if con.execute("PRAGMA user_version").fetchone()[0] < 1:
        # Cached misses came from an English-only lookup: ask again in Spanish.
        if con.execute("SELECT 1 FROM sqlite_master WHERE name='vocabulary'").fetchone():
            con.execute("UPDATE vocabulary SET definition=NULL WHERE definition=''")
        con.execute("PRAGMA user_version = 1")
    cols = {r[1] for r in con.execute("PRAGMA table_info(books)")}
    if "status" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN status TEXT NOT NULL DEFAULT 'reading'")
        if "finished" not in cols:
            con.execute("UPDATE books SET status='finished' WHERE md5 IS NULL")
        if {"total_pages", "pages_read"} <= cols:
            con.execute(
                "UPDATE books SET status='finished' WHERE total_pages IS NOT NULL AND pages_read >= total_pages"
            )
    if "finished" in cols:
        con.execute("UPDATE books SET status='finished' WHERE finished=1")
        con.execute("ALTER TABLE books DROP COLUMN finished")
    if "print_pages" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN print_pages INTEGER")
    if "isbn_pages" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN isbn_pages INTEGER")
        if "print_pages" in cols:
            con.execute("UPDATE books SET isbn_pages=print_pages, print_pages=NULL")
        if "total_pages" in cols:
            con.execute("UPDATE books SET print_pages=total_pages WHERE md5 IS NULL AND total_pages>0")
    if "koreader_ignored" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN koreader_ignored INTEGER NOT NULL DEFAULT 0")
    if "cover_custom" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN cover_custom INTEGER NOT NULL DEFAULT 0")
        # Existing covers have no provenance: keep them safe from ISBN replaces.
        for (book_id,) in con.execute("SELECT id FROM books").fetchall():
            if os.path.exists(cover_path(book_id)):
                con.execute("UPDATE books SET cover_custom=1 WHERE id=?", (book_id,))
    if "source" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN source TEXT")
    if "spine_bg" not in cols:
        con.execute("ALTER TABLE books ADD COLUMN spine_bg TEXT")
        con.execute("ALTER TABLE books ADD COLUMN spine_fg TEXT")
