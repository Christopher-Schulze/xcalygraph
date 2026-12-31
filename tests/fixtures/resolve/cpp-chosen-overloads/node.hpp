#define STR(x) x //@str
#define NUL 0
typedef char char_t;
class Q { //@q
  public: explicit Q(const char *a); };
class Vs { public: Vs(); }; //@vs
class N { public:
  int sel(const char_t* query, Vs* vars = NUL) const;
  int sel(const Q& query) const;
  int lod(const char_t* a, int b = 1);
  int lod(const Q& a, int b = 1);
  void out(Vs& to, int a = 1, int b = 2, int c = 3) const;
  void out(std::ostream& to, int a = 1, int b = 2, int c = 3) const;
  void out(std::wostream& to, int a = 1, int b = 2) const;
  N kid(const char_t* a) const;
};
