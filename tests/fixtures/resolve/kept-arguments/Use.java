package shop;

import static java.util.Objects.requireNonNull;

import java.util.Objects;

class Row {}

class Cell {}

class Store {
    void put(Row row) {}

    void put(Cell cell) {}

    void pair(Row row, Cell cell) {}

    void pair(Cell cell, Row row) {}
}

class Use {
    static <T> T same(T value) { return value; }

    static <T> T first(T value, int count) { return value; }

    void ofRow(Store store, Row row) { store.put(same(row)); }

    void ofCell(Store store, Cell cell) { store.put(Use.first(cell, 1)); }

    void twice(Store store, Row row) { store.put(same(same(row))); }

    void checked(Store store, Cell cell) { store.put(Objects.requireNonNull(cell, "cell")); }

    void imported(Store store, Row row) { store.put(requireNonNull(row)); }

    // Which of the two calls is meant stands nowhere.
    void unsure(Store store, Row row, Cell cell) { store.pair(same(row), same(cell)); }
}
