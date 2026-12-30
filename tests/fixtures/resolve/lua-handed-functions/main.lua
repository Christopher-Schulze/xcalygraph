local utils = require 'pl.utils'
local operator = require 'pl.operator'
local M = {}
local function add(a, b) return a + b end
function M.map(fun, t)
  fun = utils.function_arg(1, fun)
  t[1] = fun(t[1])
end
function M.each(t, fn)
  fn(t)
end
local function run(cb) cb(1) end
function M:go(cb) run(cb) end
function M.none(cb) cb(1) end
M.map(add, {})
M.each({}, M.map)
M.each({}, operator.add)
M:go(add)
M.none(function() end)
return M
