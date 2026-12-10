<div align="center">
    <br/>
    <p>
        <img width="120" title="Athenaeum" alt="athenaeum logo" src="docs/media/logo.png" />
        <h1>athenaeum</h1>
    </p>
    <p width="120">
        Personal reading archive: KOReader statistics, highlights and your own verdicts in one private place.
    </p>
    <br/>
</div>

<div align="center">
  <a href="docs/media/demo.mp4"><img width="70%" alt="Walkthrough of athenaeum: filtering the library by label, the shelf of spines with one book turning to face the reader, the command palette jumping into a book with reading speed and time left, its highlights, the words list and a card marked learned, then reading statistics from the totals down to the time-of-day profile, and the calendar with a day picked out" src="docs/media/demo.gif" /></a>
  <img width="1.5%" alt="" src="docs/media/divider.svg" />
  <a href="docs/media/demo-mobile.mp4"><img width="21%" alt="The library, the carousel shelf, a book with reading speed and time left, the words list, a card flipped and swiped, the statistics page and the calendar at phone width, in dark mode" src="docs/media/demo-mobile.gif" /></a>
</div>

## Features

- **Library** — cover grid or a shelf of spines coloured from each cover, with search, sorting (title, author, rating, time, pages, added) and filters by status, rating and label. On a phone the shelf scrolls sideways, one book at a time, and the one in the middle turns to face you.
- **Command palette** — `⌘K` / `Ctrl+K` from any page to jump to a book, a section or an action: add a book, toggle the theme, download the database, sign out. Results are ranked by how often and how recently you pick them.
- **Books** — title, author, ISBN, pages, reading time, progress, rating, review and cover. Add one by ISBN, title or author across Open Library and Google Books, filter the search by language and pick the edition; edit, rate or delete a book, or select several at once for bulk labeling and status changes.
- **Pace & time left** — reading speed in pages per hour, estimated time left in the current book and a projected finish date based on your last two weeks.
- **KOReader import** — sync books, sessions, highlights, notes, bookmarks and vocabulary over Wi-Fi with athenaeum.koplugin, or upload the device's SQLite file.
- **Annotations** — highlights, notes and bookmarks per book, imported from KOReader or added by hand, editable and deletable, exportable as Markdown.
- **Vocabulary** — the words saved in KOReader's vocabulary builder, each with the sentence it came from and the book it belongs to. Definitions are looked up in Spanish (Wikcionario, then the RAE) and English. Study them as flip cards.
- **Share story** — turn a book's cover, rating and a highlight you pick into a shareable image. Rendered in the browser, nothing leaves the server.
- **Statistics** — totals, current and best streak, best and longest day, 12-month reading, average time per weekday, time-of-day profile and top books, all time or any single year.
- **Calendar** — per-day reading time and pages, broken down by book.
- **To-read list** — wishlist kept separate from the library.
- **Labels** — tag books and browse the library by tag.
- **Covers** — fetched from Open Library by ISBN, with Google Books as a fallback, or uploaded manually.
- **Own your data** — whole SQLite database downloadable at any time; single file, no external service.
- **Private by default** — password gate, single-owner instance, dark mode, phone and desktop layouts.

## Run locally

```sh
cargo run --release
```

Accessible through http://localhost:8000, or `ATHENAEUM_PORT=<port>` to move it.

## Chat

The **Chat** page answers questions about your library ("which author have I read the most?", "what's my longest reading streak?") in a chat that remembers the last few turns, so you can follow up ("and how many pages?"). Each question has a model write one SQLite query over your database. The query is validated (single `SELECT` or `WITH ... SELECT`) and executed with `PRAGMA query_only=ON`, so it cannot write, then a second call turns the rows into a short answer.

Point it at any OpenAI-compatible chat completions endpoint:

```sh
ATHENAEUM_AI_URL=https://api.mistral.ai/v1/chat/completions
ATHENAEUM_AI_MODEL=mistral-small-latest
ATHENAEUM_AI_API_KEY=...
```

All three must be set: until they are, the page and its **Chat** entry stay out of the navigation (visiting `/chat` directly shows what to set). An endpoint that needs no key still wants a placeholder, e.g. `ATHENAEUM_AI_API_KEY=local` for Ollama. Queries are capped at 100 rows, and the generated SQL is shown above each answer, with the result rows folded under it.

Pages read only counts books with a print page or ISBN page count. Print page counts are fetched from Open Library when a book is added or its ISBN is edited. For books already in the database, set **Print pages** from the book's edit form; a manual value overrides the ISBN one, and clearing it falls back to the ISBN value when there is one.

## Docker

```sh
docker build -t athenaeum .
docker run -p 8000:8000 -v athenaeum-data:/data athenaeum
```

## Docker Compose

```yaml
services:
  athenaeum:
    image: ghcr.io/xhugo21/athenaeum:latest
    user: "568:568"
    ports:
      - "9372:8000"
    volumes:
      - /stacks/athenaeum:/data
    restart: unless-stopped
    environment:
      - ATHENAEUM_PASSWORD=changeme
      # Optional: when set, the plugin must send it as X-API-Key (Tools → Athenaeum → Set server URL and API key)
      - ATHENAEUM_PLUGIN_TOKEN=
      # Optional: raises the Google Books search rate limit (https://console.cloud.google.com/apis/library/books.googleapis.com)
      - GOOGLE_BOOKS_API_KEY=
```

## KOReader plugin

Syncs books, reading stats, highlights, notes and bookmarks straight from the device over Wi-Fi.

1. Grab `athenaeum.koplugin.zip` from the latest [`plugin-v*` release](https://github.com/xHugo21/athenaeum/releases) (or copy the `athenaeum.koplugin/` folder from this repo) and unpack it into `koreader/plugins/`.
2. Restart KOReader, then **Tools → Athenaeum → Set server URL and API key** and enter your athenaeum URL plus the key, if the server sets `ATHENAEUM_PLUGIN_TOKEN`.
3. **Tools → Athenaeum → Synchronize data**.

Words saved in KOReader's **Tools → Vocabulary builder** travel with the same sync: hold a word → **Add to vocabulary builder**, and it shows up under **Words** with the sentence around it, provided the builder's *context* setting is on. Words marked learned in athenaeum stay learned across syncs.

The two plugin endpoints stay open when `ATHENAEUM_PLUGIN_TOKEN` is unset, so an instance reachable from the internet is writable by anyone. Set it, and serve over HTTPS: the key travels in a header and the payload in the body.

KOReader plugin built on top of deprecated [koinsight.koplugin](https://github.com/Ko-Insight/KoInsight/tree/master/plugins/koinsight.koplugin)
