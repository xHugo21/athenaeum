import time

from fastapi import APIRouter, Request, UploadFile
from fastapi.responses import JSONResponse, RedirectResponse

from .annotations import insert_annotation
from .db import db
from .koreader import norm, parse_koreader
from .reading import book_index, find_book, rebuild_aggregates, remember_book

router = APIRouter()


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


@router.post("/api/plugin/import")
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


@router.post("/import")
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
