import 'b.dart';
class C1 { //@v_c1
  final int a;
  new(this.a, [int? b]) { ini(); }  //= v_ini
  new named(this.a);
  factory other(int a) => C1(a); //@v_oth
  factory new.fac(int b) => C1(b);
  void go() { } //@v_go1
  void ini() { } //@v_ini
}
class P1(final int x, {this.y = 1}) { int y; void go() { ini2(); } //= v_ini2
  void ini2() { } //@v_ini2
}
class P2.named(final int x);
class const P3(final int x);
void f1() { C1(1).go(); } //= v_c1 v_go1
void f2(C1 c) { c.go(); } //= v_go1
class Gen<T> {
  Gen.js(int a); //@v_genj
  static Gen<int> st() => Gen.js(1); //= v_genj
  void go() { } //@v_geng
}
void g1() { Gen<int>.js(1).go(); } //= v_genj v_geng
void g2() { final a = Gen<int>.js(1); a.go(); } //= v_genj v_geng
abstract class Ob { void ev(int a) { } } //@v_ev
class Bl { static Ob ob = const Od(); static Ob? _st; static Ob get st => _st!; //@v_bl
  final _o = Bl.ob;
  void h1() { _o.ev(1); } //= v_ev
  void h2() { Bl.st.ev(1); } //= v_ev
  void h3() { Bl.ob.ev(1); } //= v_ev
}
mixin Fac { Pw get pw; } //@v_fac
class Pw { void bld(int a) { } } //@v_bld
class Vi with Fac { final Pw pw; Vi(this.pw); }
class Us { final Fac _v; Us(this._v); void h() { _v.pw.bld(1); } } //= v_bld
class Cc { static const inst = Cc(); const Cc(); void fj(int a) { } } //@v_fj
void i1() { Cc.inst.fj(1); } //= v_fj
class Cu { //@v_cu
  void inc() { } } //@v_inc
void bt<B extends Cu, S>(String d, {required B Function() bu, dynamic Function(B b)? act}) { } //@v_bt
void i2() { bt<Cu, int>('a', bu: Cu.new, act: (c) => c.inc()); } //= v_bt v_inc
void i3() { bt('a', bu: () => Cu(), act: (c) => c.inc()); } //= v_bt v_inc v_cu
extension Re<A, B> on (Pr<A>, Pr<B>) { void seqp() { } } //@v_seqp
extension Rf<A, B, C> on (Pr<A>, Pr<B>, Pr<C>) { void seqp() { } } //@v_seqp3
class Pr<T> { } //@v_pr
void j1(Pr<int> a) { (a, a).seqp(); } //= v_seqp
void j2(Pr<int> a) { (a, a, Pr<int>()).seqp(); } //= v_seqp3 v_pr
abstract class Bb<S> { void emi(S s) { } } //@v_emi
mixin Rp<S> on Bb<S> { void emi(S s) { super.emi(s); } } //= v_emi
mixin Wr { String xs() => ''; } //@v_xs
mixin Hp<T> { void att(T a) { } } //@v_att
abstract class Nd with Wr, Hp<Nd> { Nd? get par; List<Nd> kids = []; } //@v_nd
class El extends Nd { El(); Nd? get par => null; El? root; } //@v_el
void k1(El e) { e.xs(); e.att(e); e.root!.xs(); e.kids.first.att(e); } //= v_xs v_att
void k2(Nd n) { var c = n is El ? n : n.par; while (c != null) { c.xs(); c = c.par; } } //= v_xs
void k3(List<Nd> n) { for (final e in n) { e.att(e); } n[0].xs(); n.map((e) => e.xs()); } //= v_att v_xs
class Bz { void go(){} void fj(){} void inc(){} void xs(){} void att(){} void ev(){} void bld(){} void seqp(){} void emi(){} void ini(){} void ini2(){} }
