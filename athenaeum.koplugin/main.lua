local _ = require("gettext")
local ConfirmBox = require("ui/widget/confirmbox")
local Dispatcher = require("dispatcher") -- luacheck:ignore
local InfoMessage = require("ui/widget/infomessage")
local logger = require("logger")
local AthenaeumUpload = require("athenaeum_upload")
local UIManager = require("ui/uimanager")
local WidgetContainer = require("ui/widget/container/widgetcontainer")
local AthenaeumSettings = require("athenaeum_settings")
local AthenaeumDbReader = require("athenaeum_db_reader")
local JSON = require("json")
local socket = require("socket")

-- Worst case wait for the Wi-Fi association when the device sleeps. The
-- polling loop exits as soon as the network is up: this is only the bail-out.
local SUSPEND_CONNECT_TIMEOUT_S = 10

local athenaeum = WidgetContainer:extend({
  name = "athenaeum",
  is_doc_only = false,
})

function athenaeum:init()
  self:onDispatcherRegisterActions()
  self.ui.menu:registerToMainMenu(self)
  self.athenaeum_settings = AthenaeumSettings:new({})
  self:initMenuOrder()
  pcall(require("athenaeum_update").cleanLeftovers)
end

function athenaeum:addToMainMenu(menu_items)
  menu_items.athenaeum = {
    text = _("Athenaeum"),
    sorting_hint = "tools",
    sub_item_table = {
      -- 0) When the data was last synced
      {
        text = _("Last sync"),
        text_func = function()
          local last = AthenaeumSettings:new():getLastSync()
          return last == 0 and _("Last sync: never")
            or _("Last sync: " .. os.date("%Y-%m-%d %H:%M", last))
        end,
        callback = function() end,
      },

      -- 1) Synchronize data (all books)
      {
        text = _("Synchronize data"),
        callback = function()
          self:performFullSync()
        end,
        separator = true, -- separator line
      },

      -- 2) Force a full re-sync: forget the delta watermark and the
      -- sidecar cache, then send everything again. Needed after
      -- restoring the server from a backup.
      {
        text = _("Force full sync"),
        enabled_func = function()
          local url = self.athenaeum_settings:getServerURL()
          return url ~= nil and url ~= ""
        end,
        callback = function()
          UIManager:show(ConfirmBox:new({
            text = _("Re-send all reading data and annotations?"
              .. "\n\nUse it after restoring the server from a backup."),
            ok_text = _("Sync"),
            ok_callback = function()
              self.athenaeum_settings:resetSyncState()
              self:performFullSync()
            end,
          }))
        end,
      },

      -- 3) Sync on suspend: brings Wi-Fi up when the device sleeps
      {
        text = _("Sync on suspend"),
        checked_func = function()
          return self.athenaeum_settings:getSyncOnSuspendEnabled()
        end,
        callback = function()
          self.athenaeum_settings:toggleSyncOnSuspend()
        end,
      },

      -- 4) Set server URL
      {
        text = _("Set server URL"),
        keep_menu_open = true,
        callback = function()
          self.athenaeum_settings:editServerURL()
        end,
      },

      -- 5) Set API key
      {
        text = _("Set API key (Optional)"),
        keep_menu_open = true,
        separator = true, -- separator line *after* this item (before "About")
        callback = function()
          self.athenaeum_settings:editAPIKey()
        end,
      },

      -- 6) Check for plugin updates
      {
        text = _("Check for updates"),
        keep_menu_open = true,
        callback = function()
          require("athenaeum_update").checkForUpdates()
        end,
      },

      -- 7) About Athenaeum
      {
        text = _("About Athenaeum"),
        keep_menu_open = true,
        callback = function()
          local const = require("athenaeum_const")
          UIManager:show(InfoMessage:new({
            text = "Plugin version: "
                .. const.VERSION
                .. "\n\nhttps://github.com/xHugo21/athenaeum",
          }))
        end,
      },
    },
  }
end

-- Register sync actions to make them available in gestures
function athenaeum:onDispatcherRegisterActions()
  Dispatcher:registerAction("athenaeum_sync", {
    category = "none",
    event = "AthenaeumSync",
    title = _("Athenaeum: Sync all books"),
    general = true,
  })
end

function athenaeum:onAthenaeumSync()
  self:performFullSync()
end

