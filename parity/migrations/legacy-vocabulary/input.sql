PRAGMA user_version = 0;
CREATE TABLE books (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, author TEXT, isbn TEXT, md5 TEXT,
    total_seconds INTEGER NOT NULL DEFAULT 0, pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER, last_read_at INTEGER, rating REAL, review TEXT,
    cover_failed INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL,
    finished INTEGER DEFAULT 0
);
CREATE TABLE vocabulary (
    word TEXT PRIMARY KEY, book_title TEXT, added_at INTEGER,
    context_before TEXT, context_after TEXT,
    learned INTEGER NOT NULL DEFAULT 0, definition TEXT
);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished) VALUES (1, 'Manual Book', NULL, NULL, NULL, 0, 0, NULL, NULL, 4.0, 'No device data.', 0, 1700000000, 0);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished) VALUES (2, 'Device Book', 'Author', NULL, 'aaaa', 3600, 120, 120, NULL, 3.5, NULL, 0, 1700000000, 1);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished) VALUES (3, 'Half Read', 'Author', NULL, 'bbbb', 1200, 40, 300, NULL, NULL, NULL, 0, 1700000000, 0);
INSERT INTO books (id, title, author, isbn, md5, total_seconds, pages_read, total_pages, last_read_at, rating, review, cover_failed, added_at, finished) VALUES (4, 'Done By Pages', 'Author', NULL, 'cccc', 900, 200, 200, NULL, NULL, NULL, 0, 1700000000, 0);
INSERT INTO vocabulary (word, book_title, added_at, context_before, context_after, learned, definition) VALUES ('sedulous', 'Manual Book', 1700000001, 'a was', 'and quiet', 0, '');
INSERT INTO vocabulary (word, book_title, added_at, context_before, context_after, learned, definition) VALUES ('heliotrope', 'Device Book', 1700000002, 'the sky', 'at dusk', 1, 'general: Diligent.');
