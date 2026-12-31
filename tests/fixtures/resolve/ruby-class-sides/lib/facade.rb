class Config
  def backend; @backend ||= Store.new; end
  def backend=(value); @backend = value; end
  def locale; @locale; end
  def locale=(value); @locale = value; end
  def level; 1; end
end
class Store
  def fetch(key); end
  def reload!; end
end
module Facade
  extend self
  def config
    @config ||= Config.new
  end
  %w(locale backend).each do |method|
    module_eval <<-DELEGATORS, __FILE__, __LINE__ + 1
      def #{method}
        config.#{method}
      end

      def #{method}=(value)
        config.#{method} = (value)
      end
    DELEGATORS
  end
  %i[start stop].each do |sym|
    class_eval("def #{sym}_all(rows); rows; end")
  end
  %w[open shut].each do |name|
    class_eval %{
      def #{name}?(*args, &block)
        true
      end
    }, __FILE__, 1
  end
  class_eval <<~RUBY, __FILE__, __LINE__ + 1
    def plain(value)
      value
    end
  RUBY
  def translate(key)
    self.locale = 1
    locale
    backend.fetch(key)
    config.backend.fetch(key)
    config.backend.reload!
  end
end
class Other
  def locale; end
  def backend; end
  def locale=(value); end
  def backend=(value); end
  def start_all(rows); end
  def open?; end
  def plain(value); end
  def fetch(key); end
  def reload!; end
end
def main_facade
  Facade.backend = 1
  Facade.locale
  Facade.start_all([])
  Facade.open?
  Facade.plain(1)
end
