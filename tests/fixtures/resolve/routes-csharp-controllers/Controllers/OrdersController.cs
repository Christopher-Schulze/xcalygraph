using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;

namespace Shop.Controllers;

[ApiController]
[Route("api/[controller]")]
[Authorize]
public class OrdersController : ControllerBase
{
    [HttpGet("{id}")]
    public string Show(int id) => "";

    [HttpPost("/legacy/orders")]
    [AllowAnonymous]
    public void Create() { }

    [NonAction]
    public void Helper() { }
}
