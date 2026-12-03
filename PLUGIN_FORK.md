# Forking koinsight.koplugin

Status: phase 1 landed, Change 1 is in the fork and the server now enforces it. The renamed
baseline is vendored at `athenaeum.koplugin/` and installs alongside upstream. Change 2 is
not implemented yet; Change 3 is partial (version floor and annotation types).

Upstream: <https://github.com/Ko-Insight/KoInsight/tree/master/plugins/koinsight.koplugin> (MIT).
Fork version: `0.3.2` (`const.lua`), the first release that sends annotation `type`. The
server's floor matches it, so any client older than the fork is rejected outright.

## Why fork

Three things need to happen on the device side that upstream has no reason to do for one
personal server:

1. **Annotations must carry their `type`.** The server inferred it with `plugin_ann_type`,
   and that inference was a guess (see below). The fork now sends it and the server
   requires it.
2. **The plugin API must authenticate.** `/api/plugin/device` and `/api/plugin/import` are
   exempt from `ATHENAEUM_PASSWORD` in `app/main.py`'s auth middleware, so anyone on the
   network can write to the database.
3. **Malformed payloads must fail as 4xx, not 500.** The server parses the version with
   `int(v[0])` and reads JSON before validating it.

The fork stays small on purpose: a handful of lines in four files. Everything else keeps
tracking upstream.

## The fork is renamed so both plugins fit on one device

Testing happens on the real reader, which keeps upstream `koinsight.koplugin` installed
next to ours. That forces a rename deeper than the folder name, because all of these
collide otherwise:

- `require("upload")` and friends — Lua caches modules in `package.loaded` by bare name
  for the whole process, so the second plugin to load gets the first one's tables.
- `settings/koinsight.lua` and its `"koinsight"` key — one file, two writers.
- `menu_items.koinsight`, the `koinsight_sync` dispatcher action, the menu order entry.

Upstream's helper functions are globals too (`get_headers`, `send_statistics_data`,
`response_not_valid`, …), so the plugin loaded last silently replaces the other's copies
— the Change 2 edit to `get_headers` would have been overwritten and looked like a no-op.
They are `local` in the fork. The full mapping is in `athenaeum.koplugin/README.md`.

The rename is a one-time structural change; the diff discipline below still applies to
behavioural edits, which stay a handful of lines. File names in the change descriptions
are the fork's names.

## Why `type` cannot be inferred from content

KOReader stores a page bookmark's chapter label in `text`:

```lua
-- koreader/frontend/apps/reader/modules/readerbookmark.lua, toggleBookmark
text = T(_("in %1"), chapter)
```

and classifies annotations by `drawer`, ignoring `text`:

```lua
function ReaderBookmark.getBookmarkType(bookmark)
  if bookmark.drawer then
    if bookmark.note then return "note" end
    return "highlight"
  end
  return "bookmark"
end
```

The plugin forwards `text` verbatim (`annotation_reader.lua`, `cleanAnnotations`), so a
plain bookmark in a book with a TOC arrives as `text = "in Loomings"`. A content rule
("bookmark when there is no text or note") would turn every one of those into a highlight
with the chapter title as its quote. That is why `app/main.py` had two rules, and why only
one of them survives:

- `plugin_ann_type` — position metadata decided; mirrored `getBookmarkType`. Deleted once
  the fork started sending `type`.
- `manual_ann_type` — content decides; the web form has no position to send. Stays.

## Change 1 — send `type` with every annotation

File: `athenaeum.koplugin/athenaeum_annotation_reader.lua`, function `cleanAnnotations`.
Add one field:

```lua
local cleaned_annotation = {
  datetime = annotation.datetime,
  drawer = annotation.drawer,
  color = annotation.color,
  text = annotation.text,
  note = annotation.note,
  type = annotation.drawer and (annotation.note and "note" or "highlight") or "bookmark",
  chapter = annotation.chapter,
  pageno = annotation.pageno,
  page = annotation.page,
  total_pages = total_pages,
}
```

Both annotation paths go through `cleanAnnotations` (`getAnnotationsByBook` for the current
book, `send_book_annotations` for the bulk sync), so one edit covers both.

Server side: `insert_annotation` stores `a["type"]` as sent. `plugin_ann_type` is gone and
the version floor moved to `0.3.2`, so a payload with a missing or unknown type is a 400
that touches nothing — no row, no book, no stats. `manual_ann_type` stays: the web form has
no position to send.

