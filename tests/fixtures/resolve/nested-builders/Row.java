package shop;

class Row {
    static class Builder {
        Builder size(int count) { return this; }
        Row build() { return new Row(); }
    }
}

class Cell {
    static class Builder {
        Builder size(int count) { return this; }
        Cell build() { return new Cell(); }
    }

    Cell own() { return new Builder().size(1).build(); }
    Row other() { return new Row.Builder().size(1).build(); }
}

class Use {
    Row direct() { return new Row.Builder().build(); }
    void typed(Cell.Builder builder) { builder.size(2); }
}
