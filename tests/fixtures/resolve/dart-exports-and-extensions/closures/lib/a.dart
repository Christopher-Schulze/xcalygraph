class Cu<S> { void inc() { } //@inc
}
class C2 extends Cu<int> { //@c2
  void inc() { } //@inc2
}
class Bz { void inc() { } void nxt() { } void onea() { } }
void bt<B extends Cu<S>, S>(String d, {required B Function() build, dynamic Function(B b)? act, dynamic Function()? expect}) { } //@bt
void i1() { bt<C2, int>('a', build: C2.new, act: (c) => c.inc()); } //= bt inc2
void i2() { bt<C2, int>('a', build: C2.new, act: (c) => c.inc(),); } //= bt inc2
void i3() { bt<C2, int>('a', build: () => C2(), act: (c) => c.inc(),); } //= bt inc2 c2
void i4() { bt<C2, int>('a', act: (c) => c.inc()); } //= bt inc2
void i5() { bt<C2, int>('a', act: (c) { c.inc(); }); } //= bt inc2
void i6() {
  bt<C2, int>('a', act: (c) => c.inc()); //= bt inc2
}
void i7() { //@i7
  bt<C2, int>(
    'a', act: (c) => c.inc()); //= inc2
}
void i8() {
  bt<C2, int>(
    'a', act: (c) => c.inc() //= inc2
    );
}
void main() { gp('a', () { bt<C2, int>('a', act: (c) => c.inc()); }); } //= bt inc2
class Hd { void nxt(int a) { } //@nxt
}
typedef Cb = void Function(
  int o,
  Hd h,
);
class In { //@in
  In({Cb? onReq});
}
void j3() { In(onReq: (o, h) { h.nxt(1); }); } //= nxt in
void j4() {
  final q = In(
    onReq: (o, h) {
      h.nxt(1); //= nxt
    },
  );
}
