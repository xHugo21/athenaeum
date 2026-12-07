import os
from contextlib import asynccontextmanager

from fastapi import FastAPI
from fastapi.middleware.gzip import GZipMiddleware
from fastapi.staticfiles import StaticFiles

from . import annotations, api, auth, books, covers, import_koreader, vocabulary
from .config import STATIC_DIR, cover_path
from .covers import spine_colors
from .db import SCHEMA, db, migrate
from .reading import rebuild_aggregates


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
app.middleware("http")(auth.static_cache)
app.middleware("http")(auth.auth)
app.include_router(auth.router)
app.include_router(books.router)
app.include_router(api.router)
app.include_router(vocabulary.router)
app.include_router(import_koreader.router)
app.include_router(annotations.router)
app.include_router(covers.router)
