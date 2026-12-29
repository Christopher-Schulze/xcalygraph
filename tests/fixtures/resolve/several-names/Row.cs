namespace Shop;

public class SRow {
    public void Load() {}
}

public class SUse {
    SRow _first = null!, _second = null!;
    SRow _third, _fourth;

    void One() { _first.Load(); }
    void Two() { _second.Load(); }
    void Three() { _third.Load(); }

    void Locals() {
        SRow a = null, b = null;
        a.Load();
    }

    void Generic() {
        System.Collections.Generic.List<SRow> rows = null, others = null;
        rows[0].Load();
    }
}
