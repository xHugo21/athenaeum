#!/usr/bin/env python3
"""Generate a synthetic athenaeum database for previews and local poking.

Writes the schema from src/schema.sql, then books, the per-page reading rows KOReader
records, the daily and hourly aggregates the stats pages read, annotations, labels, the
to-read list and vocabulary. Timestamps are anchored to now, so streaks and the calendar
look alive. Covers are left out on purpose: the app falls back to a typographic cover,
and the spine colours below drive the shelf view.

    python3 seed.py                    # writes ./athenaeum.db
    python3 seed.py --db /tmp/x.db     # somewhere else
    python3 seed.py --force            # overwrite an existing database

The app reads ATHENAEUM_DB when it is set, so the default matches an unset one.
Nothing is written unless the target is missing or --force is passed.
"""

import argparse
import os
import random
import shutil
import sqlite3
import time
from datetime import date, datetime, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parent

SPINE = {
    "The Left Hand of Darkness": ("#2f4858", "#f6f4ee"),
    "Piranesi": ("#8c7b5c", "#fdfaf2"),
    "Ficciones": ("#3f4a3a", "#f2f0e6"),
    "The Road": ("#4a4a4a", "#e8e6e1"),
    "Solaris": ("#1f3a5f", "#dce7f2"),
    "Stoner": ("#6b3f2f", "#f7ece4"),
    "Gilead": ("#8a6a3a", "#fbf5e8"),
    "Pale Fire": ("#5b3a52", "#f3e9f0"),
    "The Emigrants": ("#5a6146", "#f1f1e6"),
    "Kristin Lavransdatter": ("#7a3b2e", "#f9e9e3"),
    "Roadside Picnic": ("#3d5a4a", "#e8f2ec"),
    "A Wizard of Earthsea": ("#2e4a63", "#e9f1f7"),
    "The Dispossessed": ("#4b4453", "#efeaf2"),
    "My Struggle, Book One": ("#54524d", "#eceae5"),
    "The Master and Margarita": ("#6d2c2c", "#f8e8e4"),
    "The Sea, The Sea": ("#2f5560", "#e6f2f4"),
}

# id, title, author, isbn, md5, total_pages, print_pages, percent read, rating, review,
# status, days since added, days since the last page was turned
BOOKS = [
    (1, "The Left Hand of Darkness", "Ursula K. Le Guin", "9780441478125", "a" * 32, 304, 304, 100, 5.0, "A bleak, generous book about learning to trust a stranger.", "finished", 420, 212),
    (2, "Piranesi", "Susanna Clarke", "9781635575637", "b" * 32, 245, 245, 62, 4.5, "The house is the best character of the year.", "reading", 40, 0),
    (3, "Ficciones", "Jorge Luis Borges", None, None, 174, 174, 41, None, None, "reading", 90, 6),
    (4, "The Road", "Cormac McCarthy", "9780307387899", None, 287, 287, 18, 2.0, None, "abandoned", 300, 214),
    (5, "Solaris", "Stanisław Lem", "9780156027601", "c" * 32, 204, 204, 100, 4.5, None, "finished", 260, 168),
    (6, "Stoner", "John Williams", "9781590171998", None, 278, 278, 100, 5.0, "Quietly devastating. Read it in two sittings.", "finished", 190, 96),
    (7, "Gilead", "Marilynne Robinson", "9780312424404", "d" * 32, 247, 247, 75, 4.5, None, "reading", 120, 2),
    (8, "Pale Fire", "Vladimir Nabokov", "9780679723455", None, 315, 315, 100, 4.0, None, "finished", 510, 402),
    (9, "The Emigrants", "W. G. Sebald", "9780811220972", None, 237, 237, 30, None, None, "reading", 25, 3),
    (10, "Kristin Lavransdatter", "Sigrid Undset", "9780143039556", "e" * 32, 1120, 1120, 100, 5.0, "Three volumes, one long life.", "finished", 700, 520),
    (11, "Roadside Picnic", "Arkady Strugatsky", "9781613743416", None, 224, 224, 100, 3.5, None, "finished", 380, 300),
    (12, "A Wizard of Earthsea", "Ursula K. Le Guin", "9780547773742", None, 183, 183, 100, 4.0, None, "finished", 240, 150),
    (13, "The Dispossessed", "Ursula K. Le Guin", "9780060512750", "f" * 31 + "0", 387, 387, 12, None, None, "reading", 12, 1),
    (14, "My Struggle, Book One", "Karl Ove Knausgård", "9780374534141", None, 441, 441, 8, 1.5, None, "abandoned", 210, 196),
    (15, "The Master and Margarita", "Mikhail Bulgakov", "9780143108276", None, 384, 384, 100, 5.0, None, "finished", 330, 250),
    (16, "The Sea, The Sea", "Iris Murdoch", "9780141186160", None, 502, 502, 100, 3.5, None, "finished", 600, 430),
]

