import json
import os
import re
import sqlite3
import threading
from datetime import date, timedelta

import pytest
from app import main
from app.koreader import parse_koreader
from app.main import app, db, migrate
from fastapi.testclient import TestClient


class FakeResp:
    status_code = 200
    content = b""

    def __init__(self, payload):
        self.payload = payload

    def json(self):
        return self.payload


def http_stub(routes):
    """Answer httpx.get by URL fragment; "404" stands for a miss."""

    def get(url, **kwargs):
        for fragment, response in routes.items():
            if fragment in str(url):
                if response == "404":
                    break
                return response
        return type("R", (), {"status_code": 404, "json": lambda self: {}})()

    return get


@pytest.fixture
def workdir(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)


@pytest.fixture
def client(workdir):
    with TestClient(app) as c:
        yield c


def koreader_bytes(
    with_duplicate=False,
    *,
    title="  The   Hobbit ",
    md5="a" * 32,
    seconds=180,
    pages_read=2,
    last_open=1700086400,
) -> bytes:
    con = sqlite3.connect(":memory:")
    con.executescript(
        """
        CREATE TABLE book (
          id INTEGER PRIMARY KEY, title TEXT, authors TEXT, pages INTEGER,
          total_read_time INTEGER, total_read_pages INTEGER, last_open INTEGER, md5 TEXT);
        CREATE TABLE page_stat (id_book INTEGER, page INTEGER, start_time INTEGER, duration INTEGER);
        CREATE TABLE page_stat_data (id_book INTEGER, page INTEGER, start_time INTEGER, duration INTEGER, total_pages INTEGER DEFAULT 0);
        INSERT INTO page_stat VALUES (1, 1, 1700000000, 60);
        INSERT INTO page_stat VALUES (1, 2, 1700086400, 120);
        INSERT INTO page_stat_data VALUES (1, 1, 1700000000, 60, 300);
        INSERT INTO page_stat_data VALUES (1, 2, 1700086400, 120, 300);
        """
    )
    con.execute(
        "INSERT INTO book VALUES (1, ?, 'J.R.R. Tolkien', 300, ?, ?, ?, ?)",
        (title, seconds, pages_read, last_open, md5),
    )
    if with_duplicate:
        con.execute(
            "INSERT INTO book VALUES (2, 'The Hobbit', 'J. r. r. Tolkien', 300, 30, 1, 1700172800, ?)",
            (md5,),
        )
        con.execute("INSERT INTO page_stat VALUES (2, 1, 1700172800, 30)")
        con.execute("INSERT INTO page_stat_data VALUES (2, 1, 1700172800, 30, 300)")
    return bytes(con.serialize())


def test_parse_merges_duplicates():
    stats = parse_koreader(koreader_bytes(with_duplicate=True))
    assert len(stats) == 1, "duplicate book entries should merge"
    s = stats[0]
    assert s.title == "The Hobbit"
    assert s.author == "J.R.R. Tolkien"
    assert s.total_seconds == 210
    assert s.pages_read == 3
    assert s.total_pages == 300
    assert sum(d for _, _, d, _ in s.sessions) == 210


def test_import_and_reimport(client):
    data = koreader_bytes(with_duplicate=True)

    r = client.post("/import", files={"file": ("statistics.sqlite3", data, "application/octet-stream")}, follow_redirects=False)
    assert r.status_code == 303, r.text
    assert "imported=1" in r.headers["location"]

    r = client.post("/import", files={"file": ("statistics.sqlite3", data, "application/octet-stream")}, follow_redirects=False)
    assert "imported=0" in r.headers["location"]

    r = client.post("/books/1/rate", data={"rating": 5, "review": "nice"}, follow_redirects=False)
    assert r.status_code == 303
    r = client.post("/books/1/rate", data={"rating": 3.5, "review": "nice"}, follow_redirects=False)
    assert r.status_code == 303
    r = client.post("/books/1/rate", data={"rating": 4.7, "review": "nice"}, follow_redirects=False)
    assert r.status_code == 303

    with sqlite3.connect("athenaeum.db") as c:
        (n,) = c.execute("SELECT COUNT(*) FROM books").fetchone()
        assert n == 1, "re-import must not duplicate"
        (title, author, tot, pages) = c.execute(
            "SELECT title, author, total_seconds, pages_read FROM books"
        ).fetchone()
        assert (title, author, tot, pages) == ("The Hobbit", "J.R.R. Tolkien", 210, 3)
        ms = c.execute("SELECT SUM(duration) FROM sessions").fetchone()
        assert ms[0] == 210
        (rating, review) = c.execute("SELECT rating, review FROM books").fetchone()
        assert (rating, review) == (4.5, "nice"), "re-import must keep rating/review; 4.7 snaps to 4.5"


def test_file_reimport_propagates_title_on_md5_match(client):
    first = koreader_bytes(title="  The  Hobbit  ")
    second = koreader_bytes(title="The Hobbit, or There and Back Again")

    r = client.post("/import", files={"file": ("statistics.sqlite3", first, "application/octet-stream")}, follow_redirects=False)
    assert r.status_code == 303

    r = client.post("/import", files={"file": ("statistics.sqlite3", second, "application/octet-stream")}, follow_redirects=False)
    assert r.status_code == 303
    assert "imported=0" in r.headers["location"], "same md5 = same book, no new row"

    with sqlite3.connect("athenaeum.db") as c:
        (n,) = c.execute("SELECT COUNT(*) FROM books").fetchone()
        assert n == 1
        (title,) = c.execute("SELECT title FROM books").fetchone()
        assert title == "The Hobbit, or There and Back Again", "md5 match must propagate corrected title"


def test_import_finishes_books_past_95_percent(client):
    def import_pages(title, md5, pages_read):
        data = koreader_bytes(title=title, md5=md5, pages_read=pages_read)
        r = client.post("/import", files={"file": ("statistics.sqlite3", data, "application/octet-stream")}, follow_redirects=False)
        assert r.status_code == 303

    import_pages("Nearly Done", "b" * 32, 285)
    import_pages("Just Short", "c" * 32, 284)
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE books SET status='abandoned' WHERE title='Nearly Done'")

    import_pages("Nearly Done", "b" * 32, 285)

    with sqlite3.connect("athenaeum.db") as c:
        statuses = dict(c.execute("SELECT title, status FROM books").fetchall())
    assert statuses == {"Nearly Done": "abandoned", "Just Short": "reading"}, "95% of 300 pages is 285"

    import_pages("Almost Done", "d" * 32, 285)
    with sqlite3.connect("athenaeum.db") as c:
        (status,) = c.execute("SELECT status FROM books WHERE title='Almost Done'").fetchone()
    assert status == "finished"

    payload = {
        "version": "0.3.4",
        "books": [{"id": 1, "title": "Plugin Nearly Done", "authors": "Someone", "pages": 300,
                   "total_read_time": 600, "total_read_pages": 290, "last_open": 1700086400, "md5": "e" * 32}],
        "stats": [],
        "annotations": {},
    }
    assert client.post("/api/plugin/import", json=payload).status_code == 200
    with sqlite3.connect("athenaeum.db") as c:
        (status,) = c.execute("SELECT status FROM books WHERE title='Plugin Nearly Done'").fetchone()
    assert status == "finished", "plugin sync applies the same rule"


def test_manual_add_with_isbn(client, monkeypatch):
    monkeypatch.setattr(
        main.httpx,
        "get",
        lambda *a, **k: FakeResp(
            {
                "ISBN:9780140328721": {
                    "details": {
                        "title": "Matilda",
                        "authors": [{"name": "Roald Dahl"}],
                        "number_of_pages": 96,
                    }
                }
            }
        ),
    )
    r = client.post(
        "/books",
        data={"title": "whatever", "author": "", "isbn": "978-0-14-032872-1", "rating": 5, "review": "great"},
        follow_redirects=False,
    )
    assert r.status_code == 303
    r = client.post(
        "/books",
        data={"title": "My Book", "author": "Me", "isbn": "978-0-14-032872-1", "pages": "250", "rating": 0, "review": ""},
        follow_redirects=False,
    )
    assert r.status_code == 303
    assert client.get("/stats").status_code == 200, "stats must survive a library with no sessions"
    with sqlite3.connect("athenaeum.db") as c:
        row = c.execute("SELECT title, author, isbn, rating FROM books ORDER BY id").fetchall()
    assert row == [
        ("whatever", "Roald Dahl", "9780140328721", 5),
        ("My Book", "Me", "9780140328721", None),
    ]
    (total, print_pages, isbn_pages) = sqlite3.connect("athenaeum.db").execute(
        "SELECT total_pages, print_pages, isbn_pages FROM books WHERE title='My Book'"
    ).fetchone()
    assert (total, print_pages, isbn_pages) == (250, 250, 96), "the pages typed on add are the print pages"


def test_set_isbn_fills_pages_for_manual_add(client, monkeypatch):
    monkeypatch.setattr(
        main.httpx,
        "get",
        lambda *a, **k: FakeResp(
            {
                "ISBN:9780140328721": {
                    "details": {
                        "title": "Matilda",
                        "authors": [{"name": "Roald Dahl"}],
                        "number_of_pages": 96,
                    }
                }
            }
        ),
    )
    client.post("/books", data={"title": "Manual Book", "pages": ""}, follow_redirects=False)
    r = client.post("/books/1/edit", data={"title": "Manual Book", "isbn": "9780140328721"}, follow_redirects=False)
    assert r.status_code == 303
    with sqlite3.connect("athenaeum.db") as c:
        (total, read, isbn_pages, manual) = c.execute(
            "SELECT total_pages, pages_read, isbn_pages, print_pages FROM books WHERE id=1"
        ).fetchone()
    assert (total, read, isbn_pages, manual) == (96, 96, 96, None), "the ISBN page count must be stored"


def test_add_book_keeps_the_metadata_source(client, monkeypatch):
    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    monkeypatch.setattr(main, "fetch_cover", lambda *a: None)
    client.post(
        "/books",
        data={"title": "Dune", "isbn": "9780441013593", "source": "Google Books"},
        follow_redirects=False,
    )
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT source FROM books WHERE id=1").fetchone()[0] == "Google Books"


def test_edit_book_updates_and_preserves_the_metadata_source(client, monkeypatch):
    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    monkeypatch.setattr(main, "fetch_cover", lambda *a: None)
    client.post("/books", data={"title": "Dune", "source": "Open Library"}, follow_redirects=False)
    client.post("/books/1/edit", data={"title": "Dune", "source": "Google Books"}, follow_redirects=False)
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT source FROM books WHERE id=1").fetchone()[0] == "Google Books"
    client.post("/books/1/edit", data={"title": "Dune"}, follow_redirects=False)
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT source FROM books WHERE id=1").fetchone()[0] == "Google Books", \
            "an edit without source keeps the stored one"


