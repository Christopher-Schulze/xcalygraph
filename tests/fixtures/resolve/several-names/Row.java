package shop;

class Row {
    void load() {}
}

class Use {
    private Row first = null, second;

    void fields() { first.load(); }
    void others() { second.load(); }

    void locals() {
        Row one = null, two = make(1, 2), three;
        one.load();
    }

    void loop() {
        for (Row at = new Row(), end = null; at != end; at = null) { at.load(); }
    }

    Row make(int a, int b) { return new Row(); }

    void not(Cell first, Row second) { first.load(); }
}

class Cell {
    void load() {}
}
