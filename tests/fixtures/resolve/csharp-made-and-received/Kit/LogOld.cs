namespace Shop;
public partial class Logger
{
    public void Debug(object value) { }
    public void Debug(System.IFormatProvider p, object value) { }
    public void Debug(string message, bool argument) { } //@d_bool
    [EditorBrowsable(EditorBrowsableState.Never)]
    [Format("message")]
#if NETSTANDARD2_1_OR_GREATER || NET9_0_OR_GREATER
    [OverloadResolutionPriority(-1)]
#endif
    public void Debug([Localizable(false)][Template] string message, int argument) { }
}
public partial class Policy { public static Policy NoOp() => null; } //@noop
public abstract class Based { protected abstract Mapping Make(); protected Mapping held => new(c => c.Scan()); } //= scan mapcls
public class Derived : Based { protected override Mapping Make() => new(c => { c.Scan(); }); } //= scan mapcls
public class Held2
{
    private readonly Mapping own = new(c => c.Scan()); //= scan mapcls
    public Mapping Own { get; } = new(c => { c.Scan(); }); //= scan mapcls
    public Mapping Make(int n)
    {
        if (n > 1) { return new(c => c.Scan()); } //= scan mapcls
        Mapping two = new(d => d.Scan()); //= scan mapcls
        System.Func<LogFactory2> f = () => { return new(c => c.Scan()); }; //!
        return two;
    }
}
