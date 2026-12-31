class View
  def setup; end
  def self.setup; end
  setup
  def self.inherited(sub)
    sub.setup
  end
  def self.template
    @template
  end
  def self.template=(value)
    @template = value
  end
  def template
    @template ||= self.class.template
  end
  def template=(value)
    @template = value
  end
  def self.root=(value); end
  def root=(value); end
  class << self
    alias_method :path=, :root=
  end
  alias_method :path=, :root=
  def compiled?
    self.class.compiled?
  end
  def self.compiled?; true; end
  def render; end
  def self.render(*args)
    new.render(*args)
  end
end
class Simple < View
  self.path = '.'
  self.template = 'x'
  def go
    self.template = 'y'
    template
    self.class.render
  end
end
def views
  view = View.new
  view.template = 1
  view.render
  View.template = 2
  View.compiled?
  view.compiled?
  klass = Class.new(View)
  klass.root = '.'
end
class Unrelated
  def template=(value); end
  def render; end
  def self.path=(value); end
  def self.template; end
  def compiled?; end
end