# word, book_id, book_title, learned, definition, prev_context, next_context, days ago
VOCAB = [
    ("heliotrope", 5, "Solaris", 0, None, "the sky was the colour of", "at dusk", 3),
    ("sedulous", 1, "The Left Hand of Darkness", 1, "general: diligent, persistent", "a behaviour that was", "and quiet", 9),
    ("crepuscular", 9, "The Emigrants", 0, None, "the", "light of the last week", 6),
    ("peregrination", 10, "Kristin Lavransdatter", 0, None, "her long", "northward", 21),
    ("baldachin", 15, "The Master and Margarita", 0, None, "under a torn", "of silk", 14),
    ("lambent", 7, "Gilead", 1, "general: softly glowing or flickering", "a", "light on the water", 30),
    ("antediluvian", 4, "The Road", 0, None, "an", "habit of prayer", 44),
    ("reticulate", 8, "Pale Fire", 0, None, "to", "the veins of a leaf", 58),
    ("susurrus", 2, "Piranesi", 0, None, "a", "of tides in the halls", 5),
    ("anhedonia", 14, "My Struggle, Book One", 0, None, "a low-grade", "all winter", 70),
]

# book_id, kind, text, note, chapter, page, colour, days ago
ANNOTATIONS = [
    (1, "highlight", "It is good to have an end to journey toward; but it is the journey that matters, in the end.", "The only line I underlined twice.", "The Journey", 118, "yellow", 214),
    (1, "note", None, "Estraven's loyalty is the whole argument of the book.", None, 204, None, 213),
    (2, "highlight", "The Beauty of the House is immeasurable; its Kindness infinite.", None, "The Halls", 12, "yellow", 20),
    (2, "bookmark", None, None, None, 88, "blue", 12),
    (5, "highlight", "We need no other worlds. We need mirrors.", "First contact, read twice.", "The Visitors", 7, "yellow", 166),
    (5, "highlight", "The ocean is a mirror that remembers.", None, "The Visitors", 8, None, 166),
    (6, "highlight", "He was forty-three years old and nothing had happened to him.", None, None, 1, "green", 97),
    (7, "note", None, "The letters are the plot, not the frame.", "Home", 96, None, 40),
    (15, "highlight", "Manuscripts don't burn.", None, "The Escape", 288, "yellow", 252),
]

LABELS = [(1, "sci-fi"), (2, "fantasy"), (3, "re-read")]
BOOK_LABELS = [(1, 1), (5, 1), (11, 1), (13, 1), (2, 2), (12, 2), (1, 3), (10, 3), (15, 3)]

TBR = [
    ("The Once and Future King", "T. H. White", 5),
    ("The Copenhagen Trilogy", "Tove Ditlevsen", 12),
    ("Ancillary Justice", "Ann Leckie", 26),
    ("Austerlitz", "W. G. Sebald", 61),
]

PAGES_PER_SITTING = (12, 34)
SECONDS_PER_PAGE = (38, 115)


def page_rows(book_id, total_pages, target_pages, last_day, rng):
    """Rows shaped like KOReader's page_stat_data: one row per page turned, in order."""
    chunks = []
    remaining = target_pages
    while remaining > 0:
        chunk = min(rng.randint(*PAGES_PER_SITTING), remaining)
        chunks.append(chunk)
        remaining -= chunk

    # Walk back from the last read day so the final sitting lands on it and no two
    # sittings share a day unless the run of reading is longer than the window allows.
    offsets = [last_day]
    for _ in range(len(chunks) - 1):
        offsets.append(offsets[-1] + rng.choice([1, 1, 1, 2, 3]))
    offsets.reverse()

    rows = []
    page = 1
    for chunk, days_ago in zip(chunks, offsets):
        hour = rng.choice([7, 8, 9, 13, 20, 21, 21, 22, 22, 23])
        when = (datetime.now() - timedelta(days=days_ago)).replace(
            hour=hour, minute=rng.randint(0, 50), second=0, microsecond=0
        )
        start = int(when.timestamp())
        for _ in range(chunk):
            duration = rng.randint(*SECONDS_PER_PAGE)
            rows.append((book_id, page, start, duration, total_pages))
            start += duration
            page += 1
    return rows


