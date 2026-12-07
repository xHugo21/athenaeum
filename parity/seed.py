"""The synthetic seed shared by the capture harness and the comparator."""

import io
import os
import sqlite3
import sys
from pathlib import Path

from PIL import Image

FROZEN_TS = 1767225600
PASSWORD = "hunter2"
PLUGIN_TOKEN = "k3y"

os.environ.setdefault("ATHENAEUM_PASSWORD", PASSWORD)
os.environ.setdefault("ATHENAEUM_PLUGIN_TOKEN", PLUGIN_TOKEN)
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from app.db import SCHEMA
from app.reading import rebuild_aggregates


def pin_mtimes(directory: Path):
    for path in directory.rglob("*"):
        if path.is_file():
            os.utime(path, (FROZEN_TS, FROZEN_TS))


def jpeg(color=(34, 71, 120), size=(120, 180)):
    buf = io.BytesIO()
    Image.new("RGB", size, color).save(buf, "JPEG")
    return buf.getvalue()


COVER_JPEG = jpeg()


def copy_db(src: Path, dst: Path):
    source = sqlite3.connect(f"file:{src}?mode=ro", uri=True)
    target = sqlite3.connect(dst)
    source.backup(target)
    target.close()
    source.close()


def synthetic_seed(path: Path):
    con = sqlite3.connect(path)
    con.executescript(SCHEMA)
    book_rows = [
        (1, "The Left Hand of Darkness", "Ursula K. Le Guin", "9780441478125", "Open Library",
         304, 304, 304, 4.5, "A bleak, generous book.", "finished"),
        (2, "Piranesi", "Susanna Clarke", "9781635575637", None, 245, 245, None, None, None, "reading"),
        (3, "Ficciones", "Jorge Luis Borges", None, None, 0, None, None, None, None, "reading"),
        (4, "The Road", "Cormac McCarthy", "9780307387899", None, 287, 287, None, 2.0, None, "abandoned"),
        (5, "Essays", "Michel de Montaigne", None, None, 0, None, None, None, None, "finished"),
        (6, "Solaris", "Stanisław Lem", "9780156027601", "Google Books", 204, 204, None, None, None, "reading"),
    ]
    for bid, title, author, isbn, source, pages_read, total_pages, print_pages, rating, review, status in book_rows:
        con.execute(
            "INSERT INTO books (id, title, author, isbn, source, pages_read, total_pages, print_pages,"
            " rating, review, status, added_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
            (bid, title, author, isbn, source, pages_read, total_pages, print_pages,
             rating, review, status, FROZEN_TS - 60 * 86400),
        )
    day = 86400
    sessions = [
        (1, 100, 0, 600, 304),
        (2, 12, day // 24 * 9, 900, 245),
        (2, 13, day // 24 * 9 + 1800, 900, 245),
        (2, 14, day // 24 * 9 + 3600, 900, 245),
        (4, 40, day // 24 * 8, 1200, 287),
        (6, 7, day // 24 * 22, 1500, 204),
        (6, 8, day // 24 * 22 + 900, 1500, 204),
        (2, 15, day // 24, 600, 245),
        (2, 16, day // 24 + 900, 600, 245),
    ]
    for idx, (bid, page, offset, duration, total_pages) in enumerate(sessions):
        start = FROZEN_TS - (2 * day if idx < 7 else 0) + offset
        con.execute(
            "INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES (?,?,?,?,?)",
            (bid, page, start, duration, total_pages),
        )
    con.executemany(
        "INSERT INTO annotations (book_id, datetime, page_ref, type, text, note, chapter, pageno,"
        " total_pages, color) VALUES (?,?,?,?,?,?,?,?,?,?)",
        [
            (6, "2025-12-30T10:00:00", "7", "highlight", "The ocean is a mirror.",
             "First contact.", "The Visitors", 7, 204, "yellow"),
            (6, "2025-12-30T11:00:00", "8", "highlight", "We need no other worlds.", None,
             "The Visitors", 8, 204, None),
            (6, "2025-12-31T09:00:00", "9", "bookmark", None, None, "The Visitors", 9, 204, "blue"),
            (2, "2025-12-31T09:30:00", "12", "note", "Borrowed horror.", None, None, 12, 245, None),
        ],
    )
    con.executemany("INSERT INTO labels (id, name) VALUES (?,?)", [(1, "sci-fi"), (2, "essays")])
    con.executemany("INSERT INTO book_labels (book_id, label_id) VALUES (?,?)",
                    [(1, 1), (2, 1), (5, 2)])
    con.executemany(
        "INSERT INTO vocabulary (word, book_id, book_title, create_time, prev_context,"
        " next_context, learned, definition) VALUES (?,?,?,?,?,?,?,?)",
        [
            ("heliotrope", 6, "Solaris", FROZEN_TS - 86400, "the sky was", "at dusk", 0, None),
            ("sedulous", 1, "The Left Hand of Darkness", FROZEN_TS - 172800,
             "a behaviour that was", "and quiet", 1, "general: Diligent."),
        ],
    )
    con.executemany("INSERT INTO tbr (id, title, author, added_at) VALUES (?,?,?,?)",
                    [(1, "The Dispossessed", "Ursula K. Le Guin", FROZEN_TS - 86400),
                     (2, "Stoner", "John Williams", FROZEN_TS - 43200)])
    rebuild_aggregates(con)
    con.commit()
    con.close()
    covers_dir = path.parent / "covers"
    covers_dir.mkdir(exist_ok=True)
    (covers_dir / "1.jpg").write_bytes(jpeg((90, 40, 40)))
    (covers_dir / "5.jpg").write_bytes(jpeg((200, 200, 190)))


def koreader_bytes() -> bytes:
    con = sqlite3.connect(":memory:")
    con.executescript("""
        CREATE TABLE book (id INTEGER PRIMARY KEY, title TEXT, authors TEXT, pages INTEGER,
          total_read_time INTEGER, total_read_pages INTEGER, last_open INTEGER, md5 TEXT);
        CREATE TABLE page_stat (id_book INTEGER, page INTEGER, start_time INTEGER, duration INTEGER);
        CREATE TABLE page_stat_data (id_book INTEGER, page INTEGER, start_time INTEGER,
          duration INTEGER, total_pages INTEGER DEFAULT 0);
        INSERT INTO book VALUES (1, 'Moby Dick', 'Herman Melville', 720, 5400, 120,
          1700086400, 'ffffffffffffffffffffffffffffffff');
        INSERT INTO page_stat_data VALUES (1, 3, 1700000000, 600, 720);
        INSERT INTO page_stat_data VALUES (1, 4, 1700086400, 900, 720);
    """)
    data = bytes(con.serialize())
    con.close()
    return data


PLUGIN_MD5 = "f" * 32
PLUGIN_PAYLOAD = {
    "version": "0.3.4",
    "books": [{"id": 1, "title": "Moby Dick", "authors": "Herman Melville", "pages": 720,
               "total_read_time": 5400, "total_read_pages": 120, "last_open": 1700086400,
               "md5": PLUGIN_MD5}],
    "stats": [
        {"book_md5": PLUGIN_MD5, "page": 3, "start_time": 1700000000, "duration": 600,
         "total_pages": 720},
        {"book_md5": PLUGIN_MD5, "page": 4, "start_time": 1700086400, "duration": 900,
         "total_pages": 720},
    ],
    "annotations": {PLUGIN_MD5: [
        {"datetime": "2024-01-05T10:00:00", "page": 42, "pageno": 42, "total_pages": 720,
         "text": "Call me Ishmael.", "chapter": "Loomings", "drawer": "lighten", "type": "highlight"},
        {"datetime": "2024-01-07T09:00:00", "page": 100, "pageno": 100, "total_pages": 720,
         "text": "in Loomings", "chapter": "Loomings", "type": "bookmark"},
    ]},
}

UPSTREAMS = [
    ("openlibrary.org/api/books", {
        "ISBN:9780441478125": {"details": {
            "title": "The Left Hand of Darkness",
            "authors": [{"name": "Ursula K. Le Guin"}],
            "number_of_pages": 304,
            "publishers": ["Ace Books"],
            "publish_date": "1969",
        }},
        "ISBN:9781635575637": {"details": {
            "title": "Piranesi",
            "authors": [{"name": "Susanna Clarke"}, {"name": "Someone Else"}],
            "number_of_pages": 245,
            "publishers": [],
        }},
    }),
    ("openlibrary.org/search.json", {"docs": [
        {"title": "The Left Hand of Darkness", "author_name": ["Ursula K. Le Guin"],
         "first_publish_year": 1969, "number_of_pages_median": 304,
         "isbn": ["0441478123", "9780441478125"], "cover_i": 240727},
        {"title": "A Wizard of Earthsea", "author_name": ["Ursula K. Le Guin"],
         "first_publish_year": 1968, "isbn": [], "cover_i": None},
        {"title": "No Author No Cover", "isbn": ["not-an-isbn"]},
    ]}),
    ("googleapis.com/books", {"items": [
        {"volumeInfo": {"title": "The Left Hand of Darkness", "authors": ["Ursula K. Le Guin"],
                        "pageCount": 304, "publisher": "Ace",
                        "publishedDate": "1969-03-01",
                        "industryIdentifiers": [{"type": "ISBN_13", "identifier": "9780441478125"}],
                        "imageLinks": {"thumbnail": "http://books.google.com/cover.jpg"}}},
        {"volumeInfo": {"title": "Untitled Item"}},
    ]}),
    ("covers.openlibrary.org", COVER_JPEG),
    ("books.google.com", COVER_JPEG),
    ("es.wiktionary.org", {"query": {"pages": {"1": {"extract": (
        "== {{lengua|es}} ==\n=== Etimología ===\nDel latín.\n"
        "=== Sustantivo masculino ===\n;1: Utensilio para escribir.\n"
        ";2: Corto.\n"
    )}}}}),
    ("rae-api.com", {"data": {"meanings": [
        {"senses": [{"description": "Utensilio con que se escribe.",
                     "category_labels": ["general"]}]},
    ]}}),
    ("dictionaryapi.dev", [{"meanings": [
        {"partOfSpeech": "noun", "definitions": [{"definition": "An instrument for writing."}]},
    ]}]),
]
