using System;
namespace Shop;

enum Level { Low, High }

class Row {}

class Log {
    public void At(string name, Level level) {}
    public void At(string name, Row row) {}
    public void Each(string name, params Row[] rows) {}
    public void Each(Func<Row, int> take, params string[] names) {}
    public void Each(string name, Func<Row, int> take, int size = 0) {}
}

class Use {
    void Shift(Log log, Level level, int step) {
        var next = level + step;
        log.At("a", next);
    }

    void Lambda(Log log) {
        log.Each("a", row => 1);
    }

    void Noted(Log log, Row row) {
        log.At(
            // Which one it is.
            "a",
            /* the row */ row);
    }
}

class Push {
    static void Add(params Row[] rows) { Add(rows.AsSpan()); }
    static void Add(params ReadOnlySpan<Row> rows) {}
    static void Name(string key, object value) {}
    static void Name<T>(string key, Func<T, bool> test) {}
    static void Of<T>() { Name("a", typeof(T).FullName!); }
}
