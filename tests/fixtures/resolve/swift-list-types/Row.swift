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
