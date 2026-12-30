import java.util.*;
import java.util.function.*;

class Row {
    void open() {}
    Page page() { return new Page(); }
    int id() { return 1; }
}

class Page {
    void open() {}
}

record Line(Row row, Page page) {}

record Two<A, B>(A first, B second) {}

enum Mode {
    ON;
    void open() {}
}

class Uses {
    List<Row> rows;
    Map<String, Page> pages;

    void conditional(boolean wide, Row one, Row other) { (wide ? one : other).open(); }

    void chosen(boolean wide, Row one) {
        var row = wide ? one : new Row();
        row.open();
    }

    void cast(Object value) {
        var page = (Page) value;
        page.open();
    }

    void looped() {
        for (var row : rows) row.open();
        for (var page : pages.values()) page.open();
    }

    void several(Page... all) { all[0].open(); }

    void taken(Object value) {
        if (value instanceof Line(var row, var page)) page.open();
    }

    void array() { new Row[] { new Row() }[0].open(); }

    void arms(Mode mode) {
        var page = switch (mode) { case ON -> new Page(); default -> null; };
        page.open();
    }

    void applied(Function<Row, Page> change, Row row) { change.apply(row).open(); }

    <T extends Row> void bounded(List<T> all) { all.get(0).open(); }

    void named() { Mode.valueOf("ON").open(); }

    void diamond() { new Two<>(new Row(), new Page()).second().open(); }

    void sorted() { rows.sort(Comparator.comparing(row -> row.id())); }

    void differing(boolean wide, Row row, Page page) { var it = wide ? row : page; it.open(); }

    void unknown(boolean wide) { var row = wide ? Library.load() : null; row.open(); }

    void unknownLoop() { for (var row : Library.all()) row.open(); }
}
