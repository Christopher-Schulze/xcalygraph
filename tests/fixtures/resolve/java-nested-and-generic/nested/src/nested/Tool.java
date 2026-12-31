package nested;
public class Tool { //@ntool
  public static int check(int a) { return a; } //@ncheck
  static int inner(int a) { return a; } //@ninner
  public int own(int a) { return a; } //@nown
  public static class Deep { public static void dive() { } //@ndive
  }
}
