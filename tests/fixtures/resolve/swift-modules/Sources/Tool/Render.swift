import Rows

extension Row {
    func render() -> String { mark() }

    func mark() -> String { "" }
}

func show(row: Row) -> String {
    return row.render()
}
