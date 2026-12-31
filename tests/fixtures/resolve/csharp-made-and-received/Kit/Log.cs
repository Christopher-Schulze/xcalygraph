using System;
namespace Shop;
public partial class Logger
{
    public void Debug<T>(T value) { }
    public void Debug<T>(IFormatProvider p, T value) { }
    public void Debug(Func<string> make) { } //@d_func
    public void Debug([Localizable(false)] string message) { } //@d_text
    [Obsolete] //@d_args
    public void Debug(string message, params object[] args) { }
    public void Debug<A>(string message, A one) { } //@d_one
}
#if NETFRAMEWORK
[Serializable] //@old
#endif
public class OldException : Exception { public OldException(string a) : base(a) { } }
public class LogFactory2 { public Logger GetLogger(string name) => new Logger(); } //@own_get
public class Setup2 : ISetup { public LogFactory2 LogFactory2 => null; } //@factory_prop
public static class Load2 { public static ISetup Begin(this LogFactory2 f) => null; public static Setup2 Load(this ISetup s, string x) => null; } //@lload
public interface ISetup { }
public static class SetupExt { public static Logger GetLogger(this ISetup s, string name) => null; } //@ext_get
public partial class Policy { public static Policy<T> NoOp<T>() => null; public static Policy<T> Handle<T>() => null; public void Go() { } } //@p_go
public class Policy<T> { public void Go2() { } } //@p_go2
public interface ICfg { IMap<A, B> CreateMap<A, B>(); void Scan(); } //@scan
public interface IMap<A, B> { IMap<B, A> Reverse(); IMap<A, B> For(string n, Action<IMember> o); } //@map
public interface IMember { void Ignore(); } //@ignore
public class Mapping { public Mapping(Action<ICfg> c) { } public static void Init(Action<ICfg> c, int n = 0) { } public T Map<T>(object s) => default; public B Map<A, B>(A s) => default; } //@mapcls
