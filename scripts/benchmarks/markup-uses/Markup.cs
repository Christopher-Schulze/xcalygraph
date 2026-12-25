// XAML as XML: names, namescopes and the parts of a markup extension.
using System.Xml;
using System.Xml.Linq;

static class Markup {
  public static XDocument Load(string path) => XDocument.Parse(File.ReadAllText(path), LoadOptions.SetLineInfo | LoadOptions.PreserveWhitespace);
  public static int Line(XObject item) => ((IXmlLineInfo)item).LineNumber;
  public static bool IsX(XAttribute one, string name) => one.Name.LocalName == name
      && one.Name.NamespaceName is "http://schemas.microsoft.com/winfx/2006/xaml" or "http://schemas.microsoft.com/winfx/2009/xaml";
  public static string? X(XElement element, string name) => (string?)element.Attributes().FirstOrDefault(one => IsX(one, name));
  public static bool IsMaui(XElement element) => element.Document!.Root!.GetDefaultNamespace().NamespaceName.Contains("/maui");

  /// Elements with a name of their own: `x:Name`, and `Name` outside MAUI.
  public static IEnumerable<(string, XAttribute)> Named(XElement root) =>
      from element in root.DescendantsAndSelf()
      let attribute = element.Attributes().FirstOrDefault(one => IsX(one, "Name"))
          ?? (IsMaui(root) || ClrNamespace(element.Name.NamespaceName) is not null ? null : element.Attribute("Name"))
      where attribute is not null && !attribute.Value.StartsWith('{') && System.Text.RegularExpressions.Regex.IsMatch(attribute.Value, @"^[A-Za-z_]\w*$")
      select (attribute.Value, attribute);

  /// The template around an element: names inside it make no field and stay inside.
  public static XElement? TemplateOf(XElement element) =>
      element.Ancestors().FirstOrDefault(one => one.Name.LocalName is "DataTemplate" or "ControlTemplate" or "ItemsPanelTemplate" or "HierarchicalDataTemplate" or "FrameworkTemplate" or "TreeDataTemplate");

  public static string? ClrNamespace(string uri) =>
      uri.StartsWith("using:") ? uri[6..] : uri.StartsWith("clr-namespace:") ? uri[14..].Split(';')[0].Trim() : null;
}
