using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.Mvc.RazorPages;
using Shop.Web.Models;
namespace Shop.Web.Pages;
public class IndexModel : PageModel
{
    public string Title { get; set; } = "";
    public string Hidden { get; set; } = "";
    public Item First { get; set; } = new();
    public void OnGetSave() { }
    public async Task<IActionResult> OnPostSaveAsync() => RedirectToPage("/Orders/Index");
}
