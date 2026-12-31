using Shop;
namespace Shop.Use;
public class Logs
{
    public void Run(LogFactory2 f, string text, int n)
    {
        var logger = f.GetLogger("A"); //= own_get
        logger.Debug("x"); //= d_text
        logger.Debug(text); //= d_text
        logger.Debug("x {0}", true); //= d_bool
        logger.Debug("x {0}", 1, 2); //= d_args
        logger.Debug(() => "x"); //= d_func
        logger.Debug($"x {n}"); //= d_text
        logger.Debug("a" + n); //= d_text
        f.GetLogger("A").Debug("x"); //= own_get d_text
        Policy.NoOp().Go(); //= noop p_go
        Policy.NoOp<int>().Go2(); //= p_go2 p_go
        logger.Debug("priority {0}", 1); //= d_one
        throw new OldException("a"); //= old
        var made = new LogFactory2().Begin().Load(@"<a>
        </a>").LogFactory2;
        made.GetLogger("x"); //= own_get
        var m = new Mapping(cfg =>
        {
            cfg.CreateMap<Row, Main>().Reverse().For("a", o => o.Ignore()); //= scan map ignore
            cfg.Scan(); //= scan
        });
        Mapping.Init(c => c.Scan()); //= mapcls scan
        var r = m.Map<Row>(n); //= mapcls
        r.Info(); //= frow
    }
}
