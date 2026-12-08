-- Drives the real athenaeum_upload sync logic with stubbed KOReader modules.

local here = (arg[0] or "."):match("^(.*)[/\\][^/\\]*$") or "."
local PLUGIN_DIR = here .. "/../../athenaeum.koplugin"
package.path = PLUGIN_DIR .. "/?.lua;" .. here .. "/?.lua;" .. package.path

local sidecars = {}   -- sidecar path -> settings table
local mtimes = {}     -- sidecar path -> mtime
local settings_store = {} -- settings file path -> { key = value }
local api_calls = {}  -- recorded callApi invocations
local api_should_fail = false
local progress_events = {}

local function preload(name, fn) package.preload[name] = fn end

preload("gettext", function()
  return setmetatable({}, { __call = function(_, s) return s end })
end)

preload("logger", function()
  local logger = {}
  for _, level in ipairs({ "dbg", "info", "warn", "err" }) do
    logger[level] = function() end
  end
  return logger
end)

preload("docsettings", function()
  return {
    findSidecarFile = function(_, file) return file .. ".sdr" end,
    openSettingsFile = function(path)
      return {
        readSetting = function(_, key)
          local data = sidecars[path]
          return data and data[key] or nil
        end,
      }
    end,
  }
end)

preload("libs/libkoreader-lfs", function()
  return {
    attributes = function(path, what)
      if what == "modification" then return mtimes[path] end
      return "file"
    end,
  }
end)

preload("datastorage", function()
  return { getSettingsDir = function() return "/tmp/ath_test" end }
end)

preload("luasettings", function()
  local LuaSettings = {}
  function LuaSettings.open(path)
    return {
      readSetting = function(_, key, default)
        local data = settings_store[path]
        if data and data[key] ~= nil then return data[key] end
        return default
      end,
      saveSetting = function(_, key, value)
        settings_store[path] = settings_store[path] or {}
        settings_store[path][key] = value
      end,
      flush = function() end,
    }
  end
  return LuaSettings
end)

preload("ui/uimanager", function()
  return { show = function() end, close = function() end, nextTick = function(f) f() end }
end)
preload("ui/widget/infomessage", function()
  return { new = function(_, t) return t end }
end)
preload("ui/bidi", function() return {} end)
preload("ui/widget/inputdialog", function() return { new = function() end } end)
preload("ui/widget/menu", function() return {} end)

preload("json", function()
  return {
    encode = function(v) return v end,
    decode = function(v) return v end,
  }
end)