def test_stats_page(client):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    r = client.get("/stats")
    assert r.status_code == 200
    assert "The Hobbit" in r.text
    assert "3m" in r.text
    assert "Monthly reading" in r.text and "Time of day" in r.text
    assert r.text.count('class="hit"') == 24, "every hour needs a hover target"
    assert r.text.count('role="img"') == 2, "two charts only: the hour profile and the heatmap"
    with sqlite3.connect("athenaeum.db") as c:
        hours = c.execute("SELECT COUNT(*), SUM(seconds) FROM hours").fetchone()
        total = c.execute("SELECT SUM(duration) FROM sessions").fetchone()[0]
    assert hours[1] == total, "the hour table is rebuilt from every session"
    assert 0 < hours[0] <= 24
    assert "Stats (KOReader only)" in r.text

    def stats_pages():
        html = client.get("/stats").text
        return (
            re.search(r'Print pages read.*?<div class="v num">([\d,]+)', html, re.S).group(1),
            re.search(r'KOReader pages read.*?<div class="v num">([\d,]+)', html, re.S).group(1),
        )

    assert stats_pages() == ("0", "2"), "no print page count yet, but KOReader pages are still there"

    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE books SET isbn='9780261102217', isbn_pages=300 WHERE title='The Hobbit'")
    assert stats_pages() == ("2", "2"), "2 of 300 KOReader pages against a 300-page edition"

    client.post("/books", data={"title": "Manual Book", "pages": 96}, follow_redirects=False)
    assert stats_pages() == ("2", "2"), "manual books have no reading sessions and stay out of stats"


def test_stats_year_selector(client):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("INSERT INTO days VALUES ('2020-06-01', 3600, 40)")
        c.execute("INSERT INTO days VALUES ('2020-06-02', 60, 10)")

    def time_read(url):
        html = client.get(url).text
        return re.search(r'Time read</div><div class="v num">([^<]+)', html).group(1)

    assert time_read("/stats") == "3min", "all time counts every session"
    assert time_read("/stats?year=2020") == "1h 01min", "a year counts only its own days"
    assert time_read("/stats?year=1999") == "3min", "a year without data falls back to all time"

    html = client.get("/stats").text
    assert "All time" in html and 'href="/stats?year=2020"' in html
    year_html = client.get("/stats?year=2020").text
    assert 'href="/stats?year=2020" aria-current="page"' in year_html
    assert "2 days read in 2020" in year_html
    assert "current streak" not in year_html and "streak at year end" in year_html


def test_reject_garbage(client):
    r = client.post("/import", files={"file": ("x.sqlite3", b"not a db at all", "application/octet-stream")}, follow_redirects=False)
    assert r.status_code == 303
    assert "error" in r.headers["location"]


def test_plugin_sync_no_dupes(client):
    md5 = "f" * 32
    payload = {
        "version": "0.3.4",
        "books": [{"id": 1, "title": "Moby Dick", "authors": "Herman Melville", "pages": 720,
                   "total_read_time": 5400, "total_read_pages": 120, "last_open": 1700086400, "md5": md5}],
        "stats": [
            {"book_md5": md5, "page": 3, "start_time": 1700000000, "duration": 600, "total_pages": 720},
            {"book_md5": md5, "page": 4, "start_time": 1700086400, "duration": 900, "total_pages": 720},
        ],
        "annotations": {md5: [
            {"datetime": "2024-01-05T10:00:00", "page": 42, "pageno": 42, "total_pages": 720,
             "text": "Call me Ishmael.", "chapter": "Loomings", "drawer": "lighten", "type": "highlight"},
            {"datetime": "2024-01-07T09:00:00", "page": 100, "pageno": 100, "total_pages": 720,
             "text": "in Loomings", "chapter": "Loomings", "type": "bookmark"},
        ]},
    }

    r = client.post("/api/plugin/import", json=payload, follow_redirects=False)
    assert r.status_code == 200 and r.json()["created"] == 1

    r = client.post("/api/plugin/import", json=payload, follow_redirects=False)
    assert r.json()["created"] == 0, "re-sync must not duplicate"

    r = client.post("/api/plugin/import", json=dict(payload, version="0.2.9"), follow_redirects=False)
    assert r.status_code == 400
    r = client.post("/api/plugin/import", json=dict(payload, version="0.3.3"), follow_redirects=False)
    assert r.status_code == 400, "0.3.3 still registers a device, which this server no longer serves"
    r = client.post("/api/plugin/import", json=dict(payload, version="0.3.4"), follow_redirects=False)
    assert r.status_code == 200
    r = client.post("/api/plugin/import", json=dict(payload, version="0.3.5"), follow_redirects=False)
    assert r.status_code == 200
    r = client.post("/api/plugin/import", json=dict(payload, version="bad"), follow_redirects=False)
    assert r.status_code == 400

    file_import = client.post(
        "/import",
        files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")},
        follow_redirects=False,
    )
    assert file_import.status_code == 303

    with sqlite3.connect("athenaeum.db") as c:
        (secs, pread) = c.execute("SELECT total_seconds, pages_read FROM books WHERE title='Moby Dick'").fetchone()
        assert (secs, pread) == (5400, 120), "plugin sync must store reading totals"
        (n,) = c.execute("SELECT COUNT(*) FROM books").fetchone()
        assert n == 2, "plugin book + file book stay separate (different md5)"
        (n,) = c.execute("SELECT COUNT(*) FROM annotations").fetchone()
        assert n == 2, "re-sync must not duplicate annotations"
        (session_secs,) = c.execute("SELECT SUM(duration) FROM sessions WHERE book_id=1").fetchone()
        assert session_secs == 1500, "plugin stats rows must land in sessions"
        (day_secs,) = c.execute("SELECT SUM(seconds) FROM days").fetchone()
        assert day_secs == 1680, "global stats = plugin sessions + file sessions (1500 + 180)"
        (book_secs,) = c.execute("SELECT SUM(seconds) FROM book_days WHERE book_id=1").fetchone()
        assert book_secs == 1500, "book stats must rebuild from plugin sessions"
        (secs,) = c.execute("SELECT total_seconds FROM books WHERE md5=?", ("a" * 32,)).fetchone()
        assert secs == 180, "manual file import owns its books' stats"

    r = client.get("/books/1")
    assert "Call me Ishmael" in r.text
    r = client.get("/stats")
    assert "Time of day" in r.text


def test_plugin_endpoints_require_the_shared_token(client, monkeypatch):
    payload = {"version": "0.3.4", "books": [{"title": "Ulysses", "md5": "e" * 32}], "stats": [], "annotations": {}}

    assert client.post("/api/plugin/import", json=payload).status_code == 200, "no token configured stays open"

    monkeypatch.setattr(main, "PLUGIN_TOKEN", "k3y")
    r = client.post("/api/plugin/import", json=payload)
    assert r.status_code == 401 and r.json()["error"] == "Invalid plugin token"
    assert client.post("/api/plugin/import", json=payload, headers={"X-API-Key": "nope"}).status_code == 401
    assert client.post("/api/plugin/import", json=payload, headers={b"X-API-Key": b"caf\xe9"}).status_code == 401

    assert client.post("/api/plugin/import", json=payload, headers={"X-API-Key": "k3y"}).status_code == 200
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM books WHERE md5=?", ("e" * 32,)).fetchone()[0] == 1


def test_plugin_token_works_alongside_the_password_gate(client, monkeypatch):
    monkeypatch.setattr(main, "PASSWORD", "secret")
    monkeypatch.setattr(main, "PLUGIN_TOKEN", "k3y")
    payload = {"version": "0.3.4", "books": []}

    assert client.post("/api/plugin/import", json=payload).status_code == 401
    assert client.get("/", follow_redirects=False).status_code == 303
    assert client.post("/api/plugin/import", json=payload, headers={"X-API-Key": "k3y"}).status_code == 200


def test_stats_streaks(client):

    base = date.today()
    client.post("/books", data={"title": "T"}, follow_redirects=False)
    con = sqlite3.connect("athenaeum.db")
    for i in range(3):
        con.execute("INSERT INTO days VALUES (?, 60, 1)", ((base - timedelta(days=i)).isoformat(),))
    con.execute("INSERT INTO days VALUES (?, 60, 1)", ((base - timedelta(days=10)).isoformat(),))
    con.commit()
    con.close()
    r = client.get("/stats")
    assert r.status_code == 200
    assert "Monthly reading" in r.text
    assert re.search(r'class="streak current">\s*<div class="n num">3<', r.text)
    assert re.search(r'class="streak best">\s*<div class="n num">3<', r.text)


def test_annotations_export(client):
    client.post("/books", data={"title": "1984", "author": "Orwell"}, follow_redirects=False)
    con = sqlite3.connect("athenaeum.db")
    con.execute(
        "INSERT INTO annotations VALUES (?,?,?,?,?,?,?,?,?,?)",
        (1, "2024-01-01 10:00:00", "5", "highlight", "It was a bright cold day in April.", None, "Chapter 1", 5, 200, "#ff0000"),
    )
    con.execute(
        "INSERT INTO annotations VALUES (?,?,?,?,?,?,?,?,?,?)",
        (1, "2024-01-01 11:00:00", "12", "note", "The clocks were striking thirteen.", "Surreal.", "Chapter 2", 12, 200, None),
    )
    con.execute(
        "INSERT INTO annotations VALUES (?,?,?,?,?,?,?,?,?,?)",
        (1, "2024-01-02 09:00:00", "42", "bookmark", "in Chapter 3", "A bookmark note", "Chapter 3", 42, 200, None),
    )
    con.commit()
    con.close()
    r = client.get("/books/1/annotations.md")
    assert r.status_code == 200
    assert r.headers["content-type"].startswith("text/markdown")
    assert 'filename="1984-annotations.md"' in r.headers["content-disposition"]
    body = r.text
    assert "# 1984" in body and "*Orwell*" in body
    assert "## Highlights" in body and "## Bookmarks" in body
    assert "- Chapter 3 · p. 42" in body
    assert "**Note:** A bookmark note" in body
    assert "in Chapter 3" not in body, "a bookmark's text is the chapter label, not a quote"
    assert "> It was a bright cold day in April." in body
    assert "*— Chapter 1 — p. 5*" in body
    assert "> The clocks were striking thirteen." in body
    assert "**Note:** Surreal." in body


