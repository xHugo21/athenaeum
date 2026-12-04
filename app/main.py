import calendar
import hashlib
import hmac
import mimetypes
import os
import re
import secrets
import sqlite3
import tempfile
import time
from contextlib import asynccontextmanager, contextmanager
from datetime import date, timedelta
from urllib.parse import quote

import httpx
from PIL import Image
from fastapi import BackgroundTasks, FastAPI, Form, Request, UploadFile
from fastapi.middleware.gzip import GZipMiddleware
from fastapi.responses import FileResponse, JSONResponse, RedirectResponse, Response
from fastapi.staticfiles import StaticFiles
from fastapi.templating import Jinja2Templates

from .koreader import norm, parse_koreader

mimetypes.add_type("application/manifest+json", ".webmanifest")

DB_PATH = os.environ.get("ATHENAEUM_DB", "athenaeum.db")
COVERS_DIR = os.path.join(os.path.dirname(DB_PATH), "covers")
SKIM_PAGES = 20
os.makedirs(COVERS_DIR, exist_ok=True)


def cover_path(book_id: int) -> str:
    return os.path.join(COVERS_DIR, f"{book_id}.jpg")


def drop_cover(book_id: int):
    path = cover_path(book_id)
    if os.path.exists(path):
        os.remove(path)


PASSWORD = os.environ.get("ATHENAEUM_PASSWORD")
PLUGIN_TOKEN = os.environ.get("ATHENAEUM_PLUGIN_TOKEN")
SESSION_COOKIE = "athenaeum_session"
DATE_FMT = "%-d %b %Y"
STATIC_DIR = os.path.join(os.path.dirname(__file__), "static")
STATIC_V = int(max(
    os.path.getmtime(os.path.join(STATIC_DIR, f))
    for f in os.listdir(STATIC_DIR) if f.endswith((".css", ".js"))
))
templates = Jinja2Templates(
    directory=os.path.join(os.path.dirname(__file__), "templates"),
    context_processors=[
        lambda request: {
            "session": bool(PASSWORD and request.cookies.get(SESSION_COOKIE)),
            "static_v": STATIC_V,
        }
    ],
)


def ts_date(ts: int) -> str:
    return time.strftime(DATE_FMT, time.localtime(ts))


templates.env.filters["ts_date"] = ts_date
templates.env.filters["day_fmt"] = lambda d: date.fromisoformat(d).strftime(DATE_FMT)
templates.env.filters["comma"] = lambda n: f"{int(n):,}"
def read_hm(s: int) -> str:
    h, m = s // 3600, s % 3600 // 60
    if h and m:
        return f"{h}h {m:02d}min"
    if h:
        return f"{h}h"
    return f"{m}min"
templates.env.filters["read_hm"] = lambda s: read_hm(int(s))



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


@asynccontextmanager
async def lifespan(app):
    with db() as con:
        con.executescript(SCHEMA)
        migrate(con)
        for (book_id,) in con.execute("SELECT id FROM books WHERE spine_bg IS NULL").fetchall():
            path = cover_path(book_id)
            if os.path.exists(path):
                bg, fg = spine_colors(path)
                if bg:
                    con.execute("UPDATE books SET spine_bg=?, spine_fg=? WHERE id=?", (bg, fg, book_id))
        if con.execute("SELECT 1 FROM sessions LIMIT 1").fetchone():
            rebuild_aggregates(con)
    yield

app = FastAPI(title="athenaeum", lifespan=lifespan)
app.add_middleware(GZipMiddleware, minimum_size=500)
app.mount("/static", StaticFiles(directory=STATIC_DIR), name="static")


@app.middleware("http")
async def static_cache(request: Request, call_next):
    response = await call_next(request)
    if request.url.path.startswith("/static/"):
        response.headers["Cache-Control"] = "public, max-age=31536000, immutable"
    return response


def make_token(nonce: str, expires: int) -> str:
    sig = hmac.new(PASSWORD.encode(), f"{expires}|{nonce}".encode(), hashlib.sha256).hexdigest()
    return f"{expires}|{nonce}|{sig}"


def check_token(token: str) -> bool:
    try:
        expires, nonce, sig = token.split("|")
        if time.time() > int(expires):
            return False
    except ValueError:
        return False
    return hmac.compare_digest(make_token(nonce, int(expires)), token)


@app.middleware("http")
async def auth(request: Request, call_next):
    path = request.url.path
    if path.startswith("/api/plugin/"):
        sent = request.headers.get("X-API-Key", "")
        if PLUGIN_TOKEN and not hmac.compare_digest(sent.encode(), PLUGIN_TOKEN.encode()):
            return JSONResponse({"error": "Invalid plugin token"}, status_code=401)
    elif PASSWORD and path != "/login" and not path.startswith("/static/"):
        token = request.cookies.get(SESSION_COOKIE, "")
        if not check_token(token):
            return RedirectResponse("/login", 303)
    return await call_next(request)


@app.get("/login")
def login_form(request: Request):
    return templates.TemplateResponse(request, "login.html", {"error": request.query_params.get("error")})


@app.post("/login")
def login(request: Request, password: str = Form("")):
    if not secrets.compare_digest(password, PASSWORD or ""):
        return RedirectResponse("/login?error=Wrong+password", 303)
    expires = int(time.time()) + 30 * 86400
    token = make_token(secrets.token_hex(16), expires)
    res = RedirectResponse("/", 303)
    res.set_cookie(SESSION_COOKIE, token, max_age=30 * 86400, httponly=True, samesite="lax")
    return res


@app.post("/logout")
def logout():
    res = RedirectResponse("/login", 303)
    res.delete_cookie(SESSION_COOKIE)
    return res


def clean_isbn(isbn: str) -> str:
    return re.sub(r"[^0-9Xx]", "", isbn)


BOOK_SOURCES = ("Open Library", "Google Books")


def clean_source(value: str, fallback: str | None = None) -> str | None:
    return value if value in BOOK_SOURCES else fallback


def snap_rating(rating: float) -> float:
    return round(rating * 2) / 2


def read_pages(con, book_id, page_count):
    # ponytail: gaps up to SKIM_PAGES are turns under KOReader's min_sec that got no stats row; bigger ones are jumps.
    pages, prev = set(), 0
    for page, session_pages in con.execute(
        "SELECT page, total_pages FROM sessions WHERE book_id=? ORDER BY start_time, rowid", (book_id,)
    ):
        if session_pages and session_pages != page_count:
            page = (page - 1) * page_count // session_pages + 1
        page = min(page, page_count)
        if page <= 0:
            continue
        if 0 < page - prev <= SKIM_PAGES:
            pages.update(range(prev + 1, page))
        pages.add(page)
        prev = page
    return min(len(pages), prev) if pages else 0


def read_pct(pages_read, page_count):
    return int((pages_read or 0) * 100 / page_count + 0.5) if page_count else None


def pages_read_equiv(pages_read, total_pages, print_pages):
    if not total_pages or not print_pages:
        return 0
    frac = min(1.0, max(0.0, (pages_read or 0) / total_pages))
    return round(frac * print_pages)


def book_index(con):
    by_md5, by_key = {}, {}
    for r in con.execute("SELECT id, title, author, md5, koreader_ignored FROM books"):
        entry = dict(r)
        if entry["md5"]:
            by_md5[entry["md5"]] = entry
        by_key.setdefault((norm(entry["title"]), norm(entry["author"] or "")), entry)
    return by_md5, by_key


def find_book(index, title: str, author: str | None, md5: str | None = None):
    by_md5, by_key = index
    if md5 and md5 in by_md5:
        return by_md5[md5]
    return by_key.get((norm(title), norm(author or "")))


def remember_book(index, book_id: int, title: str, author: str | None, md5: str | None):
    by_md5, by_key = index
    for key, entry in list(by_key.items()):
        if entry["id"] == book_id:
            del by_key[key]
    entry = {"id": book_id, "title": title, "author": author, "md5": md5}
    by_key[(norm(title), norm(author or ""))] = entry
    if md5:
        by_md5[md5] = entry


