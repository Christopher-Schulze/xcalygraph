package nested;
/** a class */
public class CommandLine { //@ncl
  public CommandLine(Object command) { this(command, 1); }
  public CommandLine(Object command, int factory) { }
  public static final class Model {
    public static class CommandSpec { //@nspec
      public static CommandSpec create() { return null; } //@ncreate
      public CommandSpec name(String s) { return this; } //@nname
      public CommandLine line() { return null; } //@nline
    }
  }
}
