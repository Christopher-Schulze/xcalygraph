class Left
  def turn; end
end

class Right
  def turn; end
end

def same(side)
  kept = side
  kept
end

def left_side
  same(Left.new).turn
end

def right_side
  same(Right.new).turn
end

def only(side)
  side
end

def one_side
  only(Left.new).turn
end
