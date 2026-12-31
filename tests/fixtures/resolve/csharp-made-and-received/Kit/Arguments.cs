using System;
namespace Shop.Named;
public class Opt { public Func<Exception, int> Sel { get; set; } } //@opt
public class N9
{
    int Set(ILogger logger, bool dispose, Action<Opt>? conf = null, Action<string>? call = null) => 1; //@set1
    (int, string) Set(Action<Opt>? conf = null, Action<string>? call = null) { return (1, ""); } //@set2
    public void T1() { Set(o => o.Sel = e => 1, call: _ => throw new Exception("a")); } //= set2
    public void T2() { Set(o => o.Sel = e => 1, _ => { }); } //= set2
}
public class Wr
{
    public void Val(float a) { } //@v_f
    public void Val(float? a) { } //@v_fn
    public void Val(decimal a) { } //@v_m
    public void Val(int a) { } //@v_i
    public void Val(string a, int b = 0) { } //@v_s
    public T Des<T>(string a) => default; //@des_t
    public object Des(string a) => null; //@des
    public virtual void Eq(object a) { } //@eq_o
    protected void Eq(Wr a) { } //@eq_p
}
public class X1 { void H(Wr w) { w.Val((float?)null); } } //= v_fn
public class X2 { void H(Wr w) { w.Val(-1m); } } //= v_m
public class X3 { void H(Wr w) { w.Des<int>(@"[
 ""a"", (
]"); } } //= des_t
public class X4 { void H(Wr w, string[] a) { w.Val($"{a["x, "]} {{ (", 1); } } //= v_s
public class X5 { void H(Wr w) { w.Val(@"C:\"); w.Des<int>("a"); } } //= v_s des_t
public class X6 { void H(Wr w) { w.Eq(w); } } //= eq_o
public class X7 : Wr { void H(Wr w) { Eq(w); } } //= eq_p
