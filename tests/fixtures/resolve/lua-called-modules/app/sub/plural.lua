local plural = {}
local here = ...
local folder = here:match("(.-)[^%.]+$")
local variants = require(folder .. "variants")
function plural.reset()
  variants.root(1)
end
return plural
