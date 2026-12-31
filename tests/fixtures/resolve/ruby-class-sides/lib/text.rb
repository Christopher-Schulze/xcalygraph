class Words
  def size; end
  def extension; end
  def name; end
  def self.root; end
  def show(list)
    path = "#{size}/a"
    list.map { |p| "#{p}/#{name}.#{extension}" }.find { |f| f }
    "#{self.name}"
  end
  def self.find(file)
    path = "#{root}/#{file}.rb"
    return path unless "#{root}"
  end
end
module Helped
  def test_it
    assert_calm { 1 }
    prepare
  end
end
class BaseCase
  def assert_calm; yield; end
  def prepare; end
end
class RealCase < BaseCase
  include Helped
end
class OtherCase
  def assert_calm; end
  def prepare; end
  def size; end
  def extension; end
  def root; end
end
class Kinds
  def items; end
  def self.make; new; end
end
def told(arg, args)
  args.map { |arg| arg.is_a?(Kinds) ? arg.items : arg }
  arg.is_a?(Kinds) ? arg.items : 1
  arg.items if arg.is_a?(Kinds)
  arg.is_a?(Kinds) && arg.items
end
