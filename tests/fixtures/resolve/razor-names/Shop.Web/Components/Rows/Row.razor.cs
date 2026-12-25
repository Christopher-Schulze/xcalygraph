using Microsoft.AspNetCore.Components;
using Shop.Web.Models;
namespace Shop.Web.Components.Rows;
public partial class Row
{
    [Parameter] public Item? Item { get; set; }
    [Parameter] public EventCallback<Item> OnPicked { get; set; }
    Task Choose() => OnPicked.InvokeAsync(Item);
}
