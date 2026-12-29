struct Row {}

extension Row {
    func render() -> String { "" }
}

func other(row: Row) -> String {
    return row.render()
}
