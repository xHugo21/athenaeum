local _ = require("gettext")
local DataStorage = require("datastorage")
local InfoMessage = require("ui/widget/infomessage")
local InputDialog = require("ui/widget/inputdialog")
local logger = require("logger")
local LuaSettings = require("luasettings")
local UIManager = require("ui/uimanager")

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
  last_sync = 0, -- os.time() of the last successful upload, drives delta syncs
}

local function open_settings_handle()
  local path = DataStorage:getSettingsDir() .. "/" .. SETTING_KEY .. ".lua"
  return LuaSettings:open(path)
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

function AthenaeumSettings:editServerURL()
  local dialog
  dialog = InputDialog:new({
    title = _("Athenaeum server URL"),
    input = self:getServerURL(),
    input_hint = _("http://example.com:port"),
    buttons = {
      {
        {
          text = _("Cancel"),
          id = "close",
          callback = function()
            UIManager:close(dialog)
          end,
        },
        {
          text = _("Apply"),
          callback = function()
            local url = dialog:getInputText()

            if not url:match("^https?://") then
              UIManager:show(InfoMessage:new({
                text = _("The server URL must start with 'http://' or 'https://'."),
              }))
              return
            end

            self:setServerURL(url)
            UIManager:close(dialog)
            UIManager:show(InfoMessage:new({ text = _("Server URL saved."), timeout = 2 }))
          end,
        },
      },
    },
  })

  UIManager:show(dialog)
  dialog:onShowKeyboard()
end

function AthenaeumSettings:editAPIKey()
  local dialog
  dialog = InputDialog:new({
    title = _("Athenaeum API key"),
    input = self:getAPIKey(),
    input_hint = _("blank if the server has none"),
    buttons = {
      {
        {
          text = _("Cancel"),
          id = "close",
          callback = function()
            UIManager:close(dialog)
          end,
        },
        {
          text = _("Info"),
          callback = function()
            UIManager:show(InfoMessage:new({
              text = _("The API key is the ATHENAEUM_PLUGIN_TOKEN set on the server. Leave it blank if the server has none."),
            }))
          end,
        },
        {
          text = _("Apply"),
          callback = function()
            self:setAPIKey(dialog:getInputText())
            UIManager:close(dialog)
            UIManager:show(InfoMessage:new({ text = _("API key saved."), timeout = 2 }))
          end,
        },
      },
    },
  })

  UIManager:show(dialog)
  dialog:onShowKeyboard()
end

return AthenaeumSettings
