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

  local ok, response = callApi("POST", url, get_headers(body, settings), body)

  if ok then
    settings:setLastSync(os.time())
  end

  if not silent then
    if ok then
      render_response_message(response, "Success:", "Data uploaded.")
    else
      render_response_message(response, "Error:", "Data upload failed.")
    end
  end
end

-- Send annotations for a specific book
local function send_book_annotations(server_url, book_md5, annotations, total_pages, book_metadata)
  local url = server_url .. API_UPLOAD_LOCATION

  -- Clean up annotations for JSON serialization
  local cleaned_annotations = AthenaeumAnnotationReader.cleanAnnotations(annotations, total_pages)

  -- Use provided book metadata instead of querying database
  -- This allows bulk sync to work even if book isn't in statistics DB yet
  local book_to_send = book_metadata

  -- Fallback: try to get from statistics database if metadata not provided
  if not book_to_send then
    local all_books = AthenaeumDbReader.bookData()
    for _, book in ipairs(all_books) do
      if book.md5 == book_md5 then
        book_to_send = book
        break
      end
    end
  end

  -- WARN: We MUST have book metadata to send annotations
  -- The server has a foreign key constraint: annotations.book_md5 -> book.md5
  -- If we don't send book data, annotation insert will fail
  if not book_to_send then
    logger.err(
      "[Athenaeum] Cannot sync annotations for book " .. book_md5 .. ": no book metadata available"
    )
    return false, { error = "No book metadata available" }
  end

  -- Create minimal payload
  local annotations_by_book = {}
  annotations_by_book[book_md5] = cleaned_annotations

  local body = {
    stats = {}, -- empty stats on annotations sync path, handled server side
    books = { book_to_send }, -- Always send book metadata for FK constraint
    annotations = annotations_by_book,
    version = const.VERSION,
  }

  body = JSON.encode(body)
  return callApi("POST", url, get_headers(body), body)
end

-- Bulk sync all books with annotations
local function bulk_sync_all_books(server_url, progress_callback)
  logger.info("[Athenaeum] Starting bulk sync of all books")

  -- Get all books with annotations from reading history
  local books_with_annotations = AthenaeumAnnotationReader.getAllBooksWithAnnotations()

  if #books_with_annotations == 0 then
    logger.info("[Athenaeum] No books with annotations found")
    if progress_callback then
      progress_callback({
        phase = "complete",
        total = 0,
        success = 0,
        failed = 0,
        message = "No books with annotations found",
      })
    end
    return
  end

  logger.info("[Athenaeum] Found", #books_with_annotations, "books to sync")

  local total_books = #books_with_annotations
  local success_count = 0
  local failed_count = 0

  -- Sync each book one by one
  for i, book_info in ipairs(books_with_annotations) do
    logger.info(
      string.format(
        "[Athenaeum] Syncing book %d/%d (MD5: %s, %d annotations)",
        i,
        total_books,
        book_info.md5,
        book_info.annotation_count
      )
    )

    -- Report progress
    if progress_callback then
      progress_callback({
        phase = "syncing",
        current = i,
        total = total_books,
        book_md5 = book_info.md5,
        annotation_count = book_info.annotation_count,
      })
    end

    -- Send annotations for this book
    local ok, response = send_book_annotations(
      server_url,
      book_info.md5,
      book_info.annotations,
      book_info.total_pages,
      book_info.book_metadata -- Pass metadata from sidecar
    )

    if ok then
      success_count = success_count + 1
      logger.info("[Athenaeum] Successfully synced book:", book_info.md5)
    else
      failed_count = failed_count + 1
      logger.err("[Athenaeum] Failed to sync book:", book_info.md5)
    end

    -- Small delay between requests to avoid overwhelming the server
    -- and to allow UI to update
    if i < total_books then
      UIManager:nextTick(function() end)
    end
  end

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

-- Sync current book only (stats + current book annotations)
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

  send_statistics_data(server_url, silent)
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
  send_statistics_data(server_url, true) -- silent

  -- Then, sync all annotations for all books
  bulk_sync_all_books(server_url, progress_callback)
end

return AthenaeumUpload
