class Row
  def run = 1
  def self.make = new
end

class Page
  def run = 2
end

class Late < StandardError
  def run = 3
end

class Shelf
  FIRST = Row.new
  ALL = [Row.new, Row.new].freeze
  NAMED = { a: Row.new, "b" => Row.new }.freeze
  attr_reader :rows, :page, :mixed, :loaded

  def initialize(source)
    @rows = []
    @page = Page.new
    @mixed = [Row.new]
    @mixed << Page.new
    @loaded = [Row.new]
    @loaded = source.load
  end

  def fill
    @rows << Row.new
  end

  def each_row
    rows.each { |row| row.run }
  end

  def first_row
    @rows.select(&:sold).first.run
  end

  def symbols
    @rows.each(&:run)
  end

  def reads
    page.run
  end

  def constants
    FIRST.run
    ALL.last.run
    NAMED[:a].run
  end

  def other_mixed
    mixed.each { |row| row.run }
  end

  def other_loaded
    loaded.first.run
  end

  def other_parameter(rows, page)
    rows.each { |row| row.run }
    page.run
  end
end

def mapped(lines)
  rows = lines.map { |line| Row.new(line) }
  rows.each do |row|
    row.run
  end
end

def grown
  by = Hash.new { |rows, key| rows[key] = Row.new }
  by[:a].run
end

def replaced(lines)
  rows = [Row.new]
  rows.concat(lines)
  rows.first.run
end

def checked(thing)
  thing.run if thing.is_a?(Page)
end

def guarded(thing)
  return unless thing.is_a?(Page)
  thing.run
end

def either(thing)
  thing.run if thing.is_a?(Page) || thing.nil?
end

def behind(thing)
  if thing.is_a?(Page)
    thing.name
  else
    thing.run
  end
end

def cased(thing)
  case thing
  when Row
    thing.run
  when Page then thing.run
  when Row, Page
    thing.run
  else
    thing.run
  end
end

def matched(thing)
  case thing
  in { row: Row => row }
    row.run
  end
end

def rescued
  mapped([])
rescue Late => error
  error.run
end

def chosen(sold)
  row = sold ? Row.new : nil
  row.run
end

def unsure(sold)
  row = sold ? Row.new : Page.new
  row.run
end

def branched(sold)
  if sold
    Row.new
  else
    Row.new
  end
end

def uses_branched
  branched(true).run
end

def split(sold)
  if sold
    Row.new
  else
    Page.new
  end
end

def uses_split
  split(true).run
end

def standard(row = Row.new, page: Page.new)
  row.run
  page.run
end

def several
  row, page = Row.new, Page.new
  page.run
end

def copied
  Row.new.dup.run
  Row.make.run
end
