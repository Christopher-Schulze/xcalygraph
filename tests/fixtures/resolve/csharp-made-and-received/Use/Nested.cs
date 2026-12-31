using System;
using System.Collections;
using System.Collections.Generic;
using Shop.Third;
using Shop.Fourth.Reg;
namespace Shop.Third
{
    public static partial class Sql
    {
    }
}
namespace Shop.Fourth.Reg
{
    public class Registry<K> { public void Put() { } public static Registry<K> One() => null; } //@regk
    public class Cpb<T> : IEnumerable { public void Add(string a, Func<T, bool> b) { } public Row Build() => null; public IEnumerator GetEnumerator() => null; } //@cpb
    public delegate void Hand<A, B>(A a, B b); //@hand
}
namespace Shop.Fourth
{
    public class Registry { } //@reg0
    public class O1 { void H() { var r = new Registry<int>(); r.Put(); } } //= regk
    public class O2 { void H() { Registry<int>.One().Put(); } } //= regk
    public class O3 { static readonly Row R = new Cpb<int> { { "a", t => true }, { "b", t => t == 1 } }.Build(); } //= cpb
    public class O4 { static readonly Dictionary<char, Hand<Row, Row>> D = new Dictionary<char, Hand<Row, Row>> { { 'a', (p, q) => q.Info() } }; } //= row3
    public class O5 { static readonly Dictionary<char, Hand<Row, Row>> D = new() { ['a'] = (p, q) => q.Info() }; } //= row3
    public abstract class Tok
    {
        public void Wt(Row w) { } //@t_wt
        public abstract void Wt(Row w, params int[] c); //@t_wtp
        public virtual void Add(object o) { } //@t_add
        public virtual void Vir(int a) { } //@t_vir
    }
    public class Ob : Tok, ICollection<string>
    {
        public override void Wt(Row w, params int[] c) { } //@o_wtp
        void ICollection<string>.Add(string s) { } //@o_add
        public override void Vir(int a) { } //@o_vir
    }
    public class R1 { void H(Ob o, Row w) { o.Wt(w); } } //= t_wt
    public class R2 { void H(Ob o, Row w) { o.Wt(w, 1); } } //= o_wtp
    public class R3 { void H(Ob o, Row w) { o.Add(w); } } //= t_add
    public class R4 { void H(Ob o) { o.Vir(1); } } //= o_vir
    public interface ISpan<T> { } //@ispan
    public class Rd { public T Pa<T>(int i) where T : ISpan<T> => default; } //@pa_own
    public static class RdExt { public static E Pa<E>(this Rd r, int i) where E : struct, Enum => default; } //@pa_ext
    public enum Lev { A } //@lev
    public class Sp : ISpan<Sp> { } //@sp
    public class S1 { void H(Rd r) { r.Pa<Lev>(1); } } //= pa_ext
    public class S2 { void H(Rd r) { r.Pa<Sp>(1); } } //= pa_own
    public class S3 { void H<E>(Rd r) where E : struct, Enum { r.Pa<E>(1); } } //= pa_ext
    public class Lg { public void Tr<T>(IFormatProvider f, T v) { } } //@tr_own
    public static class LgExt { public static void Tr(this Lg l, Exception e, Func<string> f) { } } //@tr_ext
    public class U1 { void H(Lg l) { try { } catch (Exception ex) { l.Tr(ex, () => "a"); } } } //= tr_ext
    public class U2 { void H() { (new Lg()).Tr(null, 1); } } //= tr_own
}
