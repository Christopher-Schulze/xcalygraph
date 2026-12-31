return function()
  local core = {}
  function core.subscribe(name)
    return name
  end
  function core.publish(name)
    core.subscribe(name)
  end
  core.late = function() end
  return core
end
