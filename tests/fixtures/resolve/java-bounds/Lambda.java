package shop;

interface Handler<T> {
    void handle(T item, int count);
}

class Lambda {
    void run(Object any) {}

    void cast() {
        run((Handler<Row>) (item, count) -> item.open());
    }

    void local() {
        Handler<Cell> handler = (item, count) -> item.open();
    }

    Handler<Row> field = (item, count) -> {
        item.open();
    };
}
