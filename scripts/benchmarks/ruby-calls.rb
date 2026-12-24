# frozen_string_literal: true

# Calls of Ruby sources as they run: which line reaches which method.
# Usage: ruby -r ruby-calls.rb ... with CALL_ROOT, CALLS and METHODS in the environment.
#   Only what runs is seen, so a call without a row says nothing. A call through a name that the
#   line does not hold (`each`, `send`) is left out; `Row.new` counts as the class `Row`.
# Used by measure-ruby-oracle.sh.
module CallTracer
  ROOT = File.realpath(ENV.fetch("CALL_ROOT")) + "/"
  SEEN = {}
  ABOVE = {}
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

    lines = Hash.new { |known, path| known[path] = File.file?(path) ? File.binread(path).split("\n") : [] }
    rows = SEEN.keys.map do |source, line, target, first, name|
      next unless (lines[source][line - 1] || "").include?(name.to_s.chomp("=").b)

      ["call", place(source), line, place(target), first, first, name].join("\t") + "\n"
    end
    over = ABOVE.filter_map do |(target, first, name), places|
      [place(target), first, first, name, places.join(";")].join("\t") + "\n" unless places.empty?
    end
    File.write(ENV.fetch("CALLS"), rows.compact.uniq.sort.join)
    File.write(ENV.fetch("METHODS"), over.sort.join)
  end

  TRACE = TracePoint.new(:call) do |point|
    target = point.path
    if target.start_with?(ROOT)
      from = caller_locations(2, 1)&.first
      source = from&.absolute_path
      if source&.start_with?(ROOT)
        first, name = point.lineno, point.callee_id
        if name == :initialize
          made = point.self.class.name
          target, first = made && Object.const_source_location(made)
          name = made&.split("::")&.last
        else
          ABOVE[[target, first, name]] ||= above(point)
        end
        SEEN[[source, from.lineno, target, first, name]] = true if target&.start_with?(ROOT)
      end
    end
  end
end

at_exit { CallTracer::TRACE.disable; CallTracer.write }
CallTracer::TRACE.enable
