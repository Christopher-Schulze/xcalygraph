class Setting
  def layout; end

  def scope
    Scope.new
  end
end

class Scope
  def rules; end
end

class Stack
  def use(name); end
end

module Builder
  module_function

  def build(setting, scope:)
    stack = Stack.new
    fill(stack, setting, scope)
    setting.layout
  end

  def fill(stack, setting, scope)
    stack.use(setting.layout)
    scope.rules
    part = setting.scope
    part.rules
  end

  def unknown(setting)
    setting.layout
  end

  def shadowed(setting)
    [1].each { |setting| setting.layout }
  end
end

class Endpoint
  attr_reader :setting

  def initialize(setting, name = nil)
    @setting = setting
    @name = name
  end

  def run
    Builder.build(@setting, scope: @setting.scope)
    @setting.layout
  end
end

class Below < Endpoint
  def initialize(setting)
    super(setting)
  end
end

class Proxy
  def initialize(body)
    @body = body
  end

  def go
    @body.layout
  end
end

class Decoy
  def layout; end
  def rules; end
  def use(name); end
end

def start(given)
  Below.new(Setting.new).run
  Endpoint.new(Setting.new).setting.layout
  body = Decoy.new
  body = Proxy.new(body)
  Builder.unknown(given)
  Builder.shadowed(Setting.new)
  body
end
