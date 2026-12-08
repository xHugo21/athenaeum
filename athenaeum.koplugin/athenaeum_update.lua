local ConfirmBox = require("ui/widget/confirmbox")
local DataStorage = require("datastorage")
local InfoMessage = require("ui/widget/infomessage")
local JSON = require("json")
local NetworkMgr = require("ui/network/manager")
local SocketHttp = require("socket/http")
local Trapper = require("ui/trapper")
local UIManager = require("ui/uimanager")
local logger = require("logger")
local ltn12 = require("ltn12")
local socketutil = require("socketutil")
local util = require("ffi/util")
local _ = require("gettext")
local T = util.template

local PLUGIN_DIR = (debug.getinfo(1, "S").source or ""):match("@?(.*)/[^/]*$") or "."
local REPO = "xHugo21/athenaeum"
local ASSET = "athenaeum.koplugin.zip"
local RELEASE_TAG_PATTERN = "^plugin%-v(.+)$"
-- App releases share the releases list, so a single page of it can be all
-- app releases: walk the pages instead of trusting the newest 20 entries
local PER_PAGE = 100
local MAX_PAGES = 3
local TMP_DIR = DataStorage:getDataDir() .. "/athenaeum_update"
local TMP_ZIP = TMP_DIR .. ".zip"

local function installedVersion()
  local ok, const = pcall(dofile, PLUGIN_DIR .. "/athenaeum_const.lua")
  return ok and const and const.VERSION or "0"
end

local function fileExists(path)
  local file = io.open(path, "r")
  if not file then
    return false
  end
  file:close()
  return true
end

