"""Freeze the Python app's responses as golden fixtures for the Rust port.

Usage:
    .venv/bin/python parity/capture.py                 # synthetic seed, committed fixtures
    .venv/bin/python parity/capture.py --db prod.db --out parity/fixtures-prod

TZ is pinned to UTC, the clock is frozen, and every outbound HTTP call is
stubbed, so captures are byte-stable. Each case runs against its own fresh copy
of the seed database; the fixture records the responses plus per-table digests
of the database afterwards, so writes are part of the spec too.
"""

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import sqlite3
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

os.environ["TZ"] = "UTC"
time.tzset()
sys.path.insert(0, str(ROOT))

from parity.seed import (
    COVER_JPEG,
    FROZEN_TS,
    PASSWORD,
    PLUGIN_MD5,
    PLUGIN_PAYLOAD,
    PLUGIN_TOKEN,
    copy_db,
    jpeg,
    koreader_bytes,
    pin_mtimes,
    synthetic_seed,
)

import datetime as dt

import httpx
from fastapi.testclient import TestClient

import app.db as dbmod
from app import books, config, covers
from app.db import SCHEMA
from app.main import app
from app.reading import rebuild_aggregates

COVERS_SEED = None

FROZEN_DAY = time.strftime("%Y-%m-%d", time.gmtime(FROZEN_TS))


class FrozenDate(dt.date):
    @classmethod
    def today(cls):
        return cls(2026, 1, 1)

    @classmethod
    def fromisoformat(cls, value):
        return cls(*dt.date.fromisoformat(value).timetuple()[:3])


books.date = FrozenDate
time.time = lambda: FROZEN_TS
config.STATIC_V = 1700000000

TOKEN_RE = re.compile(r"\d+\|[0-9a-f]{32}\|[0-9a-f]{64}")


class Resp:
    def __init__(self, payload=None, content=b"", status_code=200):
        self.status_code = status_code
        self.content = content
        self._payload = payload if payload is not None else {}

    def json(self):
        return self._payload


STUB_ROUTES = [
    ("openlibrary.org/api/books", Resp({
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
    })),
    ("openlibrary.org/search.json", Resp({"docs": [
        {"title": "The Left Hand of Darkness", "author_name": ["Ursula K. Le Guin"],
         "first_publish_year": 1969, "number_of_pages_median": 304,
         "isbn": ["0441478123", "9780441478125"], "cover_i": 240727},
        {"title": "A Wizard of Earthsea", "author_name": ["Ursula K. Le Guin"],
         "first_publish_year": 1968, "isbn": [], "cover_i": None},
        {"title": "No Author No Cover", "isbn": ["not-an-isbn"]},
    ]})),
    ("googleapis.com/books", Resp({"items": [
        {"volumeInfo": {"title": "The Left Hand of Darkness", "authors": ["Ursula K. Le Guin"],
                        "pageCount": 304, "publisher": "Ace",
                        "publishedDate": "1969-03-01",
                        "industryIdentifiers": [{"type": "ISBN_13", "identifier": "9780441478125"}],
                        "imageLinks": {"thumbnail": "http://books.google.com/cover.jpg"}}},
        {"volumeInfo": {"title": "Untitled Item"}},
    ]})),
    ("covers.openlibrary.org", Resp(content=COVER_JPEG)),
    ("books.google.com", Resp(content=COVER_JPEG)),
    ("es.wiktionary.org", Resp({"query": {"pages": {"1": {"extract": (
        "== {{lengua|es}} ==\n=== Etimología ===\nDel latín.\n"
        "=== Sustantivo masculino ===\n;1: Utensilio para escribir.\n"
        ";2: Corto.\n"
    )}}}})),
    ("rae-api.com", Resp({"data": {"meanings": [
        {"senses": [{"description": "Utensilio con que se escribe.",
                     "category_labels": ["general"]}]},
    ]}})),
    ("dictionaryapi.dev", Resp([{"meanings": [
        {"partOfSpeech": "noun", "definitions": [{"definition": "An instrument for writing."}]},
    ]}])),
]


