class Row
  def open; end
end
class Page
  def open; end
end
class Decoy
  def open; end
  def self.find(x); end
end
class Shop
  # The rows of the shop.
  # @return [Array<Row>]
  attr_reader :rows

  # @return [Page] the first page
  attr_reader :page

  # @param [Row] row
  # @param page [Page, nil] the page
  # @param [Array<Row>] all
  # @param [String] text
  def sell(row, page = nil, all = [], text = "")
    row.open
    page.open
    all.each { |it2| it2.open }
    all.first.open
    text.open
  end

  def go
    page.open
    rows.each { |r| r.open }
    load_row(1).open
    made.open
  end

  # @param [Integer] id
  # @return [Row, nil]
  def load_row(id)
    DB.find(id)
  end

  # @return [Row]
  def made
    Page.new
  end

  # @param [Row] row
  def initialize(row)
    @row = row
  end

  def kept
    @row.open
  end
end

class Action
  # @param [Row] row
  def up(row)
    raise NotImplementedError
  end
end

class Add < Action
  def up(row)
    row.open
  end
end

class Log
  # @param [Action] action
  # @param [Class] kind
  def push(action, kind)
    action.up(Row.new)
    kind.find(1)
  end

  def start
    push(Add.new, Decoy)
  end

  def text
    text = String.new
    text.force_encoding("UTF-8")
  end
end