Verification after syncing:

```sh
sqlite3 athenaeum.db "select type, count(*) from annotations group by type"
```

A bookmark must stay `bookmark` even though its `text` is `in <chapter>`, and a bookmark
with a note must stay `bookmark` too.

## Change 2 — authenticate the plugin API

Plugin files: `athenaeum_upload.lua` (`get_headers`) and `athenaeum_settings.lua` (new
setting, surfaced in `editServerSettings`).

```lua
local function get_headers(body)
  local headers = {
    ["Content-Type"] = "application/json",
    ["Content-Length"] = tostring(#body),
  }
  local token = G_reader_settings:readSetting("koinsight_token")
  if token then
    headers["Authorization"] = "Bearer " .. token
  end
  return headers
end
```

Add a token field to the config dialog next to the server URL, and store it with
`G_reader_settings:saveSetting("koinsight_token", token)`.

Server: require the token on `/api/plugin/*` when `ATHENAEUM_PASSWORD` is set, keep
`/login` and `/static/*` public. The token is HMAC-SHA256 over a fixed label keyed by
`ATHENAEUM_PASSWORD`, so it needs no storage, no migration and no settings page; changing
the password rotates it and forces a device reconfigure. Print it inside the container:

```sh
python -c "import hashlib,hmac,os;print(hmac.new(os.environ['ATHENAEUM_PASSWORD'].encode(),b'plugin',hashlib.sha256).hexdigest())"
```

The token is a bearer secret stored in KOReader's settings; plain HTTP over a home LAN is
the current transport.

**Rollout order matters:** install the fork and configure the token *before* enforcing it
server-side. Enforcing first breaks every sync from a 0.3.x device.

## Change 3 — version and payload validation

Landed: the floor is `0.3.2`, the first payload that carries `type`, and every annotation is
checked for a `bookmark`/`highlight`/`note` type before the database is touched.

- Keep the plugin version in the payload. Optionally add an integer `schema = 2` so a
  future payload change does not need a new plugin version.
- Server: parse the version with `try/except` and return 400. A version with three
  non-numeric parts still raises and returns 500.
- Still to do: validate the rest of the body shape (lists where lists are expected).

## Change 4 (optional) — device identity

`/api/plugin/device` is a deliberate stub. The fork already sends
`{id, model, version}`; a real registry could dedupe imports per device and allow
revoking one device's token. Not needed with a single reader.

## What we do not touch

- Stats payload, `db_reader.lua`, the upload flow and the endpoint paths stay upstream.
- Do not rename `/api/plugin/import`; the server depends on it.
- The `statistics.sqlite` file import is a separate path in `app/koreader.py` and is not
  part of this fork.

## Compatibility

| Plugin | Server | Result |
| --- | --- | --- |
| 0.3.2 | today | works |
| < 0.3.2 | today | 400, sync blocked, nothing written |
| 0.3.2 | token enforced | works once the token is configured |
| < 0.3.2 | token enforced | 400 before the token is even checked |

No coordinated release: the current server already reads `type`, and old servers ignore
unknown JSON fields.

## Maintenance

Watch upstream for changes to:

- `annotation_reader.lua` — the `cleanAnnotations` field list (where `type` goes).
- `upload.lua` — headers and the payload.
- `settings.lua` — the config dialog.
- `const.lua` — the version.

Any new upstream module needs the `athenaeum_` prefix and a matching `require`, or the two
plugins will share it through `package.loaded`.

Keep the diff under ~30 lines and record the upstream commit SHA the fork is based on in
its own README. If upstream ever sends `type` itself, drop Change 1 and keep the rest.

## Rollout checklist

1. Copy `athenaeum.koplugin/` into `koreader/plugins/`, leaving upstream in place, and
   point it at a scratch instance (`ATHENAEUM_DB=test.db`) rather than the production
   database.
2. Sync and check `type` counts as above.
3. Configure the token on the device and sync again.
4. Enable token enforcement on the server.
5. Keep the 0.3.2 zip for rollback. Earlier zips no longer sync: the floor rejects them.

## Non-goals

- Publishing the fork to a plugin registry.
- Changing KoInsight's own web app.
- Merging the manual and plugin type rules in the server: the payloads differ, and
  position is the only reliable signal for the plugin.