preload("athenaeum_call_api", function()
  return function(method, url, headers, body)
    local call = { books = body.books, annotations = body.annotations, stats = body.stats }
    api_calls[#api_calls + 1] = call
    if api_should_fail then
      return false, "http_error"
    end
    return true, { message = "ok" }
  end
end)

preload("athenaeum_db_reader", function()
  return {
    flushStatistics = function() end,
    bookData = function() return {} end,
    progressData = function() return {} end,
  }
end)
preload("athenaeum_vocab_reader", function()
  return { vocabularyData = function() return {} end }
end)

local readerui = {}
preload("apps/reader/readerui", function() return readerui end)

local readhistory = { hist = {} }
preload("readhistory", function() return readhistory end)

local upload = require("athenaeum_upload")
local const = require("athenaeum_const")
local Settings = require("athenaeum_settings")

local failures = 0
local function check(name, cond)
  if cond then
    print("PASS " .. name)
  else
    print("FAIL " .. name)
    failures = failures + 1
  end
end

local function make_annotation(name)
  return {
    datetime = "2024-01-01 10:00:00",
    drawer = "lighten",
    text = "text " .. name,
    note = "note " .. name,
    pageno = 5,
    page = "5",
    chapter = "ch",
  }
end

-- Three books with sidecars, one deleted (dim)
local books = {
  { file = "/books/a.epub", dim = false },
  { file = "/books/b.epub", dim = false },
  { file = "/books/c.epub", dim = false },
  { file = "/books/gone.epub", dim = true },
}
readhistory.hist = books

sidecars["/books/a.epub.sdr"] = {
  partial_md5_checksum = "md5a",
  annotations = { make_annotation("a") },
  doc_pages = 100,
  doc_props = { title = "Book A", authors = "Author A" },
  stats = { highlights = 1, notes = 1 },
}
sidecars["/books/b.epub.sdr"] = {
  partial_md5_checksum = "md5b",
  doc_pages = 50,
  doc_props = { title = "Book B", authors = "Author B" },
  stats = {},
}
sidecars["/books/c.epub.sdr"] = {
  partial_md5_checksum = "md5c",
  annotations = { make_annotation("c1"), make_annotation("c2") },
  doc_pages = 200,
  doc_props = { title = "Book C", authors = "Author C" },
  stats = { highlights = 2 },
}
mtimes["/books/a.epub.sdr"] = 100
mtimes["/books/b.epub.sdr"] = 100
mtimes["/books/c.epub.sdr"] = 100

local function progress(ev) progress_events[#progress_events + 1] = ev end

-- 1. Fresh sync: A and C have annotations, B does not, gone is dim
upload.syncAllBooks("http://server", progress)

local settings = Settings:new()
check("1: one annotation request sent", #api_calls == 1)
check("1: both annotated books in one request",
  #api_calls[1].books == 2
  and api_calls[1].books[1].md5 == "md5a"
  and api_calls[1].books[2].md5 == "md5c")
check("1: annotations grouped by md5",
  #api_calls[1].annotations["md5a"] == 1 and #api_calls[1].annotations["md5c"] == 2)
check("1: complete success", progress_events[#progress_events].success == 2
  and progress_events[#progress_events].failed == 0)
local cache = settings:getSidecarCache(const.VERSION)
check("1: cache marks all three sidecars",
  cache["/books/a.epub"] == 100
  and cache["/books/b.epub"] == 100
  and cache["/books/c.epub"] == 100)

-- 2. Nothing changed: no requests, cache survives
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://server", progress)
check("2: no requests when nothing changed", #api_calls == 0)
check("2: reports zero books", progress_events[#progress_events].total == 0)
check("2: message says nothing changed", progress_events[#progress_events].message == "Nothing new since the last sync")
cache = settings:getSidecarCache(const.VERSION)
check("2: cache still marks all three sidecars",
  cache["/books/a.epub"] == 100
  and cache["/books/b.epub"] == 100
  and cache["/books/c.epub"] == 100)

-- 3. Book C's sidecar changed: only C is re-synced
mtimes["/books/c.epub.sdr"] = 200
sidecars["/books/c.epub.sdr"].annotations[3] = make_annotation("c3")
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://server", progress)
check("3: one request for the changed book", #api_calls == 1 and api_calls[1].books[1].md5 == "md5c")
check("3: three annotations sent", #api_calls[1].annotations["md5c"] == 3)
cache = settings:getSidecarCache(const.VERSION)
check("3: cache updated for c, others untouched",
  cache["/books/c.epub"] == 200
  and cache["/books/a.epub"] == 100
  and cache["/books/b.epub"] == 100)

-- 4. Book A changed but the server is down: A must stay unmarked for retry
mtimes["/books/a.epub.sdr"] = 150
api_should_fail = true
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://server", progress)
check("4: failure reported", progress_events[#progress_events].failed == 1
  and progress_events[#progress_events].success == 0)
cache = settings:getSidecarCache(const.VERSION)
check("4: failed book not marked", cache["/books/a.epub"] == nil)
check("4: others keep their marks",
  cache["/books/b.epub"] == 100 and cache["/books/c.epub"] == 200)

-- 5. Server is back: A is retried and marked
api_should_fail = false
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://server", progress)
check("5: failed book retried", #api_calls == 1 and api_calls[1].books[1].md5 == "md5a")
cache = settings:getSidecarCache(const.VERSION)
check("5: cache restored for a",
  cache["/books/a.epub"] == 150
  and cache["/books/b.epub"] == 100
  and cache["/books/c.epub"] == 200)

-- 6. Pointing the plugin at another server must re-send everything
settings:setServerURL("http://other")
check("6: watermark reset on server change", settings:getLastSync() == 0)
check("6: sidecar cache reset on server change",
  next(settings:getSidecarCache(const.VERSION)) == nil)
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://other", progress)
check("6: full annotations re-sent to the new server",
  #api_calls == 1 and #api_calls[1].books == 2)
check("6: new server stamped once synced", settings:getSidecarCache(const.VERSION)["/books/a.epub"] == 150)

-- 7. Manual reset (server restored from backup) re-parses everything
settings:resetSyncState()
check("7: watermark cleared by reset", settings:getLastSync() == 0)
check("7: cache cleared by reset", next(settings:getSidecarCache(const.VERSION)) == nil)
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://other", progress)
check("7: everything re-sent after reset", #api_calls == 1 and #api_calls[1].books == 2)

-- 8. Unchanged again after the reset: back to zero work
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://other", progress)
check("8: no requests once synced again", #api_calls == 0)

-- 9. Two copies of the same book (same md5) in one chunk keep both sets
readhistory.hist[#readhistory.hist + 1] = { file = "/books/a-copy.epub", dim = false }
sidecars["/books/a-copy.epub.sdr"] = {
  partial_md5_checksum = "md5a",
  annotations = { make_annotation("copy-of-a") },
  doc_pages = 100,
  doc_props = { title = "Book A", authors = "Author A" },
  stats = { highlights = 1 },
}
mtimes["/books/a-copy.epub.sdr"] = 500
mtimes["/books/a.epub.sdr"] = 400 -- both copies changed, same chunk
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://other", progress)
check("9: both copies in one request", #api_calls == 1 and #api_calls[1].books == 2)
check("9: duplicate md5 keeps both annotation sets",
  #api_calls[1].annotations["md5a"] == 2)
check("9: both copies marked as synced",
  settings:getSidecarCache(const.VERSION)["/books/a.epub"] == 400
  and settings:getSidecarCache(const.VERSION)["/books/a-copy.epub"] == 500)

-- 10. Open book already sent by the stats request: bulk skips its chunk
mtimes["/books/c.epub.sdr"] = 900
local c_sidecar = sidecars["/books/c.epub.sdr"]
readerui.instance = {
  document = { file = "/books/c.epub", getPageCount = function() return c_sidecar.doc_pages end },
  doc_settings = {
    readSetting = function(_, key) return c_sidecar[key] end,
    flush = function() end,
  },
}
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://other", progress)
check("10: only the stats request carries the open book",
  #api_calls == 1 and #api_calls[1].annotations["md5c"] == 3)
check("10: no separate chunk for the open book",
  progress_events[#progress_events].total == 0)
check("10: open book marked as synced",
  settings:getSidecarCache(const.VERSION)["/books/c.epub"] == 900)

-- 11. Read + annotate after a sync with the open book: changes still travel
c_sidecar.annotations[4] = make_annotation("c4")
c_sidecar.annotations[5] = make_annotation("c5")
mtimes["/books/c.epub.sdr"] = 1000
api_calls = {}
progress_events = {}
upload.syncAllBooks("http://other", progress)
check("11: new annotations of the open book are sent",
  #api_calls == 1 and #api_calls[1].annotations["md5c"] == 5)
check("11: still no duplicate chunk for the open book",
  progress_events[#progress_events].total == 0)
check("11: open book re-marked with the new mtime",
  settings:getSidecarCache(const.VERSION)["/books/c.epub"] == 1000)

-- 12. Suspend sync sends a book annotated and closed before suspending
mtimes["/books/a.epub.sdr"] = 1300
api_calls = {}
upload.syncCurrentBook("http://other", true)
check("12: closed book sent on suspend",
  #api_calls == 2 and #api_calls[2].books == 1 and api_calls[2].books[1].md5 == "md5a")
check("12: open book still only in the stats request",
  #api_calls[1].annotations["md5c"] == 5 and api_calls[2].annotations["md5a"] ~= nil)
check("12: closed book marked as synced",
  settings:getSidecarCache(const.VERSION)["/books/a.epub"] == 1300)

-- 13. Suspend with nothing changed sends no annotation chunk
api_calls = {}
upload.syncCurrentBook("http://other", true)
check("13: only the stats request on an idle suspend", #api_calls == 1)

-- 14. An idle sync still moves the watermark so the menu shows the check
local before = settings:getLastSync()
upload.syncCurrentBook("http://other", true)
check("14: idle sync advances the last sync time", settings:getLastSync() >= before)

print(failures == 0 and "ALL PASS" or (failures .. " FAILURES"))
os.exit(failures == 0 and 0 or 1)
