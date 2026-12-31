package app;
import javax.lang.model.element.Modifier;
import java.util.*;
import java.util.function.*;
interface Handler<T> { void on(T t); }
interface Rewind<T> { void on(T t); }
interface Proc extends Runnable { }
interface Fact<T> { Proc make(T t); }
class Mine implements Handler<String> { public void on(String s) { } } //@wmine
class Wind implements Rewind<String> { public void on(String s) { } } //@wwind
class Over<T> {
  Over<T> mods(Modifier... m) { return this; } //@wmodsv
  Over<T> mods(Iterable<Modifier> m) { return this; } //@wmodsi
  final void with(final Handler<? super T>... h) { } //@wwithh
  final void with(final Proc... p) { } //@wwithp
  final void with(final Fact<T>... f) { } //@wwithf
  void expect(Class<? extends Throwable> type) { } //@wexpectc
  void expect(Matcher<?> m) { } //@wexpectm
  static Matcher<Object> any() { return null; } //@wany
  void removes(Object a, int... i) { } //@wremoves
  Object[] removes(Object[] a, int... i) { return a; } //@wremovea
  void state(Object o) { }
  void state(Thread.State s) { } //@wstates
  void raw(Object o) { } //@wrawo
  void raw(int i) { } //@wrawi
  void raw(String s) { } //@wraws
  void raw(char c) { } //@wrawc
  void raw(double d) { } //@wrawd
}
interface Matcher<T> { }
class Use {
  void f0(Over<String> o) { o.state(Thread.State.NEW); } //= wstates
  void f1(Over<String> o) { o.mods(Modifier.PUBLIC); } //= wmodsv
  void f2(Over<String> o) { o.mods(Modifier.PUBLIC, Modifier.STATIC); } //= wmodsv
  void f3(Over<String> o, List<Modifier> l) { o.mods(l); } //= wmodsi
  void f4(Over<String> o) { o.with(new Mine()); } //= wwithh wmine
  void f5(Over<String> o) { o.with(new Mine(), new Mine()); } //= wwithh wmine
  void f6(Over<String> o) { o.expect(java.io.IOException.class); } //= wexpectc
  void f7(Over<String> o) { o.expect(Over.any()); } //= wexpectm wany
  void f8(Over<String> o) { o.removes((Object[]) null); } //= wremovea
  void f9(Over<String> o) { o.removes(new Object[] { "a" }, 1); } //= wremovea
  void g1(Over<String> o) { Map<String, Integer> m = new HashMap<>(); o.raw(m.get("a")); } //= wrawo
  void g2(Over<String> o) { List<String> m = new ArrayList<>(); o.raw(m.get(0)); } //= wraws
  void g3(Over<String> o) { o.raw("ab".charAt(0)); } //= wrawc
  void g4(Over<String> o) { o.raw(Optional.of("a").get()); } //= wraws
  void g5(Over<String> o, boolean b) { o.raw(b ? 1.0 : 2.0); } //= wrawd
  void g6(Over<String> o, Mine h) { o.with(h); } //= wwithh
}
