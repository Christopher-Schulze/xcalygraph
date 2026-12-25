using System.Collections.ObjectModel;
namespace Demo;
public class MainModel
{
    public string Title { get; set; } = "";
    public ObservableCollection<Row> Rows { get; } = new();
    public object Save { get; } = new();
}
public class Row { public string Title { get; set; } = ""; public Row? Parent { get; set; } }
public class Flag { public static string Text => "x"; }
public class Marker
{
    public static readonly object KindProperty = new();
    public static void SetKind(object target, string value) { }
}
