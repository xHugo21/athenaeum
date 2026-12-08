-- Drives the real athenaeum_update against a stubbed GitHub API.

local here = (arg[0] or "."):match("^(.*)[/\\][^/\\]*$") or "."
local PLUGIN_DIR = here .. "/../../athenaeum.koplugin"
package.path = PLUGIN_DIR .. "/?.lua;" .. here .. "/?.lua;" .. package.path

local pages = {}       -- url -> { body = <string>, decoded = <table>, headers = <table> }
local bodies = {}      -- body string -> decoded table
local requested = {}   -- ordered list of requested urls
local shown = {}       -- UI widgets shown (InfoMessage / ConfirmBox payloads)

local function preload(name, fn) package.preload[name] = fn end

preload("logger", function()
  local logger = {}
  for _, level in ipairs({ "dbg", "info", "warn", "err" }) do
    logger[level] = function() end
  end
  return logger
end)

preload("gettext", function()
  return setmetatable({}, { __call = function(_, s) return s end })
end)

preload("ffi/util", function()
  return {
    template = function(s, ...)
      local args = { ... }
      return (s:gsub("%%(%d+)", function(index)
        return tostring(args[tonumber(index)] or "")
      end))
    end,
    purgeDir = function() end,
  }
end)

preload("datastorage", function()
  return { getDataDir = function() return "/tmp/athenaeum-plugin-test/data" end }
end)

preload("json", function()
  return {
    decode = function(body)
      return bodies[body]
    end,
  }
end)

preload("socketutil", function()
  return {
    LARGE_BLOCK_TIMEOUT = 1,
    LARGE_TOTAL_TIMEOUT = 1,
    set_timeout = function() end,
    reset_timeout = function() end,
  }
end)

preload("ltn12", function()
  return {
    sink = {
      table = function(t) return function(chunk) t[#t + 1] = chunk; return 1 end end,
      file = function() return function() return 1 end end,
    },
  }
end)

local function transport()
  return {
    request = function(req)
      requested[#requested + 1] = req.url
      local page = pages[req.url]
      if not page then
        return 1, 404, {}, "HTTP/1.1 404 Not Found"
      end
      req.sink(page.body)
      return 1, 200, page.headers or {}, "HTTP/1.1 200 OK"
    end,
  }
end

preload("socket/http", transport)
preload("socket.http", transport)
preload("ssl.https", transport)

preload("ui/trapper", function()
  return {
    dismissableRunInSubprocess = function(_, func) return true, func() end,
  }
end)

preload("ui/network/manager", function()
  local NetworkMgr = {}
  function NetworkMgr:runWhenConnected(func) func() end
  NetworkMgr.runWhenOnline = NetworkMgr.runWhenConnected
  return NetworkMgr
end)

preload("ui/widget/confirmbox", function()
  return { new = function(_, t) shown[#shown + 1] = { kind = "confirm", text = t.text }; return t end }
end)
preload("ui/widget/infomessage", function()
  return { new = function(_, t) shown[#shown + 1] = { kind = "info", text = t.text }; return t end }
end)
preload("ui/uimanager", function()
  return { show = function() end, close = function() end, restartKOReader = function() end }
end)

package.path = PLUGIN_DIR .. "/?.lua;" .. package.path
local update = require("athenaeum_update")

local failures = 0
local function check(name, cond)
  if cond then
    print("PASS " .. name)
  else
    print("FAIL " .. name)
    failures = failures + 1
  end
end

local FIRST_PAGE = "https://api.github.com/repos/xHugo21/athenaeum/releases?per_page=100"
local SECOND_PAGE = "https://api.github.com/repos/xHugo21/athenaeum/releases?per_page=100&page=2"

local function release(tag, with_asset, extra)
  local r = { tag_name = tag, draft = false, prerelease = false, assets = {} }
  if with_asset then
    r.assets = { { name = "athenaeum.koplugin.zip", browser_download_url = tag .. ".zip" } }
  end
  for k, v in pairs(extra or {}) do
    r[k] = v
  end
  return r
end

local function set_page(url, releases, next_url)
  local headers = {}
  if next_url then
    headers.Link = '<' .. next_url .. '>; rel="next", <' .. next_url .. '>; rel="last"'
  end
  local body = "body:" .. url
  pages[url] = { body = body, decoded = releases, headers = headers }
  bodies[body] = releases
end

local function run()
  requested = {}
  shown = {}
  update.checkForUpdates()
end

-- 1. First page is all app releases: follow the next link to find the plugin
set_page(FIRST_PAGE, {
  release("v0.3.2"), release("v0.3.1"), release("v0.3.0"),
}, SECOND_PAGE)
set_page(SECOND_PAGE, { release("plugin-v999.0.0", true) })
run()
check("1: followed the next page", #requested == 2 and requested[2] == SECOND_PAGE)
check("1: offered the plugin release found on page 2",
  shown[1] and shown[1].kind == "confirm" and shown[1].text:find("999.0.0", 1, true) ~= nil)

-- 2. Plugin release on the first page: no extra request
set_page(FIRST_PAGE, { release("plugin-v999.0.0", true), release("v0.3.2") })
run()
check("2: single request", #requested == 1)
check("2: offered the newest plugin release", shown[1] and shown[1].kind == "confirm"
  and shown[1].text:find("999.0.0", 1, true) ~= nil)

-- 3. Plugin release present but without the package asset is ignored
set_page(FIRST_PAGE, { release("plugin-v999.1.0", false), release("plugin-v999.0.0", true) })
run()
check("3: skipped the release without the package", shown[1] and shown[1].kind == "confirm"
  and shown[1].text:find("999.0.0", 1, true) ~= nil)

-- 4. Prereleases are ignored
set_page(FIRST_PAGE, {
  release("plugin-v999.1.0", true, { prerelease = true }),
  release("plugin-v999.0.0", true),
})
run()
check("4: ignored the prerelease", shown[1] and shown[1].text:find("999.0.0", 1, true) ~= nil)

-- 5. Nothing newer anywhere: report up to date, no extra page walked
set_page(FIRST_PAGE, { release("plugin-v0.0.1", true), release("v0.3.2") })
run()
check("5: reported up to date", #requested == 1 and shown[1] and shown[1].kind == "info"
  and shown[1].text:find("up to date", 1, true) ~= nil)

-- 6. No plugin release and no further pages
set_page(FIRST_PAGE, { release("v0.3.2") })
run()
check("6: reported no plugin release", shown[1] and shown[1].kind == "info"
  and shown[1].text:find("athenaeum.koplugin.zip", 1, true) ~= nil)

-- 7. Page cap: three pages of app releases stop the walk
local THIRD = FIRST_PAGE .. "&page=3"
local FOURTH = FIRST_PAGE .. "&page=4"
set_page(FIRST_PAGE, { release("v0.3.2") }, SECOND_PAGE)
set_page(SECOND_PAGE, { release("v0.3.1") }, THIRD)
set_page(THIRD, { release("v0.3.0") }, FOURTH)
set_page(FOURTH, { release("plugin-v999.0.0", true) })
run()
check("7: stopped at the page cap", #requested == 3 and shown[1] and shown[1].kind == "info"
  and shown[1].text:find("athenaeum.koplugin.zip", 1, true) ~= nil)

print(failures == 0 and "ALL PASS" or (failures .. " FAILURES"))
os.exit(failures == 0 and 0 or 1)
