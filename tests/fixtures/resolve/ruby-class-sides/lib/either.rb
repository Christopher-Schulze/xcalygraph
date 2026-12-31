class Pick
  def a
    if @x
      FileScanner.new
    else
      TextScanner.new
    end
  end
  def b
    @x ? FileScanner.new : TextScanner.new
  end
  def c
    return FileScanner.new if @x
    TextScanner.new
  end
  def use
    a.keep
    y = a
    y.keep
    b.keep
    c.keep
    z = @x ? FileScanner.new : TextScanner.new
    z.keep
    @w = a
    @w.keep
  end
end
class Words
  def other(p)
    "#{p}/#{beside}"
  end
end
class Pick2
  def scanner
    FileScanner.new
  end
  def built
    FileScanner.new
  end
  def one
    @scanner = scanner
    @scanner.keep
  end
  def two
    @other = built
    @other.keep
  end
  def three
    scanner = self.scanner
    scanner.keep
  end
end
