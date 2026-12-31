return function(core)
  local block = {}
  function block.run(x)
    core.publish(x)
  end
  return block
end
