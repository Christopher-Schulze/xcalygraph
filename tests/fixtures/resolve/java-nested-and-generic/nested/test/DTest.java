package other;
import nested.CommandLine.Model.CommandSpec;
class DTest {
  void f1() { CommandSpec s = CommandSpec.create(); } //= ncreate
  void f3(CommandSpec s) { s.name("a").line(); } //= nname nline
}