@app.get("/")
def index(request: Request):
    sort = request.query_params.get("sort", "recent")
    d = request.query_params.get("dir", "desc")
    if d not in ("asc", "desc"):
        d = "desc"
    label = request.query_params.get("label", "")
    search = request.query_params.get("q", "").strip()[:200].lower()
    progress = request.query_params.get("progress", "all")
    if progress not in ("all", "reading", "finished", "abandoned"):
        progress = "all"
    rating = request.query_params.get("rating", "any")
    if rating not in ("any", "none", "1", "2", "3", "4", "5"):
        rating = "any"
    page_equiv = (
        "COALESCE(print_pages, isbn_pages) * MIN(1.0, pages_read * 1.0 / NULLIF(total_pages, 0))"
    )
    sort_sql = {
        ("recent", "asc"): "COALESCE(last_read_at, added_at) ASC",
        ("recent", "desc"): "COALESCE(last_read_at, added_at) DESC",
        ("title", "asc"): "title COLLATE NOCASE ASC",
        ("title", "desc"): "title COLLATE NOCASE DESC",
        ("author", "asc"): "author IS NULL, author COLLATE NOCASE ASC",
        ("author", "desc"): "author IS NULL, author COLLATE NOCASE DESC",
        ("rating", "asc"): "rating IS NULL, rating ASC",
        ("rating", "desc"): "rating DESC",
        ("time", "asc"): "total_seconds ASC",
        ("time", "desc"): "total_seconds DESC",
        ("pages", "asc"): f"({page_equiv}) IS NULL, {page_equiv} ASC",
        ("pages", "desc"): f"({page_equiv}) IS NULL, {page_equiv} DESC",
        ("added", "asc"): "added_at ASC",
        ("added", "desc"): "added_at DESC",
    }.get((sort, d), "COALESCE(last_read_at, added_at) DESC")
    with db() as con:
        books = [dict(r) for r in con.execute(f"SELECT * FROM books ORDER BY {sort_sql}").fetchall()]
        book_labels, label_counts = {}, {}
        for r in con.execute(
            "SELECT bl.book_id, l.id, l.name FROM book_labels bl JOIN labels l ON l.id=bl.label_id "
            "ORDER BY l.name COLLATE NOCASE"
        ):
            book_labels.setdefault(r["book_id"], []).append(r["name"])
            label_counts.setdefault(r["name"], {"id": r["id"], "name": r["name"], "n": 0})["n"] += 1
        for b in books:
            b["labels"] = book_labels.get(b["id"], [])
            b["pct"] = read_pct(b["pages_read"], b["total_pages"])
    pages_total = sum(
        pages_read_equiv(b["pages_read"], b["total_pages"], b["print_pages"] or b["isbn_pages"]) for b in books
    )
    missing = [
        {"id": b["id"], "title": b["title"]}
        for b in books
        if b["pages_read"] and not (b["print_pages"] or b["isbn_pages"])
    ]
    active_label = next((name for name in label_counts if name.casefold() == label.casefold()), None)
    cover_ts = {}
    if os.path.isdir(COVERS_DIR):
        cover_ts = {
            int(e.name[:-4]): int(e.stat().st_mtime) for e in os.scandir(COVERS_DIR) if e.name.endswith(".jpg") and e.name[:-4].isdigit()
        }
    return templates.TemplateResponse(
        request,
        "index.html",
        {
            "books": books,
            "pages_total": pages_total,
            "missing": missing,
            "sort": sort,
            "dir": d,
            "search": search,
            "progress": progress,
            "rating": rating,
            "imported": request.query_params.get("imported"),
            "added": request.query_params.get("added"),
            "error": request.query_params.get("error"),
            "cover_ts": cover_ts,
            "labels": list(label_counts.values()),
            "active_label": active_label,
        },
    )


@app.get("/api/books.json")
def books_json():
    with db() as con:
        rows = con.execute(
            "SELECT id, title, author, status FROM books "
            "ORDER BY COALESCE(last_read_at, added_at) DESC, id DESC"
        ).fetchall()
    return JSONResponse([dict(r) for r in rows], headers={"Cache-Control": "private, no-store"})


@app.get("/api/search")
def api_search(q: str = "", lang: str = "", source: str = "", text: str = ""):
    q = q.strip()
    if not q:
        return JSONResponse([])
    isbn = clean_isbn(q)
    stripped = re.sub(r"[\s-]", "", q)
    isbn_query = not text and len(isbn) in (10, 13) and stripped.lower() == isbn.lower()
    if source == "gb":
        results = google_books_search(f"isbn:{isbn}" if isbn_query else q, lang)
    else:
        results = openlibrary_isbn(isbn) if isbn_query else openlibrary_search(q, lang)
    return JSONResponse(results[:15], headers={"Cache-Control": "private, no-store"})