-- Perform full sync of all books with progress UI
function athenaeum:performFullSync()
  local url = self.athenaeum_settings:getServerURL()
  if not url or url == "" then
    UIManager:show(
      InfoMessage:new({ text = _("Athenaeum server URL is not configured."), timeout = 3 })
    )
    return
  end

  -- Show initial message
  local progress_info = InfoMessage:new({
    text = _("Starting sync..\nScanning reading history for books with annotations."),
  })
  UIManager:show(progress_info)

  -- Run sync in background with progress updates
  local NetworkMgr = require("ui/network/manager")
  NetworkMgr:runWhenOnline(function()
    local ok, err = pcall(function()
      AthenaeumUpload.syncAllBooks(url, function(progress)
        -- Update progress UI
        if progress.phase == "syncing" then
          UIManager:close(progress_info)
          progress_info = InfoMessage:new({
            text = string.format(
              _("Syncing: %d/%d books"),
              progress.current,
              progress.total
            ),
          })
          UIManager:show(progress_info)
        elseif progress.phase == "complete" then
          UIManager:close(progress_info)
          if progress.total == 0 then
            UIManager:show(InfoMessage:new({
              text = progress.message and _(progress.message) or _("Nothing new to sync."),
              timeout = 3,
            }))
          else
            UIManager:show(InfoMessage:new({
              text = string.format(
                _("Sync complete!\n%d/%d books synced successfully\n%d failed"),
                progress.success,
                progress.total,
                progress.failed
              ),
              timeout = 5,
            }))
          end
        end
      end)
    end)

    if not ok then
      UIManager:close(progress_info)
      logger.err("[Athenaeum] Full sync failed: " .. tostring(err))
      UIManager:show(InfoMessage:new({ text = _("Sync failed: " .. tostring(err)), timeout = 5 }))
    end
  end)
end

-- Sync when the device goes to sleep. KOReader turns Wi-Fi off right
-- before this event, so the radio comes back up for the sync and its
-- original state is restored afterwards.
function athenaeum:onSuspend()
  self:performSuspendSync("suspending")
end

function athenaeum:onPowerOff()
  self:performSuspendSync("powering off")
end

function athenaeum:onReboot()
  self:performSuspendSync("rebooting")
end

function athenaeum:performSuspendSync(reason)
  if not self.athenaeum_settings:getSyncOnSuspendEnabled() then
    logger.dbg("[Athenaeum] Sync on suspend is disabled, skipping")
    return
  end

  local server_url = self.athenaeum_settings:getServerURL()
  if not server_url or server_url == "" then
    logger.info("[Athenaeum] No server URL configured, skipping sync")
    return
  end

  logger.info("[Athenaeum] Device " .. reason .. " - syncing data")

  local NetworkMgr = require("ui/network/manager")
  local was_wifi_on = NetworkMgr:isWifiOn()

  -- Protected call: a crash here would take the device down with it
  local success, error_msg = pcall(function()
    if not NetworkMgr:isConnected() then
      logger.info("[Athenaeum] Bringing Wi-Fi up for the sync")
      NetworkMgr:turnOnWifi()
      if not self:waitForConnection() then
        logger.warn("[Athenaeum] No connection, skipping sync")
        return
      end
    end
    AthenaeumUpload.syncCurrentBook(server_url, true) -- true = silent mode
  end)

  if not was_wifi_on and NetworkMgr:isWifiOn() then
    logger.info("[Athenaeum] Turning Wi-Fi back off")
    NetworkMgr:turnOffWifi()
  end

  if not success then
    -- Silent by design: a dialog here would linger until the device wakes
    logger.err("[Athenaeum] Error during auto sync: " .. tostring(error_msg))
  end
end

-- Blocking wait: the suspend handler runs before the device sleeps and the
-- event loop is blocked, so a NetworkMgr callback would never fire in time
function athenaeum:waitForConnection()
  local NetworkMgr = require("ui/network/manager")
  local timeout = SUSPEND_CONNECT_TIMEOUT_S
  local started = socket.gettime()
  while socket.gettime() - started < timeout do
    if NetworkMgr:isConnected() then
      logger.info(string.format("[Athenaeum] Connected after %.1fs", socket.gettime() - started))
      return true
    end
    socket.sleep(0.25)
  end
  return NetworkMgr:isConnected()
end

function athenaeum:initMenuOrder()
  local menu_order_modules = {
    "ui/elements/filemanager_menu_order",
    "ui/elements/reader_menu_order",
  }

  for _, module_name in ipairs(menu_order_modules) do
    local success, menu_order = pcall(require, module_name)
    if success and menu_order and menu_order.tools then
      local pos = 1
      for i, val in ipairs(menu_order.tools) do
        if val == "statistics" then
          pos = i + 1
          break
        end
      end
      table.insert(menu_order.tools, pos, "athenaeum")
      logger.info("[Athenaeum] Added to menu order using module: " .. module_name)
    end
  end
end

return athenaeum