def main():
    parser = argparse.ArgumentParser(description="Generate a synthetic athenaeum database.")
    parser.add_argument("--db", default=os.environ.get("ATHENAEUM_DB", "athenaeum.db"), help="database path")
    parser.add_argument("--force", action="store_true", help="overwrite an existing database")
    args = parser.parse_args()

    path = Path(args.db).expanduser().resolve()
    if path.exists():
        if not args.force:
            raise SystemExit(f"{path} already exists; pass --force to replace it")
        for suffix in ("", "-wal", "-shm"):
            Path(str(path) + suffix).unlink(missing_ok=True)

    covers = path.parent / "covers"
    if covers.is_dir():
        shutil.rmtree(covers)

    con = sqlite3.connect(path)
    con.executescript((ROOT / "src" / "schema.sql").read_text())
    con.execute("PRAGMA foreign_keys=ON")

    rng = random.Random(7)
    now = int(time.time())
    day = 86400

    all_rows = []
    for (book_id, title, author, isbn, md5, total_pages, print_pages, percent, rating,
         review, status, added, last) in BOOKS:
        pages_read = round(total_pages * percent / 100)
        rows = page_rows(book_id, total_pages, pages_read, last, rng)
        all_rows.extend(rows)
        background, foreground = SPINE[title]
        con.execute(
            "INSERT INTO books (id, title, author, isbn, source, md5, total_seconds, pages_read,"
            " total_pages, print_pages, last_read_at, rating, review, spine_bg, spine_fg, status,"
            " added_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            (book_id, title, author, isbn, "Open Library" if isbn else None, md5,
             sum(row[3] for row in rows), pages_read, total_pages, print_pages,
             max(row[2] for row in rows), rating, review, background, foreground, status,
             now - added * day),
        )

    con.executemany(
        "INSERT INTO sessions (book_id, page, start_time, duration, total_pages) VALUES (?,?,?,?,?)",
        all_rows,
    )
    con.executemany(
        "INSERT INTO annotations (book_id, datetime, page_ref, type, text, note, chapter,"
        " pageno, total_pages, color) VALUES (?,?,?,?,?,?,?,?,?,?)",
        [
            (book_id, datetime.fromtimestamp(now - days * day).replace(microsecond=0).isoformat(),
             str(page), kind, text, note, chapter, page, None, colour)
            for book_id, kind, text, note, chapter, page, colour, days in ANNOTATIONS
        ],
    )
    con.executemany("INSERT INTO labels (id, name) VALUES (?,?)", LABELS)
    con.executemany("INSERT INTO book_labels (book_id, label_id) VALUES (?,?)", BOOK_LABELS)
    con.executemany(
        "INSERT INTO tbr (id, title, author, added_at) VALUES (?,?,?,?)",
        [(index, title, author, now - days * day) for index, (title, author, days) in enumerate(TBR, 1)],
    )
    con.executemany(
        "INSERT INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context,"
        " learned, definition) VALUES (?,?,?,?,?,?,?,?)",
        [(word, book_id, title, now - days * day, prev, nxt, learned, definition)
         for word, book_id, title, learned, definition, prev, nxt, days in VOCAB],
    )

    # The aggregates the stats and calendar pages read, mirroring rebuild_aggregates.
    per_book_day = {}
    hours = {}
    for book_id, page, start, duration, _ in all_rows:
        key = (book_id, date.fromtimestamp(start).isoformat())
        entry = per_book_day.setdefault(key, [0, set()])
        entry[0] += duration
        entry[1].add(page)
        hours[datetime.fromtimestamp(start).hour] = hours.get(datetime.fromtimestamp(start).hour, 0) + duration
    days = {}
    for (book_id, day_key), (seconds, pages) in per_book_day.items():
        con.execute(
            "INSERT INTO book_days (book_id, day, seconds, pages) VALUES (?,?,?,?)",
            (book_id, day_key, seconds, len(pages)),
        )
        total = days.setdefault(day_key, [0, 0])
        total[0] += seconds
        total[1] += len(pages)
    con.executemany("INSERT INTO days (day, seconds, pages) VALUES (?,?,?)",
                    [(key, value[0], value[1]) for key, value in sorted(days.items())])
    con.executemany("INSERT INTO hours (hour, seconds) VALUES (?,?)", sorted(hours.items()))

    con.commit()
    books = con.execute("SELECT COUNT(*) FROM books").fetchone()[0]
    rows = con.execute("SELECT COUNT(*) FROM sessions").fetchone()[0]
    span = con.execute("SELECT MIN(day), MAX(day) FROM days").fetchone()
    con.close()

    print(f"seeded {path}")
    print(f"  {books} books, {rows} page rows across {span[0]} → {span[1]}")
    print(f"  start the preview (ATHENAEUM_DB={os.environ.get('ATHENAEUM_DB', 'unset')}) and it is there")


if __name__ == "__main__":
    main()
