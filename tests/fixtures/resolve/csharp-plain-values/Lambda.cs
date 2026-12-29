using System;

namespace Shop;

class Options {
    public Action<Row, int>? Loaded { get; set; }
    public event Action<Cell>? Closed;
}

class Lambdas {
    void ByEvent(Options options) {
        options.Loaded += (row, count) => row.Open();
        options.Closed += cell => cell.Open();
    }

    void ByVariable() {
        Action<Row> run = row => row.Open();
        Func<string, Cell, int> other = (key, cell) => { cell.Open(); return 1; };
    }

    void Unknown() {
        var run = Make();
        run += row => row.Open();
    }
}