@app.get("/stats")
def stats(request: Request):
    today = date.today()
    with db() as con:
        years = [int(r[0]) for r in con.execute("SELECT DISTINCT substr(day, 1, 4) FROM days ORDER BY 1 DESC")]
        year = request.query_params.get("year", "")
        year = int(year) if year.isdigit() and int(year) in years else None
        prefix = f"{year}-%" if year else "%"
        totals = con.execute(
            "SELECT COUNT(*) n, COALESCE(SUM(total_seconds),0) secs, AVG(rating) avg_rating FROM books"
        ).fetchone()
        koreader_books = con.execute(
            "SELECT b.total_pages, COALESCE(b.print_pages, b.isbn_pages) print_pages, SUM(bd.pages) pages_read "
            "FROM book_days bd JOIN books b ON b.id = bd.book_id WHERE bd.day LIKE ? GROUP BY b.id",
            (prefix,),
        ).fetchall() if year else con.execute(
            "SELECT total_pages, COALESCE(print_pages, isbn_pages) print_pages, pages_read "
            "FROM books WHERE md5 IS NOT NULL AND NOT koreader_ignored"
        ).fetchall()
        pages_total = sum(
            pages_read_equiv(r["pages_read"], r["total_pages"], r["print_pages"]) for r in koreader_books
        )
        koreader_pages = sum(r["pages_read"] or 0 for r in koreader_books)
        missing = [
            {"id": r["id"], "title": r["title"]}
            for r in con.execute(
                "SELECT id, title FROM books WHERE md5 IS NOT NULL AND NOT koreader_ignored "
                "AND COALESCE(print_pages, isbn_pages) IS NULL"
            )
        ]
        days = con.execute(
            "SELECT day, seconds, pages FROM days WHERE day LIKE ? ORDER BY day", (prefix,)
        ).fetchall()
        top = con.execute(
            "SELECT b.id, b.title, b.author, SUM(bd.seconds) total_seconds FROM book_days bd "
            "JOIN books b ON b.id = bd.book_id WHERE bd.day LIKE ? GROUP BY b.id "
            "ORDER BY total_seconds DESC LIMIT 5",
            (prefix,),
        ).fetchall() if year else con.execute(
            "SELECT id, title, author, total_seconds FROM books WHERE total_seconds > 0 ORDER BY total_seconds DESC LIMIT 5"
        ).fetchall()
        hour_rows = con.execute(
            "SELECT CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER), SUM(duration) "
            "FROM sessions WHERE date(start_time, 'unixepoch', 'localtime') LIKE ? GROUP BY 1",
            (prefix,),
        ) if year else con.execute("SELECT hour, seconds FROM hours")
        hour_secs = [0] * 24
        for h, secs in hour_rows:
            hour_secs[h] = secs
    secs = totals["secs"] if year is None else sum(r["seconds"] for r in days)
    max_secs = max((d["seconds"] for d in days), default=0) or 1
    best = max(days, key=lambda r: r["pages"], default=None)
    longest = max(days, key=lambda r: r["seconds"], default=None)
    month_secs, wd_secs, wd_count = {}, [0] * 7, [0] * 7
    for r in days:
        month_secs[r["day"][:7]] = month_secs.get(r["day"][:7], 0) + r["seconds"]
        wd = date.fromisoformat(r["day"]).weekday()
        wd_secs[wd] += r["seconds"]
        wd_count[wd] += 1
    if year:
        months = [date(year, mo, 1) for mo in range(1, 13)]
    else:
        m, months = today.replace(day=1), []
        for _ in range(12):
            months.append(m)
            m = (m - timedelta(days=1)).replace(day=1)
        months.reverse()
    month_bars = [(mo.strftime("%b"), month_secs.get(mo.isoformat()[:7], 0)) for mo in months]
    day_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
    wd_bars = [(lbl, int(wd_secs[i] // wd_count[i]) if wd_count[i] else 0) for i, lbl in enumerate(day_names)]
    hour_bars = [(h, f"{h:02d}:00 – {h + 1:02d}:00 · {read_hm(s)}") for h, s in enumerate(hour_secs)]
    peak_hour = hour_secs.index(max(hour_secs))
    max_hour = hour_secs[peak_hour] or 1
    xs = [(i + 0.5) * 100 / 24 for i in range(24)]
    pts = [(x, 100 - 100 * v / max_hour) for x, v in zip(xs, hour_secs)]
    profile = " ".join(f"{x:.2f},{y:.2f}" for x, y in pts)
    profile_area = f"M{pts[0][0]:.2f},100 " + " ".join(f"L{x:.2f},{y:.2f}" for x, y in pts) + f" L{pts[-1][0]:.2f},100 Z"
    have = {r["day"] for r in days if r["seconds"] > 0}
    anchor = min(today, date(year, 12, 31)) if year else today
    cur_streak, d0 = 0, anchor
    if d0.isoformat() not in have:
        d0 -= timedelta(days=1)
    while d0.isoformat() in have:
        cur_streak += 1
        d0 -= timedelta(days=1)
    best_streak = run = 0
    prev = None
    for day in sorted(have):
        dd = date.fromisoformat(day)
        run = run + 1 if prev and (dd - prev).days == 1 else 1
        best_streak = max(best_streak, run)
        prev = dd
    max_month = max((s for _, s in month_bars), default=0) or 1
    max_wd = max(s for _, s in wd_bars) or 1
    fmt = lambda day: f"{int(day[8:10])} {date.fromisoformat(day).strftime('%b %Y')}"
    day_map = {r["day"]: (r["seconds"], r["pages"]) for r in days}
    if year:
        d, end = date(year, 1, 1), date(year, 12, 31)
    else:
        d = today - timedelta(days=364)
        end = today + timedelta(days=(6 - today.weekday()) % 7)
    d -= timedelta(days=(d.weekday() + 1) % 7)
    weeks, cur_m, last_lbl = [], None, -9
    while d <= end:
        wk, start = [], d
        for _ in range(7):
            hit = day_map.get(d.isoformat())
            alpha = round(max(0.25, hit[0] / max_secs), 2) if hit else 0
            wk.append((d.strftime(DATE_FMT), hit[0], hit[1], alpha) if hit else None)
            d += timedelta(days=1)
        changed = start.month != cur_m and start.year == (year or start.year)
        name = start.strftime("%b" if year else "%b %Y") if changed and len(weeks) - last_lbl >= (1 if year else 3) else None
        if name:
            last_lbl = len(weeks)
        cur_m = start.month
        weeks.append((wk, name))
    return templates.TemplateResponse(
        request,
        "stats.html",
        {
            "totals": totals,
            "secs": secs,
            "years": years,
            "year": year,
            "span": f"in {year}" if year else "in the last twelve months",
            "streak_label": "current streak" if anchor == today else "streak at year end",
            "pages_total": pages_total,
            "koreader_pages": koreader_pages,
            "missing": missing,
            "weeks": weeks,
            "top": top,
            "best": (best["pages"], fmt(best["day"])) if best else None,
            "longest": (
                (longest["seconds"], fmt(longest["day"]))
                if longest
                else None
            ),
            "month_bars": month_bars,
            "max_month": max_month,
            "max_hour": max_hour,
            "peak_hour": peak_hour,
            "hour_bars": hour_bars,
            "profile": profile,
            "profile_area": profile_area,
            "wd_bars": wd_bars,
            "max_wd": max_wd,
            "cur_streak": cur_streak,
            "best_streak": best_streak,
        },
    )


@app.get("/calendar")
def calendar_page(request: Request):
    today = date.today()
    month = request.query_params.get("month", "")
    try:
        first = date.fromisoformat(month + "-01").replace(day=1)
    except ValueError:
        first = today.replace(day=1)
    next_month = (first + timedelta(days=32)).replace(day=1)
    prev_month = (first - timedelta(days=1)).replace(day=1)
    with db() as con:
        rows = con.execute(
            "SELECT bd.day, bd.book_id, b.title, b.author, bd.seconds, bd.pages "
            "FROM book_days bd JOIN books b ON b.id=bd.book_id "
            "WHERE bd.day >= ? AND bd.day < ? "
            "ORDER BY bd.day, bd.seconds DESC, b.title COLLATE NOCASE",
            (first.isoformat(), next_month.isoformat()),
        ).fetchall()
    by_day = {}
    for r in rows:
        day = by_day.setdefault(r["day"], {"books": [], "seconds": 0, "pages": 0})
        day["books"].append(r)
        day["seconds"] += r["seconds"]
        day["pages"] += r["pages"]
    book_days = {}
    for r in rows:
        book = book_days.setdefault(r["book_id"], {"title": r["title"], "dates": set()})
        book["dates"].add(date.fromisoformat(r["day"]))
    runs = []
    for book_id, book in book_days.items():
        dates = sorted(book["dates"])
        start = prev = dates[0]
        for d in dates[1:]:
            if (d - prev).days == 1:
                prev = d
            else:
                runs.append((book_id, book["title"], start, prev))
                start = prev = d
        runs.append((book_id, book["title"], start, prev))
    weeks = []
    for week in calendar.Calendar(firstweekday=0).monthdatescalendar(first.year, first.month):
        cells = []
        for d in week:
            info = by_day.get(d.isoformat()) if d.month == first.month else None
            cells.append(
                {
                    "date": d,
                    "in_month": d.month == first.month,
                    "seconds": info["seconds"] if info else 0,
                    "pages": info["pages"] if info else 0,
                    "books": info["books"] if info else [],
                }
            )
        segments = []
        for book_id, title, start_d, end_d in runs:
            seg_start = max(start_d, week[0])
            seg_end = min(end_d, week[-1])
            if seg_start > seg_end:
                continue
            segments.append(
                {
                    "book_id": book_id,
                    "title": title,
                    "start": (seg_start - week[0]).days,
                    "length": (seg_end - seg_start).days + 1,
                    "continues_left": start_d < week[0],
                    "continues_right": end_d > week[-1],
                }
            )
        segments.sort(key=lambda s: (s["start"], -s["length"], s["title"].casefold()))
        lane_ends = []
        for seg in segments:
            for i, end in enumerate(lane_ends):
                if end < seg["start"]:
                    seg["lane"] = i
                    lane_ends[i] = seg["start"] + seg["length"] - 1
                    break
            else:
                seg["lane"] = len(lane_ends)
                lane_ends.append(seg["start"] + seg["length"] - 1)
        weeks.append({"cells": cells, "events": segments, "extra": max(0, len(lane_ends) - 1)})
    selected = request.query_params.get("day", "")
    try:
        selected_date = date.fromisoformat(selected)
    except ValueError:
        selected_date = None
    if not selected_date or (selected_date.year, selected_date.month) != (first.year, first.month):
        selected = (
            today.isoformat()
            if by_day and (today.year, today.month) == (first.year, first.month)
            else (max(by_day) if by_day else "")
        )
    info = by_day.get(selected, {"books": [], "seconds": 0, "pages": 0})
    context = {
        "month_name": first.strftime("%B %Y"),
        "month_key": first.strftime("%Y-%m"),
        "prev_month": prev_month.strftime("%Y-%m"),
        "next_month": next_month.strftime("%Y-%m"),
        "weeks": weeks,
        "days_read": len(by_day),
        "month_seconds": sum(d["seconds"] for d in by_day.values()),
        "month_pages": sum(d["pages"] for d in by_day.values()),
        "books_read": len({r["book_id"] for d in by_day.values() for r in d["books"]}),
        "selected_day": selected,
        "selected_books": info["books"],
        "selected_seconds": info["seconds"],
        "selected_pages": info["pages"],
    }
    template = "_day_panel.html" if request.query_params.get("partial") else "calendar.html"
    return templates.TemplateResponse(request, template, context)


@app.get("/books/{book_id}")
def book_detail(request: Request, book_id: int):
    with db() as con:
        book = con.execute("SELECT * FROM books WHERE id=?", (book_id,)).fetchone()
        if not book:
            return RedirectResponse("/", 303)
        agg = con.execute(
            "SELECT COUNT(*) n, SUM(seconds) secs, MIN(day) first_day, MAX(day) last_day FROM book_days WHERE book_id=?",
            (book_id,),
        ).fetchone()
        sessions_n = con.execute("SELECT COUNT(*) FROM sessions WHERE book_id=?", (book_id,)).fetchone()[0]
        speed = con.execute(
            "SELECT SUM(duration) secs, COUNT(DISTINCT page) pages FROM sessions WHERE book_id=?", (book_id,)
        ).fetchone()
        pace = con.execute(
            "SELECT SUM(seconds)/14.0 FROM book_days WHERE book_id=? AND day>=date('now','-14 day')",
            (book_id,),
        ).fetchone()[0]
        best = con.execute(
            "SELECT day, seconds FROM book_days WHERE book_id=? ORDER BY seconds DESC LIMIT 1",
            (book_id,),
        ).fetchone()
        anns = con.execute(
            "SELECT * FROM annotations WHERE book_id=? ORDER BY pageno, datetime",
            (book_id,),
        ).fetchall()
        labels = [
            r["name"]
            for r in con.execute(
                "SELECT l.name FROM labels l JOIN book_labels bl ON bl.label_id=l.id "
                "WHERE bl.book_id=? ORDER BY l.name COLLATE NOCASE",
                (book_id,),
            )
        ]
    secs_per_page = speed["secs"] / speed["pages"] if speed["secs"] and speed["pages"] >= 2 else None
    pct = read_pct(book["pages_read"], book["total_pages"])
    left = max(0, (book["total_pages"] or 0) - book["pages_read"]) if book["status"] == "reading" else 0
    time_left = left * secs_per_page if secs_per_page and left > 0 else None
    days_left = round(time_left / pace) if time_left and pace else None
    eta = date.today() + timedelta(days=days_left) if days_left and days_left <= 120 else None
    try:
        cover_ts = int(os.path.getmtime(cover_path(book_id)))
    except OSError:
        cover_ts = 0
    return templates.TemplateResponse(
        request,
        "book.html",
        {
            "b": book,
            "pct": pct,
            "agg": agg,
            "sessions_n": sessions_n,
            "best": best,
            "anns": anns,
            "quotes": [
                {"text": a["text"], "page": a["pageno"]}
                for a in anns
                if a["type"] != "bookmark" and (a["text"] or "").strip()
            ],
            "labels": labels,
            "pph": round(3600 / secs_per_page) if secs_per_page else None,
            "time_left": time_left,
            "eta": eta.strftime("%-d %b") if eta else None,
            "custom_cover": bool(book["cover_custom"]),
            "cover_ts": cover_ts,
        },
    )


@app.get("/books/{book_id}/edit")
def edit_book_form(request: Request, book_id: int):
    with db() as con:
        book = con.execute("SELECT * FROM books WHERE id=?", (book_id,)).fetchone()
    if not book:
        return RedirectResponse("/", 303)
    try:
        cover_ts = int(os.path.getmtime(cover_path(book_id)))
    except OSError:
        cover_ts = 0
    return templates.TemplateResponse(request, "book_edit.html", {"b": book, "cover_ts": cover_ts})


@app.post("/books")
def add_book(
    title: str = Form(...),
    author: str = Form(""),
    isbn: str = Form(""),
    source: str = Form(""),
    pages: int = Form(0),
    rating: float = Form(0),
    review: str = Form(""),
):
    rating = snap_rating(rating)
    isbn = clean_isbn(isbn)
    source = clean_source(source)
    meta = fetch_metadata(isbn) if isbn else {}
    book_pages = pages or meta.get("pages")
    with db() as con:
        cur = con.execute(
            "INSERT INTO books (title, author, isbn, source, pages_read, total_pages, print_pages, isbn_pages, rating, review, status, added_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
            (
                title or meta.get("title"),
                author or meta.get("author") or None,
                isbn or None,
                source,
                book_pages or 0,
                book_pages,
                pages or None,
                meta.get("pages"),
                rating or None,
                review or None,
                "finished",
                int(time.time()),
            ),
        )
        book_id = cur.lastrowid
    if isbn:
        # Resolve the cover before redirecting so the next render has the file.
        try:
            fetch_cover(book_id, isbn, 0)
        except OSError:
            pass
    return RedirectResponse("/?added=1", 303)


@app.post("/books/{book_id}/rate")
def rate_book(book_id: int, rating: float = Form(0), review: str = Form("")):
    rating = snap_rating(rating)
    with db() as con:
        con.execute(
            "UPDATE books SET rating=?, review=? WHERE id=?",
            (rating or None, review or None, book_id),
        )
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/{book_id}/edit")
def edit_book(
    book_id: int,
    title: str = Form(...),
    author: str = Form(""),
    isbn: str = Form(""),
    source: str = Form(""),
    pages_read: int = Form(0),
    total_pages: int = Form(0),
    print_pages: int = Form(0),
):
    isbn = clean_isbn(isbn)
    with db() as con:
        row = con.execute(
            "SELECT isbn, source, total_seconds, print_pages, isbn_pages, cover_custom FROM books WHERE id=?", (book_id,)
        ).fetchone()
        if not row:
            return RedirectResponse("/", 303)
        new_source = clean_source(source, row["source"])
        isbn_changed = bool(isbn) and isbn != row["isbn"]
        if isbn_changed:
            new_source = clean_source(source)
        meta = fetch_metadata(isbn) if isbn and (isbn_changed or not row["isbn_pages"]) else {}
        isbn_pages = row["isbn_pages"] if isbn == row["isbn"] else None
        if isbn and not isbn_pages:
            isbn_pages = meta.get("pages")
        manual = row["print_pages"]
        effective = manual or row["isbn_pages"] or 0
        if max(0, print_pages) != effective:
            manual = max(0, print_pages) or None
        new_total = total_pages or meta.get("pages")
        new_read = pages_read
        if new_total and not row["total_seconds"] and not pages_read:
            new_read = new_total
        keep_cover = bool(row["cover_custom"])
        if isbn_changed:
            if not keep_cover:
                drop_cover(book_id)
            con.execute("UPDATE books SET cover_failed=0 WHERE id=?", (book_id,))
        con.execute(
            "UPDATE books SET title=?, author=?, isbn=?, source=?, pages_read=?, total_pages=?, print_pages=?, isbn_pages=? WHERE id=?",
            (
                title.strip() or None,
                author.strip() or None,
                isbn or None,
                new_source,
                max(0, new_read),
                new_total,
                manual,
                isbn_pages,
                book_id,
            ),
        )
    if isbn and not keep_cover:
        # Resolve the cover before redirecting so the next render has the file.
        try:
            fetch_cover(book_id, isbn, 0)
        except OSError:
            pass
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/{book_id}/status")
def set_status(book_id: int, status: str = Form("reading")):
    if status not in ("reading", "finished", "abandoned"):
        status = "reading"
    with db() as con:
        con.execute("UPDATE books SET status=? WHERE id=?", (status, book_id))
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/{book_id}/clear-stats")
def clear_stats(book_id: int):
    with db() as con:
        con.execute("DELETE FROM sessions WHERE book_id=?", (book_id,))
        con.execute(
            "UPDATE books SET koreader_ignored=1, total_seconds=0, pages_read=0, total_pages=NULL, last_read_at=NULL WHERE id=?",
            (book_id,),
        )
        rebuild_aggregates(con)
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/{book_id}/count-koreader")
def count_koreader(book_id: int):
    with db() as con:
        con.execute("UPDATE books SET koreader_ignored=0 WHERE id=?", (book_id,))
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/{book_id}/delete")
def delete_book(book_id: int):
    with db() as con:
        con.execute("DELETE FROM books WHERE id=?", (book_id,))
    drop_cover(book_id)
    return RedirectResponse("/", 303)


def clean_label(name: str) -> str:
    return " ".join(name.split())


def safe_next(next: str) -> str:
    return next if next.startswith("/") and not next.startswith("//") else "/"


def attach_label(con, name: str, book_ids: list[int]):
    con.execute("INSERT INTO labels (name) VALUES (?) ON CONFLICT(name) DO NOTHING", (name,))
    ph = ",".join("?" * len(book_ids))
    con.execute(
        f"INSERT OR IGNORE INTO book_labels (book_id, label_id) "
        f"SELECT id, (SELECT id FROM labels WHERE name=?) FROM books WHERE id IN ({ph})",
        (name, *book_ids),
    )


@app.post("/books/{book_id}/labels")
def set_labels(book_id: int, labels: str = Form("")):
    names = {}
    for raw in labels.split(","):
        name = clean_label(raw)
        if name:
            names.setdefault(name.casefold(), name)
    with db() as con:
        if not con.execute("SELECT 1 FROM books WHERE id=?", (book_id,)).fetchone():
            return RedirectResponse("/", 303)
        con.execute("DELETE FROM book_labels WHERE book_id=?", (book_id,))
        for name in names.values():
            attach_label(con, name, [book_id])
        con.execute("DELETE FROM labels WHERE id NOT IN (SELECT label_id FROM book_labels)")
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/bulk")
def bulk_books(
    ids: str = Form(""),
    action: str = Form(""),
    label: str = Form(""),
    next: str = Form("/"),
):
    book_ids = list(dict.fromkeys(int(x) for x in ids.split(",") if x.strip().isdigit()))[:500]
    target = safe_next(next)
    if book_ids:
        ph = ",".join("?" * len(book_ids))
        with db() as con:
            if action == "label":
                name = clean_label(label)
                if name:
                    attach_label(con, name, book_ids)
            elif action in ("reading", "finished", "abandoned"):
                con.execute(
                    f"UPDATE books SET status=? WHERE id IN ({ph})",
                    (action, *book_ids),
                )
            elif action == "delete":
                con.execute(f"DELETE FROM books WHERE id IN ({ph})", tuple(book_ids))
                con.execute("DELETE FROM labels WHERE id NOT IN (SELECT label_id FROM book_labels)")
        if action == "delete":
            for bid in book_ids:
                drop_cover(bid)
    return RedirectResponse(target, 303)


@app.post("/labels/{label_id}/rename")
def rename_label(label_id: int, name: str = Form(""), next: str = Form("/")):
    name = clean_label(name)
    if name:
        with db() as con:
            old = con.execute("SELECT id FROM labels WHERE id=?", (label_id,)).fetchone()
            existing = con.execute(
                "SELECT id FROM labels WHERE name=? AND id<>?", (name, label_id)
            ).fetchone()
            if old and existing:
                con.execute(
                    "INSERT OR IGNORE INTO book_labels (book_id, label_id) "
                    "SELECT book_id, ? FROM book_labels WHERE label_id=?",
                    (existing["id"], label_id),
                )
                con.execute("DELETE FROM labels WHERE id=?", (label_id,))
                con.execute("UPDATE labels SET name=? WHERE id=?", (name, existing["id"]))
            elif old:
                con.execute("UPDATE labels SET name=? WHERE id=?", (name, label_id))
    return RedirectResponse(safe_next(next), 303)


@app.post("/labels/{label_id}/delete")
def delete_label(label_id: int, next: str = Form("/")):
    with db() as con:
        con.execute("DELETE FROM labels WHERE id=?", (label_id,))
    return RedirectResponse(safe_next(next), 303)


@app.get("/tbr")
def tbr(request: Request):
    with db() as con:
        books = con.execute("SELECT * FROM tbr ORDER BY added_at DESC, id DESC").fetchall()
    return templates.TemplateResponse(request, "tbr.html", {"books": books})


@app.post("/tbr")
def add_tbr(title: str = Form(...), author: str = Form("")):
    if title.strip():
        with db() as con:
            con.execute(
                "INSERT INTO tbr (title, author, added_at) VALUES (?,?,?)",
                (title.strip(), author.strip() or None, int(time.time())),
            )
    return RedirectResponse("/tbr", 303)


@app.post("/tbr/{book_id}/delete")
def delete_tbr(book_id: int):
    with db() as con:
        con.execute("DELETE FROM tbr WHERE id=?", (book_id,))
    return RedirectResponse("/tbr", 303)


def context_window(prev, next, keep=90):
    prev, next = prev or "", next or ""
    if len(prev) > keep:
        tail = prev[-keep:].lstrip()
        prev = "…" + (tail.split(" ", 1)[-1] if " " in tail else tail)
    if len(next) > keep:
        head = next[:keep].rstrip()
        next = (head.rsplit(" ", 1)[0] if " " in head else head) + "…"
    return prev, next


@app.get("/vocabulary")
def vocabulary(request: Request):
    show = request.query_params.get("show", "pending")
    if show not in ("pending", "learned", "all"):
        show = "pending"
    q = request.query_params.get("q", "").strip()[:100]
    where, params = [], []
    if show != "all":
        where.append("learned=?")
        params.append(1 if show == "learned" else 0)
    if q:
        where.append("(word LIKE ? OR book_title LIKE ?)")
        params += [f"%{q}%", f"%{q}%"]
    with db() as con:
        rows = con.execute(
            "SELECT * FROM vocabulary"
            + (" WHERE " + " AND ".join(where) if where else "")
            + " ORDER BY learned, create_time DESC, word",
            params,
        ).fetchall()
        rows = [dict(r) for r in rows]
        for r in rows:
            r["prev_context"], r["next_context"] = context_window(r["prev_context"], r["next_context"])
        counts = dict(con.execute("SELECT learned, COUNT(*) FROM vocabulary GROUP BY learned").fetchall())
        studiable = con.execute(
            "SELECT COUNT(*) FROM vocabulary WHERE learned=0 AND (definition IS NULL OR definition <> '')"
        ).fetchone()[0]
    return templates.TemplateResponse(
        request,
        "vocabulary.html",
        {
            "words": rows,
            "show": show,
            "q": q,
            "pending": counts.get(0, 0),
            "learned": counts.get(1, 0),
            "total": sum(counts.values()),
            "studiable": studiable,
        },
    )


@app.get("/vocabulary/study")
def vocabulary_study(request: Request):
    word = request.query_params.get("word", "")
    side = request.query_params.get("side", "word")
    if side not in ("word", "definition"):
        side = "word"
    with db() as con:
        queue = [
            r[0]
            for r in con.execute(
                "SELECT word FROM vocabulary WHERE learned=0 AND (definition IS NULL OR definition <> '')"
                " ORDER BY create_time DESC, word"
            )
        ]
        entry = con.execute("SELECT * FROM vocabulary WHERE word=?", (word,)).fetchone() if word else None
        if not entry and queue:
            entry = con.execute("SELECT * FROM vocabulary WHERE word=?", (queue[0],)).fetchone()
        if side == "definition" and entry and entry["definition"] is None:
            definition = fetch_definition(entry["word"])
            if definition is not None:
                con.execute("UPDATE vocabulary SET definition=? WHERE word=?", (definition, entry["word"]))
                entry = con.execute("SELECT * FROM vocabulary WHERE word=?", (entry["word"],)).fetchone()
        skipped = con.execute("SELECT COUNT(*) FROM vocabulary WHERE learned=0 AND definition=''").fetchone()[0]
    pos = queue.index(entry["word"]) + 1 if entry and entry["word"] in queue else 0
    front = "definition" if side == "definition" and entry and entry["definition"] else "word"
    return templates.TemplateResponse(
        request,
        "vocabulary_study.html",
        {
            "v": entry,
            "pending": len(queue),
            "side": side,
            "front": front,
            "pos": pos,
            "total": len(queue),
            "prev_word": queue[pos - 2] if pos > 1 else "",
            "next_word": queue[pos] if 0 < pos < len(queue) else (queue[0] if queue and not pos else ""),
            "skipped": skipped,
        },
    )


@app.post("/vocabulary/learn")
def vocabulary_learn(word: str = Form(...), learned: int = Form(1), next: str = Form("/vocabulary")):
    with db() as con:
        con.execute("UPDATE vocabulary SET learned=? WHERE word=?", (1 if learned else 0, word))
    return RedirectResponse(safe_next(next), 303)


@app.post("/vocabulary/define")
def vocabulary_define(request: Request, word: str = Form(...), next: str = Form("/vocabulary")):
    definition = fetch_definition(word)
    if definition is not None:
        with db() as con:
            con.execute("UPDATE vocabulary SET definition=? WHERE word=?", (definition, word))
    if "application/json" in request.headers.get("accept", ""):
        return JSONResponse({"definition": definition})
    return RedirectResponse(safe_next(next), 303)


@app.get("/db/download")
def download_db():
    with tempfile.NamedTemporaryFile(suffix=".db") as tmp:
        with db() as con:
            con.execute(f"VACUUM INTO '{tmp.name}'")
        tmp.seek(0)
        data = tmp.read()
    return Response(
        data,
        media_type="application/octet-stream",
        headers={"Content-Disposition": 'attachment; filename="athenaeum.db"'},
    )


def rebuild_aggregates(con):
    con.execute("DELETE FROM days")
    con.execute("DELETE FROM book_days")
    con.execute("DELETE FROM hours")
    for book_id, page_count in con.execute("SELECT id, total_pages FROM books WHERE total_pages").fetchall():
        con.execute(
            "UPDATE books SET pages_read=MAX(COALESCE(pages_read,0), ?) WHERE id=?",
            (read_pages(con, book_id, page_count), book_id),
        )
    con.execute(
        "INSERT INTO book_days (book_id, day, seconds, pages) "
        "SELECT book_id, date(start_time, 'unixepoch', 'localtime'), SUM(duration), COUNT(DISTINCT page) "
        "FROM sessions GROUP BY 1, 2"
    )
    con.execute(
        "INSERT INTO days (day, seconds, pages) "
        "SELECT day, SUM(seconds), SUM(pages) FROM book_days GROUP BY 1"
    )
    con.execute(
        "INSERT INTO hours (hour, seconds) "
        "SELECT CAST(strftime('%H', start_time, 'unixepoch', 'localtime') AS INTEGER), SUM(duration) "
        "FROM sessions GROUP BY 1"
    )


def mark_finished(con):
    con.execute(
        "UPDATE books SET status='finished' "
        "WHERE status='reading' AND total_pages>0 AND pages_read*100 >= total_pages*95"
    )


def add_book_row(con, title, author, md5, total_seconds, pages_read, total_pages, last_read_at):
    status = "finished" if total_pages and pages_read >= total_pages else "reading"
    cur = con.execute(
        "INSERT INTO books (title, author, md5, total_seconds, pages_read, total_pages, last_read_at, status, added_at) VALUES (?,?,?,?,?,?,?,?,?)",
        (title, author, md5, total_seconds, pages_read, total_pages, last_read_at, status, int(time.time())),
    )
    return cur.lastrowid


def upsert_session(con, book_id, page, start_time, duration, total_pages):
    con.execute(
        "INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES (?,?,?,?,?) "
        "ON CONFLICT(book_id, page, start_time) DO UPDATE SET duration=excluded.duration, total_pages=excluded.total_pages",
        (book_id, page, start_time, duration, total_pages),
    )


@app.post("/api/plugin/import")
async def plugin_import(request: Request):
    # ponytail: version gate is a floor on purpose, so later plugin bumps keep importing; 0.3.4 is the first plugin that does not register a device.
    # ceiling: a version with three non-numeric parts still raises.
    body = await request.json()
    v = body.get("version", "0.0.0").split(".")
    if len(v) != 3 or tuple(int(p) for p in v) < (0, 3, 4):
        return JSONResponse({"error": "Unsupported plugin version, need >=0.3.4"}, status_code=400)
    created = 0
    anns = body.get("annotations") or {}
    if any(a.get("type") not in ("bookmark", "highlight", "note") for g in anns.values() for a in g):
        return JSONResponse({"error": "Annotation type is required: bookmark, highlight or note"}, status_code=400)
    with db() as con:
        index = book_index(con)
        for book in body.get("books") or []:
            md5 = book.get("md5")
            if not md5:
                continue
            title = " ".join((book.get("title") or "").split()) or "Untitled"
            authors = " ".join((book.get("authors") or "").replace(";", ",").split()) or None
            row = find_book(index, title, authors, md5)
            if row and row["koreader_ignored"]:
                continue
            if row:
                bid = row["id"]
                con.execute(
                    "UPDATE books SET md5=?, title=?, author=coalesce(nullif(?, ''), author), "
                    "total_seconds=max(coalesce(total_seconds,0),coalesce(?,0)), "
                    "pages_read=max(coalesce(pages_read,0),coalesce(?,0)), "
                    "total_pages=coalesce(?,total_pages), "
                    "last_read_at=max(coalesce(last_read_at,0),coalesce(?,0)) WHERE id=?",
                    (md5, title, authors, book.get("total_read_time"), book.get("total_read_pages"), book.get("pages"), book.get("last_open"), bid),
                )
                remember_book(index, bid, title, authors or row["author"], md5)
            else:
                created += 1
                bid = add_book_row(
                    con, title, authors, md5, book.get("total_read_time") or 0,
                    book.get("total_read_pages") or 0, book.get("pages"), book.get("last_open"),
                )
                remember_book(index, bid, title, authors, md5)
            for s_row in body.get("stats") or []:
                if s_row.get("book_md5") != md5:
                    continue
                if not s_row.get("start_time") or not s_row.get("duration"):
                    continue
                upsert_session(
                    con, bid, s_row.get("page") or 0, s_row.get("start_time"),
                    s_row.get("duration"), s_row.get("total_pages") or 0,
                )
            for a in anns.get(md5, []):
                insert_annotation(con, bid, a)
        vocab = body.get("vocab") or []
        if vocab:
            by_title = {norm(r["title"]): r["id"] for r in con.execute("SELECT id, title FROM books")}
            for v in vocab:
                word = " ".join((v.get("word") or "").split())
                title = " ".join((v.get("title") or "").split()) or None
                if word:
                    con.execute(
                        "INSERT OR IGNORE INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context) "
                        "VALUES (?,?,?,?,?,?)",
                        (word, by_title.get(norm(title or "")), title, v.get("create_time"), v.get("prev_context"), v.get("next_context")),
                    )
        rebuild_aggregates(con)
        mark_finished(con)
    return {"message": "Upload successful", "created": created}


@app.post("/import")
def import_koreader(file: UploadFile):
    if file.size and file.size > 20_000_000:
        return RedirectResponse("/?error=File too large", 303)
    data = file.file.read()
    try:
        stats = parse_koreader(data)
    except ValueError as e:
        return RedirectResponse(f"/?error={e}", 303)
    created = 0
    with db() as con:
        index = book_index(con)
        for s in stats:
            row = find_book(index, s.title, s.author, s.md5)
            if row and row["koreader_ignored"]:
                continue
            if row:
                bid = row["id"]
                con.execute(
                    "UPDATE books SET md5=?, title=?, author=coalesce(?,author), total_seconds=?, pages_read=?, total_pages=coalesce(?,total_pages), last_read_at=coalesce(?,last_read_at) WHERE id=?",
                    (s.md5, s.title, s.author, s.total_seconds, s.pages_read, s.total_pages, s.last_read_at, bid),
                )
                remember_book(index, bid, s.title, s.author or row["author"], s.md5)
            else:
                created += 1
                bid = add_book_row(
                    con, s.title, s.author, s.md5, s.total_seconds,
                    s.pages_read, s.total_pages, s.last_read_at,
                )
                remember_book(index, bid, s.title, s.author, s.md5)
            for page, start, dur, tp in s.sessions:
                upsert_session(con, bid, page, start, dur, tp)
        rebuild_aggregates(con)
        mark_finished(con)
    return RedirectResponse(f"/?imported={created}", 303)


@app.get("/books/{book_id}/annotations.md")
def download_annotations(book_id: int):
    with db() as con:
        book = con.execute("SELECT title, author FROM books WHERE id=?", (book_id,)).fetchone()
        if not book:
            return RedirectResponse("/", 303)
        anns = con.execute(
            "SELECT * FROM annotations WHERE book_id=? ORDER BY pageno, datetime",
            (book_id,),
        ).fetchall()
    out = [f"# {book['title']}", ""]
    if book["author"]:
        out.append(f"*{book['author']}*")
        out.append("")
    highlights = [a for a in anns if a["type"] != "bookmark"]
    if highlights:
        out += ["## Highlights", ""]
        for a in highlights:
            meta_bits = []
            if a["chapter"]:
                meta_bits.append(a["chapter"])
            meta_bits.append(f"p. {a['pageno'] or '?'}")
            meta = " — ".join(meta_bits)
            for line in (a["text"] or "").splitlines() or [""]:
                out.append(f"> {line}")
            out.append(f">")
            out.append(f"> *— {meta}*")
            if a["note"]:
                out.append(">")
                for i, line in enumerate(a["note"].splitlines()):
                    out.append(f"> **Note:** {line}" if i == 0 else f"> {line}")
            out.append("")
    bookmarks = [a for a in anns if a["type"] == "bookmark"]
    if bookmarks:
        out += ["## Bookmarks", ""]
        for a in bookmarks:
            meta_bits = []
            if a["chapter"]:
                meta_bits.append(a["chapter"])
            meta_bits.append(f"p. {a['pageno'] or '?'}")
            out.append("- " + " · ".join(meta_bits))
            if a["note"]:
                for i, line in enumerate(a["note"].splitlines()):
                    out.append("  " + (f"**Note:** {line}" if i == 0 else line))
            out.append("")
    body = "\n".join(out).rstrip() + "\n"
    fname = re.sub(r"[^A-Za-z0-9._-]+", "_", book["title"]).strip("_") or "annotations"
    return Response(
        body.encode(),
        media_type="text/markdown; charset=utf-8",
        headers={"Content-Disposition": f'attachment; filename="{fname}-annotations.md"'},
    )


@app.get("/books/{book_id}/annotations/edit")
def annotation_form(request: Request, book_id: int, datetime: str = "", page_ref: str = ""):
    with db() as con:
        book = con.execute("SELECT * FROM books WHERE id=?", (book_id,)).fetchone()
        if not book:
            return RedirectResponse("/", 303)
        row = con.execute(
            "SELECT * FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?",
            (book_id, datetime, page_ref),
        ).fetchone()
    return templates.TemplateResponse(
        request, "annotation_edit.html", {"b": book, "a": dict(row) if row else {}}
    )


@app.post("/books/{book_id}/annotations/edit")
def annotation_save(
    book_id: int,
    text: str = Form(""),
    note: str = Form(""),
    pageno: str = Form(""),
    chapter: str = Form(""),
    datetime: str = Form(""),
    page_ref: str = Form(""),
):
    a = {
        "text": text.strip() or None,
        "note": note.strip() or None,
        "chapter": chapter.strip() or None,
        "pageno": int(pageno) if pageno.strip().isdigit() else None,
    }
    with db() as con:
        if datetime and page_ref:
            row = con.execute(
                "SELECT type, text FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?",
                (book_id, datetime, page_ref),
            ).fetchone()
            if not row:
                return RedirectResponse(f"/books/{book_id}#highlights", 303)
            text_value = row["text"] if row["type"] == "bookmark" else a["text"]
            con.execute(
                "UPDATE annotations SET text=?, note=?, chapter=?, pageno=? "
                "WHERE book_id=? AND datetime=? AND page_ref=?",
                (text_value, a["note"], a["chapter"], a["pageno"], book_id, datetime, page_ref),
            )
            anchor = "bookmarks" if row["type"] == "bookmark" else "highlights"
        else:
            a["type"] = manual_ann_type(a)
            a["datetime"] = time.strftime("%Y-%m-%d %H:%M:%S")
            a["page"] = "m:" + secrets.token_hex(6)
            insert_annotation(con, book_id, a)
            anchor = "bookmarks" if a["type"] == "bookmark" else "highlights"
    return RedirectResponse(f"/books/{book_id}#{anchor}", 303)


@app.post("/books/{book_id}/annotations/delete")
def annotation_delete(book_id: int, datetime: str = Form(...), page_ref: str = Form(...)):
    with db() as con:
        row = con.execute(
            "SELECT type FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?",
            (book_id, datetime, page_ref),
        ).fetchone()
        con.execute(
            "DELETE FROM annotations WHERE book_id=? AND datetime=? AND page_ref=?",
            (book_id, datetime, page_ref),
        )
    anchor = "bookmarks" if row and row["type"] == "bookmark" else "highlights"
    return RedirectResponse(f"/books/{book_id}#{anchor}", 303)


def manual_ann_type(a: dict) -> str:
    if not (a.get("text") or a.get("note")):
        return "bookmark"
    if a.get("note"):
        return "note"
    return "highlight"


def insert_annotation(con, book_id: int, a: dict):
    con.execute(
        "INSERT INTO annotations (book_id, datetime, page_ref, type, text, note, chapter, pageno, total_pages, color) "
        "VALUES (?,?,?,?,?,?,?,?,?,?) "
        "ON CONFLICT(book_id, datetime, page_ref) DO UPDATE SET "
        "type=excluded.type, text=excluded.text, note=excluded.note, chapter=excluded.chapter, color=excluded.color",
        (
            book_id,
            a.get("datetime"),
            str(a.get("page")),
            a["type"],
            a.get("text"),
            a.get("note"),
            a.get("chapter"),
            a.get("pageno"),
            a.get("total_pages"),
            a.get("color"),
        ),
    )


COVER_PENDING: set[int] = set()


def spine_colors(path: str) -> tuple[str, str]:
    try:
        with Image.open(path) as im:
            im = im.convert("RGB")
            im.thumbnail((64, 96))
            q = im.quantize(colors=8)
            palette = q.getpalette()
            best, best_score = (0, 0, 0), -1.0
            for n, idx in q.getcolors() or []:
                r, g, b = palette[idx * 3 : idx * 3 + 3]
                luma = (0.299 * r + 0.587 * g + 0.114 * b) / 255
                sat = (max(r, g, b) - min(r, g, b)) / 255
                score = n * (sat + 0.25) * (1.0 - abs(luma - 0.42))
                if score > best_score:
                    best, best_score = (r, g, b), score
    except Exception:
        return "", ""
    r, g, b = best
    fg = "#1c1c1e" if 0.299 * r + 0.587 * g + 0.114 * b > 158 else "#f4f2ed"
    return f"#{r:02x}{g:02x}{b:02x}", fg


def write_fetched_cover(book_id: int, data: bytes) -> str:
    path = cover_path(book_id)
    os.makedirs(COVERS_DIR, exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    bg, fg = spine_colors(path)
    with db() as con:
        con.execute("UPDATE books SET cover_custom=0, spine_bg=?, spine_fg=? WHERE id=?", (bg, fg, book_id))
    return path


def fetch_cover(book_id: int, isbn: str | None, failed: int) -> str | None:
    path = cover_path(book_id)
    if os.path.exists(path):
        return path
    if not isbn or failed or book_id in COVER_PENDING:
        return None
    COVER_PENDING.add(book_id)
    try:
        try:
            r = httpx.get(
                f"https://covers.openlibrary.org/b/isbn/{isbn}-L.jpg",
                follow_redirects=True,
                timeout=10,
            )
        except httpx.HTTPError:
            r = None
        if r is not None and r.status_code == 200 and len(r.content) > 1000:
            if os.path.exists(path):
                return path
            return write_fetched_cover(book_id, r.content)
        # Google Books is the fallback for ISBNs that Open Library does not cover.
        for result in google_books_search(f"isbn:{isbn}", ""):
            cover = result.get("cover")
            if not cover:
                continue
            try:
                r = httpx.get(cover, follow_redirects=True, timeout=10)
            except httpx.HTTPError:
                continue
            if r.status_code == 200 and len(r.content) > 1000:
                if os.path.exists(path):
                    return path
                return write_fetched_cover(book_id, r.content)
    finally:
        COVER_PENDING.discard(book_id)
    with db() as con:
        con.execute("UPDATE books SET cover_failed=1 WHERE id=?", (book_id,))
    return None


@app.get("/covers/{book_id}.jpg")
def cover_image(book_id: int, background: BackgroundTasks, v: str = ""):
    path = cover_path(book_id)
    if os.path.exists(path):
        cache = {"Cache-Control": "public, max-age=31536000, immutable"} if v else {"Cache-Control": "no-cache"}
        return FileResponse(path, media_type="image/jpeg", headers=cache)
    with db() as con:
        book = con.execute("SELECT isbn, cover_failed, cover_custom FROM books WHERE id=?", (book_id,)).fetchone()
    if book and book["isbn"] and not book["cover_failed"] and not book["cover_custom"]:
        background.add_task(fetch_cover, book_id, book["isbn"], 0)
    return Response(status_code=404, headers={"Cache-Control": "public, max-age=300"})


@app.post("/books/{book_id}/cover/remove")
def remove_cover(book_id: int):
    drop_cover(book_id)
    with db() as con:
        con.execute("UPDATE books SET cover_failed=0, cover_custom=0, spine_bg=NULL, spine_fg=NULL WHERE id=?", (book_id,))
    return RedirectResponse(f"/books/{book_id}", 303)


@app.post("/books/{book_id}/cover")
async def upload_cover(book_id: int, cover: UploadFile):
    if cover.content_type and not cover.content_type.startswith("image/"):
        return RedirectResponse(f"/books/{book_id}?error=Not+an+image", 303)
    data = await cover.read()
    if len(data) > 5_000_000 or not data.startswith((b"\xff\xd8\xff", b"\x89PNG", b"GIF8", b"RIFF", b"WEBP")):
        return RedirectResponse(f"/books/{book_id}?error=Invalid+image", 303)
    os.makedirs(COVERS_DIR, exist_ok=True)
    path = cover_path(book_id)
    with open(path, "wb") as f:
        f.write(data)
    bg, fg = spine_colors(path)
    with db() as con:
        con.execute("UPDATE books SET cover_custom=1, cover_failed=0, spine_bg=?, spine_fg=? WHERE id=?", (bg, fg, book_id))
    return RedirectResponse(f"/books/{book_id}", 303)


def fetch_definition(word: str) -> str | None:
    # None means "try again later", "" means no source knows this word.
    retry = False
    for source in (wikcionario_definition, rae_definition, dictionary_definition):
        found = source(word)
        if found:
            return found
        retry = retry or found is None
    return None if retry else ""


SKIP_SECTIONS = ("conjugaci", "traducci", "referencias", "anagramas", "etimolog", "véase", "locuciones", "refranes")


def wikcionario_definition(word: str) -> str | None:
    try:
        r = httpx.get(
            "https://es.wiktionary.org/w/api.php",
            params={"action": "query", "prop": "extracts", "explaintext": 1, "format": "json", "titles": word},
            headers={"User-Agent": "athenaeum"},
            timeout=10,
        )
    except httpx.HTTPError:
        return None
    if r.status_code == 404:
        return ""
    if r.status_code != 200:
        return None
    try:
        page = next(iter(r.json()["query"]["pages"].values()))
    except (ValueError, TypeError, KeyError, StopIteration):
        return None
    if "extract" not in page:
        return ""
    return wikcionario_lines(page["extract"])


def wikcionario_lines(extract: str) -> str:
    lines = extract.splitlines()
    heading, found = "", []
    for i, line in enumerate(lines):
        if line.startswith("=="):
            level = len(line) - len(line.lstrip("="))
            heading = line.strip("= ").lower() if level == 4 else ""
            continue
        if not heading or heading.startswith(SKIP_SECTIONS) or len(found) == 3:
            continue
        match = re.match(r"\d{1,2}\.?\s*(.*)", line.strip())
        if not match:
            continue
        text = match.group(1)
        if len(text) <= 25:
            text = next((l.strip() for l in lines[i + 1:] if l.strip()), "")
        if text:
            found.append(f"{heading}: {text}")
    return "\n".join(found)


def rae_definition(word: str) -> str | None:
    try:
        r = httpx.get(f"https://rae-api.com/api/words/{quote(word)}", timeout=10)
    except httpx.HTTPError:
        return None
    if r.status_code == 404:
        return ""
    if r.status_code != 200:
        return None
    try:
        meanings = r.json()["data"]["meanings"]
    except (ValueError, KeyError, TypeError):
        return None
    lines = []
    for meaning in meanings or []:
        for sense in (meaning.get("senses") or [])[:1]:
            if sense.get("description"):
                labels = ", ".join(sense.get("category_labels") or [])
                lines.append(f"{labels}: {sense['description']}" if labels else sense["description"])
    return "\n".join(lines[:3])


def dictionary_definition(word: str) -> str | None:
    try:
        r = httpx.get(f"https://api.dictionaryapi.dev/api/v2/entries/en/{quote(word)}", timeout=10)
    except httpx.HTTPError:
        return None
    if r.status_code == 404:
        return ""
    if r.status_code != 200:
        return None
    try:
        entries = r.json()
    except ValueError:
        return ""
    lines = []
    for entry in entries if isinstance(entries, list) else []:
        for meaning in entry.get("meanings") or []:
            for d in (meaning.get("definitions") or [])[:1]:
                if d.get("definition"):
                    lines.append(f"{meaning.get('partOfSpeech') or ''}: {d['definition']}".lstrip(": "))
    return "\n".join(lines[:3])


def fetch_metadata(isbn: str) -> dict:
    try:
        r = httpx.get(
            "https://openlibrary.org/api/books",
            params={"bibkeys": f"ISBN:{isbn}", "format": "json", "jscmd": "details"},
            timeout=10,
        )
        entry = r.json().get(f"ISBN:{isbn}", {}) if r.status_code == 200 else {}
    except (httpx.HTTPError, ValueError):
        return {}
    details = entry.get("details") or {}
    return {
        "title": details.get("title"),
        "author": ", ".join(a["name"] for a in details.get("authors") or [] if a.get("name")) or None,
        "pages": details.get("number_of_pages") or None,
        "publisher": ", ".join(details.get("publishers") or []) or None,
        "year": next(iter(re.findall(r"\d{4}", details.get("publish_date") or "")), None),
    }


def openlibrary_isbn(isbn: str) -> list[dict]:
    meta = fetch_metadata(isbn)
    if not meta.get("title"):
        return []
    return [{
        "source": "Open Library",
        "isbn": isbn,
        "cover": f"https://covers.openlibrary.org/b/isbn/{isbn}-M.jpg?default=false",
        **meta,
    }]


def openlibrary_search(query: str, lang: str) -> list[dict]:
    params = {
        "q": query,
        "limit": 15,
        "fields": "title,author_name,first_publish_year,number_of_pages_median,isbn,cover_i",
    }
    if lang:
        params["language"] = {"en": "eng", "es": "spa", "fr": "fre", "de": "ger", "it": "ita", "pt": "por", "ca": "cat"}.get(lang, lang)
    try:
        r = httpx.get("https://openlibrary.org/search.json", params=params, timeout=10)
        docs = r.json().get("docs", []) if r.status_code == 200 else []
    except (httpx.HTTPError, ValueError):
        return []
    out = []
    for d in docs:
        if not d.get("title"):
            continue
        isbn = next((i for i in d.get("isbn") or [] if len(clean_isbn(i)) in (10, 13)), "")
        if d.get("cover_i"):
            cover = f"https://covers.openlibrary.org/b/id/{d['cover_i']}-M.jpg?default=false"
        elif isbn:
            cover = f"https://covers.openlibrary.org/b/isbn/{isbn}-M.jpg?default=false"
        else:
            cover = ""
        out.append({
            "source": "Open Library",
            "title": d["title"],
            "author": ", ".join(d.get("author_name") or []),
            "isbn": isbn,
            "pages": d.get("number_of_pages_median"),
            "publisher": None,
            "year": d.get("first_publish_year"),
            "cover": cover,
        })
    return out


GOOGLE_BOOKS_KEY = os.environ.get("GOOGLE_BOOKS_API_KEY", "")


def google_books_search(query: str, lang: str) -> list[dict]:
    params = {"q": query, "maxResults": 15}
    if GOOGLE_BOOKS_KEY:
        params["key"] = GOOGLE_BOOKS_KEY
    if lang:
        params["langRestrict"] = lang
    try:
        r = httpx.get("https://www.googleapis.com/books/v1/volumes", params=params, timeout=10)
        items = r.json().get("items", []) if r.status_code == 200 else []
    except (httpx.HTTPError, ValueError):
        return []
    out = []
    for it in items:
        v = it.get("volumeInfo") or {}
        if not v.get("title"):
            continue
        isbns = [i["identifier"] for i in v.get("industryIdentifiers") or [] if i.get("type") == "ISBN_13"]
        cover = (v.get("imageLinks") or {}).get("thumbnail") or ""
        out.append({
            "source": "Google Books",
            "title": v["title"],
            "author": ", ".join(v.get("authors") or []),
            "isbn": isbns[0] if isbns else "",
            "pages": v.get("pageCount") or None,
            "publisher": v.get("publisher") or None,
            "year": (v.get("publishedDate") or "")[:4] or None,
            "cover": cover.replace("http://", "https://"),
        })
    return out
