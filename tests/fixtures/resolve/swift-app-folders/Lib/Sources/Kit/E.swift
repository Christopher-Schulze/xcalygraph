extension Ofb { public struct Of3<P0: Pas, P1: Pas>: Pas where P0.In == P1.In, P0.Ou == P1.Ou { //@of3
    public let p0: P0, p1: P1
    public func pas(_ i: inout P0.In) -> P0.Ou { //@pas3
        self.p1.pas(&i) //= pas pas4
    }
} }
extension Ofb.Of3: Pri where P0: Pri, P1: Pri {
    public func prt(_ o: P0.Ou, into i: inout P0.In) { //@prt5
        do { self.p1.prt(o, into: &i) } //= prt prtd
    }
}
extension Ofb.Of3: Pri2 where P0: Pri, P1: Pri { public func prt2(_ o: P0.Ou, into i: inout P0.In) { p0.prt(o, into: &i) } } //= prt prt5 prtd
extension Pri where In: Hashable { public func prt(_ o: Ou, into i: inout In) { } } //@prtd
extension Pri where In == String { public func prt(_ o: Ou) -> In { "" } } //@prtx
public struct Of4<P1: Pas> { let p1: P1; let o: Optional<P1>? }
extension Of4 where P1: Pri { func a(_ i: inout P1.In, _ x: P1.Ou) { try self.o?.prt(x, into: &i); switch 1 { default: p1.prt(x, into: &i) } } } //= prt prt5 prtd
public protocol Obs { associatedtype E } //@obsp
public class Src: Srcs { public func sub<O: Obs>(_ o: O) -> Int { 0 } } //@subo
public protocol Srcs { } //@srcs
extension Srcs { public func sub(_ on: @escaping (Int) -> Void) -> Int { 1 } } //@subc
func h1(_ s: Src) { _ = s.sub { e in } } //= subc
func h2<O: Obs>(_ s: Src, _ o: O) { _ = s.sub(o) } //= subo
public struct Dis { static func mak(_ all: [Int]) -> Dis { Dis() } } //@maka
extension Dis { static func mak() -> Dis { Dis() } } //@maks
extension Dis { static func mak(with f: () -> Void) -> Dis { Dis() } } //@makw
extension Dis { static func mak(_ a: Int, at b: Int) -> Dis { Dis() } } //@makt
func h3(_ f: (() -> Void)?) {
    let one = f.map(Dis.mak(with:)) //= makw
    let two = Dis.mak() //= maks
    let tre: (Int, Int) -> Dis = Dis.mak(_:at:) //= makt
}
extension Num { init<T: BinaryInteger>(_ v: T) { self.init() } } //@numi
extension Num { init<T: BinaryFloatingPoint>(_ v: T) { self.init() } } //@numf
extension Num { init(_ v: UnsafeRawBufferPointer) { self.init() } } //@numu
public struct Num { init() { } } //@numn
extension Num { init?<T: BinaryInteger>(ex v: T) { self.init(v) } } //= numi
extension Num { init?<T>(ex v: T) where T: BinaryFloatingPoint { self.init(v) } } //= numf