def test_clear_stats_keeps_book(client):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    with sqlite3.connect("athenaeum.db") as c:
        (book_id,) = c.execute("SELECT id FROM books").fetchone()
        assert c.execute("SELECT COUNT(*) FROM sessions").fetchone()[0] > 0
    assert "Clear stats" in client.get(f"/books/{book_id}").text
    assert "not counted" in client.get("/stats").text

    r = client.post(f"/books/{book_id}/clear-stats", follow_redirects=False)
    assert r.status_code == 303

    with sqlite3.connect("athenaeum.db") as c:
        row = c.execute(
            "SELECT title, md5, koreader_ignored, total_seconds, last_read_at, pages_read, total_pages FROM books"
        ).fetchone()
        assert row[:2] == ("The Hobbit", "a" * 32), "the md5 stays for an exact match on re-import"
        assert row[2:] == (1, 0, None, 0, None), "stats and progress go, book stays"
        for table in ("sessions", "days", "book_days", "hours"):
            assert c.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0] == 0, table

    assert client.get(f"/books/{book_id}").status_code == 200
    assert "Clear stats" not in client.get(f"/books/{book_id}").text
    assert "Kept out of KOReader stats" in client.get(f"/books/{book_id}").text
    assert "not counted" not in client.get("/stats").text, "an ignored book leaves the KOReader stats"
    assert "not counted" not in client.get("/").text, "and it has no pages left to warn about"

    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")}, follow_redirects=False)
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM books").fetchone()[0] == 1, "re-import must not clone the ignored book"
        assert c.execute("SELECT total_seconds, pages_read FROM books").fetchone() == (0, 0), "nor resurrect its stats"
        assert c.execute("SELECT COUNT(*) FROM sessions").fetchone()[0] == 0
    assert "not counted" not in client.get("/stats").text

    client.post(f"/books/{book_id}/count-koreader", follow_redirects=False)
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")}, follow_redirects=False)
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT total_seconds, pages_read FROM books").fetchone() == (180, 2), "counting again re-imports"
    assert "not counted" in client.get("/stats").text


def test_clear_stats_on_already_cleared_book(client):
    with db() as con:
        cur = con.execute(
            "INSERT INTO books (title, md5, total_seconds, pages_read, total_pages, added_at, status) "
            "VALUES ('Half Cleared', ?, 0, 120, 300, 0, 'reading')",
            ("d" * 32,),
        )
        book_id = cur.lastrowid
    assert "Clear stats" in client.get(f"/books/{book_id}").text, "a leftover KOReader link still needs clearing"

    client.post(f"/books/{book_id}/clear-stats", follow_redirects=False)

    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute(
            "SELECT koreader_ignored, pages_read, total_pages FROM books WHERE id=?", (book_id,)
        ).fetchone() == (1, 0, None)
    assert "Clear stats" not in client.get(f"/books/{book_id}").text
    assert "Kept out of KOReader stats" in client.get(f"/books/{book_id}").text


def test_delete_book_removes_cover_file(client):
    os.makedirs("covers", exist_ok=True)
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    r = client.post("/books/1/cover", files={"cover": ("c.jpg", b"\xff\xd8\xff" + b"x" * 100, "image/jpeg")}, follow_redirects=False)
    assert r.status_code == 303
    assert os.path.exists("covers/1.jpg"), "upload should write the cover"

    r = client.post("/books/1/delete", follow_redirects=False)
    assert r.status_code == 303

    assert not os.path.exists("covers/1.jpg"), "deleting a book must remove its cover file"
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM books").fetchone()[0] == 0


def test_tbr_add_and_remove(client):
    r = client.post("/tbr", data={"title": "  Dune  ", "author": "Frank Herbert"}, follow_redirects=False)
    assert r.status_code == 303
    client.post("/tbr", data={"title": "  ", "author": "nobody"}, follow_redirects=False)
    r = client.get("/tbr")
    assert r.status_code == 200
    assert "Dune" in r.text and "Frank Herbert" in r.text
    with sqlite3.connect("athenaeum.db") as c:
        rows = c.execute("SELECT title, author FROM tbr").fetchall()
    assert rows == [("Dune", "Frank Herbert")], "blank title must be ignored, title trimmed"
    r = client.post("/tbr/1/delete", follow_redirects=False)
    assert r.status_code == 303
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM tbr").fetchone()[0] == 0


def test_book_page_shows_sessions_and_days(client):

    client.post("/books", data={"title": "T"}, follow_redirects=False)
    con = sqlite3.connect("athenaeum.db")
    con.execute("INSERT INTO book_days VALUES (1, '2024-01-01', 1800, 40)")
    for i in range(3):
        con.execute("INSERT INTO sessions VALUES (1, ?, ?, 600, 0)", (i, 1704067200 + i))
    con.commit()
    con.close()
    r = client.get("/books/1")
    assert r.status_code == 200

    def stat(label):
        m = re.search(r'class="label">' + label + r'</div>\s*<div class="v num"[^>]*>([^<]+)<', r.text)
        return m.group(1) if m else None

    assert stat("Sessions") == "3", "sessions must count session rows, not days"
    assert stat("Days read") == "1"


def test_pages_read_fills_skimmed_pages_but_not_jumps(client):
    md5 = "b" * 32
    stats = [
        {"book_md5": md5, "page": page, "start_time": 1000 + page, "duration": 60, "total_pages": 100}
        for page in range(1, 61)
    ] + [
        {"book_md5": md5, "page": 70, "start_time": 2000, "duration": 60, "total_pages": 100},
        {"book_md5": md5, "page": 95, "start_time": 3000, "duration": 60, "total_pages": 100},
    ]
    payload = {
        "version": "0.3.4",
        "books": [{"id": 1, "title": "B", "pages": 100, "total_read_time": 1980,
                   "total_read_pages": 62, "last_open": 3000, "md5": md5}],
        "stats": stats,
    }
    client.post("/api/plugin/import", json=payload, follow_redirects=False)
    page = client.get("/books/1").text
    assert "71 / 100" in page, "a 10-page skim fills, a 25-page jump does not"
    assert "71% read" in page


def test_md5_lookup_is_indexed(client):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    with sqlite3.connect("athenaeum.db") as c:
        plan = c.execute("EXPLAIN QUERY PLAN SELECT id FROM books WHERE md5=?", ("x",)).fetchall()
        assert any("idx_books_md5" in r[3] for r in plan), f"md5 lookup must use the index, got {plan}"


def test_manual_highlight_crud(client):
    client.post("/books", data={"title": "Kindle Book", "author": "Someone"}, follow_redirects=False)
    r = client.post(
        "/books/1/annotations/edit",
        data={"text": "A passage", "pageno": "12", "chapter": "One"},
        follow_redirects=False,
    )
    assert r.status_code == 303
    page = client.get("/books/1").text
    assert "A passage" in page and "One" in page and "p. 12" in page

    with sqlite3.connect("athenaeum.db") as c:
        datetime, page_ref, kind, total_pages = c.execute(
            "SELECT datetime, page_ref, type, total_pages FROM annotations"
        ).fetchone()
    assert kind == "highlight" and page_ref.startswith("m:") and total_pages is None

    form = client.get(f"/books/1/annotations/edit?datetime={datetime}&page_ref={page_ref}").text
    assert "A passage" in form and "Delete" in form
    assert "Edit highlight" in form and 'name="text"' in form
    r = client.post(
        "/books/1/annotations/edit",
        data={"text": "A passage", "note": "My thought", "pageno": "12", "chapter": "One",
              "datetime": datetime, "page_ref": page_ref},
        follow_redirects=False,
    )
    assert r.status_code == 303

    with sqlite3.connect("athenaeum.db") as c:
        (n,) = c.execute("SELECT COUNT(*) FROM annotations").fetchone()
        kind, note = c.execute("SELECT type, note FROM annotations").fetchone()
    assert n == 1, "editing must update in place"
    assert (kind, note) == ("highlight", "My thought"), "editing never reclassifies an annotation"

    assert "My thought" in client.get("/books/1").text, "typed notes must show on the book page"
    r = client.post(
        "/books/1/annotations/delete",
        data={"datetime": datetime, "page_ref": page_ref},
        follow_redirects=False,
    )
    assert r.status_code == 303
    assert "No highlights yet" in client.get("/books/1").text

    with sqlite3.connect("athenaeum.db") as c:
        (n,) = c.execute("SELECT COUNT(*) FROM annotations").fetchone()
    assert n == 0


def test_manual_book_status_and_abandoned_filter(client):
    client.post("/books", data={"title": "Bought yesterday"}, follow_redirects=False)
    assert 'data-state="finished"' in client.get("/").text
    book = client.get("/books/1").text
    assert '<option value="finished" selected>' in book
    assert 'id="status-tag"' not in book

    client.post("/books/1/status", data={"status": "reading"}, follow_redirects=False)
    assert 'data-state="reading"' in client.get("/").text
    assert '<option value="reading" selected>' in client.get("/books/1").text

    client.post("/books/1/status", data={"status": "abandoned"}, follow_redirects=False)
    page = client.get("/?progress=abandoned").text
    assert 'data-state="abandoned"' in page
    assert 'data-value="abandoned" aria-pressed="true"' in page
    assert '<option value="abandoned" selected>' in client.get("/books/1").text


def test_imported_book_can_be_marked_read_short_of_last_page(client):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    assert 'data-state="reading"' in client.get("/").text
    assert '<option value="reading" selected>' in client.get("/books/1").text

    client.post("/books/1/status", data={"status": "finished"}, follow_redirects=False)
    assert 'data-state="finished"' in client.get("/").text
    book = client.get("/books/1").text
    assert '<option value="finished" selected>' in book
    assert 'id="status-tag"' not in book


def test_migrate_marks_manual_books_read(workdir):

    con = sqlite3.connect("athenaeum.db")
    con.execute("CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT NOT NULL, md5 TEXT)")
    con.execute("INSERT INTO books (title, md5) VALUES ('manual', NULL), ('synced', 'abc')")
    migrate(con)
    con.commit()
    rows = dict(con.execute("SELECT title, status FROM books").fetchall())
    assert rows == {"manual": "finished", "synced": "reading"}


