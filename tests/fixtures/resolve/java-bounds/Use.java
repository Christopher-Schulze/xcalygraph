package shop;

class Row {
    void open() {}
}

interface Named {
    void show();
}

class Cell {
    void open() {}

    void show() {}
}

class Box<T extends Row> {
    T held;

    void run() {
        held.open();
    }

    <T extends Cell> void own(T item) {
        item.open();
    }

    <T> void free(T item) {
        item.open();
    }
}

class Use {
    <T extends Row & Named> void both(T item) {
        item.open();
        item.show();
    }
}
