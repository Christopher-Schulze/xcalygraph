public enum Nam { case red } //@nam
public enum Col { //@col
    case named(Nam) //@named
    case bit(Int) //@bit
}
public enum Bak { case named(Int); case bit(Int) } //@bak
public struct Txt {
    public func app(_ c: Nam) -> Txt { app(.named(c)) } //@app1
    public func app(_ c: Col) -> Txt { self } //@app2
    public func bg(_ c: Bak) -> Txt { self } //@bg
    func t1() { _ = app(.bit(1)) }  //= app2 bit
    func t2() -> Col { .named(.red) } //= named
    func t3() -> Txt { return bg(.named(1)) } //= bg bak
}
open class Nod { //@nod
    open func copy(with z: Int) -> Nod { self } //@copyw
    open func copy(clone: Nod) -> Nod { self } //@copyc
    func copy(clone: Nod, parent: Nod?) -> Nod { self } //@copyp
}
class Com: Nod {
    override func copy(with z: Int) -> Nod { return copy(clone: self) } //= copycc
    override func copy(clone: Nod) -> Nod { //@copycc
        return copy(clone: clone, parent: nil) }
    func own() { _ = copy(clone: self, parent: nil) } //= copyp
}
class Doc: Nod { override func copy(with z: Int) -> Nod { let c = Nod(); return copy(clone: c) } } //= nod copyc
struct Bag<T> { //@bag
    mutating func insert(_ t: T) -> Int { 0 } } //@insert
class Hold<E> { typealias Observers = Bag<E> //@obsa
    var obs = Observers() //= obsa
    func f(_ e: E) { _ = obs.insert(e) } } //= insert
extension String { var bits: [UInt8] { [] }; func md() -> [UInt8] { self.bits.dig() } } //= dig
extension Array where Element == UInt8 { func dig() -> [UInt8] { self } } //@dig
extension Int { func bys(total: Int = 1) -> [UInt8] { [] } } //@bys
func h1(_ n: Int) { _ = n.bys() + [1] } //= bys
func h2(_ n: Int) { let a = n.bigEndian.bys(); _ = a.dig() } //= bys dig
extension String { func trim(ch: Character) -> String { self } } //@trim
func h3(_ s: String) { _ = s.split(separator: ",").map { String($0).trim(ch: " ") } } //= trim
func h4(_ s: [String]) { _ = s.map { $0.trim(ch: " ") } } //= trim
