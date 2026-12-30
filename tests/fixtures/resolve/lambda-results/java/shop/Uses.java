package shop;

import java.util.List;
import java.util.Optional;
import java.util.function.Function;
import java.util.stream.Collectors;

class Page {
    void pageOnly() {}
}

class Row {
    private Page page;
    Page page() { return page; }
    List<Page> pages() { return null; }
    void rowOnly() {}
    <R> R map(Function<Row, R> change) { return change.apply(this); }
}

class Uses {
    private List<Row> rows;
    private Row held;

    void reference() { rows.stream().map(Row::page).findFirst().get().pageOnly(); }

    void lambda() { rows.stream().map(row -> row.page()).forEach(page -> page.pageOnly()); }

    void flat() { rows.stream().flatMap(row -> row.pages().stream()).forEach(page -> page.pageOnly()); }

    void collected() {
        var pages = rows.stream().map(Row::page).collect(Collectors.toList());
        pages.get(0).pageOnly();
    }

    void optional(Optional<Row> row) { row.map(it -> it.page()).get().pageOnly(); }

    void own(Row row) { row.map(it -> it.page()).pageOnly(); }

    Object other() {
        return new Object() {
            Page held = new Page();
            void run() { held.pageOnly(); }
        };
    }

    void field() { held.rowOnly(); }

    void unknown() { rows.stream().map(row -> Library.convert(row)).findFirst().get().pageOnly(); }
}
