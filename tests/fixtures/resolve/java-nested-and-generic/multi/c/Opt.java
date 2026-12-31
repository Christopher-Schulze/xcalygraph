package c;
import m.Val;
public interface Opt<T> extends Val<T> {
  @Override //@moget
  T get();
  final class Some<T> implements Opt<T> {
    final T value;
    @Override //@msget
    public T get() { return value; }
  }
  final class None<T> implements Opt<T> {
    @Override //@mnget
    public T get() { throw new RuntimeException(); }
  }
}
