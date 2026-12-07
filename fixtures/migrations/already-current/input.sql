PRAGMA user_version = 0;
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, source TEXT,
    md5 TEXT, koreader_ignored INTEGER NOT NULL DEFAULT 0,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, print_pages INTEGER, isbn_pages INTEGER, last_read_at INTEGER,
    rating REAL, review TEXT, cover_failed INTEGER NOT NULL DEFAULT 0,
    cover_custom INTEGER NOT NULL DEFAULT 0, spine_bg TEXT, spine_fg TEXT,
    status TEXT NOT NULL DEFAULT 'reading', added_at INTEGER NOT NULL
);
CREATE TABLE vocabulary (
    word TEXT PRIMARY KEY, book_id INTEGER REFERENCES books(id) ON DELETE SET NULL,
    book_title TEXT, create_time INTEGER, prev_context TEXT, next_context TEXT,
    learned INTEGER NOT NULL DEFAULT 0, definition TEXT
);
INSERT INTO books (id, title, author, isbn, source, md5, koreader_ignored, total_seconds, pages_read, total_pages, print_pages, isbn_pages, last_read_at, rating, review, cover_failed, cover_custom, spine_bg, spine_fg, status, added_at) VALUES (1, 'Manual Book', NULL, NULL, NULL, NULL, 0, 0, 0, NULL, 304, NULL, NULL, 4.0, NULL, 0, 0, NULL, NULL, 'finished', 1700000000);
INSERT INTO books (id, title, author, isbn, source, md5, koreader_ignored, total_seconds, pages_read, total_pages, print_pages, isbn_pages, last_read_at, rating, review, cover_failed, cover_custom, spine_bg, spine_fg, status, added_at) VALUES (2, 'Device Book', 'Author', NULL, NULL, 'aaaa', 0, 3600, 120, 300, NULL, NULL, NULL, 2.5, NULL, 0, 0, NULL, NULL, 'reading', 1700000000);
INSERT INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context, learned, definition) VALUES ('sedulous', 1, 'Manual Book', 1700000001, 'a was', 'and quiet', 1, 'Diligent.');
