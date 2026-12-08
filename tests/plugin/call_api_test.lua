-- Drives the real athenaeum_call_api with stubbed transport modules.

local here = (arg[0] or "."):match("^(.*)[/\\][^/\\]*$") or "."
local PLUGIN_DIR = here .. "/../../athenaeum.koplugin"
package.path = PLUGIN_DIR .. "/?.lua;" .. here .. "/?.lua;" .. package.path

local http_called, https_called
local next_code = 200
local next_body = '{"message":"ok"}'
local shown = {}

local function preload(name, fn) package.preload[name] = fn end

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
    sink = { table = function(t) return function(chunk) t[#t + 1] = chunk; return 1 end end },
    source = { string = function(s) return function() return s end end },
  }
end)

preload("socket", function()
  return { skip = function(n, ...) return select(n + 1, ...) end }
end)

local function transport(flag)
  return function()
    return {
      request = function(req)
        flag.called = true
        req.sink(next_body)
        return 1, next_code, { ["content-type"] = "application/json" }, "status line"
      end,
    }
  end
end
http_called = {}
https_called = {}

preload("socket.http", function() return transport(http_called)() end)
preload("ssl.https", function() return transport(https_called)() end)

preload("logger", function()
  local logger = {}
  for _, level in ipairs({ "dbg", "info", "warn", "err" }) do
    logger[level] = function() end
  end
  return logger
end)

preload("ui/uimanager", function()
  return { show = function(_, w) shown[#shown + 1] = w end }
end)
preload("ui/widget/infomessage", function()
  return { new = function(_, t) return t end }
end)
preload("gettext", function()
  return setmetatable({}, { __call = function(_, s) return s end })
end)
preload("json", function()
  return {
    decode = function(s)
      if s == '{"message":"ok"}' then return { message = "ok" } end
      if s == '{"error":"nope"}' then return { error = "nope" } end
      error("bad json")
    end,
  }
end)

local callApi = require("athenaeum_call_api")

local failures = 0
local function check(name, cond)
  if cond then
    print("PASS " .. name)
  else
    print("FAIL " .. name)
    failures = failures + 1
  end
end

-- http goes through socket.http
local ok, response = callApi("POST", "http://server/api/plugin/import", {}, "{}")
check("http url uses socket.http", http_called.called == true)
check("http url does not use tls", https_called.called == nil)
check("http response decoded", ok == true and response.message == "ok")

-- https goes through ssl.https
ok, response = callApi("POST", "https://server/api/plugin/import", {}, "{}")
check("https url uses ssl.https", https_called.called == true)
check("https response decoded", ok == true and response.message == "ok")

-- server error: no dialog when quiet, dialog otherwise
next_code = 500
next_body = '{"error":"nope"}'
shown = {}
local ok_quiet = callApi("POST", "https://server/api/plugin/import", {}, "{}", nil, true)
check("http error with quiet shows no dialog", ok_quiet == false and #shown == 0)
local ok_loud = callApi("POST", "https://server/api/plugin/import", {}, "{}")
check("http error without quiet shows a dialog", ok_loud == false and #shown == 1)

-- invalid JSON: dialog suppressed when quiet
next_code = 200
next_body = "not json at all"
shown = {}
local ok_bad_quiet = callApi("POST", "https://server/api/plugin/import", {}, "{}", nil, true)
check("invalid json with quiet shows no dialog", ok_bad_quiet == false and #shown == 0)
local ok_bad_loud = callApi("POST", "https://server/api/plugin/import", {}, "{}")
check("invalid json without quiet shows a dialog", ok_bad_loud == false and #shown == 1)

print(failures == 0 and "ALL PASS" or (failures .. " FAILURES"))
os.exit(failures == 0 and 0 or 1)
