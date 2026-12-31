using System;
using System.Collections;
using System.Collections.Generic;
using System.Threading.Tasks;
namespace Shop.Third
{
public class Row { public void Info() { } } //@row3
public interface IMb //@imb
{
    T Map<T>(object s); //@imb1
    T Map<T>(object s, Action<Row> o); //@imb2
    B Map<A, B>(A s); //@imb3
}
public interface IMp : IMb { void Other(); } //@imp
public sealed class Mapper : IMp //@mapper
{
    public T Map<T>(object s) => default; //@m1
    public T Map<T>(object s, Action<Row> o) => default; //@m2
    public B Map<A, B>(A s) => default; //@m3
    public void Other() { } //@m_other
    public static void Reset() { } //@m_reset
}
public class Spec { protected IMp Mapper => null; } //@spec
public class N1 : Spec { void H(object o) { Mapper.Map<Row>(o); } } //= imb1 m1
public class N2 { void H(IServiceProvider p, object o) { var m = p.GetService<IMp>(); m.Map<Row>(o); } } //= imb1
public class N3 { void H(Mapper m, object o) { m.Map<Row>(o); } } //= m1
public class N4 { void H() { Mapper.Reset(); } } //= m_reset
public static partial class Sql
{
    public partial class Grid : IDisposable //@grid
    {
        public Row Read<T>() => null; //@read
        public void Dispose() { } //@g_disp
    }
    private sealed class Ident { public Ident(string a) { } public void Go() { } } //@ident
}
public class Dj { public void Go() { } } //@dj
public static partial class Sql
{
    public partial class Grid : IAsyncDisposable
    {
        public Row ReadAsync() { return new Row(); } //@reada
    }
}
}
namespace Shop.Third
{
public static partial class Sql
{
    private static void Q1() { var g = new Grid(); g.Read<int>().Info(); g.ReadAsync(); } //= grid read reada row3
}
public static partial class Sql
{
    private static void Q2() { var i = new Ident("a"); i.Go(); } //= ident
}
}
