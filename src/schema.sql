
CREATE TABLE IF NOT EXISTS books (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    author TEXT,
    isbn TEXT,
    source TEXT,
    md5 TEXT,
    koreader_ignored INTEGER NOT NULL DEFAULT 0,
    total_seconds INTEGER NOT NULL DEFAULT 0,
    pages_read INTEGER NOT NULL DEFAULT 0,
    total_pages INTEGER,
    print_pages INTEGER,
    isbn_pages INTEGER,
    last_read_at INTEGER,
    rating REAL,
    review TEXT,
    cover_failed INTEGER NOT NULL DEFAULT 0,
    cover_custom INTEGER NOT NULL DEFAULT 0,
    spine_bg TEXT,
    spine_fg TEXT,
    status TEXT NOT NULL DEFAULT 'reading',
    added_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    page INTEGER NOT NULL,
    start_time INTEGER NOT NULL,
    duration INTEGER NOT NULL,
    total_pages INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (book_id, page, start_time)
);
CREATE TABLE IF NOT EXISTS days (
    day TEXT PRIMARY KEY,
    seconds INTEGER NOT NULL,
    pages INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hours (
    hour INTEGER PRIMARY KEY,
    seconds INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS book_days (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    day TEXT NOT NULL,
    seconds INTEGER NOT NULL,
    pages INTEGER NOT NULL,
    PRIMARY KEY (book_id, day)
);
CREATE TABLE IF NOT EXISTS annotations (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    datetime TEXT NOT NULL,
    page_ref TEXT NOT NULL,
    type TEXT NOT NULL,
    text TEXT,
    note TEXT,
    chapter TEXT,
    pageno INTEGER,
    total_pages INTEGER,
    color TEXT,
    PRIMARY KEY (book_id, datetime, page_ref)
);
CREATE TABLE IF NOT EXISTS tbr (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    author TEXT,
    added_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS labels (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);
CREATE TABLE IF NOT EXISTS book_labels (
    book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (book_id, label_id)
);
CREATE TABLE IF NOT EXISTS vocabulary (
    word TEXT PRIMARY KEY,
    book_id INTEGER REFERENCES books(id) ON DELETE SET NULL,
    book_title TEXT,
    create_time INTEGER,
    prev_context TEXT,
    next_context TEXT,
    learned INTEGER NOT NULL DEFAULT 0,
    definition TEXT
);
CREATE INDEX IF NOT EXISTS idx_books_md5 ON books(md5);
CREATE INDEX IF NOT EXISTS idx_book_days_day ON book_days(day);
CREATE INDEX IF NOT EXISTS idx_book_labels_label ON book_labels(label_id);
