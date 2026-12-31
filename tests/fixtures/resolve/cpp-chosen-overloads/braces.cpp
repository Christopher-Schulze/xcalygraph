namespace br {
class Row { public: //@rowb
  Row(int a) {}
  int size() { return 1; } //@sizeb
};
void f1() { auto r = Row{1}; r.size(); } //= rowb sizeb
void f2() { Row{1}.size(); } //= rowb sizeb
void f3() { Row r{1}; r.size(); } //= rowb sizeb
Row f4() { return Row{1}; } //= rowb

namespace sh {
template <class T> class Box { public: //@box
  Box() {}
  Box(T a, int b) {}
  void add(const Row &r, int n) {} //@addb
};
class List { public: //@list
  List(int a) {}
  List(std::initializer_list<int> all) {}
};
class Kind { public: //@kind
  Kind(int a) {}
  Kind(const char *a) {}
};
}
void g1() { auto b = sh::Box<int>{1, 2}; } //= box
void g2(sh::Box<int> &b) { b.add(Row{1}, 2); } //= addb rowb
void g3() { sh::List l{1, 2, 3}; } //= list
void g4() { sh::Kind k{"a"}; } //= kind
void g5() { sh::Kind k(1); } //= kind
int g6(bool a) { auto r = a ? Row{1} : Row{2}; if (a) { do { r.size(); } while (a); } else { } return 1; } //= rowb sizeb
void g7() { struct Own : Row { Own() : Row{1} {} }; }
auto g8() -> Row { return {1}; }
void g9() { std::vector<Row> all{Row{1}, Row{2}}; } //= rowb
}
