import re
from urllib.parse import quote

import httpx
from fastapi import APIRouter, Form, Request
from fastapi.responses import JSONResponse, RedirectResponse

from .books import safe_next
from .config import templates
from .db import db

router = APIRouter()


def context_window(prev, next, keep=90):
    prev, next = prev or "", next or ""
    if len(prev) > keep:
        tail = prev[-keep:].lstrip()
        prev = "…" + (tail.split(" ", 1)[-1] if " " in tail else tail)
    if len(next) > keep:
        head = next[:keep].rstrip()
        next = (head.rsplit(" ", 1)[0] if " " in head else head) + "…"
    return prev, next


@router.get("/vocabulary")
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


@router.get("/vocabulary/study")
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


@router.post("/vocabulary/learn")
def vocabulary_learn(word: str = Form(...), learned: int = Form(1), next: str = Form("/vocabulary")):
    with db() as con:
        con.execute("UPDATE vocabulary SET learned=? WHERE word=?", (1 if learned else 0, word))
    return RedirectResponse(safe_next(next), 303)


@router.post("/vocabulary/define")
def vocabulary_define(request: Request, word: str = Form(...), next: str = Form("/vocabulary")):
    definition = fetch_definition(word)
    if definition is not None:
        with db() as con:
            con.execute("UPDATE vocabulary SET definition=? WHERE word=?", (definition, word))
    if "application/json" in request.headers.get("accept", ""):
        return JSONResponse({"definition": definition})
    return RedirectResponse(safe_next(next), 303)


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
