public protocol Pri<In, Ou>: Pas { func prt(_ o: Ou, into i: inout In) } //@prt
public protocol Pas<In, Ou> { associatedtype In; associatedtype Ou; func pas(_ i: inout In) -> Ou } //@pas
extension Pri where Ou == Void { public func prt(into i: inout In) { self.prt((), into: &i) } } //= prt prtd
public struct Lzz<LP: Pas> { var lp: LP?; func mk() -> LP { lp! } } //@mk
extension Lzz: Pas { public func pas(_ i: inout LP.In) -> LP.Ou { guard let p = self.lp else { let p = self.mk(); return p.pas(&i) }; return p.pas(&i) } } //= pas mk pas3 pas4
extension Lzz: Pri where LP: Pri { public func prt(_ o: LP.Ou, into i: inout LP.In) { guard let p = self.lp else { let p = self.mk(); p.prt(o, into: &i); return }; p.prt(o, into: &i) } } //= prt mk prt5 prtd
public enum Ctl { //@ctl
    case fg(Col) //@fg
    case bk(Bak) //@bk
}
func c1() -> Ctl { return .bk(.named(1)) } //= bk bak
func c2(_ n: Nam) -> Ctl { .fg(.named(n)) } //= fg named
extension String {
    func bgx(_ c: Nam) -> String { self } //@bgx1
    func bgx(_ c: Col) -> String { self } //@bgx2
    func onb(_ c: Int) -> String { return bgx(.bit(c)) } //= bgx2 bit
}
struct Sty { init(t: Col, b: Bak? = nil) { } } //@sty
func c3() { var a: [Sty] = []; a.append(.init(t: .red2)); _ = a } //= sty
extension Col { static var red2: Col { .named(.red) } } //= named
func c4(_ a: Sty?) { let s: [Sty] = [.init(t: .bit(1), b: .bit(2))]; _ = s } //= sty bit bak
class Bld { func add(_ c: Bool, _ f: (String) -> String) { } } //@bldadd
func c5(_ b: Bld, _ n: Nam) { b.add(true) { $0.bgx(n) } } //= bldadd bgx1
