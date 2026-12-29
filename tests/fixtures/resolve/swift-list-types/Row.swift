struct Row {
    func open() {}
    func close() {}
}

struct Cell {
    func open() {}
    func close() {}
}

struct Grid {
    subscript(index: Int) -> Cell { Cell() }
}

func byIndex(rows: [Row], at index: Int) {
    let row = rows[index]
    row.open()
}

func bySlice(rows: [Row], from start: Int) {
    let part = rows[start...]
    part.first?.open()
}

func byGenericList(rows: ArraySlice<Row>) {
    for row in rows {
        row.open()
    }
}

func byCopy(first: Row) {
    let row = first
    row.open()
}

func byOwnSubscript(grid: Grid) {
    let cell = grid[1]
    cell.open()
}

func byNumber(rows: [Row]) {
    for (index, row) in rows.enumerated() {
        row.open()
    }
}

struct Store {
    var rows: [Row]
    var cells: [Cell]

    func at(_ index: Int) {}
    func at(_ row: Row) {}

    func inPath(from start: Int) {
        let place = rows[start...].firstIndex(where: { _ in true })!
        at(place)
    }
}

func throughIndex(stores: [Store]) {
    let row = stores[0].rows.first
    row?.open()
}

struct Queue {
    struct Place {}

    struct Item { var ready: Bool }

    var items: ArraySlice<Item> { [] }

    func drop(at index: Int) {}
    func drop(at place: Place) {}

    func add(_ items: [Item]) {}
    func add(_ item: Item) {}

    func first() {
        guard let index = items.firstIndex(where: { $0.ready })
        else { return }
        drop(at: index)
    }

    func behind(start: Int) {
        if let next = items[start...].firstIndex(where: { $0.ready }) {
            drop(at: next)
        }
    }

    func more(known: [Item], last: Item) {
        let all = known + [last]
        add(all)
    }
}

extension Queue {
    func add(_ items: ArraySlice<Item>) {}

    mutating func last(known: [Item], extra: Item) {
        guard let index = items.firstIndex(where: { $0.ready })
        else { return }
        drop(at: index)
        let part = known[0...1]
        add(part)
        let longer = part + [extra]
        add(longer)
    }
}
