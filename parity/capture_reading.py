"""Capture the pure reading logic as reference fixtures for the Rust port.

Usage: .venv/bin/python parity/capture_reading.py

Writes parity/reading/{norm,read_pages,index,rebuild}.json plus one file per
KOReader payload under parity/reading/koreader/. TZ is pinned to UTC because the
aggregates use SQLite's 'localtime'.
"""

import argparse
import base64
import json
import os
import shutil
import sqlite3
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

os.environ["TZ"] = "UTC"
time.tzset()

from app.db import SCHEMA, migrate
from app.koreader import norm, parse_koreader
from app.reading import (
    book_index,
    find_book,
    pages_read_equiv,
    read_pages,
    read_pct,
    rebuild_aggregates,
    remember_book,
)

OUT = ROOT / "parity" / "reading"

KOREADER_DDL = """
CREATE TABLE book (id INTEGER PRIMARY KEY, title TEXT, authors TEXT, pages INTEGER,
  total_read_time INTEGER, total_read_pages INTEGER, last_open INTEGER, md5 TEXT);
CREATE TABLE page_stat_data (id_book INTEGER, page INTEGER, start_time INTEGER,
  duration INTEGER, total_pages INTEGER DEFAULT 0);
"""


def koreader_bytes(books=(), sessions=(), ddl=KOREADER_DDL):
    con = sqlite3.connect(":memory:")
    con.executescript(ddl)
    for row in books:
        con.execute(
            "INSERT INTO book (id, title, authors, pages, total_read_time, total_read_pages,"
            " last_open, md5) VALUES (?,?,?,?,?,?,?,?)", row)
    for row in sessions:
        con.execute(
            "INSERT INTO page_stat_data (id_book, page, start_time, duration, total_pages)"
            " VALUES (?,?,?,?,?)", row)
    data = bytes(con.serialize())
    con.close()
    return data


def stats_out(stats):
    return [
        {
            "title": s.title,
            "author": s.author,
            "total_seconds": s.total_seconds,
            "pages_read": s.pages_read,
            "total_pages": s.total_pages,
            "last_read_at": s.last_read_at,
            "md5": s.md5,
            "sessions": [list(session) for session in s.sessions],
        }
        for s in stats
    ]


def koreader_cases():
    md5 = "a" * 32
    basic_books = [(1, "  The   Hobbit ", "J.R.R. Tolkien", 300, 180, 2, 1700086400, md5)]
    basic_sessions = [(1, 1, 1700000000, 60, 300), (1, 2, 1700086400, 120, 300)]
    cases = {
        "basic": koreader_bytes(basic_books, basic_sessions),
        "duplicates": koreader_bytes(
            [
                (1, "The Hobbit", "J.R.R. Tolkien", 300, 180, 2, 1700086400, md5),
                (2, "the   HOBBIT", "J. r. r.  Tolkien", 300, 30, 1, 1700172800, md5),
                (3, "Different Book", "Someone", 100, 0, 0, None, None),
            ],
            [(1, 1, 1700000000, 60, 300), (2, 1, 1700172800, 30, 300)],
        ),
        "untitled": koreader_bytes([(1, None, None, None, 0, 0, None, None),
                                    (2, "   ", "  ;,  ", 0, 0, 0, None, None)]),
        "author-punctuation": koreader_bytes([(1, "Book", "  J.R.R.  Tolkien ;", 10, 0, 0, None, None)]),
        "null-fields": koreader_bytes([(1, "Book", None, None, None, None, None, None)]),
        "empty": koreader_bytes(),
        "session-zero": koreader_bytes(
            [(1, "Book", None, 100, 0, 0, 0, None)],
            [(1, 0, 1700000000, 60, 1000), (1, 5, 1700000100, 60, None),
             (1, 6, 1700000200, 0, 100)],
        ),
        "garbage": b"not a database at all",
        "wrong-schema": koreader_bytes(
            ddl="CREATE TABLE something_else (id INTEGER PRIMARY KEY, x TEXT);"
                " INSERT INTO something_else VALUES (1, 'x');"),
    }
    wal = koreader_bytes(basic_books, basic_sessions)
    cases["wal-header"] = wal[:18] + b"\x02\x02" + wal[20:]
    return cases


def fresh_db():
    work = Path(os.environ["PARITY_TMP"]) / f"reading-{time.time_ns()}"
    work.mkdir(parents=True)
    db_file = work / "athenaeum.db"
    con = sqlite3.connect(db_file)
    con.row_factory = sqlite3.Row
    con.executescript(SCHEMA)
    return con, work


