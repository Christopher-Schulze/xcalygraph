using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.Mvc.RazorPages;
namespace Shop.Web.Pages
{
    public class IndexModel : PageModel { public string Title { get; set; } = ""; public void OnPostSave() { } }
}
namespace Shop.Admin
{
    public class HomeController : Controller { public IActionResult Edit() => View(); }
}