def test_migrate_finished_column_to_status(workdir):

    con = sqlite3.connect("athenaeum.db")
    con.execute(
        "CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT NOT NULL, md5 TEXT, pages_read INTEGER, total_pages INTEGER, finished INTEGER)"
    )
    con.execute("INSERT INTO books (title, md5, pages_read, total_pages, finished) VALUES ('manual', NULL, 0, NULL, 0)")
    con.execute("INSERT INTO books (title, md5, pages_read, total_pages, finished) VALUES ('complete', 'abc', 100, 100, 0)")
    con.execute("INSERT INTO books (title, md5, pages_read, total_pages, finished) VALUES ('marked', 'def', 10, 100, 1)")
    con.execute("INSERT INTO books (title, md5, pages_read, total_pages, finished) VALUES ('reading', 'ghi', 10, 100, 0)")
    migrate(con)
    con.commit()
    rows = dict(con.execute("SELECT title, status FROM books").fetchall())
    assert rows == {"manual": "reading", "complete": "finished", "marked": "finished", "reading": "reading"}
    assert "finished" not in {r[1] for r in con.execute("PRAGMA table_info(books)")}


def test_db_is_wal_and_survives_concurrent_writes(client):

    with db() as con:
        assert con.execute("PRAGMA journal_mode").fetchone()[0] == "wal"
        assert con.execute("PRAGMA busy_timeout").fetchone()[0] == 5000
        assert con.execute("PRAGMA synchronous").fetchone()[0] == 1

    errors = []

    def writer(i):
        try:
            with db() as con:
                con.execute("INSERT INTO tbr (title, added_at) VALUES (?, ?)", (f"book {i}", i))
        except Exception as e:
            errors.append(e)

    threads = [threading.Thread(target=writer, args=(i,)) for i in range(10)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()

    assert errors == []
    with db() as con:
        assert con.execute("SELECT COUNT(*) FROM tbr").fetchone()[0] == 10


def test_book_labels_assign_and_filter(client):

    client.post("/books", data={"title": "Dune"}, follow_redirects=False)
    client.post("/books", data={"title": "Emma"}, follow_redirects=False)
    r = client.post("/books/1/labels", data={"labels": " Sci-Fi, space ,sci-fi,, "}, follow_redirects=False)
    assert r.status_code == 303
    client.post("/books/2/labels", data={"labels": "classic"}, follow_redirects=False)

    page = client.get("/books/1").text
    assert "Sci-Fi" in page and "space" in page
    assert 'href="/?label=Sci-Fi"' in page
    assert 'class="label-x"' in page and 'id="label-add"' in page

    r = client.get("/?label=space")
    data = json.loads(re.search(r'id="book-data" type="application/json">(.*?)</script>', r.text, re.S).group(1))
    assert [b["title"] for b in data] == ["Dune", "Emma"], "label filtering happens in the browser"
    dune = next(b for b in data if b["title"] == "Dune")
    assert sorted(dune["labels"]) == ["Sci-Fi", "space"]
    assert '<button type="button" data-value="space" aria-pressed="true">' in r.text

    client.post("/books/1/labels", data={"labels": "sci-fi, favorite"}, follow_redirects=False)

    with sqlite3.connect("athenaeum.db") as c:
        names = dict(c.execute("SELECT name, id FROM labels").fetchall())
        assert sorted(names) == ["Sci-Fi", "classic", "favorite"], "labels are reused case-insensitively and orphans removed"
        rows = c.execute(
            "SELECT l.name FROM book_labels bl JOIN labels l ON l.id=bl.label_id WHERE bl.book_id=1 ORDER BY l.name"
        ).fetchall()
    assert {r[0] for r in rows} == {"Sci-Fi", "favorite"}


def test_file_inputs_are_keyboard_reachable(client):
    client.post("/books", data={"title": "Dune"}, follow_redirects=False)
    for path in ("/", "/books/1"):
        tags = re.findall(r'<input[^>]*type="file"[^>]*>', client.get(path).text)
        assert tags, path
        assert all("sr-only" in t and "display:none" not in t and not re.search(r"\shidden", t) for t in tags), path


def test_empty_library_keeps_add_panel_working(client):
    html = client.get("/").text
    assert 'id="add-card"' in html
    assert "function panel(" in html, "add and import buttons are dead without books"


def test_base_css_is_cacheable(client):
    m = re.search(r'href="(/static/app\.css\?v=\d+)"', client.get("/").text)
    assert m, "base styles must be a versioned static file"
    r = client.get(m.group(1))
    assert r.status_code == 200 and "immutable" in r.headers["cache-control"]
    assert "--accent" in r.text, "the file really is the stylesheet"


def test_theme_toggle_reports_its_state(client):
    html = client.get("/").text
    assert 'role="switch"' in html and 'aria-label="Dark mode"' in html
    assert "syncThemeBtn" in html, "initial aria-checked is only corrected by script"
    assert '<main id="content" tabindex="-1">' in html, "skip link must move focus, not just scroll"


def test_library_filters_in_url(client):
    client.post("/books", data={"title": "Dune", "rating": 5}, follow_redirects=False)
    client.post("/books/1/labels", data={"labels": "space"}, follow_redirects=False)
    r = client.get("/?q=Dune&progress=finished&rating=5&label=SPACE")
    assert r.status_code == 200
    assert 'data-value="finished" aria-pressed="true"' in r.text
    assert 'data-value="5" aria-pressed="true"' in r.text
    assert 'data-value="space" aria-pressed="true"' in r.text
    assert 'q: "dune"' in r.text
    assert 'label: "space"' in r.text
    assert 'id="bulk-bar"' in r.text and 'class="book-cell"' in r.text


def test_bulk_actions(client):
    for title in ("A", "B", "C"):
        client.post("/books", data={"title": title}, follow_redirects=False)

    r = client.post(
        "/books/bulk",
        data={"ids": "1,2,1", "action": "label", "label": " Favorites ", "next": "/?progress=finished"},
        follow_redirects=False,
    )
    assert r.status_code == 303 and r.headers["location"] == "/?progress=finished"

    r = client.post("/books/bulk", data={"ids": "1,2", "action": "reading", "next": "/"}, follow_redirects=False)
    assert r.status_code == 303
    client.post("/books/bulk", data={"ids": "1", "action": "abandoned", "next": "/"}, follow_redirects=False)

    r = client.post("/books/bulk", data={"ids": "3", "action": "delete", "next": "//evil.test"}, follow_redirects=False)
    assert r.status_code == 303 and r.headers["location"] == "/"

    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM books").fetchone()[0] == 2
        assert c.execute("SELECT COUNT(*) FROM labels WHERE name='Favorites'").fetchone()[0] == 1
        assert c.execute("SELECT COUNT(*) FROM book_labels").fetchone()[0] == 2
        assert c.execute("SELECT COUNT(*) FROM books WHERE status='reading'").fetchone()[0] == 1
        assert c.execute("SELECT COUNT(*) FROM books WHERE status='abandoned'").fetchone()[0] == 1


def test_label_management_rename_merge_delete(client):
    client.post("/books", data={"title": "A"}, follow_redirects=False)
    client.post("/books", data={"title": "B"}, follow_redirects=False)
    client.post("/books/1/labels", data={"labels": "fantasy, space"}, follow_redirects=False)
    client.post("/books/2/labels", data={"labels": "fantasy"}, follow_redirects=False)
    page = client.get("/").text
    assert "/labels/" in page and "labels-manage" in page

    with sqlite3.connect("athenaeum.db") as c:
        ids = dict(c.execute("SELECT name, id FROM labels"))

    r = client.post(f"/labels/{ids['space']}/rename", data={"name": "sci-fi", "next": "/?sort=title"}, follow_redirects=False)
    assert r.status_code == 303 and r.headers["location"] == "/?sort=title"
    r = client.post(f"/labels/{ids['fantasy']}/rename", data={"name": "sci-fi", "next": "//evil.com"}, follow_redirects=False)
    assert r.status_code == 303 and r.headers["location"] == "/"

    page = client.get("/").text
    assert "sci-fi" in page and "fantasy" not in page
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM labels").fetchone()[0] == 1
        assert c.execute("SELECT COUNT(*) FROM book_labels").fetchone()[0] == 2
        label_id = c.execute("SELECT id FROM labels").fetchone()[0]

    client.post(f"/labels/{label_id}/delete", follow_redirects=False)

    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM labels").fetchone()[0] == 0
        assert c.execute("SELECT COUNT(*) FROM book_labels").fetchone()[0] == 0


def test_library_sorts(client):

    client.post("/books", data={"title": "Zebra", "author": "Alice", "pages": 100}, follow_redirects=False)
    client.post("/books", data={"title": "Alpha", "author": "Bob", "pages": 200}, follow_redirects=False)
    client.post("/books", data={"title": "Middle", "pages": 50}, follow_redirects=False)
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE books SET total_seconds=10, pages_read=10, added_at=30 WHERE id=1")
        c.execute("UPDATE books SET total_seconds=300, pages_read=200, added_at=10 WHERE id=2")
        c.execute("UPDATE books SET total_seconds=100, pages_read=50, added_at=20 WHERE id=3")

    def order(url):
        html = client.get(url).text
        return [int(x) for x in re.findall(r'class="book-cell" data-id="(\d+)"', html)]

    assert order("/?sort=title&dir=asc") == [2, 3, 1]
    assert order("/?sort=author&dir=asc") == [1, 2, 3]
    assert order("/?sort=pages&dir=desc") == [2, 3, 1]
    assert order("/?sort=time&dir=desc") == [2, 3, 1]
    assert order("/?sort=added&dir=asc") == [2, 3, 1]


def test_placeholder_cover_uses_html_fallback(client):
    client.post("/books", data={"title": "No Cover", "author": "Nobody"}, follow_redirects=False)
    miss = client.get("/covers/1.jpg", follow_redirects=False)
    assert miss.status_code == 404
    assert "immutable" not in miss.headers.get("cache-control", ""), "a miss must not be cached for a year"
    assert 'class="cover-fallback"' in client.get("/").text
    assert 'class="cover-fallback"' in client.get("/books/1").text
    assert "A·001" not in client.get("/").text


def test_cover_fetch_runs_after_the_response(client, monkeypatch):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE books SET isbn='9780140328721' WHERE id=1")
    calls = []
    monkeypatch.setattr(main, "fetch_cover", lambda *a: calls.append(a))
    assert client.get("/covers/1.jpg").status_code == 404
    assert calls == [(1, "9780140328721", 0)], "the miss schedules a fetch instead of waiting on it"


def test_cover_fetch_fills_the_file_for_the_next_render(client, monkeypatch):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE books SET isbn='9780140328721' WHERE id=1")

    class Img:
        status_code = 200
        content = b"\xff\xd8\xff" + b"x" * 2000

    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: Img())
    assert client.get("/covers/1.jpg").status_code == 404
    assert os.path.exists("covers/1.jpg"), "the background task wrote the cover"
    version = re.search(r'/covers/1\.jpg\?v=(\d+)', client.get("/").text)
    assert version and version.group(1) != "0", "the next render dates the new file"
    r = client.get(f"/covers/1.jpg?v={version.group(1)}")
    assert r.status_code == 200 and "immutable" in r.headers["cache-control"]


