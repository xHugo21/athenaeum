local SQ3 = require("lua-ljsqlite3/init")
local DataStorage = require("datastorage")
local logger = require("logger")

local db_location = DataStorage:getSettingsDir() .. "/statistics.sqlite3"

local AthenaeumDbReader = {}

-- Live page count of the currently opened book, resolved once per sync.
-- The statistics DB can hold a stale count after a reflow; the open document
-- is the authority while it is open. No DB access needed.
function AthenaeumDbReader.currentDocumentPages()
  local ok, ReaderUI = pcall(require, "apps/reader/readerui")
  local ui = ok and ReaderUI and ReaderUI.instance
  if not (ui and ui.document and ui.doc_settings) then
    return nil, nil
  end
  local md5 = ui.doc_settings:readSetting("partial_md5_checksum")
  if not md5 then
    return nil, nil
  end
  return md5, ui.document:getPageCount()
end

-- Flush the open book's in-memory statistics so DB reads below see them
function AthenaeumDbReader.flushStatistics()
  local ok, ReaderUI = pcall(require, "apps/reader/readerui")
  local ui = ok and ReaderUI and ReaderUI.instance
  if ui and ui.statistics and ui.statistics.is_doc then
    local ok_flush, err = pcall(function() ui.statistics:insertDB() end)
    if ok_flush then
      logger.info("[Athenaeum] Flushed statistics to DB before sync")
    else
      logger.warn("[Athenaeum] Failed to flush statistics to DB: " .. tostring(err))
    end
  end
end

function AthenaeumDbReader.bookData()
  local live_md5, live_pages = AthenaeumDbReader.currentDocumentPages()
  local conn = SQ3.open(db_location)
  local result, rows = conn:exec("SELECT * FROM book")
  local books = {}

  for i = 1, rows do
    local book_md5 = result[10][i]
    local pages = tonumber(result[7][i])

    if book_md5 == live_md5 and live_pages then
      logger.info(
        string.format("[Athenaeum] Using live page count for book %s: %d", book_md5, live_pages)
      )
      pages = live_pages
    end

    books[#books + 1] = {
      id = tonumber(result[1][i]),
      title = result[2][i],
      authors = result[3][i],
      notes = tonumber(result[4][i]),
      last_open = tonumber(result[5][i]),
      highlights = tonumber(result[6][i]),
      pages = pages,
      series = result[8][i],
      language = result[9][i],
      md5 = book_md5,
      total_read_time = tonumber(result[11][i]),
      total_read_pages = tonumber(result[12][i]),
    }
  end

  conn:close()
  return books
end

function AthenaeumDbReader.progressData(books, since)
  books = books or AthenaeumDbReader.bookData()

  local md5_by_id = {}
  for _, book in ipairs(books) do
    md5_by_id[book.id] = book.md5
  end

  local query = "SELECT * FROM page_stat_data"
  if since then
    query = query .. string.format(" WHERE start_time >= %d", since)
  end

  local conn = SQ3.open(db_location)
  local result, rows = conn:exec(query)
  local stats = {}

  for i = 1, rows do
    local book_md5 = md5_by_id[tonumber(result[1][i])]

    if book_md5 == nil then
      logger.warn("[Athenaeum] Stats row references unknown book id: " .. tostring(result[1][i]))
    else
      stats[#stats + 1] = {
        page = tonumber(result[2][i]),
        start_time = tonumber(result[3][i]),
        duration = tonumber(result[4][i]),
        total_pages = tonumber(result[5][i]),
        book_md5 = book_md5,
      }
    end
  end

  conn:close()
  return stats
end

return AthenaeumDbReader
