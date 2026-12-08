local _ = require("gettext")
local BD = require("ui/bidi")
local DataStorage = require("datastorage")
local InfoMessage = require("ui/widget/infomessage")
local logger = require("logger")
local LuaSettings = require("luasettings")
local MultiInputDialog = require("ui/widget/multiinputdialog")
local UIManager = require("ui/uimanager")
local Menu = require("ui/widget/menu")

local AthenaeumSettings = {
  settings = nil, -- LuaSettings handle
  data = nil, -- in-memory normalized table
}
AthenaeumSettings.__index = AthenaeumSettings

local SETTING_KEY = "athenaeum"
local DEFAULTS = {
  server_url = "",
  api_key = "",
  sync_on_suspend = true,
  aggressive_suspend_sync = false,
  suspend_connect_timeout_s = 10, -- clamped to [3, 60]
  last_sync = 0, -- os.time() of the last successful upload, drives delta syncs
}

local function open_settings_handle()
  local path = DataStorage:getSettingsDir() .. "/" .. SETTING_KEY .. ".lua"
  return LuaSettings:open(path)
end

-- small helper function to clamp numeric values, e.g. timeout
local function clamp(v, lo, hi)
  if v < lo then
    return lo
  end
  if v > hi then
    return hi
  end
  return v
end

function AthenaeumSettings:new()
  local obj = setmetatable({}, self)
  obj.settings = open_settings_handle()
  -- Safe initialization with error handling
  local success, result = pcall(function()
    return obj.settings:readSetting(SETTING_KEY, {}) or {}
  end)
  if success then
    obj.data = result
  else
    logger.err("[Athenaeum] Error reading settings, using defaults:", result)
    obj.data = {}
  end
  return obj
end

-- optional for now, if we ever want to re-read from disk
function AthenaeumSettings:reload()
  local success, result = pcall(function()
    return self.settings:readSetting(SETTING_KEY, {}) or {}
  end)
  if success then
    self.data = result
  else
    logger.err("[Athenaeum] Error reloading settings:", result)
  end
end

function AthenaeumSettings:writeData()
  local success, error_msg = pcall(function()
    if not self.settings then
      logger.err("[Athenaeum] No settings object available for write")
      return false
    end
    logger.dbg("[Athenaeum] Saving settings data:", self.data)
    self.settings:saveSetting(SETTING_KEY, self.data)
    self.settings:flush()
    logger.dbg("[Athenaeum] Settings saved and flushed successfully")
    return true
  end)

  if not success then
    logger.err("[Athenaeum] Error writing settings:", error_msg)
    return false
  end
  return true
end

function AthenaeumSettings:update(patch)
  for k, v in pairs(patch or {}) do
    logger.dbg("[Athenaeum] Updating setting:", k, "=", v)
    self.data[k] = v
  end
  return self:writeData()
end

-- getters/setters
function AthenaeumSettings:getServerURL()
  return self.data.server_url or DEFAULTS.server_url
end
function AthenaeumSettings:setServerURL(url)
  url = tostring(url or ""):gsub("/*$", "")
  self:update({ server_url = url })
end

function AthenaeumSettings:getAPIKey()
  return self.data.api_key or DEFAULTS.api_key
end
function AthenaeumSettings:setAPIKey(key)
  self:update({ api_key = tostring(key or ""):match("^%s*(.-)%s*$") })
end

function AthenaeumSettings:getSyncOnSuspendEnabled()
  local value = self.data.sync_on_suspend
  if value == nil then
    logger.dbg("[Athenaeum] sync_on_suspend not set, using default:", DEFAULTS.sync_on_suspend)
    return DEFAULTS.sync_on_suspend
  end
  return value
end
function AthenaeumSettings:setSyncOnSuspendEnabled(enabled)
  return self:update({ sync_on_suspend = (enabled == true) })
end
function AthenaeumSettings:toggleSyncOnSuspend()
  local current = self:getSyncOnSuspendEnabled()
  local new_value = not current
  local success = self:setSyncOnSuspendEnabled(new_value)

  if success then
    local message = new_value and _("Sync on suspend enabled") or _("Sync on suspend disabled")
    UIManager:show(InfoMessage:new({ text = message, timeout = 2 }))
    logger.info("[Athenaeum] Sync on suspend toggled from", current, "to", new_value)
  else
    UIManager:show(InfoMessage:new({ text = _("Error toggling sync setting"), timeout = 3 }))
    logger.err("[Athenaeum] Failed to toggle sync_on_suspend")
  end

  return success
end

function AthenaeumSettings:getAggressiveSuspendEnabled()
  local value = self.data.aggressive_suspend_sync
  if value == nil then
    logger.dbg(
      "[Athenaeum] aggressive_suspend_sync not set, using default:",
      DEFAULTS.aggressive_suspend_sync
    )
    return DEFAULTS.aggressive_suspend_sync
  end
  return value
end
function AthenaeumSettings:setAggressiveSuspendEnabled(enabled)
  return self:update({ aggressive_suspend_sync = (enabled == true) })
