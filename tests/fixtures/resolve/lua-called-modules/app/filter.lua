return function()
  local function filter(core, options)
    core.subscribe('x')
  end
  return filter
end
