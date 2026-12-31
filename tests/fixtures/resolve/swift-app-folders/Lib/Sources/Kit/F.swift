open class Element: Knot { //@element
    func emp() -> Int { 0 } //@emp
    override func dup(clone: Knot) -> Knot { clone } //@dupe
}
open class Knot { //@knot
    func dup(clone: Knot) -> Knot { clone } //@dupk
    func blank() -> Bool { true } //@blank
}
class Docu: Element { func dup(with a: Int) -> Knot { super.dup(clone: self) } } //= dupe
class Docv: Docu { override func dup(clone: Knot) -> Knot { return super.dup(clone: clone) } } //= dupe
class Pile {
    fileprivate var this: Array<Element> = Array<Element>()
    static var shared: Pile? = nil
    func each() { for one: Element in this { _ = one.emp() } } //= emp
    func many() { for one in this { if (one.emp() == 1) { return } } } //= emp
    func got(_ a: Int) -> Element { this[a] } //@got
    func run() { let held = Self.shared; if let one = held?.got(1), one.emp() == 1 { return } } //= got emp
    func cast(_ k: Knot) { if let one = (k as? Element), one.emp() == 1, !one.blank() { return } } //= emp blank
    func cast2(_ k: Any) { if let one = k as? Pile, let two = one.got(1) as Element? { _ = two } } //= got
    func add(_ all: Element...) { add(all) } //= addl
    func add(_ all: [Element]) { } //@addl
    func add(to all: Knot...) { add(to: all) } //= addk
    private func add(to all: [Knot]) { } //@addk
    func add(to all: Pile...) { add(to: all) } //= addp
    private func add(to all: [Pile]) { } //@addp
}
extension Array where Element == UInt8 { func hexa() -> String { "" } } //@hexa
extension Array where Element == UInt8 {
    func dige() -> [Element] { self } //@dige
}
extension String {
    var raws: Array<UInt8> { Array(self.utf8) }
    func h1() -> String { self.raws.dige().hexa() } //= dige hexa
    func cut(_ a: Int) -> String { self } //@cut
    func h2() -> String { let str = String(self).uppercased(); return str.cut(1) } //= cut
    func h3() -> [String] { self.components(separatedBy: ",").filter { !$0.isEmpty }.map { $0.cut(2) } } //= cut
    func h4() -> [String] { self.split(separator: ",").map { String($0).cut(2) } } //= cut
}
struct Tok { let text: String
    lazy var parts: String = self.text.cut(3) //= cut
}
final class Lzy<In, LzP: Pas>: Pas where In == LzP.In { //@lzy
    internal var lzp: LzP?
    let make: () -> LzP
    init(_ make: @escaping () -> LzP) { self.make = make }
    func pas(_ i: inout LzP.In) -> LzP.Ou { //@pas4
        guard let one = self.lzp else {
            let one = self.make()
            self.lzp = one
            return one.pas(&i)
        }
        return one.pas(&i) //= pas pas3
    }
}
enum Cond<First: Pas, Second: Pas> {
    case first(First)
    case second(Second)
    case both(Int, Second.Type, Element)
    func go(_ i: inout First.In) {
        switch self {
        case .first(let first):
            _ = first.pas(&i) //= pas pas3 pas4
        case .second(let second): break
        case .both(_, _, let one): _ = one.emp() //= emp
        }
    }
}
extension Cond where First: Pri { func went(_ o: First.Ou, _ i: inout First.In) {
    switch self {
    case .first(let first):
        first.prt(o, into: &i) //= prt prt5 prtd
    default: break
    }
} }
struct Oper { init(lhs: Int, rhs: Int) { } } //@oper
enum Ops { case two(Int, Oper.Type)
    func make() -> Oper? {
        switch self {
        case .two(let power, let type):
            return type.init(lhs: power, rhs: 1) //= oper
        }
    }
}
public struct Bunch<T> { mutating func push(_ t: T) { } } //@push
public struct Watch<E> { } //@watch
extension Watch { typealias s = Bunch<(E) -> Void> } //@watchs
class Watcher<E> {
    typealias Watchers = Watch<E>.s
    var all = Watchers()
    var pairs = Bunch<(at: Int, row: E)>()
    func f(_ e: E) { all.push { _ in } } //= push
    func g(_ e: E) { pairs.push((1, e)) } //= push
}
public struct Digi<B: Cnv> {
    let made: B
    init(_ a: Int) where B == Cs.Utf { self.made = .init() } //= utf
}
extension Cnv { static func utfs() -> Self where Self == Cs.Utf { .init() } } //= utf
struct Big { typealias Word = UInt; func f() { _ = Word.approx(1) } } //= approx
extension FixedWidthInteger { static func approx(_ a: Int) -> Self { 0 } } //@approx
extension Outw.Inn { init(_ name: String) { self.init() }  //@inni
    static func dec(_ s: String) -> Outw.Inn? { let one = Self(s); return one } //= inn
}
public struct Outw { public struct Inn { init() { } } } //@inn
struct Wher { let `where`: Element?; func f() { if let `where` = self.where { [1].forEach { _ in _ = `where`.emp() } } } } //= emp
