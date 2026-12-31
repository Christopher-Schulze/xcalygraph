#include "shop.hpp"
struct Other { int size(); void *data(); void req(); void chk(int); void nm(); void add(int,int); void add(int); };
const char *cx::It::nm() const { return ""; } //@nm
void f1(const cx::membuf &b) { auto n = b.size(); } //= size
void f2() { cx::membuf b; b.size(); b.data(); } //= size data
void f3(cx::mb2 &b) { b.size(); } //= size
void f4(cx::mem<char> b) { b.data(); } //= data
void f5(cx::App &a) { int v; a.add("a", v)->req(); } //= add req
void f6(cx::App &a) { a.add("a")->chk(1)->req(); } //= add1 chk req
void f7(cx::App &a) { int v; a.add("a", v, "x")->chk(1); } //= add chk
void f8(cx::Set &s) { s[0].req(); } //= req idx
void f9(cx::Set &s) { auto n = s[0]; n.req(); } //= req idx
void g1(cx::Set &s) { for (auto i = s.begin(); i != s.end(); ++i) { i.nm(); i->req(); (*i).req(); } } //= nm req begin end
void g2(cx::Set &s) { for (auto &i : s) { i.req(); } } //= req
void g3() { auto b = cx::mem<char>(); b.size(); } //= size mem
void g4() { cx::mem<char, 20> b; b.grow(); b.size(); } //= size grow
void g5(cx::buffer<char> &b) { b.size(); } //= size
int g6(cx::App *a) { auto *o = a->add("x"); o->req(); return 1; } //= add1 req
struct Oth3 { void help(); void hel2(); void hel3(); void size(); };
void h1(cy::Opts &o) { o.help(); } //= help
void h2(cy::Opts &o) { o.hel2({}, true); } //= hel2
void h3(cy::Opts &o) { o.hel3(); } //= hel3
void h4(const cy::txt &b) { b.size(); } //= size
void i1(cz::Tree &t) { int n = 3; t.put(n); } //= puti
void i2(cz::Tree &t) { t.put(1.5); } //= putd
void i3(cz::Tree &t) { t.put(true); } //= putb
void i4(cz::Tree &t) { char text[9]; t.put(text); } //= putt
void i5(cz::Tree &t, int argc, char **argv) { t.put(argc); } //= puti
void i6(cz::Tree &t) { t.put("a", true); } //= puts
void i7(cz::Tree &t) { t.put(double(1)); } //= putd
void i8(const cz::Tree &t) { t.up(); } //= upc
void i9(cz::Tree &t) { t.up(); } //= up
void j1(cz::Tree &t, std::istream &in) { t.load(in); } //= narrow
void j2(cz::Tree &t) { t = cz::Tree{}; } //= move tree
void j3(cz::Tree &t, const cz::Tree &o) { t = o; } //= copy
void j4(cz::Tree &t, Unknown &in) { t.load(in); } //= narrow wide
