using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
namespace Shop.Gen;
public class Row { public void Info() { } } //@row
public class One { public T Map<T>(object s) => default; } //@one
public class Two { public T Map<T>(object s) => default; public B Map<A, B>(A s) => default; } //@two
public class G1 { void H(One m) { var r = m.Map<Row>(1); r.Info(); } } //= one row
public class G2 { void H(Two m) { var r = m.Map<Row>(1); r.Info(); } } //= two row
public class G3 { void H(Two m) { m.Map<Row>(1).Info(); } } //= two row
public class G4 { void H(Two m) { var r = m.Map<int, Row>(1); r.Info(); } } //= two row
public class G5 { Two m; void H() { var r = m.Map<Row>(1); r.Info(); } } //= two row
public class Assert2
{
    public static void Same(object a, object b, string m = null) { } //@s_obj
    public static void Same<T>(T a, T b, string m = null) { } //@s_gen
}
public class S1 { void H(object o) { Assert2.Same("x", o); } } //= s_obj
public class S2 { void H(object o) { Assert2.Same("x", "y"); } } //= s_gen
public class S3 { void H(object o) { Assert2.Same(1, "y"); } } //= s_obj
public class S4 { void H(object o) { Assert2.Same(1, 2L); } } //= s_gen
public class S5 { void H(Row o) { Assert2.Same(o, o); } } //= s_gen
public class S6 { void H(Row o) { Assert2.Same(o, null); } } //= s_gen
public class S7 { void H(object o) { Assert2.Same(o, o); } } //= s_obj
public class Pol { public void Ex() { } } //@pol
public class Pol<R> { public void Ex() { } } //@polr
public static class PolExt
{
    public static Pol Retry(this Pol p) => null; //@r0
    public static Pol Retry(this Pol p, int n) => null; //@r0n
    public static Pol<R> Retry<R>(this Pol<R> p) => null; //@r1
    public static Pol<R> Retry<R>(this Pol<R> p, int n) => null; //@r1n
}
public class P1 { void H(Pol p) { p.Retry().Ex(); } } //= r0 pol
public class P2 { void H(Pol<int> p) { p.Retry().Ex(); } } //= r1 polr
public class P3 { void H(Pol p) { p.Retry(1).Retry(); } } //= r0n r0
public class P4<R> { void H(Pol<R> p) { p.Retry(1).Retry(); } } //= r1n r1
public class P5 { void H() { var p = new Pol<int>(); p.Retry(2); } } //= polr r1n
public class P6 { void H() { var p = new Pol(); p.Retry(2); } } //= pol r0n
public class P7 { Pol<Row> p; void H() { p.Retry(2).Ex(); } } //= r1n polr
public class P8 { void H() { new Pol<int> { }.Retry(2); } } //= polr r1n
public static class HumExt
{
    public static string Hum(this TimeSpan t) => ""; //@h_ts
    public static string Hum(this DateTime t) => ""; //@h_dt
    public static string Hum(this DateTime? t) => ""; //@h_dtn
    public static string Hum(this Enum t) => ""; //@h_enum
    public static string Hum<T>(this IEnumerable<T> t) => ""; //@h_list
    public static string Hum(this string t) => ""; //@h_str
    public static string Hum(this int t) => ""; //@h_int
    public static string Hum(this long t) => ""; //@h_long
}
public enum Kind { A } //@kind
public class H1 { void H() { TimeSpan.FromDays(1).Hum(); } } //= h_ts
public class H2 { void H() { TimeSpan.Zero.Hum(); } } //= h_ts
public class H3 { void H(DateTime d) { d.Hum(); } } //= h_dt
public class H4 { void H(DateTime? d) { d.Hum(); } } //= h_dtn
public class H5 { void H() { Kind.A.Hum(); } } //= h_enum
public class H6 { void H(string[] d) { d.Hum(); } } //= h_list
public class H7 { void H(List<string> d) { d.Hum(); } } //= h_list
public class H8 { void H() { DateTime.UtcNow.Hum(); } } //= h_dt
public class H9 { void H(int n) { n.Hum(); } } //= h_int
public class H10 { void H(long n) { n.Hum(); } } //= h_long
public class H11 { void H() { DateTime.Now.AddDays(1).Hum(); } } //= h_dt
public class H12 { static readonly string[] Pair = ["a"]; void H() { Pair.Hum(); } } //= h_list
public class H13 { void H() { 3.Hum(); } } //= h_int
public class H14 { void H() { "a".Hum(); } } //= h_str
public class H15 { void H(TimeSpan? t) { t.Value.Hum(); } } //= h_ts
public interface ILog { void Deb(string a, Exception b); } //@ilog
public class Log : ILog
{
    void ILog.Deb(string a, Exception b) { } //@l_explicit
    public void Deb<T>(string a, T b) { } //@l_gen
}
public class L1 { void H(Log l, object o) { l.Deb("a", new Exception()); } } //= l_gen
public class L2 { void H(ILog l) { l.Deb("a", null); } } //= ilog l_explicit
public class Val { public Task Check(Row r, CancellationToken c = default) => null; } //@v_own
public static class ValExt { public static Task Check(this Val v, Row r, Action<Row> o, CancellationToken c = default) => null; } //@v_ext
public class V1 { void H(Val v, Row r) { v.Check(r, o => o.Info()); } } //= v_ext row
public class V2 { void H(Val v, Row r, CancellationToken c) { v.Check(r, c); v.Check(r); } } //= v_own
public class V3 { async Task H(Val v, Row r, CancellationToken c) { await v.Check(r); } } //= v_own
