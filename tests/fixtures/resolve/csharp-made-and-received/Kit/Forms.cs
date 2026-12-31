using System;
using System.Collections.Generic;
using System.Threading.Tasks;
namespace Shop.More;
public static class Holder
{
    public class Inner { public int A; //@inner
        public void Go() { } //@inner_go
    }
}
public class Row { public void Info() { } } //@mrow
[AttributeUsage(AttributeTargets.All)] public class DynAttribute : Attribute { public DynAttribute(int a, int b) { } } //@dyn
public static class Ext
{
    public static Bld Reg<[Dyn(1, 2)] T>(this Bld b, string name) => b; //@reg
    public static Bld Setup(this Factory f) => null; //@setup
    public static Bld LoadXml(this Bld b, string x) => b; //@load
    public static Bld LoadCfg(this Bld b, Action<Cfg> x) => b; //@loadcfg
    public static string Words(this int n, string c = null) => ((long)n).Words(c); //@w_int
    public static string Words(this int n, bool a, string c = null) => ""; //@w_intb
    public static string Words(this long n, string c = null, bool a = true) => ""; //@w_long
    public static string Metric(this double n, int? d = null) => ""; //@m_double
    public static string Metric(this long n, int? d = null) => ""; //@m_long
}
public class Cfg { public Cfg ForLog() => this; } //@cfg
public class Bld { public Factory Factory { get; } } //@bld
public class Factory { public void Shut() { } } //@shut
public class Factory<T> : Factory { } //@fgen
public class B1 { void H() { new Factory().Setup().LoadXml(@"
<a b=""c"">").Reg<Row>("x"); } } //= shut setup load reg
public class B2 { void H() { var f = new Factory().Setup().LoadXml($@"
<a b=""c{1}"">").Factory; f.Shut(); } } //= shut setup load shut
public class B3 { void H(string t) { var f = new Factory().Setup().LoadCfg(c => c.ForLog()).Factory; f.Shut(); } } //= shut setup loadcfg cfg shut
public class W1 { void H() { 1.Words(); } } //= w_int
public class W2 { void H() { Console.WriteLine("a", 1.Words()); } } //= w_int
public class W3 { void H() { 1.Words(true); } } //= w_intb
public class W4 { void H() { (-1234L).Metric(d: 1); } } //= m_long
public class W5 { void H(int n) { ((double)n).Metric(); } } //= m_double
public class W6 { void H() { 0.001.Metric(); } } //= m_double
public class W7 { void H(int n) { ((long)n).Words("a"); } } //= w_long
public class W8 { void H(long n) { n.Words().ToString(); } } //= w_long
public partial class Pol<R> { } //@prow
public partial class Pol { public static Pb Handle<E>() => null; } //@p_handle
public partial class Pol<R>
{
    public static Pb<R> Handle<E>() => null; //@pr_handle
    public static Pb<R> Result(R r) => null; //@pr_result
}
public class Pb { public Pb Or() => this; } //@pb_or
public class Pb<R> { public Pb<R> Or() => this; } //@pbr_or
public class H1 { void H() { Pol<int>.Handle<Exception>().Or(); } } //= pr_handle pbr_or
public class H2 { void H() { Pol.Handle<Exception>().Or(); } } //= p_handle pb_or
public class H3 { static readonly Pb<int> P = Pol<int>.Handle<Exception>().Or(); } //= pr_handle pbr_or
public class H4 { void H() { Pol<int>.Result(1).Or(); } } //= pr_result pbr_or
public class Outer
{
    internal sealed class Map(int a) : Val { public string Scalar(string k) => ""; } //@o_scalar
    internal abstract class Val { } //@o_val
    static class Par //@o_par
    {
        public static Map Parse(string t) { return null; } //@o_parse
    }
    class U { void H(string t) { var r = Par.Parse(t); r.Scalar("a"); } } //= o_parse o_scalar
}
public class Ctx { public Props Props { get; } } //@ctx
public class Props { public bool Try<V>(Key<V> k, out V v) { v = default; return true; } } //@try
public class Key<V> { } //@key
public readonly struct Args<R> { public Ctx Ctx { get; } } //@args
public class Opts<R> { public Func<Args<R>, Task> Gen { get; set; } public Action<Row> Done; } //@opts
public class C1 { void H(Key<int> k) { var o = new Opts<int> { Gen = static a => { a.Ctx.Props.Try(k, out var v); return null; } }; } } //= opts try
public class C2 { void H(Opts<int> o) { o.Done = r => r.Info(); } } //= mrow
public class C3Base { protected static void Add(Opts<int> o) { } } //@c3_add
public class C3 : C3Base { void H(Key<int> k) { Add(new() { Gen = a => { a.Ctx.Props.Try(k, out _); return null; }, Done = r => r.Info() }); } } //= try mrow c3_add
public class Tgt
{
    public void Wri(params Row[] r) { } //@wri_arr
    public void Wri(IList<Row> r) { } //@wri_list
    public void Exe(Action a) { } //@exe_act
    public T Exe<T>(Func<T> a) => default; //@exe_func
}
public class T1 { void H(Tgt t, Row[] r) { t.Wri(r); } } //= wri_arr
public class T2 { void H(Tgt t, List<Row> r) { t.Wri(r); } } //= wri_list
public class T3 { void H(Tgt t) { t.Exe(() => { }); } } //= exe_act
public class T4 { void H(Tgt t) { t.Exe(() => 1); } } //= exe_func
public class T5 { void H(Tgt t) { t.Exe(() => { return 1; }); } } //= exe_func
public class H5b { void H() { Pol<int>.Handle<Exception>(); } } //= pr_handle
public class H6b { void H() { Pol<int>.Result(1); } } //= pr_result
