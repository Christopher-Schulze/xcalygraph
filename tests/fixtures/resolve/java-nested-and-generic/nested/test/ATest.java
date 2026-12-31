package nested;
import nested.CommandLine.Model.CommandSpec;
class ATest {
  void f1() { CommandLine c = new CommandLine("b"); } //= ncl
  void f2() { CommandSpec s = CommandSpec.create(); } //= ncreate
  void f3(CommandSpec s) { s.name("a").line(); } //= nname nline
}
