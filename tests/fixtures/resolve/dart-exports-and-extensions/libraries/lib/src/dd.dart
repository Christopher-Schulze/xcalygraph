class Bz2 { void ev2() { } void ato() { } void cop() { } }
class Sq { //@sqc
  factory Sq.single(int a) => Sq2(); //@single
  factory Sq.many(int a) = Sq2; //@many
  void ato() { } //@ato
}
class Sq2 implements Sq { Sq2(); void ato() { } }
void a1() { Sq.single(1).ato(); } //= single ato
void a2() { final q = Sq.many(1); q.ato(); } //= many ato
abstract class Ex {
  Sq call(int a); //@ex
}
void a3(Ex e) { e(1).ato(); } //= ato
class En { final Ex key; En(this.key); void f() { key(1).ato(); } } //= ato
void a4(En e) { e.key(1).ato(); } //= ato
void a5(List<En> l) { for (final e in l) { e.key(2).ato(); } } //= ato
Iterable<Sq> a6() sync* { yield Sq.single(1)..ato(); } //= single ato
class Nl<E extends Sq> { void a7(E v) { v.ato(); } //= ato
  void a8(List<E> v) { v.first.ato(); for (final e in v) { e.ato(); } } //= ato
}
void a9<E extends Sq>(E v) { v.ato(); } //= ato
typedef Fn = Sq Function(int a);
void b1(Fn f) { f(1).ato(); } //= ato
void b2(Fn? f) { f!(1).ato(); } //= ato
void b3(Object v) { if (v is Sq) { v.ato(); } } //= ato
void b4(Object v) { if (v is Sq) v.ato(); } //= ato
void b5(Object v) { final s = switch (v) { final Sq q => q.ato(), _ => 1 }; } //= ato
void b6(Object v) { final s = v is Sq ? v.ato() : 1; } //= ato
void b7(Object v) { if (v is! Sq) return; v.ato(); } //= ato
void b8(Object v) { if (v case Sq q) { q.ato(); } if (v is Sq && v.ato() == 1) { } } //= ato
void b9(Sq? v) { v?.ato(); v!.ato(); (v as Sq).ato(); } //= ato
void c1(bool b, Sq v) { (b ? v : v).ato(); final w = b ? v : v; w.ato(); } //= ato
void c2(Sq? a, Sq v) { (a ?? v).ato(); final w = a ?? v; w.ato(); } //= ato
Future<Sq> c3() async => fz(); //@c3
void c4() async { (await c3()).ato(); final w = await c3(); w.ato(); } //= ato c3
void c5(Map<int, Sq> m) { m[1]!.ato(); m.forEach((k, v) => v.ato()); m.values.map((v) => v.ato()); } //= ato
void c6(Iterable<Sq> m) { m.where((v) => true).first.ato(); m.toList()[0].ato(); m.fold(1, (a, v) => v.ato()); } //= ato
