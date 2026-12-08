local SQ3 = require("lua-ljsqlite3/init")
local DataStorage = require("datastorage")
local logger = require("logger")

local db_location = DataStorage:getSettingsDir() .. "/vocabulary_builder.sqlite3"

local AthenaeumVocabReader = {}

local function exists(path)
  local file = io.open(path, "r")
  if file then
    file:close()
  end
  return file ~= nil
end

function AthenaeumVocabReader.vocabularyData(since)
  if not exists(db_location) then
    return {}
  end

  local ok, rows = pcall(function()
    local conn = SQ3.open(db_location)
    local query =
      "SELECT v.word, v.create_time, v.prev_context, v.next_context, t.name "
      .. "FROM vocabulary v LEFT JOIN title t ON t.id = v.title_id"
    if since then
      query = query .. string.format(" WHERE v.create_time >= %d", since)
    end
    local result, count = conn:exec(query)
    conn:close()
    local entries = {}
    for i = 1, count do
      entries[#entries + 1] = {
        word = result[1][i],
        create_time = tonumber(result[2][i]),
        prev_context = result[3][i],
        next_context = result[4][i],
        title = result[5][i],
      }
    end
    return entries
  end)

  if not ok then
    logger.warn("[Athenaeum] Could not read vocabulary_builder.sqlite3: " .. tostring(rows))
    return {}
  end
  return rows
end

return AthenaeumVocabReader
