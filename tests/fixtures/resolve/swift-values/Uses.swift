struct Uses {
    let store: Store
    let rows: [Page]

    func closures() { store.rows.filter { $0.page.isOpen }.forEach { row in row.rowOnly() } }

    func mapped() { store.rows.map { $0.page }.forEach { $0.pageOnly() } }

    func keyPath() { store.rows.map(\.page).first?.pageOnly() }

    func flat() { for page in store.rows.flatMap({ $0.pages }) { page.pageOnly() } }

    func second() { _ = store.rows.reduce(0) { sum, row in row.rowOnly(); return sum } }

    func dictionary() { for (_, page) in store.named { page.pageOnly() } }

    func part() { store.pair.page.pageOnly() }

    func parts() {
        let (row, _) = store.pair
        row.rowOnly()
    }

    func function(row: Row) { store.make(row).pageOnly() }

    func cases(event: Event) {
        switch event {
        case .row(let row): row.rowOnly()
        case let .both(_, page): page.pageOnly()
        case .none: break
        }
    }

    func tested(event: Event) {
        guard case .both(let row, _) = event else { return }
        row.rowOnly()
    }

    func result() throws { try store.load().get().rowOnly() }

    func generic(stack: Stack<Row>) { stack.top?.rowOnly() }

    func changed(stack: Stack<Row>) { stack.change { $0.page }.top?.pageOnly() }

    func own(kid: Kid) { kid.same().open() }

    func made() {
        let rows = [Row(), Row()]
        rows[0].rowOnly()
    }

    func again(row: Row) {
        let row = row.page
        row.pageOnly()
    }

    func choice(first: Bool, row: Row) {
        let page = first ? row.page : Page()
        page.pageOnly()
    }

    func cast(value: Any) { (value as? Row)?.rowOnly() }

    func kind(value: Any) {
        switch value {
        case let page as Page: page.pageOnly()
        default: break
        }
    }

    func sameNameOfAnother() { for row in rows { row.pageOnly() } }

    func unknown() { for row in Library.load() { row.open() } }

    func unknownCase(event: Library.Event) { if case .row(let row) = event { row.open() } }

    func unknownClosure() { Library.each { row in row.open() } }
}