def test_add_book_fetches_its_cover_before_rendering(client, monkeypatch):
    class Img:
        status_code = 200
        content = b"\xff\xd8\xff" + b"x" * 2000

    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: Img())
    client.post("/books", data={"title": "Matilda", "isbn": "9780140328721"}, follow_redirects=False)
    assert os.path.exists("covers/1.jpg"), "an added book must already have its cover for the next render"


def test_edit_book_fetches_its_cover_before_rendering(client, monkeypatch):
    client.post("/books", data={"title": "Book"}, follow_redirects=False)

    class Img:
        status_code = 200
        content = b"\xff\xd8\xff" + b"x" * 2000

    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: Img())
    client.post("/books/1/edit", data={"title": "Book", "isbn": "9780140328721"}, follow_redirects=False)
    assert os.path.exists("covers/1.jpg"), "saving an ISBN must resolve the cover before the redirect"


def test_cover_falls_back_to_google_books(client, monkeypatch):
    client.post("/books", data={"title": "Book"}, follow_redirects=False)

    class Miss:
        status_code = 200
        content = b""

    class Img:
        status_code = 200
        content = b"\xff\xd8\xff" + b"gb" * 2000

    calls = []

    def fake_get(url, **kw):
        calls.append(url)
        return Img() if "google" in url else Miss()

    monkeypatch.setattr(main.httpx, "get", fake_get)
    monkeypatch.setattr(
        main, "google_books_search", lambda q, lang: [{"cover": "https://books.google.com/cover.jpg"}]
    )
    main.fetch_cover(1, "9780441013593", 0)
    assert os.path.exists("covers/1.jpg")
    assert any("google" in url for url in calls), "Open Library missing the cover must not stop the fetch"


def test_search_section_can_force_text_lookup(client, monkeypatch):
    calls = []
    monkeypatch.setattr(main, "openlibrary_isbn", lambda isbn: calls.append(("isbn", isbn)) or [{"title": "By ISBN"}])
    monkeypatch.setattr(main, "openlibrary_search", lambda q, lang: calls.append(("text", q)) or [{"title": "By text"}])

    assert client.get("/api/search?q=9780140328721").json() == [{"title": "By ISBN"}]
    assert client.get("/api/search?q=9780140328721&text=1").json() == [{"title": "By text"}]
    assert client.get("/api/search?q=0-8044-2957-X").json() == [{"title": "By ISBN"}]
    assert calls == [
        ("isbn", "9780140328721"),
        ("text", "9780140328721"),
        ("isbn", "080442957X"),
    ], "the search form forces text, the ISBN field still resolves ISBNs"


def test_calendar_day_panel_renders_alone(client):
    client.post("/books", data={"title": "Dune", "author": "Frank Herbert"}, follow_redirects=False)
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("INSERT INTO book_days VALUES (1, '2026-11-11', 3600, 120)")
    r = client.get("/calendar?month=2026-11&day=2026-11-11&partial=1")
    assert r.status_code == 200
    assert '<html' not in r.text and 'class="cal-grid"' not in r.text, "the panel is the whole answer"
    assert 'id="day-panel"' in r.text and "Dune" in r.text
    assert len(r.content) < 1500, "the fragment must not carry the month grid"


def test_calendar_lists_books_per_day(client):
    client.post("/books", data={"title": "Dune", "author": "Frank Herbert"}, follow_redirects=False)
    client.post("/books", data={"title": "Emma", "author": "Jane Austen"}, follow_redirects=False)
    con = sqlite3.connect("athenaeum.db")
    con.execute("INSERT INTO book_days VALUES (1, '2026-11-09', 600, 10)")
    con.execute("INSERT INTO book_days VALUES (1, '2026-11-10', 600, 10)")
    con.execute("INSERT INTO book_days VALUES (1, '2026-11-11', 3600, 120)")
    con.execute("INSERT INTO book_days VALUES (2, '2026-11-11', 1800, 50)")
    con.execute("INSERT INTO book_days VALUES (1, '2026-11-12', 600, 20)")
    con.commit()
    con.close()

    r = client.get("/calendar?month=2026-11&day=2026-11-11")
    assert r.status_code == 200
    assert "November 2026" in r.text
    assert "1h 30min" in r.text and "170" in r.text
    assert 'role="group" aria-label="Reading calendar for November 2026"' in r.text
    assert 'aria-label="Dune, 9 Nov 2026 to 12 Nov 2026"' in r.text, "event names carry their date range"
    assert r.text.index("Dune") < r.text.index("Emma"), "books are ordered by time read"
    assert "grid-column: 1 / span 4" in r.text, "consecutive days share one book bar"
    assert 'aria-current="date"' in r.text
    assert "month=2026-10" in r.text and "month=2026-12" in r.text

    r = client.get("/calendar?month=2026-12")
    assert "December 2026" in r.text
    assert "No reading logged this month." in r.text


def test_calendar_empty_current_month_shows_the_month_state(client):
    page = client.get(f"/calendar?month={date.today():%Y-%m}").text
    assert "No reading logged this month." in page, "nothing logged means no day to select"
    assert "No reading logged for this day." not in page


def test_day_pages_add_up_when_books_share_page_numbers(workdir):
    with TestClient(app):
        pass
    with sqlite3.connect("athenaeum.db") as c:
        c.executemany(
            "INSERT INTO books (title, md5, total_pages, added_at) VALUES (?,?,300,0)",
            [("One", "a" * 32), ("Two", "b" * 32)],
        )
        c.executemany(
            "INSERT INTO sessions VALUES (?,?,?,?,300)",
            [(1, 10, 1700000000, 60), (2, 10, 1700000060, 60), (1, 11, 1700000120, 60)],
        )
    with TestClient(app):
        pass
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT pages FROM days").fetchone()[0] == 3, "same page in two books counts twice"


def test_static_assets_are_public_behind_password(client, monkeypatch):

    monkeypatch.setattr(main, "PASSWORD", "secret")
    assert client.get("/static/manifest.webmanifest").status_code == 200
    assert client.get("/static/apple-touch-icon-180.png").status_code == 200
    r = client.get("/", follow_redirects=False)
    assert r.status_code == 303 and r.headers["location"] == "/login"
    assert client.get("/covers/1.jpg", follow_redirects=False).status_code == 303
    assert client.get("/api/books.json", follow_redirects=False).status_code == 303


def test_palette_api_lists_books_newest_first(client):
    client.post("/books", data={"title": "Dune", "author": "Frank Herbert"})
    client.post("/books", data={"title": "Emma", "author": "Jane Austen"})
    r = client.get("/api/books.json")
    assert r.status_code == 200
    rows = r.json()
    assert [b["title"] for b in rows] == ["Emma", "Dune"]
    assert set(rows[0]) == {"id", "title", "author", "status"}
    assert rows[0]["author"] == "Jane Austen"


def test_palette_ships_on_every_page(client):
    client.post("/books", data={"title": "Dune"})
    for path in ("/", "/stats", "/calendar", "/tbr", "/books/1"):
        page = client.get(path).text
        assert 'id="palette"' in page and 'id="palette-input"' in page, path
    assert 'id="palette-open"' in client.get("/stats").text


