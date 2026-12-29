package shop;

class Cell {
    void open() {}
}

class Row {
    void open() {}
}

class Outer {
    Cell held;

    void load() {}

    void far() {}

    class Inner {
        Row held;

        void load() {}

        void run() {
            held.open();
            load();
            far();
        }
    }
}
