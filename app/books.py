import calendar
import os
import time
from datetime import date, timedelta

from fastapi import APIRouter, Form, Request
from fastapi.responses import RedirectResponse

from .api import clean_isbn, fetch_metadata
from .config import COVERS_DIR, DATE_FMT, cover_path, drop_cover, read_hm, templates
from .covers import fetch_cover
from .db import db
from .reading import pages_read_equiv, read_pct, rebuild_aggregates

router = APIRouter()


BOOK_SOURCES = ("Open Library", "Google Books")


def clean_source(value: str, fallback: str | None = None) -> str | None:
    return value if value in BOOK_SOURCES else fallback


def snap_rating(rating: float) -> float:
    return round(rating * 2) / 2


@router.get("/")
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


@router.get("/stats")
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


@router.get("/calendar")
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


@router.get("/books/{book_id}")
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


@router.get("/books/{book_id}/edit")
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


@router.post("/books")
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


@router.post("/books/{book_id}/rate")
def rate_book(book_id: int, rating: float = Form(0), review: str = Form("")):
    rating = snap_rating(rating)
    with db() as con:
        con.execute(
            "UPDATE books SET rating=?, review=? WHERE id=?",
            (rating or None, review or None, book_id),
        )
    return RedirectResponse(f"/books/{book_id}", 303)


@router.post("/books/{book_id}/edit")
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


@router.post("/books/{book_id}/status")
def set_status(book_id: int, status: str = Form("reading")):
    if status not in ("reading", "finished", "abandoned"):
        status = "reading"
    with db() as con:
        con.execute("UPDATE books SET status=? WHERE id=?", (status, book_id))
    return RedirectResponse(f"/books/{book_id}", 303)


@router.post("/books/{book_id}/clear-stats")
def clear_stats(book_id: int):
    with db() as con:
        con.execute("DELETE FROM sessions WHERE book_id=?", (book_id,))
        con.execute(
            "UPDATE books SET koreader_ignored=1, total_seconds=0, pages_read=0, total_pages=NULL, last_read_at=NULL WHERE id=?",
            (book_id,),
        )
        rebuild_aggregates(con)
    return RedirectResponse(f"/books/{book_id}", 303)


@router.post("/books/{book_id}/count-koreader")
def count_koreader(book_id: int):
    with db() as con:
        con.execute("UPDATE books SET koreader_ignored=0 WHERE id=?", (book_id,))
    return RedirectResponse(f"/books/{book_id}", 303)


@router.post("/books/{book_id}/delete")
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


@router.post("/books/{book_id}/labels")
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


@router.post("/books/bulk")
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


@router.post("/labels/{label_id}/rename")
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


@router.post("/labels/{label_id}/delete")
def delete_label(label_id: int, next: str = Form("/")):
    with db() as con:
        con.execute("DELETE FROM labels WHERE id=?", (label_id,))
    return RedirectResponse(safe_next(next), 303)


@router.get("/tbr")
def tbr(request: Request):
    with db() as con:
        books = con.execute("SELECT * FROM tbr ORDER BY added_at DESC, id DESC").fetchall()
    return templates.TemplateResponse(request, "tbr.html", {"books": books})


@router.post("/tbr")
def add_tbr(title: str = Form(...), author: str = Form("")):
    if title.strip():
        with db() as con:
            con.execute(
                "INSERT INTO tbr (title, author, added_at) VALUES (?,?,?)",
                (title.strip(), author.strip() or None, int(time.time())),
            )
    return RedirectResponse("/tbr", 303)


@router.post("/tbr/{book_id}/delete")
def delete_tbr(book_id: int):
    with db() as con:
        con.execute("DELETE FROM tbr WHERE id=?", (book_id,))
    return RedirectResponse("/tbr", 303)
