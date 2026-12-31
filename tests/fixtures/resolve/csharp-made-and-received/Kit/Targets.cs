namespace Shop;
public class T1
{
    void B() { Mapping a = new(c => c.Scan()); } //= scan mapcls
}
public class T2 { async System.Threading.Tasks.Task<Mapping> E() { return new(c => c.Scan()); } } //= scan mapcls
public class T3 { void G(Mapping m) { m.Map<Row>(1).Info(); } } //= mapcls frow
public class T4 { void H(Mapping m) { var r = m.Map<Row>(1); r.Info(); } } //= mapcls frow
public class T5 { void K(ISetup m) { var r = m.Load("x").LogFactory2; r.GetLogger("x"); } } //= lload own_get
public class T7 { Factory f = new(); } //= f0
public class T8 { System.Collections.Generic.IEnumerable<Factory> F() { yield return new(); } } //= f0
