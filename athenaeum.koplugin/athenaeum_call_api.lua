local socketutil = require("socketutil")
local ltn12 = require("ltn12")
local logger = require("logger")
local socket = require("socket")
local http = require("socket.http")
local UIManager = require("ui/uimanager")
local JSON = require("json")
local InfoMessage = require("ui/widget/infomessage")
local _ = require("gettext")

local function response_not_valid(content, quiet)
  logger.err("[Athenaeum] callApi: response was not valid JSON", content)
  if not quiet then
    UIManager:show(InfoMessage:new({
      text = _("Server response is not valid."),
    }))
  end
end

return function(method, url, headers, body, filepath, quiet)
  quiet = quiet or false

  local sink = {}
  local request = {
    method = method,
  }

  request.url = url
  request.headers = headers or {}

  request.sink = ltn12.sink.table(sink)
  socketutil:set_timeout(socketutil.LARGE_BLOCK_TIMEOUT, socketutil.LARGE_TOTAL_TIMEOUT)

  if body ~= nil then
    request.source = ltn12.source.string(body)
  end

  logger.dbg("[Athenaeum] callApi:", request.method, request.url)

  -- socket.http cannot speak TLS: https endpoints need luasec
  local requester = url:match("^https:") and require("ssl.https") or http
  local code, resp_headers, status = socket.skip(1, requester.request(request))
  socketutil:reset_timeout()

  -- Raise error if network is unavailable
  if resp_headers == nil then
    logger.err("[Athenaeum] callApi: network error", status or code)
    return false, "network_error"
  end

  -- If the request returned successfully
  if code == 200 then
    local content = table.concat(sink)

    if content == nil or content == "" or string.sub(content, 1, 1) ~= "{" then
      response_not_valid(content, quiet)
      return false, "empty_response"
    end

    local ok, result = pcall(JSON.decode, content)

    if ok and result then
      return true, result
    else
      response_not_valid(content, quiet)
      return false, "invalid_response"
    end
  else
    local ok, response = pcall(JSON.decode, table.concat(sink))

    if not (ok and type(response) == "table") then
      response = nil
    end

    if not quiet then
      UIManager:show(InfoMessage:new({
        text = _("Server error" .. (response and response["error"] and ": " .. response["error"] or "")),
      }))
    end

    logger.err("[Athenaeum] callApi: HTTP error", status or code, resp_headers, response)
    return false, "http_error", code
  end
end
