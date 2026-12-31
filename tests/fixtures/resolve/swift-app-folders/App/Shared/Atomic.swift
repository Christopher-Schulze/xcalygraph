final class Atomic { init(_ a: Int) { } } //@atomic
func fetch(_ a: Atomic) -> Int { 1 } //@fetch
extension Row { func more() { } } //@more
