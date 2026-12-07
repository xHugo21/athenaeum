PRAGMA user_version = 0;
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, md5 TEXT,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, last_read_at INTEGER, rating REAL, review TEXT,
    cover_failed INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL,
    finished INTEGER DEFAULT 0, print_pages INTEGER
);
CREATE TABLE vocabulary (
    word TEXT PRIMARY KEY, book_id INTEGER REFERENCES books(id) ON DELETE SET NULL,
    book_title TEXT, create_time INTEGER, prev_context TEXT, next_context TEXT,
    learned INTEGER NOT NULL DEFAULT 0, definition TEXT
);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished, print_pages) VALUES (1, 'Finished Yes', NULL, NULL, 'aaaa', 3600, 120, 120, NULL, NULL, NULL, 0, 1700000000, 1, 120);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished, print_pages) VALUES (2, 'Finished No', NULL, NULL, 'bbbb', 600, 10, 200, NULL, NULL, NULL, 0, 1700000000, 0, NULL);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished, print_pages) VALUES (3, 'Manual', NULL, NULL, NULL, 0, 0, NULL, NULL, NULL, NULL, 0, 1700000000, 0, 250);
INSERT INTO vocabulary (word, book_id, book_title, create_time, prev_context, next_context, learned, definition) VALUES ('sedulous', 1, 'Manual Book', 1700000001, 'a was', 'and quiet', 1, 'Diligent.');
