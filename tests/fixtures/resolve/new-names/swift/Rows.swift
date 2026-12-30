class Row { func run() {} }
class Fox { func run() {} }

class Holder {
  var row: Row
  func field() { row.run() }
  func unknown(_ all: [Any]) { for (_, row) in all { row.run() } }
  func same() { guard let row else { return }; row.run() }
  func parts(_ o: Any) {
    switch o {
    case let .two(_, row): row.run()
    default: break
    }
  }
}
