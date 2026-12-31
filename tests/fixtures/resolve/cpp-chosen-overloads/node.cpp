#include "node.hpp"
int N::sel(const char_t* query, Vs* vars) const { return 1; } //@sel
int N::sel(const Q& query) const { return 2; } //@selq
int N::lod(const char_t* a, int b) { return 1; } //@lod
int N::lod(const Q& a, int b) { return 1; } //@lodq
N N::kid(const char_t* a) const { return *this; } //@kid
void f1(N &n) { n.sel("a"); } //= sel
void f2(N &n) { n.sel(STR("a")); } //= sel str
void f3(N &n) { Q q("a"); n.sel(q); } //= selq q
void f4(N &n) { n.lod("a"); } //= lod
void f5(N &n) { int s = n.kid(STR("a")).sel(STR("a | b")); } //= kid sel str
void f6(N &n) { Q q("a"); n.lod(q); } //= lodq q
void N::out(Vs& to, int a, int b, int c) const { } //@out
void N::out(std::ostream& to, int a, int b, int c) const { } //@outn
void N::out(std::wostream& to, int a, int b) const { } //@outw
void f7(N &n) { Vs v; n.out(v, 1, 2); } //= out vs
