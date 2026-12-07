"""Capture startup() outcomes as reference fixtures for the Rust port.

Usage:
    .venv/bin/python parity/capture_migrations.py                    # synthetic cases
    .venv/bin/python parity/capture_migrations.py --db prod.db        # local-only cases

Each case writes input.sql (schema and data, before startup) and expected.json
(after startup: schema applied, migrate() run, canonical dump plus user_version).
Synthetic cases land in parity/migrations and are committed; real databases land
in parity/migrations-local, which stays local.
"""

import argparse
import json
import os
import shutil
import sqlite3
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from app import config as app_config
from app.db import SCHEMA, migrate

LEGACY_BOOKS = """
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, md5 TEXT,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, last_read_at INTEGER, rating REAL, review TEXT,
    cover_failed INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL,
    finished INTEGER DEFAULT 0
);
INSERT INTO books (id, title, author, md5, total_seconds, pages_read, total_pages,
    rating, review, added_at, finished) VALUES
    (1, 'Manual Book', NULL, NULL, 0, 0, NULL, 4.0, 'No device data.', 1700000000, 0),
    (2, 'Device Book', 'Author', 'aaaa', 3600, 120, 120, 3.5, NULL, 1700000000, 1),
    (3, 'Half Read', 'Author', 'bbbb', 1200, 40, 300, NULL, NULL, 1700000000, 0),
    (4, 'Done By Pages', 'Author', 'cccc', 900, 200, 200, NULL, NULL, 1700000000, 0);
"""

LEGACY_VOCABULARY = """
CREATE TABLE vocabulary (
    word TEXT PRIMARY KEY, book_title TEXT, added_at INTEGER,
    context_before TEXT, context_after TEXT,
    learned INTEGER NOT NULL DEFAULT 0, definition TEXT
);
INSERT INTO vocabulary (word, book_title, added_at, context_before, context_after, learned, definition)
VALUES
    ('sedulous', 'Manual Book', 1700000001, 'a was', 'and quiet', 0, ''),
    ('heliotrope', 'Device Book', 1700000002, 'the sky', 'at dusk', 1, 'general: Diligent.');
"""

CURRENT_BOOKS = """
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, source TEXT,
    md5 TEXT, koreader_ignored INTEGER NOT NULL DEFAULT 0,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, print_pages INTEGER, isbn_pages INTEGER, last_read_at INTEGER,
    rating REAL, review TEXT, cover_failed INTEGER NOT NULL DEFAULT 0,
    cover_custom INTEGER NOT NULL DEFAULT 0, spine_bg TEXT, spine_fg TEXT,
    status TEXT NOT NULL DEFAULT 'reading', added_at INTEGER NOT NULL
);
INSERT INTO books (id, title, author, md5, total_seconds, pages_read, total_pages,
    print_pages, rating, status, added_at) VALUES
    (1, 'Manual Book', NULL, NULL, 0, 0, NULL, 304, 4.0, 'finished', 1700000000),
    (2, 'Device Book', 'Author', 'aaaa', 3600, 120, 300, NULL, 2.5, 'reading', 1700000000);
"""

CURRENT_VOCABULARY = """
CREATE TABLE vocabulary (
    word TEXT PRIMARY KEY, book_id INTEGER REFERENCES books(id) ON DELETE SET NULL,
    book_title TEXT, create_time INTEGER, prev_context TEXT, next_context TEXT,
    learned INTEGER NOT NULL DEFAULT 0, definition TEXT
);
INSERT INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context, learned, definition)
VALUES ('sedulous', 1, 'Manual Book', 1700000001, 'a was', 'and quiet', 1, 'Diligent.');
"""

FINISHED_BOOKS = """
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, md5 TEXT,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, last_read_at INTEGER, rating REAL, review TEXT,
    cover_failed INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL,
    finished INTEGER DEFAULT 0, print_pages INTEGER
);
INSERT INTO books (id, title, md5, total_seconds, pages_read, total_pages,
    added_at, finished, print_pages) VALUES
    (1, 'Finished Yes', 'aaaa', 3600, 120, 120, 1700000000, 1, 120),
    (2, 'Finished No', 'bbbb', 600, 10, 200, 1700000000, 0, NULL),
    (3, 'Manual', NULL, 0, 0, NULL, 1700000000, 0, 250);
"""

PRINT_PAGES_BOOKS = """
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, md5 TEXT,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, print_pages INTEGER, last_read_at INTEGER, rating REAL,
    review TEXT, cover_failed INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL
);
INSERT INTO books (id, title, author, md5, total_seconds, pages_read, total_pages,
    print_pages, added_at) VALUES
    (1, 'Device Book', 'Author', 'aaaa', 3600, 120, 300, 120, 1700000000),
    (2, 'Manual Book', NULL, NULL, 0, 0, 250, NULL, 1700000000);
"""

