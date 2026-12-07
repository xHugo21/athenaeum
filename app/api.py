import os
import re
import tempfile

import httpx
from fastapi import APIRouter
from fastapi.responses import JSONResponse, Response

from .db import db

router = APIRouter()


def clean_isbn(isbn: str) -> str:
    return re.sub(r"[^0-9Xx]", "", isbn)


@router.get("/api/books.json")
def books_json():
    with db() as con:
        rows = con.execute(
            "SELECT id, title, author, status FROM books "
            "ORDER BY COALESCE(last_read_at, added_at) DESC, id DESC"
        ).fetchall()
    return JSONResponse([dict(r) for r in rows], headers={"Cache-Control": "private, no-store"})


@router.get("/api/search")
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


@router.get("/db/download")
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
