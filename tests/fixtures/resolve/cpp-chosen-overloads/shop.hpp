#define ND [[nodiscard]]
namespace cx {
template <typename T>
class buffer { //@buffer
 public:
  auto size() const noexcept -> unsigned { return 1; } //@size
  T *data() { return p; } //@data
  T *p;
};
template <typename T, int S = 10, typename A = int>
class mem : public buffer<T> { //@mem
 public:
  void grow() { //@grow
    this->size(); //= size
  }
};
using membuf = mem<char>;
using mb2 = cx::mem<char, 250>;
class Opt { //@opt
 public:
  Opt *req(bool v = true) { return this; } //@req
  Opt *chk(int a, const char *n = "") { return this; } //@chk
  Opt *chk(void (*f)(int)) { return this; } //@chk2
};
class App { //@app
 public:
  template <typename T> Opt *add(const char *n, T &v, const char *d = "") { return nullptr; } //@add
  Opt *add(const char *n) { return nullptr; } //@add1
  Opt *add(const char *n, void (*f)(int)) { return nullptr; } //@add2
};
class It { //@it
 public:
  const char *nm() const; //@nmd
  It &operator++();
  Opt *operator->() const;
  Opt &operator*() const;
};
class Set { //@set
 public:
  const Opt &operator[](unsigned i) const; //@idx
  It begin() const; //@begin
  It end() const; //@end
};
}
#include <string>
#include <vector>
namespace cy {
class Opts { //@opts
 public:
  std::string
  help(const std::vector<std::string>& groups = {}, bool usage=true) const;
  std::string hel2(const std::vector<std::string>& groups, bool usage) const;
  std::string hel3(const std::vector<std::string>& groups = std::vector<std::string>()) const;
};
inline //@help
std::string
Opts::help(const std::vector<std::string>& help_groups, bool print_usage) const
{
  return "";
}
inline std::string Opts::hel2(const std::vector<std::string>& g, bool u) const { return ""; } //@hel2
inline std::string Opts::hel3(const std::vector<std::string>& g) const { return ""; } //@hel3
#if defined(WIDE)
using txt = std::string;
#else
using txt = cx::mem<char, 250>;
#endif
}
namespace cz {
class Tree { //@tree
 public:
  Tree *up() { return nullptr; } //@up
  const Tree *up() const { return nullptr; } //@upc
  void put(int v) { } //@puti
  void put(double v) { } //@putd
  void put(bool v) { } //@putb
  void put(const char *v) { } //@putt
  void put(const std::string &v, bool raw) { } //@puts
  void load(std::istream &in, int flags = 0, int kind = 0) { } //@narrow
  void load(std::wistream &in, int flags = 0) { } //@wide
  Tree &operator=(const Tree &other) { return *this; } //@copy
  Tree &operator=(Tree &&other) { return *this; } //@move
  void walk() const { up(); } //= upc
  void walk() { up(); } //= up
};
}
