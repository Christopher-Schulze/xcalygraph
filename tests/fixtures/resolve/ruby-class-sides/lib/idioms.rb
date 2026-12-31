require 'singleton'
module Readers
  def self.included(base)
    base.extend(ClassMethods)
  end
  module ClassMethods
    def reader_of(*names); end
  end
  def inner; end
end
class Shelf
  include Readers
  reader_of :a, :b
  def self.[](*names)
    new(*names)
  end
  def ext(x); self; end
  def go
    inner
  end
end
class Clock
  include Singleton
  def tick; end
end
EARLY = Clock.instance
class LaterClock
  NONE = Clock.instance
  def tick; end
  def ext(x); end
  def self.reader_of(*names); end
end
def idioms
  Shelf["a", ".b"].ext("c")
  Shelf["a"].ext("c").ext("d")
  Clock.instance.tick
  EARLY.tick
  LaterClock::NONE.tick
end
