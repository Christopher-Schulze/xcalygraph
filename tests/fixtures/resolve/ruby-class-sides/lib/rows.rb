class Row
  def initialize(fields); @fields = fields; end
  def <<(value)
    self
  end
  def ==(other)
    true
  end
  def [](key); end
  def []=(key, value); end
  def +(other); self; end
  def push(*args)
    args.each { |arg| self << arg }
    self
  end
  def same(other)
    self == other
  end
  def take(key)
    self[key]
  end
  def put(key, value)
    self[key] = value
  end
  def join(other)
    self + other
  end
  def headers; end
  def to_list; [1]; end
  def eq(other)
    to_list == other
  end
  def size!; end
end
class Table
  def initialize(rows)
    @table = rows
    @first = Row.new([])
  end
  def headers
    @first.headers
  end
  def writer
    @writer ||= Writer.new(self)
  end
  def scanner
    if @table
      FileScanner.new
    else
      TextScanner.new
    end
  end
  def <<(row)
    writer << row
    self
  end
  def scan
    @scanner = scanner
    @scanner.keep
  end
  def self.open(path)
    table = new([])
    yield table
  end
  def self.read(path)
    open(path) { |table| table.read }
  end
  def read; end
end
class Writer
  def initialize(table); end
  def <<(row); end
end
class FileScanner
  def keep; end
end
class TextScanner
  def keep; end
end
class Noise
  def <<(row); end
  def ==(row); end
  def [](key); end
  def []=(key, value); end
  def +(row); end
  def keep; end
  def read; end
  def headers; end
end
def tables
  Table.open('x') { |t| t << 1 }
  t = Table.new([])
  t.read
  Table.read('x')
end
class String
  def shout(times = 1)
    again('x')
    'x'.again('y')
  end
  def again(other); end
end
class Array
  def to_line(**options); end
end
def core
  "text".shout
  [1, 2].to_line
end
