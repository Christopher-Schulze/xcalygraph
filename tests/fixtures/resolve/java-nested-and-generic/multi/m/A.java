package m;
import c.Opt;
import java.util.Iterator;
public interface Val<T> extends Iterable<T> { T get(); //@mvget
  default boolean has(T t) { return true; } //@mhas
}
interface Trav<T> extends Val<T> {
  @Override //@mtget
  default T get() { return head(); }
  T head(); //@mhead
}
interface Part<A, R> { R apply(A a); //@mapply
}
interface Multi<K, V> extends Trav<Tup<K, V>>, Part<K, Trav<V>> {
  Opt<Trav<V>> get(K key); //@mmget
}
abstract class AMulti<K, V, M extends Multi<K, V>> implements Multi<K, V> {
  @Override //@maget
  public Opt<Trav<V>> get(K key) { return null; }
}
final class HMulti<K, V> extends AMulti<K, V, HMulti<K, V>> {
  static <V> Builder<V> withSeq() { return null; } //@mwith
  static class Builder<V> {
    <K, V2 extends V> HMulti<K, V2> of(K k, V2 v) { return null; } //@mbof
  }
}
class Tup<K, V> { }
class U {
  void f1(HMulti<Integer, String> map) { map.get(1); } //= maget
  void f2(HMulti<Integer, String> map) { map.get(1).get(); } //= maget moget
  void f3() { final HMulti<Integer, String> map = HMulti.withSeq().of(1, "1"); map.get(1).get(); } //= mwith mbof maget moget
  void f4() {
    final HMulti<Integer, String> map =
      HMulti.withSeq()
      .of(1, "1");
    map.get(1); //= maget
    map.get(1).get().head(); //= maget moget mhead
  }
}
class U2 {
  void ck(Object o) { } //@mck
  void f1() { final HMulti<Integer, String> map = HMulti.withSeq().of(1, "1"); ck(map.get(1).get() instanceof Tup); } //= mwith mbof mck maget moget
  void f2(HMulti<Integer, String> map) { ck(map.get(1).get()); } //= mck maget moget
  void f3(HMulti<Integer, String> map) { ck(map.get(1).get().head()); } //= mck maget moget mhead
}
