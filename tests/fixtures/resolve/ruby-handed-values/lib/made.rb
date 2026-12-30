class Row
  def open; end
end

class Cell
  def open; end
end

Point = Struct.new(:row, :cell)

Pair = Struct.new(:left, :right) do
  def go
    left.open
  end

  def run
    go
  end
end

class State < Data.define(:env, :setting)
  def go
    setting.open
  end
end

Deep = Data.define(:row, :cell) do
  def initialize(row:, cell: nil)
    super
  end
end

Base = Class.new(Pair)

class Project
  def new(kind)
    kind.name
  end

  def open; end
end

def use_made
  Point.new(Row.new, Cell.new).cell.open
  State.new(env: Row.new, setting: Cell.new).setting.open
  Pair.new(Cell.new, 1).go
  Base.new(1, 2).run
  Deep.new(row: Row.new).row.open
end

def no_project
  Project.new.new(Row).open
end
