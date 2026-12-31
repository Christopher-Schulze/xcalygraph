class Dz { void inc() { } //@inc3
}
void bs<B>(String d, {required B Function() build, dynamic Function(B b)? act, dynamic Function()? expect}) { }
void i1() {
  bs<Dz>(
    'a',
    build: Dz.new,
    act: (c) => c.inc(), //= inc3
  );
}
void i2() {
  bs<Dz>(
    'a',
    act: (c) => c.inc(), //= inc3
  );
}
void i3() {
  bs<Dz>(
    'a',
    act: (c) => c.inc(), //= inc3
    expect: () => <int>[1],
  );
}
void i4() {
  bs<Dz>(
    'a',
    act: (c) => c.inc(), //= inc3
    expect: () => [1],
  );
}
