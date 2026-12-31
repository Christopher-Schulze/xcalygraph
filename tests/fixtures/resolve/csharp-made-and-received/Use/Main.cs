using Shop;
namespace Shop.Use;
public class Main
{
    private readonly Factory held = new Factory(); //= f0
    private static readonly Factory<Row> typed = new Factory<Row>(); //= f1
    public void Run(Factory given, Factory<Row> other)
    {
        var a = new Factory(); //= f0
        a.Get("x"); //= f0_get
        a.Get<Row>("x"); //= f0_getT
        var b = new Factory<Row>(); //= f1
        b.Get("x"); //= f1_get
        Factory c = new(); //= f0
        c.Get("x"); //= f0_get
        held.Get("x"); //= f0_get
        typed.Get("x"); //= f1_get
        given.Get("x"); //= f0_get
        other.Get("x"); //= f1_get
        throw new LateException("a"); //= late
    }
}
