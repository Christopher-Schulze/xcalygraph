package s;
public class Spec {
  public abstract static class Arg { //@barg
    abstract static class Builder<T extends Builder<T>> {
      public T type(Class<?> t) { return self(); } //@btype
      public T label(String s) { return self(); } //@blabel
      public abstract Arg build(); //@babuild
      protected abstract T self(); //@bselfa
    }
  }
  public static class Opt extends Arg {
    public static Builder builder(String a) { return new Builder(a); } //@bobuilder
    public static class Builder extends Arg.Builder<Builder> { //@boclass
      Builder(String a) { }
      @Override public Opt build() { return new Opt(); } //@bobuild
      @Override protected Builder self() { return this; } //@bselfo
      public Builder names(String... n) { return self(); } //@bonames
    }
    public String longest() { return ""; } //@blongest
  }
  public static class Pos extends Arg {
    public static Builder builder() { return new Builder(); } //@bpbuilder
    public static class Builder extends Arg.Builder<Builder> { //@bpclass
      @Override public Pos build() { return new Pos(); } //@bpbuild
      @Override protected Builder self() { return this; } //@bselfp
      public Builder index(String n) { return self(); } //@bpindex
    }
  }
}
