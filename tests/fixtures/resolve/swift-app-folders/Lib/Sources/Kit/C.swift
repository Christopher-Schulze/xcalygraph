public protocol Cnv { associatedtype O; func app(_ i: Int) -> O } //@cnv
public enum Cs { }
extension Cs { public struct Utf: Cnv { public init() { } public func app(_ i: Int) -> Int { i } } } //@utf
extension Cnv where Self == Cs.Utf { public static var utf: Self { .init() } } //= utf
extension Cnv where Self == Cs.Utf { public static func mk() -> Self { Self() } } //= utf
public enum Ofb<In> { }
extension Ofb { public struct Of2<P0, P1> { public let p0: P0, p1: P1 } } //@of2
extension Ofb.Of2: Prin
where
    P0: Prin, P1: Prin,
    P0.In == P1.In
{
    public func parse(_ i: inout P0.In) { try! self.p1.parse(&i) } //= parse
    public func print(_ o: Int, into i: inout P0.In) { do { try self.p1.print(o, into: &i) } catch let e { } } //= print
}
extension FixedWidthInteger { func byz(total: Int = 1) -> Array<UInt8> { [] } } //@byz
extension String { public var bys2: Array<UInt8> { Array(self.utf8) } } //@bys2
extension String { func md2() -> String { self.bys2.dig().dig(); return "" } } //= dig
func k1(_ n: UInt64) { let a = n.byz(total: 8); _ = a.dig() } //= byz dig
func k2(_ n: UInt64) { let l = UInt64(n) &* 8; let a = l.byz(total: 8) } //= byz
func k3(_ s: String) { let k = s.trim(ch: "a"); if k.trim(ch: "b") == "" { } } //= trim
class Lz<LP: Par> { let lp: LP; init(_ l: LP) { lp = l } } //@lz
extension Lz where LP: Prin { func pr(_ i: inout LP.In) { let q = lp; q.print(1, into: &i); guard let z = Optional(lp) else { return }; z.print(1, into: &i) } } //= print
