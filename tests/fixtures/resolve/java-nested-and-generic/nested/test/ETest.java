package other;
import static nested.Tool.*;
import static nested.Tool.Deep.*;
import static nested.CommandLine.Model.CommandSpec.create;
import nested.CommandLine.*;
import nested.CommandLine;
class ETest {
  void f1() { check(1); } //= ncheck
  void f2() { dive(); } //= ndive
  void f3() { create(); } //= ncreate
  void f4() { Object c = new CommandLine("a"); } //= ncl
  void f5() { new CommandLine("a"); Object o = Model.CommandSpec.create(); } //= ncl ncreate
}
class FTest {
  int check(int a) { return a; } //@nfcheck
  void f1() { check(1); } //= nfcheck
}
