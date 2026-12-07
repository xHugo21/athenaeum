import os

import httpx
from fastapi import APIRouter, BackgroundTasks, UploadFile
from fastapi.responses import FileResponse, RedirectResponse, Response
from PIL import Image

from .api import google_books_search
from .config import COVERS_DIR, cover_path, drop_cover
from .db import db

router = APIRouter()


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


@router.get("/covers/{book_id}.jpg")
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


@router.post("/books/{book_id}/cover/remove")
def remove_cover(book_id: int):
    drop_cover(book_id)
    with db() as con:
        con.execute("UPDATE books SET cover_failed=0, cover_custom=0, spine_bg=NULL, spine_fg=NULL WHERE id=?", (book_id,))
    return RedirectResponse(f"/books/{book_id}", 303)


@router.post("/books/{book_id}/cover")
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
