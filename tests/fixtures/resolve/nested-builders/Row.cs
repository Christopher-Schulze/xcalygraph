namespace Shop;

public class SRow {
    public class SBuilder {
        public SBuilder Size(int count) { return this; }
        public SRow Build() { return new SRow(); }
    }
}

public class SCell {
    public class SBuilder {
        public SBuilder Size(int count) { return this; }
        public SCell Build() { return new SCell(); }
    }
}

public class SUse {
    public SRow Chain() { return new SRow.SBuilder().Size(1).Build(); }
    public SCell Direct() { return new SCell.SBuilder().Build(); }
}
