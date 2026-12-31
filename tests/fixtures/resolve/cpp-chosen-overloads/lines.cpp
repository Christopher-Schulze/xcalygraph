namespace li {
class Res { public:
  int num() const { return 1; } //@numl
};
class Ops { public:
  Res
  run(int a);
  Res
  set(int a);
};
inline Res Ops::run(int a) { return Res(); } //@runl
Res Ops::set(int a) { return Res(); } //@setl
void k1(Ops &o) { auto r = o.run(1); r.num(); } //= runl numl
void k2(Ops &o) { auto r = o.set(1); r.num(); } //= setl numl
}
namespace lo {
struct Base { virtual void told(int a, const char *b) = 0; };
void first() {
  struct Told : Base { //@told1
    void told(int a, const char *b) override { } //@one
  };
  Told t; //= told1
  t.told(1, "a"); //= one
}
void second() {
  struct Told : Base { //@told2
    void told(int a, const char *b) override { } //@two
  };
  Told t; //= told2
  t.told(1, "a"); //= two
}
}