end
function AthenaeumSettings:toggleAggressiveSuspend()
  local current = self:getAggressiveSuspendEnabled()
  local new_value = not current
  local success = self:setAggressiveSuspendEnabled(new_value)

  if success then
    local message = new_value and _("Aggressive suspend sync enabled")
      or _("Aggressive suspend sync disabled")
    UIManager:show(InfoMessage:new({ text = message, timeout = 2 }))
    logger.info("[Athenaeum] Aggressive suspend sync toggled from", current, "to", new_value)
  else
    UIManager:show(
      InfoMessage:new({ text = _("Error toggling aggressive sync setting"), timeout = 3 })
    )
    logger.err("[Athenaeum] Failed to toggle aggressive_suspend_sync")
  end

  return success
end

function AthenaeumSettings:getSuspendConnectTimeout()
  local t = tonumber(self.data.suspend_connect_timeout_s)
  -- if it's an actual number, not nan
  if not (t and t == t) then
    logger.dbg(
      "[Athenaeum] suspend_connect_timeout_s not valid, using default:",
      DEFAULTS.suspend_connect_timeout_s
    )
    return DEFAULTS.suspend_connect_timeout_s
  end
  return clamp(t, 3, 60)
end
function AthenaeumSettings:setSuspendConnectTimeout(sec)
  local t = tonumber(sec)
  -- if it's an actual number, not nan
  if not (t and t == t) then
    logger.warn("[Athenaeum] Invalid timeout value, using default:", sec)
    t = DEFAULTS.suspend_connect_timeout_s
  end
  t = clamp(t, 3, 60)
  return self:update({ suspend_connect_timeout_s = t })
end

function AthenaeumSettings:getLastSync()
  if self:serverChanged() then
    return DEFAULTS.last_sync
  end
  return self.data.last_sync or DEFAULTS.last_sync
end

function AthenaeumSettings:setLastSync(t)
  return self:update({ last_sync = t, synced_server_url = self:getServerURL() })
end

-- The watermark and the sidecar cache describe what a specific server
-- already has: pointing the plugin at another server (or restoring it
-- from a backup) needs everything again
function AthenaeumSettings:serverChanged()
  return self.data.synced_server_url ~= self:getServerURL()
end

function AthenaeumSettings:resetSyncState()
  return self:update({ last_sync = 0, sidecar_sync_times = {} })
end

-- Sidecar sync cache: book file path -> sidecar mtime at the last
-- successful sync. Keyed by plugin version so a plugin update starts
-- from a clean cache.
function AthenaeumSettings:getSidecarCache(version)
  if self:serverChanged() or self.data.sidecar_cache_version ~= version then
    return {}
  end
  return self.data.sidecar_sync_times or {}
end

function AthenaeumSettings:setSidecarCache(version, mtimes)
  return self:update({
    sidecar_cache_version = version,
    sidecar_sync_times = mtimes,
    synced_server_url = self:getServerURL(),
  })
end

function AthenaeumSettings:editServerSettings()
  self.settings_dialog = MultiInputDialog:new({
    title = _("Athenaeum settings"),
    fields = {
      {
        text = self.data.server_url,
        description = _("Server URL:"),
        hint = _("http://example.com:port"),
      },
      {
        text = self.data.api_key,
        description = _("API key:"),
        hint = _("blank if the server has none"),
      },
    },
    buttons = {
      {
        {
          text = _("Cancel"),
          id = "close",
          callback = function()
            UIManager:close(self.settings_dialog)
          end,
        },
        {
          text = _("Info"),
          callback = function()
            UIManager:show(InfoMessage:new({
              text = _("Enter the location of your Athenaeum server. The API key is the ATHENAEUM_PLUGIN_TOKEN set on the server, leave it blank if the server has none."),
            }))
          end,
        },
        {
          text = _("Apply"),
          callback = function()
            local myfields = self.settings_dialog:getFields()
            local server_url = myfields[1]

            if server_url == "" then
                UIManager:show(InfoMessage:new({
                    text = _("Please enter a server URL."),
                }))
                return
            end

            if not server_url:match("^https?://") then
                UIManager:show(InfoMessage:new({
                    text = _("The server URL must start with 'http://' or 'https://'.\n\n"),
                }))
                return
            end

            self:setServerURL(server_url)
            self:setAPIKey(myfields[2])
            UIManager:close(self.settings_dialog)
            UIManager:show(InfoMessage:new({
                text = _("Athenaeum settings saved."),
                timeout = 2,
            }))
          end,
        },
      },
    },
  })

  UIManager:show(self.settings_dialog)
  self.settings_dialog:onShowKeyboard()
end

function AthenaeumSettings:editTimeoutDialog()
  local current = tostring(self:getSuspendConnectTimeout())
  self.timeout_dialog = MultiInputDialog:new({
    title = _("Suspend connect timeout (seconds)"),
    fields = {
      {
        text = current,
        description = _("Timeout (3..60):"),
        hint = _("10"),
        input_type = "number",
      },
    },
    buttons = {
      {
        {
          text = _("Cancel"),
          id = "close",
          callback = function()
            UIManager:close(self.timeout_dialog)
          end,
        },
        {
          text = _("Apply"),
          callback = function()
            local fields = self.timeout_dialog:getFields()
            self:setSuspendConnectTimeout(fields[1])
            UIManager:close(self.timeout_dialog)
            UIManager:show(InfoMessage:new({ text = _("Timeout saved."), timeout = 2 }))
          end,
        },
      },
    },
  })
  UIManager:show(self.timeout_dialog)
  self.timeout_dialog:onShowKeyboard()
end

return AthenaeumSettings
