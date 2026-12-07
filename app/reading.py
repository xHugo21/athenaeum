from .config import SKIM_PAGES
from .koreader import norm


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
