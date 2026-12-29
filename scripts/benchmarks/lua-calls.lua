-- Calls of Lua sources as they run: which line reaches which function.
-- Usage: lua -e 'dofile("lua-calls.lua")' ... with CALL_ROOT and CALLS in the environment.
--   Only what runs is seen, so a call without a row says nothing. A call through a name that the
--   line does not hold is left out; the row carries the name of the declaration. Left out are also
--   functions that no declaration names (`return function() .. end`, `each(function() .. end)`), as
--   no line of the source can stand for them, and a function that calls itself. A nameless function
--   that only hands its own name on (`rows:take(5)` runs what `__index` made for `take`, which calls
--   `take`) reaches what it hands on to. Runs of several programs add to one table.
-- Used by measure-lua-oracle.sh.
local root = os.getenv("CALL_ROOT") .. "/"
local seen, lines = {}, {}

local function place(source)
  local path = source:match("^@(.*)$")
  if not path then return end
  path = path:gsub("^%./", "")
  if path:sub(1, #root) == root then path = path:sub(#root + 1) end
  return path:sub(1, 1) ~= "/" and path or nil
end

local function text(path, line)
  if not lines[path] then
    lines[path] = {}
    local file = io.open(root .. path)
    if file then
      for content in file:lines() do table.insert(lines[path], content) end
      file:close()
    end
  end
  return lines[path][line] or ""
end

-- `split` of `function utils.split(s)` and `split = function(s)`; nothing for a nameless function.
local function declared(path, line)
  local content = text(path, line)
  return content:match("function%s+[%w_.:]-([%w_]+)%s*%(") or content:match("([%w_]+)%s*=%s*function%s*%(")
end

-- `rows[name] = function()` and `rawset(rows, name, function()` name the function by a value.
local function computed(path, line)
  local content = text(path, line)
  return content:match("%]%s*=%s*function%s*%(") or content:match("rawset%s*%(.*,%s*function%s*%(")
end

local getinfo, format = debug.getinfo, string.format
local handed = {}
local function called()
  local callee, caller = getinfo(2, "Sn"), getinfo(3, "Sln")
  if not caller or callee.what ~= "Lua" or not callee.name or caller.currentline < 1 then return end
  if callee.source == caller.source and callee.linedefined == caller.linedefined then return end
  local key = format("%s\t%d\t%s\t%d\t%d\t%s", caller.source, caller.currentline, callee.source, callee.linedefined, callee.lastlinedefined, callee.name)
  seen[key] = true
  if caller.what ~= "Lua" or not caller.name then return end
  local outer = getinfo(4, "Sl")
  if outer and outer.currentline > 0 then
    local site = format("%s\t%d\t%s\t%d\t%s\t%d\t%s", outer.source, outer.currentline, caller.source, caller.linedefined, callee.source, callee.linedefined, caller.name)
    handed[site] = true
  end
end

local function write()
  debug.sethook()
  local out = assert(io.open(os.getenv("CALLS"), "a"))
  for key in pairs(seen) do
    local source, line, target, first, last, name = key:match("^(.-)\t(%d+)\t(.-)\t(%d+)\t(%d+)\t(.*)$")
    source, target = place(source), place(target)
    local known = target and (declared(target, tonumber(first)) or computed(target, tonumber(first)) and name)
    -- `Date()` runs `mt.__call` of a table, which no line names.
    if source and known and known:sub(1, 2) ~= "__" and text(source, tonumber(line)):find(name, 1, true) then
      out:write(format("call\t%s\t%s\t%s\t%s\t%s\t%s\n", source, line, target, first, first, known))
    end
  end
  for key in pairs(handed) do
    local source, line, by, at, target, first, name = key:match("^(.-)\t(%d+)\t(.-)\t(%d+)\t(.-)\t(%d+)\t(.*)$")
    source, by, target = place(source), place(by), place(target)
    local nameless = by and not declared(by, tonumber(at)) and not computed(by, tonumber(at))
    if source and target and nameless and declared(target, tonumber(first)) == name and text(source, tonumber(line)):find(name, 1, true) then
      out:write(format("call\t%s\t%s\t%s\t%s\t%s\t%s\n", source, line, target, first, first, name))
    end
  end
  out:close()
end

local exit = os.exit
os.exit = function(...)
  write()
  exit(...)
end
local guard = setmetatable({}, { __gc = write })
_G["calls of the tracer"] = guard
debug.sethook(called, "c")
