class Ob { void ev(int a) { } //@ev
}
class Od extends Ob { }
class Bz { void ev(int a) { } void js() { } void go() { } }
class Ba { static Ob ob = Od(); //@ba
}
class B1 {
  final _o = Ba.ob;
  void h1() { _o.ev(1); } //= ev
  void h2() { final q = Ba.ob; q.ev(1); } //= ev
  void h3() { Ba.ob.ev(1); } //= ev
  void h4() { this._o.ev(1); } //= ev
}
final gg = Ba.ob;
void h5() { gg.ev(1); } //= ev
class Gen<T> {
  Gen.js(int a); //@js
  void go() { } //@go
}
void g1() { Gen<int>.js(1); } //= js
void g2() { Gen<int>.js(1).go(); } //= js go
void g3() { Gen.js(1).go(); } //= js go
void g4() { return f(Gen<int>.js(1)); } //= js
void g5() { final a = Gen<int>.js(1); } //= js
void j1(Bz a) { (a, a).seqp(); } //= sp
void j2(Bz a) { final r = (a, a); r.seqp(); } //= sp
void j3(Bz a) { const r = (1, 'a'); r.seqp(); } //= sp
extension Re<A, B> on (A, B) { void seqp() { } } //@sp
extension Rf<A, B, C> on (A, B, C) { void seqp() { } } //@sp3
abstract class Blo<E, S> extends Bas<S> { Blo(S s) : super(s);
  static Ob observer = const Od2();
  void m1() { _bo.ev(1); } //= ev
}
abstract class Bas<S> { Bas(this.s); S s;
  final _bo = Blo.observer;
  void m2() { _bo.ev(1); } //= ev
}
class Od2 extends Ob { const Od2(); }
