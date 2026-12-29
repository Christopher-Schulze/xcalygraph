describe Row do
  it { subject.open }

  context "with a cell" do
    subject { Cell.new }

    it { subject.open }
  end
end

describe Shop do
  it "sells" do
    Shop.new.sell("a", using: :card)
  end
end
