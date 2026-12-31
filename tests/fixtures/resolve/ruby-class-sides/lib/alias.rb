module Deep
  class FileList
    def initialize(*names); end
    def self.make(*names); end
    def exclude(name); self; end
    ARRAY = %w[select reject]
    ALL = %w[select reject map]
    ALL.each do |sym|
      class_eval %{
        def #{sym}(*args, &block)
          self
        end
      }
    end
    def existing
      select { |fn| fn }.map { |fn| fn }
    end
  end
  def self.twice(name)
    yield name
  end
  class Task
    def needed?; end
    def self.define(*args); new; end
  end
  class FileTask < Task
    def needed?; end
  end
end
class ListTest
  FileList = Deep::FileList
  def test_make
    FileList.make('a')
    FileList.new('b').exclude('c')
    Deep::FileTask.define(1).needed?
    Deep::Task.define(1).needed?
  end
end
class Fake
  def self.make(*names); end
  def exclude(name); end
  def select; end
  def map; end
  def needed?; end
  def self.define(*args); end
end