local function isNewer(a, b)
  local function parts(v)
    local t = {}
    for n in tostring(v):gsub("^v", ""):gmatch("%d+") do
      t[#t + 1] = tonumber(n)
    end
    return t
  end
  local pa, pb = parts(a), parts(b)
  for i = 1, math.max(#pa, #pb) do
    local x, y = pa[i] or 0, pb[i] or 0
    if x ~= y then
      return x > y
    end
  end
  return false
end

local function httpGet(url, dest_path, depth)
  depth = depth or 0
  if depth > 5 then
    return nil, "too many redirects"
  end
  local body = {}
  local file
  if dest_path then
    file = io.open(dest_path, "wb")
    if not file then
      return nil, "cannot write " .. dest_path
    end
  end
  local requester = url:match("^https:") and require("ssl.https") or SocketHttp
  socketutil:set_timeout(socketutil.LARGE_BLOCK_TIMEOUT, socketutil.LARGE_TOTAL_TIMEOUT)
  local ok, code, headers = requester.request({
    url = url,
    headers = { ["User-Agent"] = "athenaeum-updater" },
    sink = file and ltn12.sink.file(file) or ltn12.sink.table(body),
    redirect = false,
  })
  socketutil:reset_timeout()
  if not ok then
    return nil, tostring(code)
  end
  code = tonumber(code)
  local location = headers and (headers.location or headers.Location)
  if code >= 300 and code < 400 and location then
    return httpGet(require("socket.url").absolute(url, location), dest_path, depth + 1)
  end
  if code ~= 200 then
    return nil, "HTTP " .. tostring(code)
  end
  return dest_path and true or table.concat(body), nil, headers
end

local function nextPageUrl(headers)
  local link = headers and (headers.link or headers.Link)
  if not link then
    return nil
  end
  for url, rel in link:gmatch('<([^>]+)>%s*;%s*rel="([^"]+)"') do
    if rel == "next" then
      return url
    end
  end
  return nil
end

local function fetchLatest()
  local url = "https://api.github.com/repos/" .. REPO .. "/releases?per_page=" .. PER_PAGE
  local page = 0
  while url and page < MAX_PAGES do
    page = page + 1
    local body, err, headers = httpGet(url)
    if not body then
      return { error = tostring(err) }
    end
    local ok, releases = pcall(JSON.decode, body)
    if not ok or type(releases) ~= "table" then
      return { error = _("the release info could not be read") }
    end
    for _, release in ipairs(releases) do
      local version = type(release) == "table" and release.tag_name and release.tag_name:match(RELEASE_TAG_PATTERN)
      if version and not release.draft and not release.prerelease then
        for _, asset in ipairs(release.assets or {}) do
          if asset.name == ASSET then
            return { version = version, url = asset.browser_download_url }
          end
        end
      end
    end
    url = nextPageUrl(headers)
  end
  return { error = T(_("no release has %1"), ASSET) }
end

local function shellQuote(path)
  return "'" .. path:gsub("'", "'\\''") .. "'"
end

local function extract(zip, dest)
  local status = os.execute(string.format(
    "mkdir -p %s && unzip -o -q %s -d %s >/dev/null 2>&1",
    shellQuote(dest),
    shellQuote(zip),
    shellQuote(dest)
  ))
  if status == 0 or status == true then
    return nil
  end
  return _("unzip failed")
end

local function applyUpdate(url)
  util.purgeDir(TMP_DIR)
  os.remove(TMP_ZIP)
  local downloaded, err = httpGet(url, TMP_ZIP)
  if not downloaded then
    os.remove(TMP_ZIP)
    return T(_("download failed: %1"), tostring(err))
  end
  local extract_err = extract(TMP_ZIP, TMP_DIR)
  os.remove(TMP_ZIP)
  local new_plugin = TMP_DIR .. "/athenaeum.koplugin"
  if not fileExists(new_plugin .. "/main.lua") then
    util.purgeDir(TMP_DIR)
    return T(_("the package could not be unpacked: %1"), extract_err or _("main.lua is missing"))
  end
  local backup = PLUGIN_DIR .. ".bak"
  util.purgeDir(backup)
  if not os.rename(PLUGIN_DIR, backup) then
    util.purgeDir(TMP_DIR)
    return _("the plugin folder could not be backed up")
  end
  if not os.rename(new_plugin, PLUGIN_DIR) then
    os.rename(backup, PLUGIN_DIR)
    util.purgeDir(TMP_DIR)
    return _("the update could not be installed")
  end
  util.purgeDir(TMP_DIR)
  util.purgeDir(backup)
  return true
end

local M = {}

function M.cleanLeftovers()
  util.purgeDir(TMP_DIR)
  os.remove(TMP_ZIP)
  if fileExists(PLUGIN_DIR .. "/main.lua") then
    util.purgeDir(PLUGIN_DIR .. ".bak")
  end
end

function M.checkForUpdates()
  local function check()
    local completed, release = Trapper:dismissableRunInSubprocess(fetchLatest, _("Checking for updates…"))
    if not completed then
      return
    end
    if not release or release.error then
      logger.warn("[Athenaeum] Update check failed:", release and release.error)
      UIManager:show(InfoMessage:new({
        text = T(_("Update check failed: %1"), tostring(release and release.error)),
      }))
      return
    end
    local current = installedVersion()
    if not isNewer(release.version, current) then
      UIManager:show(InfoMessage:new({
        text = T(_("Athenaeum is up to date (v%1)."), current),
        timeout = 3,
      }))
      return
    end
    UIManager:show(ConfirmBox:new({
      text = T(
        _("Athenaeum %1 is available.\nYou have %2.\n\nDownload and install now?"),
        release.version,
        current
      ),
      ok_text = _("Update"),
      ok_callback = function()
        M.install(release.url, release.version)
      end,
    }))
  end
  if NetworkMgr.runWhenConnected then
    NetworkMgr:runWhenConnected(check)
  else
    NetworkMgr:runWhenOnline(check)
  end
end

function M.install(url, version)
  local completed, result = Trapper:dismissableRunInSubprocess(function()
    return applyUpdate(url)
  end, T(_("Downloading Athenaeum %1…"), version))
  if not completed then
    return
  end
  if result ~= true then
    UIManager:show(InfoMessage:new({
      text = T(_("Update failed: %1"), tostring(result)),
    }))
    return
  end
  UIManager:show(ConfirmBox:new({
    text = T(_("Athenaeum %1 installed.\n\nRestart KOReader to load it?"), version),
    ok_text = _("Restart"),
    ok_callback = function()
      UIManager:restartKOReader()
    end,
  }))
end

return M
