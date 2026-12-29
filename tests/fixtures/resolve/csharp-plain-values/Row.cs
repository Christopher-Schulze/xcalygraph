namespace Shop;

class Row : System.IDisposable {
    public void Open() {}
    public void Dispose() {}
}

class Cell {
    public void Open() {}
}

class Use {
    void ByUsing() {
        using (var row = new Row()) {
            row.Open();
        }
    }

    void ByCopy(Row first) {
        var row = first;
        row.Open();
    }

    void Unknown(object first) {
        var row = first;
        row.Open();
    }
}
