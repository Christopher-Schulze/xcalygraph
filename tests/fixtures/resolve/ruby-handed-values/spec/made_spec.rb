describe Pair do
  subject { dummy_class.new }

  let(:dummy_class) do
    Class.new do
      include Comparable

      def open; end

      def other
        open
      end
    end
  end

  let(:below) do
    Class.new(Pair) do
      def go; end
    end
  end

  it "opens" do
    subject.open
    subject.other
    below.new.go
    below.new.run
  end
end
