public protocol Conv { init(p: Int) throws } //@conv
public func command(_ c: @escaping () throws -> ()) -> Int { 0 } //@c0
public func command<A: Conv>(_ c: @escaping (A) throws -> ()) -> Int { 1 } //@c1
public func command<A: Conv, B: Conv>(_ c: @escaping (A, B) throws -> ()) -> Int { 2 } //@c2
public func command<A: Conv>(_ c: @escaping (A) async throws -> ()) -> String { "" } //@c1a
public class Grp { //@grp
    public func command(_ n: String, _ c: @escaping () throws -> ()) { _ = Kit.command(c) } //= c0
    public func command<A: Conv>(_ n: String, _ c: @escaping (A) throws -> ()) { _ = Kit.command(c) } //= c1
    public func command<A: Conv, B: Conv>(_ n: String, _ c: @escaping (A, B) throws -> ()) { _ = Kit.command(c) } //= c2
    public func command<A: Conv>(_ n: String, _ c: @escaping (A) async throws -> ()) { _ = Kit.command(c) } //= c1a
}
public protocol Src { associatedtype E; func asObs() -> Obs<E> } //@asreq
public protocol Typ: Src { func sub(_ a: Int) } //@subreq
extension Typ { public func asObs() -> Obs<E> { Obs() } } //@asext
public class Obs<E> { func go() { } } //@obs
extension Typ { func m1() { asObs().go() } } //= asreq asext obs
extension Typ { func m2() { self.asObs().go() } } //= asreq asext obs
func g1<T: Typ>(_ t: T) { t.asObs().go() } //= asreq asext obs
public protocol Par { associatedtype In; func parse(_ i: inout In) } //@parse
public protocol Prin: Par { func print(_ o: Int, into i: inout In) } //@print
public protocol Prep { mutating func prepend(contentsOf a: [Int]) } //@prep
extension Prep { public mutating func prepend(_ a: Int) { prepend(contentsOf: [a]) } } //@prep1
public struct One<P0, P1> { let p0: P0; let p1: P1 }
extension One: Par where P0: Par, P1: Par, P0.In == P1.In { public func parse(_ i: inout P0.In) { p0.parse(&i); self.p1.parse(&i) } } //= parse
extension One: Prin where P0: Prin, P1: Prin { public func print(_ o: Int, into i: inout P0.In) { self.p1.print(o, into: &i) } } //= print
public struct Two<In> { }
extension Two where In: Prep { func f(_ i: inout In) { i.prepend(contentsOf: [1]); i.prepend(1) } } //= prep prep1
public struct Tre<P: Par> where P.In: Prep { func f(_ i: inout P.In) { i.prepend(contentsOf: [1]) } } //= prep
