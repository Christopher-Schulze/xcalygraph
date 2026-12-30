class Row
  def run; end
end

class Fox
  def run; end
end

def known
  row = Row.new
  row.run
end

def replaced(all)
  row = Row.new
  row = all[0]
  row.run
end

def rescued
  row = Row.new
  begin
    load
  rescue => row
    row.run
  end
end

def perhaps(all)
  row = Row.new
  row = all[0] if all
  row.run
end
