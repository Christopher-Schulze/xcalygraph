package io.shop.list;
class Row {
  int group(Object a) { return io.shop.list.Lists.group(this, 1); } //@wrgroup
  void f1() { io.shop.list.Lists.of(1).rest(); } //= wof wrest
  void f2() { io.shop.list.Lists.Deep.dive(); } //= wdive
  void f4(io.shop.list.Lists l) { l.rest(); } //= wrest
}
class Row2 {
  void h1(Object a) { io.shop.list.Lists.group(a, 1); } //= wgroup
  void group(Object a) { io.shop.list.Lists.group(a, 1); } //= wgroup
  void of(Object a) { io.shop.list.Lists.of(1); } //= wof
  void h2(Object a) { io.shop.list.Lists.group(this, 1); } //= wgroup
  void h3(Object a) { Lists.group(this, 1); } //= wgroup
}
