#include <memory>
#include <sstream>
#include <vector>
#define TX(x) x
namespace ap {
class App { public: //@appa
  std::vector<App *> subs(const char *f) { return {}; } //@subsn
  std::vector<const App *> subs(const char *f) const { return {}; } //@subs
  const std::string &name() const { return n; } //@namea
  int //@count
  count(const std::string &o) const { return 1; }
  void put(std::basic_ostream<char>& os, const char* indent = TX("\t"), unsigned int flags = 1, int encoding = 2, unsigned int depth = 0) const;
  void put(std::basic_ostream<wchar_t>& os, const char* indent = TX("\t"), unsigned int flags = 1, unsigned int depth = 0) const;
  std::string n;
};
void App::put(std::basic_ostream<char>& os, const char* indent, unsigned int flags, int encoding, unsigned int depth) const { } //@putn
void App::put(std::basic_ostream<wchar_t>& os, const char* indent, unsigned int flags, unsigned int depth) const { } //@putw
int load(const std::string &s) { std::stringstream in(s); return load(in); } //@loads
int load(const char *s) { std::stringstream in(s); return load(in); } //@loadc
int load(std::istream &s) { return 1; } //@loadi
void f1(App *a) { auto subs = a->subs("a"); for (const auto *s : subs) { s->name(); } } //= subsn namea
void f2(const App *a) { for (const auto *s : a->subs("a")) { s->name(); } } //= subs namea
int f3() { std::unique_ptr<App> held(new App()); auto &o = *held; o.count("a"); return 1; } //= appa count
int f4() { std::unique_ptr<App> held(new App()); held->count("a"); return 1; } //= appa count
void f5(App &a, std::ostream &o) { a.put(o, "a", 1, 2); } //= putn
void f6(App &a, std::ostream &o) { a.put(o, "a", 1, 2, 3); } //= putn
void f7(const std::string &p) { std::ifstream in(p); load(in); } //= loadi
void f8(const std::string &p) { load(p); } //= loads
void f9() { load("a"); } //= loadc
void g1() { auto h = std::make_unique<App>(); auto &o = *h; o.count("a"); } //= count
void g2() { App a; App *all[2]; for (auto *s : all) s->name(); } //= appa namea
class Res { public:
  int num() const { return 1; } //@numa
};
class Ops { public: //@ops
  Res
  run(int argc, const char *const *argv);
  Ops &help(const char *s) { return *this; } //@helpa
};
inline //@runa
Res
Ops::run(int argc, const char *const *argv) { return Res(); }
int h1(int argc, const char *argv[])
{
  try
  {
    std::unique_ptr<Ops> allocated(new Ops());
    auto& options = *allocated;
    options
      .help("a") //= helpa
      .help("b"); //= helpa
    auto result = options.run(argc, argv); //= runa
    if (result.num()) //= numa
    {
      return 1;
    }
  }
  catch (...) { }
  return 0;
}
void h2(App *app, int least = 3) {
  app->name(); //= namea
  auto subs = app->subs(nullptr); //= subsn
  std::vector<int> list;
  for(const auto *sub : subs) {
    if(!sub->name().empty()) { //= namea
      list.emplace_back(1);
    }
  }
}
void k1(Ops &o) { auto r = o.run(1, nullptr); r.num(); } //= runa numa
void k2(Ops &o, int argc, const char *argv[]) { auto r = o.run(argc, argv); r.num(); } //= runa numa
void k3(Ops &o) { try { auto r = o.run(1, nullptr); if (r.num()) { } } catch (...) { } } //= runa numa
void k4() { std::unique_ptr<Ops> a(new Ops()); auto& o = *a; auto r = o.run(1, nullptr); r.num(); } //= runa numa ops
void k5() { std::unique_ptr<Ops> a(new Ops()); auto r = a->run(1, nullptr); r.num(); } //= runa numa ops
void k6(const std::string &p) { std::ifstream in(p); load(in); } //= loadi
void k7(const std::string &p) { std::ifstream in; load(in); } //= loadi
void k8(std::ifstream &in) { load(in); } //= loadi
void k9(const std::string &p) { std::ifstream file(p); load(file); } //= loadi
}
