package s;
import s.Spec.*;
class Use {
  void f1() { Opt.builder("a").type(int.class).build(); } //= bobuilder btype bobuild
  void f2() { Opt.builder("a").type(int.class).names("b").label("c").build().longest(); } //= bobuilder btype bonames blabel bobuild blongest
  void f3() { Pos.builder().label("c").index("0").build(); } //= bpbuilder blabel bpindex bpbuild
  void f4() { Spec.Opt o = Spec.Opt.builder("a").label("x").build(); } //= bobuilder blabel bobuild
  void f5() { Pos.Builder b = Pos.builder(); b.label("a").build(); } //= bpbuilder blabel bpbuild
}
abstract class Refl<B extends Refl<B>> { B asThis() { return (B) this; } } //@basthis
class Hash extends Refl<Hash> { Hash go() { return asThis(); } void end() { } } //@bgo
class Hash2 { void f(Hash h) { h.asThis().go().end(); } } //= basthis bgo