def test_book_reading_pace(client):
    client.post("/import", files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    r = client.get("/books/1")
    assert "pages an hour" in r.text and "Time left" in r.text
    assert "7h 27min" in r.text, "298 pages left at 90s a page"
    assert r.text.count("Reading speed") == 1
    assert client.get("/stats").status_code == 200


def test_book_page_has_story_share(client):
    client.post("/books", data={"title": "Dune", "author": "Frank Herbert", "rating": "4.5"})
    assert 'id="story-quote"' not in client.get("/books/1").text, "no highlights, no picker"
    client.post("/books/1/annotations/edit", data={"text": "Fear is the mind-killer", "pageno": "59"})
    page = client.get("/books/1").text
    assert 'id="story-overlay"' in page and 'id="story-btn"' in page
    assert 'aria-modal="true"' in page and 'tabindex="-1"' in page
    assert '"rating": 4.5' in page and '"title": "Dune"' in page
    assert '<option value="0">p. 59 · Fear is the mind-killer</option>' in page


def test_plugin_resync_keeps_high_water_totals(client):
    md5 = "e" * 32

    def payload(seconds, pages_read, last_open):
        return {
            "version": "0.3.4",
            "books": [{"title": "Moby Dick", "authors": "Herman Melville", "pages": 720,
                       "total_read_time": seconds, "total_read_pages": pages_read,
                       "last_open": last_open, "md5": md5}],
            "stats": [],
        }

    client.post("/api/plugin/import", json=payload(5400, 120, 1700086400), follow_redirects=False)
    client.post("/api/plugin/import", json=payload(100, 5, 1700172800), follow_redirects=False)

    with sqlite3.connect("athenaeum.db") as c:
        row = c.execute("SELECT total_seconds, pages_read, total_pages, last_read_at FROM books").fetchone()
    assert row == (5400, 120, 720, 1700172800), "plugin sync never lowers totals and keeps the latest read date"


def test_file_reimport_replaces_totals(client):
    first = koreader_bytes(seconds=500, pages_read=2, last_open=1700086400)
    second = koreader_bytes(seconds=120, pages_read=1, last_open=1600000000)

    client.post("/import", files={"file": ("statistics.sqlite3", first, "application/octet-stream")}, follow_redirects=False)
    client.post("/import", files={"file": ("statistics.sqlite3", second, "application/octet-stream")}, follow_redirects=False)

    with sqlite3.connect("athenaeum.db") as c:
        row = c.execute("SELECT total_seconds, pages_read, last_read_at FROM books").fetchone()
    assert row == (120, 2, 1600000000), "time replaces downwards; pages read come from the sessions"


def test_db_backup_is_valid_sqlite(client):
    client.post("/books", data={"title": "Backup Me"}, follow_redirects=False)

    r = client.get("/db/download")
    assert r.status_code == 200
    assert r.headers["content-disposition"] == 'attachment; filename="athenaeum.db"'
    con = sqlite3.connect(":memory:")
    con.deserialize(r.content)
    assert con.execute("SELECT title FROM books").fetchone()[0] == "Backup Me"


def test_db_closes_connection_after_block(workdir):
    with db() as con:
        assert con.execute("SELECT 1").fetchone()[0] == 1
    with pytest.raises(sqlite3.ProgrammingError):
        con.execute("SELECT 1")


def test_db_rolls_back_on_error(client):
    with pytest.raises(RuntimeError):
        with db() as con:
            con.execute("INSERT INTO tbr (title, added_at) VALUES ('ghost', 1)")
            raise RuntimeError("boom")

    with db() as con:
        assert con.execute("SELECT COUNT(*) FROM tbr").fetchone()[0] == 0


def test_plugin_import_rejects_annotations_without_a_type(client):
    md5 = "d" * 32
    base = {
        "version": "0.3.4",
        "books": [{"title": "Type Book", "authors": "A", "pages": 100, "md5": md5}],
        "stats": [],
    }
    cases = [
        {"datetime": "2024-01-01T09:00:00", "page": 1, "text": "in Loomings"},
        {"datetime": "2024-01-02T09:00:00", "page": 2, "text": "Call me Ishmael.", "type": "quote"},
    ]
    for ann in cases:
        r = client.post(
            "/api/plugin/import", json=dict(base, annotations={md5: [ann]}), follow_redirects=False
        )
        assert r.status_code == 400, "the server no longer guesses a type and rejects anything else"

    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM annotations").fetchone()[0] == 0


def test_plugin_annotation_types_come_from_the_payload(client):
    md5 = "f" * 32
    payload = {
        "version": "0.3.4",
        "books": [{"title": "Fork Book", "authors": "A", "pages": 100, "md5": md5}],
        "stats": [],
        "annotations": {md5: [
            {"datetime": "2024-02-01T09:00:00", "page": 1, "text": "in Loomings", "type": "bookmark"},
            {"datetime": "2024-02-02T09:00:00", "page": 2, "text": "in Loomings", "note": "bookmark note", "type": "bookmark"},
            {"datetime": "2024-02-03T09:00:00", "page": 3, "drawer": "lighten", "note": "no text", "type": "note"},
        ]},
    }
    client.post("/api/plugin/import", json=payload)
    client.post("/api/plugin/import", json=payload)

    with sqlite3.connect("athenaeum.db") as c:
        rows = c.execute("SELECT page_ref, type FROM annotations ORDER BY page_ref").fetchall()
    assert rows == [("1", "bookmark"), ("2", "bookmark"), ("3", "note")], (
        "annotations keep the type the payload sends, and a re-sync updates the row instead of adding one"
    )


def test_manual_annotation_types_follow_content(client):
    client.post("/books", data={"title": "Manual"}, follow_redirects=False)
    cases = [
        ({"text": "only a quote", "pageno": "1"}, "highlight"),
        ({"note": "only a note", "pageno": "2"}, "note"),
        ({"text": "quote", "note": "note", "pageno": "3"}, "note"),
        ({"pageno": "4"}, "bookmark"),
    ]
    for data, _ in cases:
        client.post("/books/1/annotations/edit", data=data, follow_redirects=False)

    with sqlite3.connect("athenaeum.db") as c:
        got = [r[0] for r in c.execute("SELECT type FROM annotations ORDER BY pageno")]
    assert got == [expected for _, expected in cases], "the form has no position, so content decides"


def test_editing_a_bookmark_keeps_its_type_and_label(client):
    md5 = "b" * 32
    payload = {
        "version": "0.3.4",
        "books": [{"title": "Moby Dick", "authors": "Melville", "pages": 720, "md5": md5}],
        "stats": [],
        "annotations": {md5: [
            {"datetime": "2024-01-07T09:00:00", "page": 100, "pageno": 100,
             "chapter": "Loomings", "text": "in Loomings", "note": "first", "type": "bookmark"},
        ]},
    }
    client.post("/api/plugin/import", json=payload)

    form = client.get(
        "/books/1/annotations/edit",
        params={"datetime": "2024-01-07T09:00:00", "page_ref": "100"},
    ).text
    assert "Edit bookmark" in form
    assert 'name="text"' not in form, "a bookmark's chapter label is not editable"
    assert "first" in form

    client.post(
        "/books/1/annotations/edit",
        data={"datetime": "2024-01-07T09:00:00", "page_ref": "100",
              "note": "updated", "pageno": "100", "chapter": "Loomings"},
        follow_redirects=False,
    )

    with sqlite3.connect("athenaeum.db") as c:
        row = c.execute("SELECT type, text, note FROM annotations").fetchone()
    assert row == ("bookmark", "in Loomings", "updated")

    page = client.get("/books/1").text
    assert "No bookmarks yet" not in page and "updated" in page
    assert "No highlights yet" in page, "a bookmark must stay out of the highlights section"


def test_book_page_shows_empty_annotation_sections(client):
    client.post("/books", data={"title": "Nothing yet"}, follow_redirects=False)
    page = client.get("/books/1").text
    assert "No highlights yet" in page
    assert "No bookmarks yet" in page
    assert "Add annotation" in client.get("/books/1/annotations/edit").text


def test_book_edit_controls_are_icons(client):
    client.post("/books", data={"title": "B"}, follow_redirects=False)
    page = client.get("/books/1").text
    assert 'aria-label="Edit details"' in page and "#i-pencil" in page
    assert 'href="/books/1/edit"' in page and "hdr-edit" not in page
    assert '<select name="status"' in page and 'id="status-tag"' not in page

    review = re.search(r'<button[^>]*id="review-edit-btn"[^>]*>(.*?)</button>', page, re.S).group(1)
    assert "Write a review" in review and "#i-pencil" not in review

    client.post("/books/1/rate", data={"rating": 4, "review": "Nice"}, follow_redirects=False)
    page = client.get("/books/1").text
    review = re.search(r'<button[^>]*id="review-edit-btn"[^>]*>(.*?)</button>', page, re.S).group(1)
    assert "#i-pencil" in review and "Write a review" not in review


def test_book_page_shows_isbn_without_prefix_and_copy_button(client):
    client.post("/books", data={"title": "Dune", "author": "Herbert"}, follow_redirects=False)
    with db() as con:
        con.execute("UPDATE books SET isbn='9780441013593', source='Google Books' WHERE id=1")
    page = client.get("/books/1").text
    assert ">ISBN 9780441013593<" not in page
    assert "9780441013593</a>" in page
    assert 'class="isbn-copy-btn"' in page and 'data-copy-isbn="9780441013593"' in page
    assert "books.google.com/books?vid=ISBN9780441013593" in page

    with db() as con:
        con.execute("UPDATE books SET source='Open Library' WHERE id=1")
    assert "openlibrary.org/isbn/9780441013593" in client.get("/books/1").text

    with db() as con:
        con.execute("UPDATE books SET source=NULL WHERE id=1")
    assert "google.com/search?tbm=bks&amp;q=isbn:9780441013593" in client.get("/books/1").text


def test_edit_details_page_holds_the_form(client):
    client.post("/books", data={"title": "Dune", "author": "Herbert"}, follow_redirects=False)
    page = client.get("/books/1/edit").text
    assert "Edit details" in page and 'name="print_pages"' in page and 'name="isbn"' in page
    assert client.get("/books/999/edit", follow_redirects=False).status_code == 303


def test_library_pages_only_count_isbn_editions(client):
    with db() as con:
        con.executemany(
            "INSERT INTO books (title, isbn, md5, pages_read, total_pages, print_pages, isbn_pages, added_at, status) "
            "VALUES (?,?,?,?,?,?,?,0,'reading')",
            [
                ("manual counted", "111", None, 100, 200, None, 240),
                ("synced counted", "222", "a" * 32, 150, 300, None, 100),
                ("missing isbn", None, None, 50, 100, None, None),
                ("isbn without pages", "333", None, 30, 60, None, None),
                ("manual no isbn", None, None, 20, 100, 50, None),
            ],
        )
    r = client.get("/")
    pages = re.search(r'Pages read.*?<div class="v num">([\d,]+)', r.text, re.S).group(1)
    assert pages == "180", "120 + 50 ISBN pages plus 10 from the manual override"
    assert "2 books not counted" in r.text
    assert "missing isbn" in r.text and "isbn without pages" in r.text
    assert "Only books with a print page or ISBN page count are included." in r.text
    assert "· no ISBN" not in r.text and "· ISBN without pages" not in r.text


def test_stats_pages_only_koreader_books_with_isbn(client):
    with db() as con:
        con.executemany(
            "INSERT INTO books (title, isbn, md5, pages_read, total_pages, print_pages, isbn_pages, added_at, status) "
            "VALUES (?,?,?,?,?,?,?,0,'reading')",
            [
                ("ZZ KO Counted", "111", "a" * 32, 150, 300, None, 100),
                ("ZZ KO Missing", "222", "b" * 32, 100, 200, None, None),
                ("ZZ KO Manual", "444", "c" * 32, 50, 100, 200, None),
                ("ZZ Manual Only", "333", None, 100, 200, None, 240),
            ],
        )
    r = client.get("/stats")
    pages = re.search(r'Print pages read.*?<div class="v num">([\d,]+)', r.text, re.S).group(1)
    koreader = re.search(r'KOReader pages read.*?<div class="v num">([\d,]+)', r.text, re.S).group(1)
    assert pages == "150", "50 from the ISBN book plus 100 from the manual override"
    assert koreader == "300", "KOReader pages include every imported book"
    assert "ZZ KO Missing" in r.text and "ZZ Manual Only" not in r.text
    assert "ZZ KO Manual" not in r.text, "a manual page count clears the warning"


def test_manual_print_pages_overrides_isbn(client, monkeypatch):
    monkeypatch.setattr(main, "fetch_cover", lambda *a: None)
    with db() as con:
        con.execute(
            "INSERT INTO books (title, isbn, md5, pages_read, total_pages, isbn_pages, added_at, status) "
            "VALUES ('Book', '111', 'a' * 32, 50, 100, 200, 0, 'reading')"
        )

    def total():
        html = client.get("/").text
        return re.search(r'Pages read.*?<div class="v num">([\d,]+)', html, re.S).group(1)

    assert total() == "100"
    client.post(
        "/books/1/edit",
        data={"title": "Book", "isbn": "111", "pages_read": 50, "total_pages": 100, "print_pages": 300},
        follow_redirects=False,
    )
    with sqlite3.connect("athenaeum.db") as c:
        manual, isbn_pages = c.execute("SELECT print_pages, isbn_pages FROM books WHERE id=1").fetchone()
    assert (manual, isbn_pages) == (300, 200), "the manual value sits beside the ISBN one"
    assert total() == "150", "300 print pages now drive the fraction"
    client.post(
        "/books/1/edit",
        data={"title": "Book", "isbn": "111", "pages_read": 50, "total_pages": 100, "print_pages": 0},
        follow_redirects=False,
    )
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT print_pages FROM books WHERE id=1").fetchone()[0] is None
    assert total() == "100", "clearing the manual value falls back to the ISBN one"


def test_manual_add_print_pages_count_without_isbn(client):
    client.post("/books", data={"title": "Print Only", "pages": 200}, follow_redirects=False)
    html = client.get("/").text
    pages = re.search(r'Pages read.*?<div class="v num">([\d,]+)', html, re.S).group(1)
    assert pages == "200"
    assert "not counted" not in html


def test_migrate_gives_manual_books_their_print_pages(workdir):
    con = sqlite3.connect("athenaeum.db")
    con.execute(
        "CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT, md5 TEXT, "
        "total_pages INTEGER, pages_read INTEGER)"
    )
    con.execute("INSERT INTO books (title, md5, total_pages, pages_read) VALUES ('manual', NULL, 200, 100)")
    con.execute("INSERT INTO books (title, md5, total_pages, pages_read) VALUES ('synced', 'abc', 300, 100)")
    migrate(con)
    rows = con.execute("SELECT md5, print_pages, isbn_pages, koreader_ignored FROM books ORDER BY id").fetchall()
    assert rows == [(None, 200, None, 0), ("abc", None, None, 0)]


def test_migrate_keeps_existing_covers_safe(workdir):
    os.makedirs("covers")
    with open("covers/1.jpg", "wb") as f:
        f.write(b"existing")
    con = sqlite3.connect("athenaeum.db")
    con.execute(
        "CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT, md5 TEXT, "
        "total_pages INTEGER, pages_read INTEGER)"
    )
    con.execute("INSERT INTO books (title) VALUES ('Existing')")
    migrate(con)
    assert con.execute("SELECT cover_custom FROM books WHERE id=1").fetchone()[0] == 1, \
        "a cover that predates the flag cannot be proven fetched, so keep it"


def test_isbn_does_not_overwrite_custom_cover(client, monkeypatch):
    client.post("/books", data={"title": "Book"}, follow_redirects=False)
    custom = b"\xff\xd8\xff" + b"custom-cover" * 200
    client.post(
        "/books/1/cover",
        files={"cover": ("c.jpg", custom, "image/jpeg")},
        follow_redirects=False,
    )
    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    client.post("/books/1/edit", data={"title": "Book", "isbn": "9780140328721"}, follow_redirects=False)
    main.fetch_cover(1, "9780140328721", 0)
    with open("covers/1.jpg", "rb") as f:
        assert f.read() == custom
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT cover_custom FROM books WHERE id=1").fetchone()[0] == 1


def test_isbn_change_replaces_a_fetched_cover(client, monkeypatch):
    class Old:
        status_code = 200
        content = b"\xff\xd8\xff" + b"old" * 2000

    class New:
        status_code = 200
        content = b"\xff\xd8\xff" + b"new" * 2000

    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: Old())
    client.post("/books", data={"title": "Book", "isbn": "1111111111"}, follow_redirects=False)
    assert open("covers/1.jpg", "rb").read() == Old.content

    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: New())
    client.post("/books/1/edit", data={"title": "Book", "isbn": "2222222222"}, follow_redirects=False)
    with open("covers/1.jpg", "rb") as f:
        assert f.read() == New.content, "the old ISBN cover must be replaced"


