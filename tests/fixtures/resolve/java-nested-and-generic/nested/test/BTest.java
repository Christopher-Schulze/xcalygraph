package other;
import nested.CommandLine;
import nested.CommandLine.Model;
import nested.CommandLine.Model.*;
class BTest {
  void f1() { CommandLine c = new CommandLine("a"); } //= ncl
  void f2() { CommandSpec s = CommandSpec.create(); } //= ncreate
  void f3() { Model.CommandSpec s = Model.CommandSpec.create(); } //= ncreate
}
