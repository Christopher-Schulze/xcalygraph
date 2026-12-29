class Row
  def open; end
end

class Cell
  def open; end
end

class Shop
  attr_reader :row

  def initialize
    self.row = Row.new
  end

  def run
    self.row.open
  end

  def sell(name, using:); end
end

class Till
  def totals(rows)
    rows.map(&:amount).map(&:open)
  end
end

class Coin
  def amount; end
end
