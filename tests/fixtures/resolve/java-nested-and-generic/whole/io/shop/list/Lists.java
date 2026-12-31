package io.shop.list;
public final class Lists {
  static <T> int group(T a, int b) { return 1; } //@wgroup
  public static Lists of(int a) { return null; } //@wof
  public static class Deep { public static void dive() { } } //@wdive
  public Lists rest() { return this; } //@wrest
}
