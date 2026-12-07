import mimetypes
import os
import time
from datetime import date

from fastapi.templating import Jinja2Templates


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
templates.env.tests["startswith"] = lambda value, prefix: value.startswith(prefix)
