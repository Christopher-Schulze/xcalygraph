namespace Shop.Web.Models
{
    public class Item { public string Name { get; set; } = ""; public decimal Price { get; set; } public string View { get; set; } = ""; }
    public class Clock { public string Now() => "12:00"; }
    public class ItemService
    {
        public void Create(Item item) { }
        public List<Item> All() => new();
    }
}
namespace Shop.Web.Orders
{
    public class Badge { public string Label { get; set; } = ""; }
}
