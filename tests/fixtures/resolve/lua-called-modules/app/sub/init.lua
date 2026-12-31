local path = (...):gsub("%.init$", "")
local variants = require(path .. ".variants")
local plural = require(path .. '.plural')
local M = {}
function M.go(n)
  variants.root(n)
  plural.reset()
end
return M