def read_pages_cases():
    specs = {
        "skim-gap": (100, [(1, 100, 1000), (3, 100, 2000), (5, 100, 3000)]),
        "jump": (100, [(1, 100, 1000), (30, 100, 2000)]),
        "rescale": (600, [(1, 300, 1000), (2, 300, 2000), (3, 300, 3000)]),
        "page-zero": (10, [(0, 1000, 1000)]),
        "over-page-count": (100, [(500, 100, 1000)]),
        "sp-zero": (100, [(2, 0, 1000), (4, 0, 2000)]),
        "empty": (100, []),
        "unchanged-count": (100, [(1, 0, 1000), (50, 0, 2000), (51, 0, 3000)]),
    }
    out = []
    for name, (page_count, sessions) in specs.items():
        con, work = fresh_db()
        for page, total_pages, start in sessions:
            con.execute(
                "INSERT INTO sessions (book_id, page, start_time, duration, total_pages)"
                " VALUES (1,?,?,?,?)", (page, start, 60, total_pages))
        con.commit()
        expected = read_pages(con, 1, page_count)
        con.close()
        shutil.rmtree(work, ignore_errors=True)
        out.append({"case": name, "page_count": page_count, "sessions": sessions,
                    "expected": expected})
    return out


def norm_cases():
    words = ["", "  Hello, World! ", "Cien años", "Kafka on the Shore", "ÉTÉ", "a-b_c",
             "İstanbul", "  the   HOBBIT ", "Ñandú", "x1y2"]
    return [{"input": w, "expected": norm(w)} for w in words]


def index_cases():
    books = [
        (1, "The Hobbit", "J.R.R. Tolkien", "a" * 32),
        (2, "the   HOBBIT", None, None),
        (3, "Dune", "Frank Herbert", "b" * 32),
        (4, "Empty MD5", "X", ""),
    ]
    con, work = fresh_db()
    for book_id, title, author, md5 in books:
        con.execute(
            "INSERT INTO books (id, title, author, md5, added_at) VALUES (?,?,?,?,?)",
            (book_id, title, author, md5, 1700000000))
    con.commit()
    index = book_index(con)
    out = []
    queries = [
        ("by-md5", "Nothing Like It", None, "a" * 32),
        ("by-key-case-fold", "the hobbit", None, None),
        ("by-key-author", "Dune", "frank herbert", None),
        ("miss", "Nothing", "Nobody", None),
        ("empty-md5-ignored", "Empty MD5", "X", ""),
    ]
    for name, title, author, md5 in queries:
        found = find_book(index, title, author, md5)
        out.append({"case": name, "query": {"title": title, "author": author, "md5": md5},
                    "expected": None if found is None else found["id"]})
    remember_book(index, 9, "Remembered", "Someone", "c" * 32)
    again = find_book(index, "remembered", None, "c" * 32)
    out.append({"case": "remember-by-md5", "query": {"title": "x", "author": None, "md5": "c" * 32},
                "remember": {"id": 9, "title": "Remembered", "author": "Someone", "md5": "c" * 32},
                "expected": None if again is None else again["id"]})
    remember_book(index, 1, "Renamed Hobbit", None, None)
    found = find_book(index, "renamed hobbit", None, None)
    out.append({"case": "remember-by-key", "query": {"title": "renamed hobbit", "author": None, "md5": None},
                "remember": {"id": 1, "title": "Renamed Hobbit", "author": None, "md5": None},
                "expected": None if found is None else found["id"]})
    con.close()
    shutil.rmtree(work, ignore_errors=True)
    return {"books": books, "queries": out}


def rebuild_cases():
    specs = {
        "two-books": (
            [(1, 300, 0), (2, 100, 50), (3, None, 10)],
            [(1, 1, 1700000000, 600, 300), (1, 2, 1700000600, 300, 300),
             (1, 5, 1700100000, 900, 300), (2, 3, 1700000000, 120, 100),
             (3, 1, 1700100000, 60, 0)],
        ),
        "skim-and-jump": (
            [(1, 100, 0)],
            [(1, 1, 1700000000, 60, 100), (1, 4, 1700000060, 60, 100),
             (1, 50, 1700000120, 60, 100)],
        ),
        "keep-existing-pages": (
            [(1, 100, 60), (2, 0, 7)],
            [(1, 10, 1700000000, 60, 100)],
        ),
        "no-books-with-pages": (
            [(1, None, 0)],
            [(1, 4, 1700000000, 60, 200)],
        ),
    }
    out = []
    for name, (books, sessions) in specs.items():
        con, work = fresh_db()
        for book_id, total_pages, pages_read in books:
            con.execute(
                "INSERT INTO books (id, title, total_pages, pages_read, added_at)"
                " VALUES (?,?,?,?,?)", (book_id, f"Book {book_id}", total_pages, pages_read, 1700000000))
        for book_id, page, start, duration, total_pages in sessions:
            con.execute(
                "INSERT INTO sessions (book_id, page, start_time, duration, total_pages)"
                " VALUES (?,?,?,?,?)", (book_id, page, start, duration, total_pages))
        con.commit()
        rebuild_aggregates(con)
        con.commit()
        con.row_factory = sqlite3.Row
        expected = {
            "days": [dict(r) for r in con.execute("SELECT * FROM days ORDER BY day")],
            "book_days": [dict(r) for r in con.execute("SELECT * FROM book_days ORDER BY book_id, day")],
            "hours": [dict(r) for r in con.execute("SELECT * FROM hours ORDER BY hour")],
            "books": [dict(r) for r in con.execute("SELECT id, pages_read FROM books ORDER BY id")],
        }
        con.close()
        shutil.rmtree(work, ignore_errors=True)
        out.append({"case": name, "books": books, "sessions": sessions, "expected": expected})
    return out


