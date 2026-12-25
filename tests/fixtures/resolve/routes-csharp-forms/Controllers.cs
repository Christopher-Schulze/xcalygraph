namespace Shop.Web;

[Route("api/[controller]")]
public abstract class ApiBase : ControllerBase { }

[Authorize]
public class ItemsController : ApiBase
{
    [HttpGet("{id}")]
    public string Show(int id) => "";

    [HttpGet]
    [Route("list")]
    public string List() => "";

    [HttpGet("/top/[controller]")]
    public string Top() => "";
}

public class AccountController : Controller
{
    [HttpPost]
    public string Logout() => "";
}
