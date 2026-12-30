struct Page { func open() {}; func pageOnly() {} }

struct Row {
    var page: Page
    var pages: [Page]
    var maybe: Page?
    func open() {}
    func rowOnly() {}
    func next() -> Row { self }
}

class Base {
    func same() -> Self { self }
    func open() {}
}

class Kid: Base { override func open() {} }

enum Event {
    case row(Row)
    case both(Row, page: Page)
    case none
}

struct Stack<Item> {
    var items: [Item]
    var top: Item? { items.last }
    func change<Other>(_ run: (Item) -> Other) -> Stack<Other> { fatalError() }
}

struct Store {
    var rows: [Row]
    var named: [String: Page]
    var pair: (row: Row, page: Page)
    var make: (Row) -> Page
    func load() throws -> Result<Row, Error> { fatalError() }
}
