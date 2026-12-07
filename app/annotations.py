import re
import secrets
import time

from fastapi import APIRouter, Form, Request
from fastapi.responses import RedirectResponse, Response

from .config import templates
from .db import db

router = APIRouter()


@router.get("/books/{book_id}/annotations.md")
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


@router.get("/books/{book_id}/annotations/edit")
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


@router.post("/books/{book_id}/annotations/edit")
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


@router.post("/books/{book_id}/annotations/delete")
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