CASES = [
    ("fresh", "", []),
    ("legacy-vocabulary", LEGACY_BOOKS + LEGACY_VOCABULARY, [1]),
    ("books-finished-flag", FINISHED_BOOKS + CURRENT_VOCABULARY, [3]),
    ("books-print-pages", PRINT_PAGES_BOOKS + CURRENT_VOCABULARY, [1]),
    ("already-current", CURRENT_BOOKS + CURRENT_VOCABULARY, [2]),
    ("books-only", LEGACY_BOOKS, []),
]


def dump(con) -> dict:
    con.row_factory = sqlite3.Row
    out = {"user_version": con.execute("PRAGMA user_version").fetchone()[0], "tables": {}}
    names = [r[0] for r in con.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
    for name in names:
        out["tables"][name] = [dict(r) for r in con.execute(f"SELECT * FROM {name} ORDER BY rowid")]
    return out


def sql_dump(con) -> str:
    version = con.execute("PRAGMA user_version").fetchone()[0]
    lines = [f"PRAGMA user_version = {version};"]
    for (sql,) in con.execute(
        "SELECT sql FROM sqlite_master WHERE type='table' AND sql IS NOT NULL"
        " AND name NOT LIKE 'sqlite_%' ORDER BY name"
    ):
        lines.append(sql.rstrip(";") + ";")
    con.row_factory = sqlite3.Row
    names = [r[0] for r in con.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
    for name in names:
        for row in con.execute(f"SELECT * FROM {name} ORDER BY rowid"):
            keys = row.keys()
            values = ", ".join(literal(row[k]) for k in keys)
            lines.append(f"INSERT INTO {name} ({', '.join(keys)}) VALUES ({values});")
    return "\n".join(lines) + "\n"


def literal(value) -> str:
    if value is None:
        return "NULL"
    if isinstance(value, (int, float)):
        return repr(value)
    return "'" + str(value).replace("'", "''") + "'"


def write_case(target: Path, name: str, setup_sql: str, covers: list):
    case_dir = target / name
    case_dir.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix=f"migrate-{name}-"))
    db_file = work / "athenaeum.db"
    con = sqlite3.connect(db_file)
    if setup_sql:
        con.executescript(setup_sql)
        con.commit()
    (case_dir / "input.sql").write_text(sql_dump(con))
    con.close()

    covers_dir = work / "covers"
    covers_dir.mkdir()
    for book_id in covers:
        (covers_dir / f"{book_id}.jpg").write_bytes(b"jpeg")
    app_config.DB_PATH = str(db_file)
    app_config.COVERS_DIR = str(covers_dir)
    os.environ["ATHENAEUM_DB"] = str(db_file)
    con = sqlite3.connect(db_file)
    con.executescript(SCHEMA)
    migrate(con)
    con.commit()
    expected = dump(con)
    con.close()
    shutil.rmtree(work, ignore_errors=True)
    case_dir.joinpath("expected.json").write_text(
        json.dumps({**expected, "covers": covers}, indent=1) + "\n")
    return expected


def synthetic(target: Path):
    shutil.rmtree(target, ignore_errors=True)
    for name, setup_sql, covers in CASES:
        expected = write_case(target, name, setup_sql, covers)
        counts = ", ".join(f"{k}={len(v)}" for k, v in expected["tables"].items() if v)
        print(f"{name:22} user_version={expected['user_version']} {counts}")


def real(target: Path, paths: list):
    for raw in paths:
        source = Path(raw)
        name = f"real-{source.stem}"
        work = Path(tempfile.mkdtemp(prefix=f"migrate-{name}-"))
        db_file = work / "athenaeum.db"
        src = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
        copy = sqlite3.connect(db_file)
        src.backup(copy)
        copy.close()
        src.close()
        con = sqlite3.connect(db_file)
        case_dir = target / name
        case_dir.mkdir(parents=True, exist_ok=True)
        (case_dir / "input.sql").write_text(sql_dump(con))
        con.close()
        covers_dir = work / "covers"
        covers_dir.mkdir()
        source_covers = source.parent / "covers"
        covers = []
        if source_covers.is_dir():
            for path in sorted(source_covers.glob("*.jpg")):
                shutil.copy2(path, covers_dir / path.name)
                covers.append(int(path.stem))
        app_config.DB_PATH = str(db_file)
        app_config.COVERS_DIR = str(covers_dir)
        os.environ["ATHENAEUM_DB"] = str(db_file)
        con = sqlite3.connect(db_file)
        con.executescript(SCHEMA)
        migrate(con)
        con.commit()
        expected = dump(con)
        con.close()
        shutil.rmtree(work, ignore_errors=True)
        case_dir.joinpath("expected.json").write_text(
            json.dumps({**expected, "covers": covers}, indent=1) + "\n")
        total = sum(len(rows) for rows in expected["tables"].values())
        print(f"{name:22} tables={len(expected['tables'])} rows={total} covers={len(covers)}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--db", nargs="*", default=None)
    parser.add_argument("--synthetic-only", action="store_true")
    args = parser.parse_args()
    if args.db:
        real(ROOT / "parity" / "migrations-local", args.db)
    else:
        synthetic(ROOT / "parity" / "migrations")


if __name__ == "__main__":
    main()
