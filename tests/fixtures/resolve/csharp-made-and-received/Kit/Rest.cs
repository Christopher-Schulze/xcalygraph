using System;
using System.Collections.Generic;
using System.Threading;
namespace Shop.Rest;
public class Row { public void Info() { } } //@r_row
public partial class Pipe
{
    private static Row Get(int a) => Get<string>(a); //@r_get0
    private static Row Get<T>(int a) => null; //@r_get1
    private static T Parse<T>(object a) => default; //@r_parse
    static T Q1<T>(object o) { return Parse<T>(o); } //= r_parse
    void Q2() { Get<int>(1); } //= r_get1
    void Q3() { Get(1); } //= r_get0
}
public abstract class Prov
{
    public static Prov Current { get; set; } //@r_cur
    public abstract int From(int a); //@r_from
    public int Twice() => From(1); //= r_from
}
public class P1 { void H() { var a = Prov.Current.From(1); } } //= r_from
public class P2 { void H() { var a = Shop.Rest.Prov.Current.From(1); } } //= r_from
public class P3 { void H(int t) { var a = t > 1 ? Shop.Rest.Prov.Current.From(t) : 0; } } //= r_from
public abstract class Db<T> { public static readonly T Instance = default; public static T Prop => default; } //@r_db
public class Sys { public Row Open() => null; } //@r_open
public class D1 { void H() { Db<Sys>.Instance.Open(); } } //= r_open
public class D2 { void H() { using var c = Db<Sys>.Prop.Open(); c.Info(); } } //= r_open r_row
public class D3<P> where P : Sys { void H(P p) { p.Open(); Db<P>.Instance.Open(); } } //= r_open
public class Zone
{
    public abstract class Cmp { public static Cmp Local => null; public abstract int Compare(Row a, Row b); } //@r_cmp
    void H(Row a) { Cmp.Local.Compare(a, a); } //= r_cmp
}
public class Z1 { void H(Row a) { Zone.Cmp.Local.Compare(a, a); } } //= r_cmp
public class Props { public bool Try<V>(Key<V> k, out V v) { v = default; return true; } public void Set<V>(Key<V> k, V v) { } } //@r_props
public class Key<V> { } //@r_key
public class Ctx { public Props Props { get; } } //@r_ctx
public class Str<R> { public Func<Arg<R>, bool> Should { get; set; } } //@r_str
public readonly struct Arg<R> { public Arg(Ctx c) { Ctx = c; } public Ctx Ctx { get; } } //@r_arg
public class Bld { } //@r_bld
public class Bld<R> { } //@r_bldr
public static class BldExt
{
    public static Bld Retry(this Bld b, Str<object> o) => b; //@r_re0
    public static Bld<R> Retry<R>(this Bld<R> b, Str<R> o) => b; //@r_re1
}
public class C1 { static readonly Key<int> K = new(); void H() { new Bld().Retry(new() { Should = static a => a.Ctx.Props.Try(K, out var d) }); } } //= r_bld r_re0 r_props r_key
public class C2 { static readonly Key<int> K = new(); void H() { new Bld<int>().Retry(new() { Should = a => { a.Ctx.Props.Set(K, 1); return true; } }); } } //= r_bldr r_re1 r_props r_key
public class C3 { static readonly Key<int> K = new(); void H() { new Bld<int>().Retry(new Str<int> { Should = a => { a.Ctx.Props.Set(K, 1); return true; } }); } } //= r_bldr r_re1 r_props r_str r_key
public static class En
{
    public static string Hu(this Enum e) => ""; //@r_hu_enum
    public static string Hu<T>(this T e) where T : struct, Enum => ""; //@r_hu_t
    public static string Hd(this DateTime? d, string c = null) => ""; //@r_hd
    public static string Hd(this DateTime d, string c = null) => ""; //@r_hd0
    public static string Hl(this long d, string c = null) => ""; //@r_hl
    public static string Hl(this int d, string c = null) => ""; //@r_hl0
}
public enum Lev { A } //@r_lev
public class E1 { void H() { Lev.A.Hu(); } } //= r_hu_t
public class E2 { void H(Enum e) { e.Hu(); } } //= r_hu_enum
public class E3 { void H() { ((DateTime?)null).Hd("a"); } } //= r_hd
public class E4 { void H(int c) { (c * 1000L).Hl(); (c * 2).Hl(); } } //= r_hl r_hl0
public class E5 { void H(long n) { for (long i = 0; i < 1; i++) i.Hl(); n.Hl(); } } //= r_hl
public class E6 { void H(int c) { (c * 2).Hl(); } } //= r_hl0
public class Lay { public void Ren(int a, string b) { } internal void Ini(string c) { } void IDisposable.Dispose() { } } //@r_lay
public class Lay<T> : Lay { Lay _in; void H() { _in?.Ren(1, "a"); _in.Ini("b"); } } //= r_lay
public class L2 { void H(Lay l) { l?.Ren(1, "a"); } } //= r_lay
public class L3 { Dictionary<string, Row> d = new(); void H() { foreach (var k in d.Keys.ToArr()) { } d["a"].Info(); } } //= r_toarr r_row
public static class Col { public static T[] ToArr<T>(this ICollection<T> i) => null; } //@r_toarr
public partial class Many { public void Deb(string a) { } } //@r_deb1
public partial class Many { public void Deb(string a, Exception e) { } } //@r_deb2
public partial class Many { public void Deb(int a, object b) { } void H(Exception e) { Deb("a", e); Deb("a"); } } //= r_deb2 r_deb1
public static class Fb
{
    public static Bld Fall(this Bld b, Action a) => b.Fall(a, Empty); //@r_fall1
    public static Bld Fall(this Bld b, Action a, Action<int> c) => b; //@r_fall2
    public static Bld Fall(this Bld b, Action<int> a, Action<int, int> c) => b; //@r_fall3
    public static Bld<R> Fall<R>(this Bld<R> b, R a) => b.Fall(() => a, Empty); //@r_fall4
    public static Bld<R> Fall<R>(this Bld<R> b, Func<R> a, Action<int> c) => b; //@r_fall5
    public static void ByType(this Type t, Action a) { } //@r_bytype
    private static void Empty(int a) { } //@r_empty
}
public class F1 { void H(Bld b, Action a) { b.Fall(a); b.Fall(a, X); } static void X(int a) { } } //= r_fall1 r_fall2
public class F2 { void H(Bld<int> b) { b.Fall(1); } } //= r_fall4
public class F3 { void H() { typeof(Row).ByType(H); typeof(Row).ByType(() => { }); } } //= r_bytype
public class G1 { void H() { for (long i = 0; i < 1; i++) i.Hl(); } } //= r_hl
public class G2 { void H() { for (var i = 0; i < 1; i++) i.Hl(); } } //= r_hl0
public class G3 { void H() { foreach (long i in new long[1]) i.Hl(); } } //= r_hl
public class Wrt
{
    public void V(string a) { } //@r_wv_s
    public void V(int a) { } //@r_wv_i
    public void V(long a) { } //@r_wv_l
    public void V(double a) { } //@r_wv_d
    public void V(int? a) { } //@r_wv_in
    public void V(object a) { } //@r_wv_o
    public void V(Uri a) { } //@r_wv_u
    public void V(byte[] a) { } //@r_wv_b
    public void V(ReadOnlySpan<byte> a) { } //@r_wv_sp
    public void D(Action a) { } //@r_wd0
    public void D(Action<int> a) { } //@r_wd1
    public void D(Func<int> a) { } //@r_wdf
    public void D(Func<int, int> a) { } //@r_wdf1
    public void S<T>(T a) where T : IUtf8SpanFormattable { } //@r_ws_t
    public void S(string a) { } //@r_ws_s
}
public class M1 { void H(Wrt w, int? n) { w.V(n.GetValueOrDefault()); w.V(n); } } //= r_wv_i r_wv_in
public class M2 { void H(Wrt w) { w.V(double.NaN); w.V(default(Uri)); w.V(new Version(1, 1)); } } //= r_wv_d r_wv_u r_wv_o
public class M3 { void H(Wrt w) { w.V("a"u8); w.V("a"u8.ToArray()); } } //= r_wv_sp r_wv_b
public class M4 { void H(Wrt w) { for (long i = 0; i < 2; i++) { w.V(i); } for (var j = 0; j < 2; j++) w.V(j); } } //= r_wv_l r_wv_i
public class M5 { void H(Wrt w, Action a, Action<int> b, Func<int> c, Func<int, int>? d) { w.D(a); w.D(b); w.D(c); w.D(d); } } //= r_wd0 r_wd1 r_wdf r_wdf1
public class M6 { void H(Wrt w) { w.D(default(Func<int, int>)); w.S("a"); w.S(1); } } //= r_wdf1 r_ws_s r_ws_t
public class Tv { public Tv() { } public Tv(params Action<Tv>[] a) { } public void Rule(int a) { } } //@r_tv
public class T1 { void H() { new Tv(v => v.Rule(1), w => w.Rule(2)); var t = new Tv(v => v.Rule(1)); } } //= r_tv
public class T2 { void H() { Tv t = new(v => v.Rule(1)); } } //= r_tv
public class T3b { protected static void Go(int a, params Action<Row>[] b) { } } //@r_go3
public class T3 : T3b { void H() { Go(1, r => r.Info(), s => s.Info()); } } //= r_go3 r_row