def percentage_cases():
    pairs = [(None, None), (0, 0), (0, 300), (150, 300), (1, 3), (2, 3), (299, 300), (300, 300),
             (400, 300), (None, 100)]
    equivs = [(None, None, None), (0, 300, 304), (150, 300, 304), (300, 300, 304),
              (301, 300, 304), (1, 3, 10), (2, 3, 10), (0, 0, 100), (0, 100, 0),
              (12, 100, 7), (5, 100, 7)]
    return {
        "read_pct": [{"pages_read": a, "page_count": b, "expected": read_pct(a, b)} for a, b in pairs],
        "pages_read_equiv": [
            {"pages_read": a, "total_pages": b, "print_pages": c,
             "expected": pages_read_equiv(a, b, c)} for a, b, c in equivs
        ],
    }


def real_rebuild(paths):
    target = ROOT / "parity" / "reading-local"
    shutil.rmtree(target, ignore_errors=True)
    target.mkdir(parents=True)
    for raw in paths:
        source = Path(raw)
        name = f"rebuild-{source.stem}"
        work = Path(os.environ["PARITY_TMP"]) / f"real-{name}"
        work.mkdir(parents=True, exist_ok=True)
        db_file = work / "athenaeum.db"
        src = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
        dst = sqlite3.connect(db_file)
        src.backup(dst)
        dst.close()
        src.close()
        con = sqlite3.connect(db_file)
        con.row_factory = sqlite3.Row
        con.executescript(SCHEMA)
        migrate(con)
        books = [[r["id"], r["total_pages"], r["pages_read"]]
                 for r in con.execute("SELECT id, total_pages, pages_read FROM books ORDER BY id")]
        sessions = [[r["book_id"], r["page"], r["start_time"], r["duration"], r["total_pages"]]
                    for r in con.execute(
                        "SELECT book_id, page, start_time, duration, total_pages FROM sessions"
                        " ORDER BY start_time, rowid")]
        rebuild_aggregates(con)
        con.commit()
        expected = {
            "days": [dict(r) for r in con.execute("SELECT * FROM days ORDER BY day")],
            "book_days": [dict(r) for r in con.execute("SELECT * FROM book_days ORDER BY book_id, day")],
            "hours": [dict(r) for r in con.execute("SELECT * FROM hours ORDER BY hour")],
            "books": [dict(r) for r in con.execute("SELECT id, pages_read FROM books ORDER BY id")],
        }
        con.close()
        shutil.rmtree(work, ignore_errors=True)
        (target / f"{name}.json").write_text(json.dumps(
            {"case": name, "books": books, "sessions": sessions, "expected": expected}, indent=1) + "\n")
        print(f"{name:24} books={len(books)} sessions={len(sessions)}"
              f" days={len(expected['days'])} hours={len(expected['hours'])}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--db", nargs="*", default=None)
    args = parser.parse_args()

    tmp = Path(os.environ.get("PARITY_TMP") or (ROOT / "parity" / ".work"))
    tmp.mkdir(parents=True, exist_ok=True)
    os.environ["PARITY_TMP"] = str(tmp)
    if args.db:
        real_rebuild(args.db)
        return
    shutil.rmtree(OUT, ignore_errors=True)
    (OUT / "koreader").mkdir(parents=True)

    for name, data in koreader_cases().items():
        try:
            payload = {"case": name, "data_b64": base64.b64encode(data).decode(),
                       "expected": stats_out(parse_koreader(data))}
        except ValueError as error:
            payload = {"case": name, "data_b64": base64.b64encode(data).decode(),
                       "error": str(error)}
        (OUT / "koreader" / f"{name}.json").write_text(json.dumps(payload, indent=1) + "\n")

    for filename, payload in (
        ("norm.json", norm_cases()),
        ("read_pages.json", read_pages_cases()),
        ("index.json", index_cases()),
        ("rebuild.json", rebuild_cases()),
        ("percentages.json", percentage_cases()),
    ):
        (OUT / filename).write_text(json.dumps(payload, indent=1) + "\n")
    print("cases:", len(list((OUT / "koreader").glob("*.json"))) + 5, "->", OUT)


if __name__ == "__main__":
    main()
