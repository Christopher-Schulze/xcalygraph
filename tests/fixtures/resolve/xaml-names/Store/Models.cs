using System.Collections.Generic;
namespace Store;
public class Item { public string Title { get; set; } = ""; }
public class HomeModel
{
    public string Title { get; set; } = "";
    public object Current { get; set; } = new();
    public List<Item> Items { get; } = new();
    public void Save() { }
}
public static class Format { public static string Join(string a, string b, string c) => a; }
