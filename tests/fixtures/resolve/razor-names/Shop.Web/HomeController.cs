using Microsoft.AspNetCore.Mvc;
namespace Shop.Web;
public class HomeController : Controller
{
    [HttpGet]
    public IActionResult Edit() => View();
    [HttpPost]
    public IActionResult Edit(string name) => View("Done");
}
public class CartSummaryViewComponent : ViewComponent
{
    public IViewComponentResult Invoke() => View();
}