def stub_get(url, **kwargs):
    for fragment, response in STUB_ROUTES:
        if fragment in str(url):
            return response
    return Resp(status_code=404)


httpx.get = stub_get


def use_db(path: Path):
    config.DB_PATH = str(path)
    dbmod.DB_PATH = str(path)
    config.COVERS_DIR = str(path.parent / "covers")
    covers.COVERS_DIR = config.COVERS_DIR
    books.COVERS_DIR = config.COVERS_DIR
    assert dbmod.DB_PATH == str(path) and books.COVERS_DIR == config.COVERS_DIR, "db patch did not take"


def dump_db(path: Path) -> dict:
    con = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    con.row_factory = sqlite3.Row
    out = {}
    names = [r[0] for r in con.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
    for name in names:
        out[name] = [dict(r) for r in con.execute(f"SELECT * FROM {name} ORDER BY rowid")]
    out["__user_version__"] = con.execute("PRAGMA user_version").fetchone()[0]
    con.close()
    return out


def table_digest(rows) -> str:
    return hashlib.sha256(
        json.dumps(rows, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


def digests(dump: dict) -> dict:
    return {
        name: {"rows": len(rows), "sha256": table_digest(rows)}
        for name, rows in sorted(dump.items())
        if name != "__user_version__"
    }


def normalize_cookie(value: str) -> str:
    parts = []
    for part in value.split(";"):
        part = part.strip()
        if "=" in part:
            name, _, raw = part.partition("=")
            raw = TOKEN_RE.sub("<token>", raw)
            if name == "expires":
                raw = "<date>"
            parts.append(f"{name}={raw}")
        else:
            parts.append(part)
    return "; ".join(parts)


def capture_response(response) -> dict:
    content_type = response.headers.get("content-type", "")
    out = {
        "status": response.status_code,
        "content_type": content_type,
        "location": response.headers.get("location"),
        "cache_control": response.headers.get("cache-control"),
        "content_disposition": response.headers.get("content-disposition"),
    }
    cookie = response.headers.get("set-cookie")
    if cookie:
        out["set_cookie"] = normalize_cookie(cookie)
    if content_type.startswith(("text/", "application/json")):
        out["body"] = response.content.decode("utf-8", "replace")
    else:
        out["body_sha256"] = hashlib.sha256(response.content).hexdigest()
        out["body_size"] = len(response.content)
    return out


def sample(seed_db: Path) -> dict:
    con = sqlite3.connect(f"file:{seed_db}?mode=ro", uri=True)

    def scalars(sql, params=()):
        return [r[0] for r in con.execute(sql, params).fetchall()]

    ids = scalars("SELECT id FROM books ORDER BY id")
    annotated = scalars("SELECT DISTINCT book_id FROM annotations ORDER BY 1")
    missing_pages = scalars(
        "SELECT id FROM books WHERE pages_read > 0 AND print_pages IS NULL AND isbn_pages IS NULL ORDER BY id")
    abandoned = scalars("SELECT id FROM books WHERE status = 'abandoned' ORDER BY id")
    finished = scalars("SELECT id FROM books WHERE status = 'finished' ORDER BY id")
    reading = scalars("SELECT id FROM books WHERE status = 'reading' ORDER BY id")
    picked = []
    for group in (annotated, missing_pages, abandoned, finished, reading, ids):
        if group and group[0] not in picked:
            picked.append(group[0])
    out = {
        "book_ids": picked[:6],
        "first_book": ids[0] if ids else None,
        "annotated_book": annotated[0] if annotated else None,
        "label_id": scalars("SELECT id FROM labels ORDER BY name LIMIT 1"),
        "label_name": scalars("SELECT name FROM labels ORDER BY name LIMIT 1"),
        "word": scalars("SELECT word FROM vocabulary ORDER BY word LIMIT 1"),
        "unlearned": scalars("SELECT word FROM vocabulary WHERE learned=0 ORDER BY word LIMIT 1"),
        "learned": scalars("SELECT word FROM vocabulary WHERE learned=1 ORDER BY word LIMIT 1"),
        "tbr_id": scalars("SELECT id FROM tbr ORDER BY id LIMIT 1"),
        "day": scalars("SELECT day FROM days ORDER BY day LIMIT 1"),
        "year": scalars("SELECT DISTINCT substr(day,1,4) FROM days ORDER BY 1 DESC LIMIT 1"),
        "title": scalars("SELECT title FROM books WHERE title IS NOT NULL ORDER BY id LIMIT 1"),
        "isbn": scalars("SELECT isbn FROM books WHERE isbn IS NOT NULL ORDER BY id LIMIT 1"),
        "annotation": con.execute(
            "SELECT book_id, datetime, page_ref FROM annotations ORDER BY 1, 2, 3 LIMIT 1").fetchone(),
        "sessions_books": scalars(
            "SELECT book_id FROM sessions GROUP BY 1 HAVING COUNT(*) > 0 ORDER BY 1 LIMIT 3"),
    }
    con.close()
    covers_dir = seed_db.parent / "covers"
    out["covers"] = sorted(int(p.stem) for p in covers_dir.glob("*.jpg")) if covers_dir.is_dir() else []
    out["books"] = ids
    return out


def build_cases(seed_db: Path) -> list:
    s = sample(seed_db)
    first = lambda key: s[key][0] if s.get(key) else None
    cases = []

    def add(name, method, path, body=None, auth=True, files=None, json_body=None,
            headers=None, repeat=1):
        cases.append({"name": name, "method": method, "path": path, "data": body,
                      "files": files, "json": json_body, "headers": headers,
                      "auth": auth, "repeat": repeat})

    for sort, direction in (("title", "asc"), ("author", "desc"), ("rating", "desc"),
                            ("time", "asc"), ("pages", "desc"), ("added", "asc")):
        add(f"index-sort-{sort}-{direction}", "GET", f"/?sort={sort}&dir={direction}")
    add("index-default", "GET", "/")
    add("index-progress-finished", "GET", "/?progress=finished")
    add("index-progress-abandoned", "GET", "/?progress=abandoned")
    add("index-rating-none", "GET", "/?rating=none")
    if s.get("title"):
        add("index-search", "GET", f"/?q={s['title'][0].split()[0].lower()}")
    if s.get("label_name"):
        add("index-label", "GET", f"/?label={s['label_name'][0]}")
    add("index-invalid-params", "GET", "/?sort=nope&dir=nope&progress=nope&rating=9")
    add("stats", "GET", "/stats")
    if s.get("year"):
        add("stats-year", "GET", f"/stats?year={s['year'][0]}")
    add("stats-year-invalid", "GET", "/stats?year=1999")
    add("calendar", "GET", "/calendar")
    if s.get("day"):
        add("calendar-earliest-month", "GET", f"/calendar?month={s['day'][0][:7]}")
        add("calendar-day", "GET", f"/calendar?month={s['day'][0][:7]}&day={s['day'][0]}")
        add("calendar-day-partial", "GET",
            f"/calendar?month={s['day'][0][:7]}&day={s['day'][0]}&partial=1")
    add("calendar-bad-month", "GET", "/calendar?month=nope")
    for bid in s["book_ids"]:
        add(f"book-{bid}", "GET", f"/books/{bid}")
        add(f"book-edit-{bid}", "GET", f"/books/{bid}/edit")
    if s.get("annotated_book"):
        bid = s["annotated_book"]
        add(f"book-annotations-md-{bid}", "GET", f"/books/{bid}/annotations.md")
        add(f"book-annotations-edit-{bid}", "GET", f"/books/{bid}/annotations/edit")
        if s.get("annotation"):
            _, when, ref = s["annotation"]
            add(f"book-annotations-edit-row-{bid}", "GET",
                f"/books/{bid}/annotations/edit?datetime={when}&page_ref={ref}")
    if s["covers"]:
        add("cover-existing", "GET", f"/covers/{s['covers'][0]}.jpg")
        add("cover-existing-versioned", "GET", f"/covers/{s['covers'][0]}.jpg?v=7")
    without = next((b for b in s["books"] if b not in s["covers"]), s["books"][0] if s["books"] else 1)
    add("cover-missing", "GET", f"/covers/{without}.jpg")
    add("api-books-json", "GET", "/api/books.json")
    add("api-search-empty", "GET", "/api/search?q=")
    if s.get("isbn"):
        add("api-search-isbn", "GET", f"/api/search?q={s['isbn'][0]}")
        add("api-search-isbn-text", "GET", f"/api/search?q={s['isbn'][0]}&text=1")
    if s.get("title"):
        add("api-search-title", "GET", f"/api/search?q={s['title'][0].split()[0]}")
    add("api-search-gb", "GET", "/api/search?q=darkness&source=gb")
    add("api-search-lang", "GET", "/api/search?q=darkness&lang=es")
    add("api-search-miss", "GET", "/api/search?q=zzzznothing")
    add("tbr", "GET", "/tbr")
    add("vocabulary", "GET", "/vocabulary")
    add("vocabulary-all", "GET", "/vocabulary?show=all")
    add("vocabulary-learned", "GET", "/vocabulary?show=learned")
    add("vocabulary-study", "GET", "/vocabulary/study")
    if s.get("word"):
        add("vocabulary-search", "GET", f"/vocabulary?q={s['word'][0][:3]}")
        add("vocabulary-study-word", "GET",
            f"/vocabulary/study?word={s['word'][0]}&side=definition")
    add("login-form", "GET", "/login", auth=False)
    add("login-form-error", "GET", "/login?error=Wrong+password", auth=False)
    add("static-css", "GET", "/static/app.css", auth=False)
    add("static-manifest", "GET", "/static/manifest.webmanifest", auth=False)
    add("unauth-index", "GET", "/", auth=False)
    add("unauth-api-books", "GET", "/api/books.json", auth=False)
    add("login-wrong", "POST", "/login", auth=False, body={"password": "bad"})
    add("login-ok", "POST", "/login", auth=False, body={"password": PASSWORD})
    add("logout", "POST", "/logout", body={})
    add("plugin-no-token", "POST", "/api/plugin/import", auth=False, json_body=PLUGIN_PAYLOAD)
    add("plugin-bad-token", "POST", "/api/plugin/import", auth=False,
        json_body=PLUGIN_PAYLOAD, headers={"X-API-Key": "nope"})
    add("plugin-import", "POST", "/api/plugin/import", auth=False,
        json_body=PLUGIN_PAYLOAD, headers={"X-API-Key": PLUGIN_TOKEN})
    add("plugin-import-resync", "POST", "/api/plugin/import", auth=False,
        json_body=PLUGIN_PAYLOAD, headers={"X-API-Key": PLUGIN_TOKEN}, repeat=2)
    add("plugin-import-old-version", "POST", "/api/plugin/import", auth=False,
        json_body=dict(PLUGIN_PAYLOAD, version="0.3.3"), headers={"X-API-Key": PLUGIN_TOKEN})
    add("plugin-import-bad-version", "POST", "/api/plugin/import", auth=False,
        json_body=dict(PLUGIN_PAYLOAD, version="bad"), headers={"X-API-Key": PLUGIN_TOKEN})
    add("import-file", "POST", "/import",
        files={"file": ("statistics.sqlite3", koreader_bytes(), "application/octet-stream")})
    add("import-garbage", "POST", "/import",
        files={"file": ("statistics.sqlite3", b"not a database", "application/octet-stream")})
    add("book-add", "POST", "/books", body={"title": "New Book", "author": "Someone"})
    add("book-add-isbn", "POST", "/books",
        body={"title": "", "author": "", "isbn": "9780441478125"})
    add("book-add-no-title", "POST", "/books", body={"author": "Nobody"})
    add("db-download", "GET", "/db/download")
    if s.get("first_book"):
        bid = s["first_book"]
        add(f"book-rate-{bid}", "POST", f"/books/{bid}/rate",
            body={"rating": "4.3", "review": "Solid."})
        add(f"book-rate-invalid-{bid}", "POST", f"/books/{bid}/rate", body={"rating": "nope"})
        add(f"book-edit-post-{bid}", "POST", f"/books/{bid}/edit",
            body={"title": "Renamed Book", "author": "Author", "pages_read": "10",
                  "total_pages": "300", "print_pages": "0"})
        add(f"book-status-{bid}", "POST", f"/books/{bid}/status", body={"status": "abandoned"})
        add(f"book-status-invalid-{bid}", "POST", f"/books/{bid}/status", body={"status": "nope"})
        add(f"book-labels-{bid}", "POST", f"/books/{bid}/labels",
            body={"labels": "sci-fi, Essays ,sci-fi,"})
        add(f"book-cover-upload-{bid}", "POST", f"/books/{bid}/cover",
            files={"cover": ("cover.jpg", COVER_JPEG, "image/jpeg")})
        add(f"book-cover-upload-invalid-{bid}", "POST", f"/books/{bid}/cover",
            files={"cover": ("cover.txt", b"nope", "image/jpeg")})
        add(f"book-cover-remove-{bid}", "POST", f"/books/{bid}/cover/remove")
        add(f"book-delete-{bid}", "POST", f"/books/{bid}/delete")
    for bid in s["sessions_books"]:
        add(f"book-clear-stats-{bid}", "POST", f"/books/{bid}/clear-stats")
        add(f"book-count-koreader-{bid}", "POST", f"/books/{bid}/count-koreader")
    if s.get("label_id"):
        lid = s["label_id"][0]
        add("label-rename", "POST", f"/labels/{lid}/rename", body={"name": "renamed", "next": "/"})
        add("label-delete", "POST", f"/labels/{lid}/delete", body={"next": "/"})
    if len(s["book_ids"]) >= 2:
        ids = ",".join(str(b) for b in s["book_ids"][:2])
        add("bulk-status", "POST", "/books/bulk",
            body={"ids": ids, "action": "finished", "next": "/"})
        add("bulk-label", "POST", "/books/bulk",
            body={"ids": ids, "action": "label", "label": "bulk"})
        add("bulk-delete", "POST", "/books/bulk",
            body={"ids": ids, "action": "delete", "next": "/?x=1"})
    if s.get("first_book"):
        add("bulk-bad-next", "POST", "/books/bulk",
            body={"ids": str(s["first_book"]), "action": "delete",
                  "next": "https://evil.example"})
    add("tbr-add", "POST", "/tbr", body={"title": "Queued Book", "author": "Someone"})
    add("tbr-add-empty", "POST", "/tbr", body={"title": "   "})
    if s.get("tbr_id"):
        add("tbr-delete", "POST", f"/tbr/{s['tbr_id'][0]}/delete")
    if s.get("unlearned"):
        add("vocabulary-learn", "POST", "/vocabulary/learn",
            body={"word": s["unlearned"][0], "learned": "1", "next": "/vocabulary"})
    if s.get("learned"):
        add("vocabulary-unlearn", "POST", "/vocabulary/learn",
            body={"word": s["learned"][0], "learned": "0", "next": "/vocabulary/study"})
    if s.get("word"):
        add("vocabulary-define", "POST", "/vocabulary/define",
            body={"word": s["word"][0], "next": "/vocabulary"})
    if s.get("annotation"):
        bid, when, ref = s["annotation"]
        add("annotation-save", "POST", f"/books/{bid}/annotations/edit",
            body={"text": "Edited text.", "note": "Edited note.", "pageno": "12",
                  "chapter": "Ch", "datetime": when, "page_ref": ref})
        add("annotation-save-unknown", "POST", f"/books/{bid}/annotations/edit",
            body={"text": "x", "datetime": "1999-01-01T00:00:00", "page_ref": "1"})
        add("annotation-delete", "POST", f"/books/{bid}/annotations/delete",
            body={"datetime": when, "page_ref": ref})
    return cases


def downloaded_dump(data: bytes) -> dict:
    con = sqlite3.connect(":memory:")
    con.row_factory = sqlite3.Row
    con.deserialize(data)
    con.close()
    out = {}
    check = sqlite3.connect(":memory:")
    check.deserialize(data)
    check.row_factory = sqlite3.Row
    names = [r[0] for r in check.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
    for name in names:
        rows = check.execute(f"SELECT * FROM {name} ORDER BY rowid").fetchall()
        digest = hashlib.sha256(json.dumps(
            [dict(r) for r in rows], sort_keys=True, ensure_ascii=False).encode()).hexdigest()
        out[name] = {"rows": len(rows), "sha256": digest}
    check.close()
    return out


def run(cases, seed_db: Path, out_dir: Path, pristine: dict):
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = ROOT / "parity" / ".work"
    shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True)
    seed_covers = seed_db.parent / "covers"
    manifest = []

    for index, case in enumerate(cases):
        slug = f"{index:03d}-{case['name']}"
        work = work_root / slug
        work.mkdir()
        copy_db(seed_db, work / "athenaeum.db")
        if seed_covers.is_dir():
            shutil.copytree(seed_covers, work / "covers")
        use_db(work / "athenaeum.db")

        responses = []
        raw = []
        with TestClient(app) as client:
            if case["auth"]:
                client.post("/login", data={"password": PASSWORD}, follow_redirects=False)
            for _ in range(case["repeat"]):
                response = client.request(
                    case["method"], case["path"], data=case["data"],
                    files=case["files"], json=case["json"], headers=case["headers"],
                    follow_redirects=False,
                )
                responses.append(capture_response(response))
                raw.append(response.content)

        after = dump_db(work / "athenaeum.db")
        fixture = {
            "case": case["name"],
            "request": {
                "method": case["method"],
                "path": case["path"],
                "data": case["data"],
                "json": case["json"],
                "files": {
                    name: {
                        "filename": spec[0],
                        "content_type": spec[2],
                        "b64": base64.b64encode(spec[1]).decode(),
                    }
                    for name, spec in (case["files"] or {}).items()
                },
                "headers": case["headers"],
                "auth": case["auth"],
                "repeat": case["repeat"],
            },
            "responses": responses,
            "db": digests(after),
            "db_user_version": after["__user_version__"],
            "db_diff": {
                name: rows for name, rows in after.items()
                if name != "__user_version__" and pristine.get(name) != rows and len(rows) <= 500
            },
        }
        if case["name"] == "db-download" and raw:
            fixture["downloaded_db"] = downloaded_dump(raw[0])
        (out_dir / f"{slug}.json").write_text(
            json.dumps(fixture, ensure_ascii=False, indent=1) + "\n")
        manifest.append(slug)

    version = re.search(r'^version = "(.*)"', (ROOT / "pyproject.toml").read_text(), re.M)
    meta = {
        "seed": "synthetic" if seed_db.name == "synthetic.db" else seed_db.name,
        "frozen_ts": FROZEN_TS,
        "frozen_day": FROZEN_DAY,
        "tz": "UTC",
        "static_v": config.STATIC_V,
        "password": PASSWORD,
        "plugin_token": PLUGIN_TOKEN,
        "app_version": version.group(1) if version else None,
        "cases": manifest,
    }
    (out_dir / "manifest.json").write_text(json.dumps(meta, indent=1) + "\n")
    return len(manifest)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--db", default=None,
                        help="seed database to capture against (default: synthetic)")
    parser.add_argument("--out", default=str(ROOT / "parity" / "fixtures"))
    args = parser.parse_args()

    tmp = Path(tempfile.mkdtemp(prefix="athenaeum-capture-"))
    if args.db:
        seed_db = tmp / "seed.db"
        copy_db(Path(args.db), seed_db)
        source_covers = Path(args.db).parent / "covers"
        if source_covers.is_dir():
            shutil.copytree(source_covers, seed_db.parent / "covers")
    else:
        seed_db = tmp / "synthetic.db"
        synthetic_seed(seed_db)

    if (seed_db.parent / "covers").is_dir():
        pin_mtimes(seed_db.parent / "covers")

    pristine = dump_db(seed_db)
    out_dir = Path(args.out)
    shutil.rmtree(out_dir, ignore_errors=True)
    count = run(build_cases(seed_db), seed_db, out_dir, pristine)
    shutil.rmtree(tmp, ignore_errors=True)
    shutil.rmtree(ROOT / "parity" / ".work", ignore_errors=True)
    print(f"\n{count} fixtures -> {out_dir}")


if __name__ == "__main__":
    main()
