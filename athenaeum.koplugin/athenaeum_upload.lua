local _ = require("gettext")
local callApi = require("athenaeum_call_api")
local InfoMessage = require("ui/widget/infomessage")
local JSON = require("json")
local AthenaeumDbReader = require("athenaeum_db_reader")
local AthenaeumAnnotationReader = require("athenaeum_annotation_reader")
local AthenaeumVocabReader = require("athenaeum_vocab_reader")
local AthenaeumSettings = require("athenaeum_settings")
local logger = require("logger")
local UIManager = require("ui/uimanager")
local const = require("athenaeum_const")

local API_UPLOAD_LOCATION = "/api/plugin/import"
-- Re-send window on top of the watermark: the server upserts everything,
-- so overlapping rows are free and this guards against the device clock
-- jumping backwards (e.g. after an NTP sync on resume).
local OVERLAP_S = 3600

local AthenaeumUpload = {}

local function get_headers(body, settings)
  local headers = {
    ["Content-Type"] = "application/json",
    ["Content-Length"] = tostring(#body),
  }
  local api_key = (settings or AthenaeumSettings:new()):getAPIKey()
  if api_key ~= "" then
    headers["X-API-Key"] = api_key
  end
  return headers
end

local function render_response_message(response, prefix, default_text)
  local text = prefix .. " " .. default_text
  if response ~= nil and response["message"] ~= nil then
    logger.dbg("[Athenaeum] API message received: ", JSON.encode(response))
    text = prefix .. " " .. response["message"]
  end

  UIManager:show(InfoMessage:new({
    text = _(text),
  }))
end

local function send_statistics_data(server_url, silent)
  local url = server_url .. API_UPLOAD_LOCATION
  local settings = AthenaeumSettings:new()
  local since = settings:getLastSync() - OVERLAP_S

  AthenaeumDbReader.flushStatistics()
  local books = AthenaeumDbReader.bookData()

  -- Get annotations from currently opened book
  local annotations = AthenaeumAnnotationReader.getAnnotationsByBook()

  local annotation_count = 0
  for _, book_annotations in pairs(annotations) do
    annotation_count = annotation_count + #book_annotations
  end

  local stats = AthenaeumDbReader.progressData(books, since)
  local vocab = AthenaeumVocabReader.vocabularyData(since)

  if #stats == 0 and #vocab == 0 and annotation_count == 0 then
    logger.info("[Athenaeum] Nothing changed since last sync, skipping upload")
    -- Nothing pending: move the watermark so the menu shows the check,
    -- but never stamp it for a server that has not received the history
    if not settings:serverChanged() then
      settings:setLastSync(os.time())
    end
    if not silent then
      UIManager:show(InfoMessage:new({ text = _("Nothing to sync."), timeout = 3 }))
    end
    return
  end

  if annotation_count > 0 then
    logger.info("[Athenaeum] Syncing", annotation_count, "annotations")
  end

  -- Only send metadata for books the delta touches: books with new stats,
  -- plus annotated ones (the server needs book metadata to attach
  -- annotations to, its annotations table references the book row).
  local touched = {}
  for _, row in ipairs(stats) do
    touched[row.book_md5] = true
  end
  for md5 in pairs(annotations) do
    touched[md5] = true
  end

  local delta_books = {}
  for _, book in ipairs(books) do
    if touched[book.md5] then
      delta_books[#delta_books + 1] = book
    end
  end

  local body = JSON.encode({
    stats = stats,
    books = delta_books,
    annotations = annotations,
    vocab = vocab,
    version = const.VERSION,
  })

  local ok, response = callApi("POST", url, get_headers(body, settings), body, nil, silent)

  if ok then
    settings:setLastSync(os.time())
    if annotation_count > 0 then
      return AthenaeumAnnotationReader.getCurrentDocument()
    end
  end

  if not silent then
    if ok then
      render_response_message(response, "Success:", "Data uploaded.")
    else
      render_response_message(response, "Error:", "Data upload failed.")
    end
  end
end

-- Record which sidecars are fully synced: unchanged ones keep their
-- previous mark, sent ones and parsed-but-empty ones get their current
-- mtime, books whose chunk failed stay unmarked so the next sync
-- retries them.
local function update_sidecar_cache(settings, cache, sidecar_mtimes, parsed_without_annotations, sent)
  local marked = {}
  for _, item in ipairs(parsed_without_annotations) do
    marked[item.file_path] = item.mtime
  end
  for file_path, mtime in pairs(sent) do
    marked[file_path] = mtime
  end
  local new_cache = {}
  for file_path, mtime in pairs(sidecar_mtimes) do
    if mtime and (cache[file_path] == mtime or marked[file_path]) then
      new_cache[file_path] = mtime
    end
  end
  settings:setSidecarCache(const.VERSION, new_cache)
end

-- Bulk sync all books with annotations, in batches to keep round trips
-- low without holding every book's annotations in memory at once
local CHUNK_SIZE = 25

-- synced_document: file path of the open book, whose annotations already
-- travelled in the statistics request of this same sync
local function bulk_sync_all_books(server_url, synced_document, progress_callback, silent)
  logger.info("[Athenaeum] Starting bulk sync of all books")

  local settings = AthenaeumSettings:new()
  local cache = settings:getSidecarCache(const.VERSION)

  -- Get the books whose annotations changed since the last successful sync
  local books_with_annotations, sidecar_mtimes, parsed_without_annotations =
    AthenaeumAnnotationReader.getAllBooksWithAnnotations(cache)

  -- Book file paths whose annotations were accepted by the server
  local sent = {}

  -- The open book cannot be skipped by the mtime cache, our own flush
  -- rewrites its sidecar on every sync: drop it here instead, its
  -- annotations were just sent by the statistics request
  if synced_document then
    local pending = {}
    for _, info in ipairs(books_with_annotations) do
      if info.file_path == synced_document then
        sent[info.file_path] = info.mtime
      else
        pending[#pending + 1] = info
      end
    end
    books_with_annotations = pending
  end

  if #books_with_annotations == 0 then
    logger.info("[Athenaeum] No new annotations found")
    update_sidecar_cache(settings, cache, sidecar_mtimes, parsed_without_annotations, sent)
    if progress_callback then
      progress_callback({
        phase = "complete",
        total = 0,
        success = 0,
        failed = 0,
        -- An empty cache means nothing was synced yet: no annotations
        -- exist, otherwise they are all already up to date
        message = next(cache) == nil
            and "No books with annotations found in reading history"
          or "Nothing new since the last sync",
      })
    end
    return
  end

  local total_books = #books_with_annotations
  local url = server_url .. API_UPLOAD_LOCATION
  local success_count = 0
  local failed_count = 0

  logger.info("[Athenaeum] Found", total_books, "books to sync")

  for chunk_start = 1, total_books, CHUNK_SIZE do
    local chunk_end = math.min(chunk_start + CHUNK_SIZE - 1, total_books)

    -- One request carries a batch of books plus their annotations.
    -- The server needs each book's metadata alongside its annotations:
    -- its annotations table references the book row.
    local books = {}
    local annotations_by_book = {}
    for i = chunk_start, chunk_end do
      local book_info = books_with_annotations[i]
      books[#books + 1] = book_info.book_metadata
      -- The map is keyed by md5: two copies of the same book (same
      -- content, different files) must not overwrite each other
      local merged = annotations_by_book[book_info.md5] or {}
      local cleaned =
        AthenaeumAnnotationReader.cleanAnnotations(book_info.annotations, book_info.total_pages)
      for _, annotation in ipairs(cleaned) do
        merged[#merged + 1] = annotation
      end
      annotations_by_book[book_info.md5] = merged
    end

    if progress_callback then
      progress_callback({
        phase = "syncing",
        current = chunk_end,
        total = total_books,
      })
    end

    local body = JSON.encode({
      stats = {}, -- stats were already synced by send_statistics_data
      books = books,
      annotations = annotations_by_book,
      version = const.VERSION,
    })

    local ok = callApi("POST", url, get_headers(body, settings), body, nil, silent)

    if ok then
      success_count = success_count + (chunk_end - chunk_start + 1)
      for i = chunk_start, chunk_end do
        local book_info = books_with_annotations[i]
        sent[book_info.file_path] = book_info.mtime
      end
    else
      failed_count = failed_count + (chunk_end - chunk_start + 1)
      logger.err(
        string.format("[Athenaeum] Failed to sync books %d-%d", chunk_start, chunk_end)
      )
    end
  end

  update_sidecar_cache(settings, cache, sidecar_mtimes, parsed_without_annotations, sent)

  logger.info(
    string.format(
      "[Athenaeum] Bulk sync complete: %d/%d books synced successfully, %d failed",
      success_count,
      total_books,
      failed_count
    )
  )

  -- Report completion
  if progress_callback then
    progress_callback({
      phase = "complete",
      total = total_books,
      success = success_count,
      failed = failed_count,
    })
  end
end

-- Sync the current book plus every book whose annotations changed
-- since the last sync (the ones read and closed before suspending)
function AthenaeumUpload.syncCurrentBook(server_url, silent)
  if silent == nil then
    silent = false
  end
  if server_url == nil or server_url == "" then
    UIManager:show(InfoMessage:new({
      text = _("Please configure the server URL first."),
    }))
    return
  end

  local synced_document = send_statistics_data(server_url, silent)
  bulk_sync_all_books(server_url, synced_document, nil, silent)
end

-- Sync all books (stats + all book annotations)
function AthenaeumUpload.syncAllBooks(server_url, progress_callback)
  if server_url == nil or server_url == "" then
    UIManager:show(InfoMessage:new({
      text = _("Please configure the server URL first."),
    }))
    return
  end

  -- First, sync all statistics data from the database
  -- This includes all reading progress (page_stat_data) and book metadata
  local synced_document = send_statistics_data(server_url, true) -- silent

  -- Then, sync the annotations of the remaining books
  bulk_sync_all_books(server_url, synced_document, progress_callback)
end

return AthenaeumUpload