def test_removing_a_custom_cover_lets_the_isbn_cover_return(client, monkeypatch):
    class Old:
        status_code = 200
        content = b"\xff\xd8\xff" + b"old" * 2000

    class New:
        status_code = 200
        content = b"\xff\xd8\xff" + b"new" * 2000

    monkeypatch.setattr(main, "fetch_metadata", lambda isbn: {})
    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: Old())
    client.post("/books", data={"title": "Book", "isbn": "1111111111"}, follow_redirects=False)
    client.post(
        "/books/1/cover",
        files={"cover": ("c.jpg", b"\xff\xd8\xff" + b"custom" * 200, "image/jpeg")},
        follow_redirects=False,
    )
    client.post("/books/1/cover/remove", follow_redirects=False)
    monkeypatch.setattr(main.httpx, "get", lambda *a, **k: New())
    assert client.get("/covers/1.jpg").status_code == 404
    assert open("covers/1.jpg", "rb").read() == New.content, "removing a custom cover restores the ISBN cover"


def test_isbn_pages_come_from_the_matching_edition(monkeypatch):
    asked = {}

    class Reply:
        status_code = 200

        def json(self):
            return {
                "ISBN:111": {
                    "details": {
                        "title": "Fantastic Mr. Fox",
                        "authors": [{"name": "Roald Dahl"}],
                        "number_of_pages": 96,
                        "number_of_pages_median": 128,
                    }
                }
            }

    def fake_get(url, **kw):
        asked.update(kw["params"])
        return Reply()

    monkeypatch.setattr(main.httpx, "get", fake_get)
    assert main.fetch_metadata("111") == {
        "title": "Fantastic Mr. Fox",
        "author": "Roald Dahl",
        "pages": 96,
        "publisher": None,
        "year": None,
    }
    assert asked == {"bibkeys": "ISBN:111", "format": "json", "jscmd": "details"}


def test_unknown_isbn_yields_no_metadata(monkeypatch):
    class Reply:
        status_code = 200

        def json(self):
            return {}

    monkeypatch.setattr(main.httpx, "get", lambda *a, **kw: Reply())
    assert main.fetch_metadata("111") == {"title": None, "author": None, "pages": None, "publisher": None, "year": None}


def test_spine_colors(tmp_path):
    from PIL import Image

    dark = tmp_path / "dark.png"
    Image.new("RGB", (60, 90), (0x9B, 0x1C, 0x2A)).save(dark)
    assert main.spine_colors(str(dark)) == ("#9b1c2a", "#f4f2ed")

    light = tmp_path / "light.png"
    Image.new("RGB", (60, 90), (0xEF, 0xEC, 0xE4)).save(light)
    bg, fg = main.spine_colors(str(light))
    assert bg == "#efece4" and fg == "#1c1c1e"

    assert main.spine_colors(str(tmp_path / "missing.png")) == ("", "")


def vocab_payload(books=None, vocab=None):
    return {
        "version": "0.4.0",
        "books": books if books is not None else [
            {"id": 1, "title": "Dune", "authors": "Frank Herbert", "pages": 500, "md5": "d" * 32}
        ],
        "stats": [],
        "annotations": {},
        "vocab": vocab if vocab is not None else [
            {"word": "prescience", "title": "Dune", "create_time": 1700000000,
             "prev_context": "The ", "next_context": " of the Guild was feared."},
        ],
    }


def test_plugin_vocabulary_import_and_learned_sticks(client):
    payload = vocab_payload()
    assert client.post("/api/plugin/import", json=payload).status_code == 200

    html = client.get("/vocabulary").text
    assert "prescience" in html and "of the Guild was feared." in html
    assert 'href="/books/1"' in html, "a synced word links back to its book"
    meta = re.search(r'<div class="meta">.*?</div>', html, re.S).group(0)
    ctx = re.search(r'<p class="ctx"[^>]*>.*?</p>', html, re.S).group(0)
    assert "“The prescience of the Guild was feared.”" in ctx, "the sentence is quoted on its own line"
    assert "of the Guild was feared." in ctx and "of the Guild" not in meta and "Dune" in meta, \
        "the sentence keeps its own line and the meta line keeps the book"

    r = client.post("/vocabulary/learn", data={"word": "prescience", "learned": 1, "next": "/vocabulary"}, follow_redirects=False)
    assert r.status_code == 303
    assert "prescience" not in client.get("/vocabulary").text
    assert "prescience" in client.get("/vocabulary?show=learned").text

    client.post("/api/plugin/import", json=payload)
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT COUNT(*) FROM vocabulary").fetchone()[0] == 1, "re-sync must not duplicate words"
        assert c.execute("SELECT learned FROM vocabulary WHERE word='prescience'").fetchone()[0] == 1, \
            "re-sync must keep the learned flag"

    client.post("/vocabulary/learn", data={"word": "prescience", "learned": 0, "next": "/vocabulary"})
    assert "prescience" in client.get("/vocabulary").text


def test_vocabulary_study_card(client):
    client.post("/api/plugin/import", json=vocab_payload())
    html = client.get("/vocabulary/study").text
    assert 'id="card-front"' in html and re.search(r'<div class="flashcard"[^>]*>', html)
    assert "data-flipped" not in re.search(r'<div class="flashcard"[^>]*>', html).group(0), "the card starts unflipped"
    assert "of the Guild was feared." in html and "Learned</button>" in html
    assert "Word first" in html and "Meaning first" in html
    assert 'id="card-learn"' in html and "<kbd>space</kbd>" in html, "keys flip and reveal the shortcut legend"

    client.post("/vocabulary/learn", data={"word": "prescience", "learned": 1, "next": "/vocabulary/study"})
    assert "Nothing left to learn" in client.get("/vocabulary/study").text


def test_vocabulary_study_shows_one_face_at_a_time(client):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{
        "word": "anathema", "title": "Ulysses", "create_time": 1,
        "prev_context": "It was ", "next_context": " to them.",
    }]))
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE vocabulary SET definition='noun: a thing detested' WHERE word='anathema'")

    def front(side):
        html = client.get(f"/vocabulary/study?side={side}").text
        return re.search(r'<button class="flashcard-front".*?</button>', html, re.S).group(0)

    assert "anathema" in front("word") and "detested" not in front("word")
    assert "detested" in front("definition") and "anathema" not in front("definition")


def test_vocabulary_study_skips_words_without_a_definition(client):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[
        {"word": "lacuna", "create_time": 2},
        {"word": "anathema", "create_time": 1},
    ]))
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE vocabulary SET definition='' WHERE word='lacuna'")
        c.execute("UPDATE vocabulary SET definition='noun: a thing detested' WHERE word='anathema'")
    html = client.get("/vocabulary/study").text
    assert "anathema" in html and "lacuna" not in html, "a word with no entry never reaches the cards"
    assert "1 to learn" in html and "1 of 1" in html, "the count and the queue agree"

    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE vocabulary SET learned=1 WHERE word='anathema'")
    html = client.get("/vocabulary/study").text
    assert "Nothing left to learn" in html and "1 word with no dictionary entry" in html


def test_vocabulary_offers_study_only_for_words_with_a_definition(client):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "lacuna", "create_time": 1}]))
    assert 'href="/vocabulary/study"' in client.get("/vocabulary").text, "an unlooked word is still studiable"
    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE vocabulary SET definition='' WHERE word='lacuna'")
    assert 'href="/vocabulary/study"' not in client.get("/vocabulary").text


