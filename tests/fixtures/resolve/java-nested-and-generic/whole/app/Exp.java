package app;
import org.hamcrest.Matcher;
import org.hamcrest.StringDescription;
import static org.hamcrest.CoreMatchers.is;
class Exp {
  public void expect(Matcher<?> matcher) { } //@wexpm
  public void expect(Class<? extends Throwable> type) { } //@wexpcl
  public void msg(String s) { } //@wmsgs
  public void msg(Matcher<String> s) { } //@wmsgm
}
class ExpT {
  Exp thrown;
  void f1() { thrown.expect(java.io.IOException.class); } //= wexpcl
  void f3() { thrown.expect(ExpT.class); } //= wexpcl
  void f4() { thrown.expect(Outer.Deep.class); } //= wexpcl
  void f5() { thrown.msg("a"); } //= wmsgs
}
class Outer { static class Deep { } }
