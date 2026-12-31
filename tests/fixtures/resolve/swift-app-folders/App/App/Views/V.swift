class V1 { let a = Row(1) } //= row
class V2 { private let d = Atomic(0); func f() { _ = fetch(d) } } //= atomic fetch
class V3 { func f() { helper(1).go() } } //= helper go
class V4 { func f(r: Row) { r.more() } } //= more