def test_vocabulary_looks_missing_definitions_up_on_arrival(client):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[
        {"word": "kanly", "create_time": 2},
        {"word": "anathema", "create_time": 1},
    ]))
    html = client.get("/vocabulary").text
    assert html.count('data-lookup="1"') == 2 and 'data-word="kanly"' in html, \
        "words that never reached the dictionary are looked up as soon as the list opens"

    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE vocabulary SET definition='' WHERE word='anathema'")
    assert client.get("/vocabulary").text.count('data-lookup="1"') == 1, \
        "a word the dictionary does not know is not asked for twice"

    with sqlite3.connect("athenaeum.db") as c:
        c.execute("UPDATE vocabulary SET learned=1 WHERE word='kanly'")
    assert 'data-lookup="1"' not in client.get("/vocabulary?show=all").text, "learned words need no definition"


def test_vocabulary_keeps_the_context_next_to_the_word(client):
    prev = " ".join(f"w{i:02d}" for i in range(40))
    next = " ".join(f"x{i:02d}" for i in range(40))
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{
        "word": "kanly", "create_time": 1, "prev_context": prev + " ", "next_context": " " + next,
    }]))
    ctx = re.search(r'<p class="ctx"[^>]*>.*?</p>', client.get("/vocabulary").text, re.S).group(0)
    assert "w39" in ctx and "w00" not in ctx and "x00" in ctx and "x39" not in ctx, \
        "a paragraph-long context is cut down to the words around the entry"
    assert "<b>" not in ctx, "the word carries no emphasis of its own"

    card = client.get("/vocabulary/study").text
    assert "w00" in card and "x39" in card, "the card still holds the whole sentence"


def test_vocabulary_definition_lookup(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(
        vocab=[{"word": "anathema", "title": "Ulysses", "create_time": 1}],
    ))
    monkeypatch.setattr(main.httpx, "get", http_stub({
        "dictionaryapi.dev": FakeResp(
            [{"meanings": [{"partOfSpeech": "noun", "definitions": [{"definition": "a thing detested"}]}]}]
        ),
    }))
    r = client.post("/vocabulary/define", data={"word": "anathema", "next": "/vocabulary"}, follow_redirects=False)
    assert r.status_code == 303
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT definition FROM vocabulary WHERE word='anathema'").fetchone()[0] == "noun: a thing detested"
    assert "a thing detested" in client.get("/vocabulary").text


def test_vocabulary_definition_missing_is_cached(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "zzz", "create_time": 1}]))
    monkeypatch.setattr(main.httpx, "get", http_stub({}))
    client.post("/vocabulary/define", data={"word": "zzz", "next": "/vocabulary"})
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT definition FROM vocabulary WHERE word='zzz'").fetchone()[0] == ""


def test_meaning_first_looks_the_definition_up(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "kanly", "create_time": 1}]))
    monkeypatch.setattr(main.httpx, "get", http_stub({
        "dictionaryapi.dev": FakeResp(
            [{"meanings": [{"partOfSpeech": "noun", "definitions": [{"definition": "a formal feud"}]}]}]
        ),
    }))
    html = client.get("/vocabulary/study?side=definition").text
    front = re.search(r'<button class="flashcard-front".*?</button>', html, re.S).group(0)
    assert "a formal feud" in front, "meaning-first fetches the missing definition so the card has a front"
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT definition FROM vocabulary WHERE word='kanly'").fetchone()[0] == "noun: a formal feud"


def test_study_card_navigates_without_flipping_or_marking(client):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[
        {"word": "prescience", "create_time": 3},
        {"word": "kanly", "create_time": 2},
        {"word": "anathema", "create_time": 1},
    ]))
    html = client.get("/vocabulary/study").text
    assert 'href="/vocabulary/study?side=word&amp;word=kanly" rel="next"' in html
    assert 'disabled aria-label="Previous card"' in html, "the first card has nothing before it"
    assert "1 of 3" in html

    html = client.get("/vocabulary/study?word=kanly").text
    assert 'href="/vocabulary/study?side=word&amp;word=prescience" rel="prev"' in html
    assert 'href="/vocabulary/study?side=word&amp;word=anathema" rel="next"' in html
    assert "2 of 3" in html

    html = client.get("/vocabulary/study?word=anathema").text
    assert 'disabled aria-label="Next card"' in html, "the last card has nothing after it"


def test_study_card_drops_the_book_and_the_extra_buttons(client):
    client.post("/api/plugin/import", json=vocab_payload())
    html = client.get("/vocabulary/study").text
    assert "Dune" not in html and "/books/1" not in html, "study hides where the word came from"
    assert "Not yet" not in html and "Flip back" not in html
    assert "Look up definition" not in html, "the definition loads on flip, no reload"


def test_study_card_looks_the_definition_up_before_the_flip(client):
    client.post("/api/plugin/import", json=vocab_payload())
    html = client.get("/vocabulary/study").text
    assert re.search(r"addEventListener\('click', lookup\);\s*lookup\(\);", html), \
        "the card fetches on arrival instead of waiting for the flip"


def test_definition_lookup_answers_json_for_the_card(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "anathema", "create_time": 1}]))
    monkeypatch.setattr(main.httpx, "get", http_stub({
        "dictionaryapi.dev": FakeResp(
            [{"meanings": [{"partOfSpeech": "noun", "definitions": [{"definition": "a thing detested"}]}]}]
        ),
    }))
    r = client.post("/vocabulary/define", data={"word": "anathema"}, headers={"Accept": "application/json"})
    assert r.status_code == 200 and r.json() == {"definition": "noun: a thing detested"}


def test_vocabulary_defines_spanish_words_from_wikcionario(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "atisbar", "create_time": 1}]))
    extract = (
        "\n== Español ==\n\n=== Etimología ===\nDe avistar.\n\n"
        "==== Verbo transitivo ====\n\n1\nMirar, observar con cuidado.\nSinónimos: espiar.\n2\nVislumbrar.\n\n"
        "==== Traducciones ====\n"
    )
    monkeypatch.setattr(main.httpx, "get", http_stub({
        "es.wiktionary.org": FakeResp({"query": {"pages": {"1": {"extract": extract}}}}),
        "rae-api.com": FakeResp({"data": {"meanings": [{"senses": [{"description": "la segunda fuente"}]}]}}),
    }))
    html = client.get("/vocabulary/study?side=definition").text
    front = re.search(r'<button class="flashcard-front".*?</button>', html, re.S).group(0)
    assert "Mirar, observar con cuidado." in front and "Vislumbrar." in front
    assert "la segunda fuente" not in front, "the first source that answers wins"
    with sqlite3.connect("athenaeum.db") as c:
        assert c.execute("SELECT definition FROM vocabulary WHERE word='atisbar'").fetchone()[0] == (
            "verbo transitivo: Mirar, observar con cuidado.\nverbo transitivo: Vislumbrar."
        )


def test_vocabulary_falls_back_to_rae_when_wikcionario_has_no_page(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "lacónica", "create_time": 1}]))
    monkeypatch.setattr(main.httpx, "get", http_stub({
        "es.wiktionary.org": FakeResp({"query": {"pages": {"-1": {"missing": ""}}}}),
        "rae-api.com": FakeResp({"data": {"meanings": [{"senses": [
            {"description": "Breve, conciso, compendioso", "category_labels": ["adjetivo"]},
        ]}]}}),
    }))
    html = client.get("/vocabulary/study?side=definition").text
    assert "adjetivo: Breve, conciso, compendioso" in html


def test_vocabulary_still_answers_english_words(client, monkeypatch):
    client.post("/api/plugin/import", json=vocab_payload(vocab=[{"word": "prescience", "create_time": 1}]))
    monkeypatch.setattr(main.httpx, "get", http_stub({
        "es.wiktionary.org": FakeResp({"query": {"pages": {"-1": {"missing": ""}}}}),
        "rae-api.com": "404",
        "dictionaryapi.dev": FakeResp(
            [{"meanings": [{"partOfSpeech": "noun", "definitions": [{"definition": "knowledge of what comes"}]}]}]
        ),
    }))
    html = client.get("/vocabulary/study?side=definition").text
    assert "noun: knowledge of what comes" in html


def test_migrate_retries_words_cached_as_missing(workdir):
    con = sqlite3.connect("athenaeum.db")
    con.execute("CREATE TABLE books (id INTEGER PRIMARY KEY, title TEXT NOT NULL, md5 TEXT)")
    con.execute(
        "CREATE TABLE vocabulary (word TEXT PRIMARY KEY, book_id INTEGER, book_title TEXT, create_time INTEGER,"
        " prev_context TEXT, next_context TEXT, learned INTEGER NOT NULL DEFAULT 0, definition TEXT)"
    )
    con.execute("INSERT INTO vocabulary (word, definition) VALUES ('lacuna', ''), ('kanly', 'noun: a feud')")
    migrate(con)
    assert dict(con.execute("SELECT word, definition FROM vocabulary")) == {"lacuna": None, "kanly": "noun: a feud"}

    con.execute("UPDATE vocabulary SET definition='' WHERE word='lacuna'")
    migrate(con)
    assert con.execute("SELECT definition FROM vocabulary WHERE word='lacuna'").fetchone()[0] == "", \
        "a miss found after the migration stays cached"


def test_vocabulary_can_send_a_learned_word_back(client):
    client.post("/api/plugin/import", json=vocab_payload())
    client.post("/vocabulary/learn", data={"word": "prescience", "learned": 1, "next": "/vocabulary"})
    html = client.get("/vocabulary?show=learned").text
    assert 'name="learned" value="0"' in html and 'href="#i-reply"' in html
    assert 'value="/vocabulary?show=learned"' in html, "the button keeps the current view"

    client.post("/vocabulary/learn", data={"word": "prescience", "learned": 0, "next": "/vocabulary?show=learned"})
    pending = client.get("/vocabulary").text
    assert "prescience" in pending and 'href="#i-reply"' not in pending, "the word is back to learn"


def test_migrate_rebuilds_the_old_vocabulary_table(workdir):
    con = sqlite3.connect("athenaeum.db")
    con.executescript(
        """
        CREATE TABLE vocabulary (
          word TEXT PRIMARY KEY, book_title TEXT, added_at INTEGER NOT NULL,
          reviewed_at INTEGER, reviews INTEGER NOT NULL DEFAULT 0,
          context_before TEXT, context_after TEXT, quote TEXT);
        INSERT INTO vocabulary (word, book_title, added_at, context_before, context_after)
          VALUES ('kanly', 'Dune', 1700000000, 'The ', ' was feared.');
        """
    )
    migrate(con)
    rows = con.execute("SELECT word, book_title, create_time, prev_context, next_context, learned FROM vocabulary").fetchall()
    assert rows == [("kanly", "Dune", 1700000000, "The ", " was feared.", 0)]
