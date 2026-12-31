class Tiny
  def self.only; end
  def self.both; end
  def both; end
  def a
    self.class.only
    self.class.both
    x = self.class.both
  end
  def b(row)
    row.class.only
  end
end
