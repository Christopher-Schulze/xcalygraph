# frozen_string_literal: true

# Calls of Ruby sources as they run: which line reaches which method.
# Usage: ruby -r ruby-calls.rb ... with CALL_ROOT, CALLS, METHODS and COMPILED in the environment.
#   Only what runs is seen, so a call without a row says nothing. A call through a name that the
#   line does not hold (`each`, `send`) is left out; `Row.new` counts as the class `Row`, at every
#   place that opens it. A method that only hands its own name on (`define_method(name) { |*args|
#   send(name, *args) }` over the methods of another object) also reaches what it hands on to.
#   COMPILED takes the declarations of the project without those of a branch that did not run.
# Used by measure-ruby-oracle.sh.
require "coverage"

module CallTracer
  ROOT = File.realpath(ENV.fetch("CALL_ROOT")) + "/"
  SEEN = {}
  ABOVE = {}
  OPENED = Hash.new { |known, name| known[name] = [] }
  LINES = Hash.new { |known, path| known[path] = File.file?(path) ? File.binread(path).split("\n") : [] }
  DECLARES = /\b(?:def|class|module|define_method|define_singleton_method|def_delegators?|attr_\w+|Struct\.new|Data\.define)\b/n
  NAME = Module.instance_method(:name)
  PROCESS = Process.pid

  def self.place(path) = path.delete_prefix(ROOT)

  # The methods of the same name in the classes and modules above.
  def self.above(point)
    owner = point.defined_class
    owner.ancestors.drop_while { |ancestor| ancestor != owner }.drop(1).filter_map do |ancestor|
      next unless ancestor.method_defined?(point.method_id, false) || ancestor.private_method_defined?(point.method_id, false)

      file, line = ancestor.instance_method(point.method_id).source_location
      "#{place(file)}:#{line}:#{line}" if file&.start_with?(ROOT)
    end
  end

  def self.write
    return unless Process.pid == PROCESS

    rows = SEEN.keys.map do |source, line, target, first, name|
      next unless holds?(source, line, name)

      ["call", place(source), line, place(target), first, first, name].join("\t") + "\n"
    end
    over = ABOVE.filter_map do |(target, first, name), places|
      [place(target), first, first, name, places.join(";")].join("\t") + "\n" unless places.empty?
    end
    File.write(ENV.fetch("COMPILED"), compiled.sort.join)
    File.write(ENV.fetch("CALLS"), rows.compact.uniq.sort.join)
    File.write(ENV.fetch("METHODS"), over.sort.join)
  end

  def self.holds?(path, line, name) = (LINES[path][line - 1] || "".b).include?(name.to_s.chomp("=").b)

  # Every declaration but the methods whose `def` never ran: `if ENV["CI"]` holds two of a name.
  def self.compiled
    ran = Coverage.running? ? Coverage.peek_result : {}
    ran = ran.transform_values { |counts| counts.is_a?(Hash) ? counts[:lines] : counts }
    Dir.glob("**/*.rb", base: ROOT).flat_map do |path|
      counts = ran[ROOT + path]
      LINES[ROOT + path].each_with_index.filter_map do |text, index|
        next unless text.match?(DECLARES)
        next if counts && counts[index] == 0 && text.match?(/\bdef\b/n)

        "#{path}\t#{index + 1}\n"
      end
    end
  end

  # Methods that run and whose name does not stand where they are declared, with their call.
  def self.handed = Thread.current[:call_tracer_handed] ||= []

  TRACE = TracePoint.new(:call, :return, :class) do |point|
    target = point.path
    if point.event == :class
      name = NAME.bind_call(point.self)
      OPENED[name] |= [[target, point.lineno]] if name && target.start_with?(ROOT)
      next
    end
    if point.event == :return
      handed.pop if handed.last&.first == [target, point.method_id, point.self.__id__]
      next
    end
    next unless target.start_with?(ROOT)

    first, name = point.lineno, point.callee_id
    from = caller_locations(2, 1)&.first
    source = from&.absolute_path
    site = [source, from.lineno] if source&.start_with?(ROOT)
    if name == :initialize
      made = point.self.class.name
      # A class inside of one without a name has no constant.
      next unless site && made && !made.start_with?("#")

      places = OPENED.fetch(made, []) | [Object.const_source_location(made)]
      places.each { |path, line| SEEN[[*site, path, line, made.split("::").last]] = true if path&.start_with?(ROOT) }
      next
    end
    written = site && holds?(*site, name)
    if site
      ABOVE[[target, first, name]] ||= above(point)
      SEEN[[*site, target, first, name]] = true
      by = handed.reverse_each.find { |(_, method, _), call| call && method == point.method_id } unless written
      SEEN[[*by.last, target, first, name]] = true if by
    end
    handed << [[target, point.method_id, point.self.__id__], (site if written)] unless holds?(target, first, name)
  end
end

at_exit { CallTracer::TRACE.disable; CallTracer.write }
Coverage.start(lines: true) unless Coverage.running?
CallTracer::TRACE.enable
