// References of XAML files: classes of tags, members of `x:Bind` and `Binding` paths, handlers, resource
// keys, named elements and files, for WPF, WinUI/UWP, MAUI and Avalonia.
using System.Text.RegularExpressions;
using System.Xml.Linq;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;

/// `{Name first, Key=Value}`: values are strings or extensions.
sealed record Extension(string Name, List<object> First, Dictionary<string, object> Named) {
  public static object Read(string text) {
    text = text.Trim();
    if (!text.StartsWith('{') || text.StartsWith("{}") || !text.EndsWith('}')) return text;
    var body = text[1..^1].Trim();
    var cut = body.IndexOfAny([' ', '\t', '\n', '\r']);
    var made = new Extension(cut < 0 ? body : body[..cut], [], []);
    if (cut < 0) return made;
    foreach (var part in Split(body[cut..], ',')) {
      var equal = Split(part, '=');
      if (equal.Count > 1 && Regex.IsMatch(equal[0].Trim(), @"^[\w:.]+$")) made.Named[equal[0].Trim()] = Read(part[(part.IndexOf('=') + 1)..]);
      else if (part.Trim().Length > 0) made.First.Add(Read(part));
    }
    return made;
  }
  /// Splits outside brackets and quotes.
  public static List<string> Split(string text, char by) {
    var parts = new List<string>();
    int depth = 0, start = 0; var quote = '\0';
    for (var at = 0; at < text.Length; at++) {
      var one = text[at];
      if (quote != '\0') { if (one == quote) quote = '\0'; }
      else if (one is '\'' or '"') quote = one;
      else if (one is '{' or '(' or '[') depth++;
      else if (one is '}' or ')' or ']') depth--;
      else if (one == by && depth == 0) { parts.Add(text[start..at]); start = at + 1; }
    }
    parts.Add(text[start..]);
    return parts;
  }
  public object? Value(string key) => Named.GetValueOrDefault(key);
}

readonly record struct Context(ITypeSymbol? Type, bool Exact);

sealed class XamlReader(Projects projects, Project project, Output output) {
  static readonly Dictionary<string, XDocument?> loaded = [];
  readonly Dictionary<XElement, Context> contexts = [];
  string file = "";
  XElement root = null!;
  INamedTypeSymbol? page;
  bool maui, avalonia, compiled;

  static XDocument? Load(string path) {
    if (!loaded.TryGetValue(path, out var made)) {
      try { made = Markup.Load(path); } catch (System.Xml.XmlException) { made = null; }
      loaded[path] = made;
    }
    return made;
  }

  public void Read() {
    foreach (var path in project.Xaml) {
      if (Load(path)?.Root is not { } top) { output.Skip("XAML files that are no XML"); continue; }
      (file, root) = (path, top);
      var space = root.GetDefaultNamespace().NamespaceName;
      maui = space.Contains("/maui");
      avalonia = space.Contains("avaloniaui");
      compiled = Regex.IsMatch(project.Xml, @"<AvaloniaUseCompiledBindingsByDefault>\s*true", RegexOptions.IgnoreCase);
      var name = Markup.X(root, "Class");
      page = name is null ? null : project.Code.GetTypeByMetadataName(name);
      if (name is not null) {
        var line = Markup.Line(root.Attributes().First(one => Markup.IsX(one, "Class")));
        output.Declare("class", file, line, name);
        if (page is not null) output.Use("class", true, file, line, "", Code.Places(projects, page).Where(place => !Code.IsMarkup(place.Split(':')[0])), name.Split('.')[^1]);
      }
      foreach (var (named, at) in Markup.Named(root)) output.Declare(Markup.TemplateOf(at.Parent!) is null ? "name" : "templatename", file, Markup.Line(at), named);
      foreach (var one in root.DescendantsAndSelf())
        if (Key(one) is { } key && one.Parent is not null && !key.StartsWith("type:")) output.Declare("resource", file, KeyLine(one), key);
      Visit(root, Root());
    }
  }

  /// What the code-behind or the code that makes the page puts into `DataContext`.
  Context Root(string? element = null) {
    if (page is null) return default;
    var types = new HashSet<ITypeSymbol>(SymbolEqualityComparer.Default);
    var casts = new HashSet<ITypeSymbol>(SymbolEqualityComparer.Default);
    static bool IsContext(ExpressionSyntax side) => side.ToString() is "DataContext" or "BindingContext" or "this.DataContext" or "this.BindingContext";
    stated ??= project.Code.SyntaxTrees.Where(one => one.FilePath.EndsWith(".cs") && !project.Generated.ContainsKey(one) && Regex.IsMatch(one.ToString(), "DataContext|BindingContext"))
        .Select(one => (project.Code.GetSemanticModel(one), one.GetRoot().DescendantNodes().Where(node => node is AssignmentExpressionSyntax or CastExpressionSyntax).ToList())).ToList();
    foreach (var (model, nodes) in stated) {
      foreach (var node in nodes) {
        var own = node.Ancestors().OfType<ClassDeclarationSyntax>().FirstOrDefault() is { } type && SymbolEqualityComparer.Default.Equals(model.GetDeclaredSymbol(type), page);
        if (node is AssignmentExpressionSyntax set) {
          var value = set.Right;
          while (value is AssignmentExpressionSyntax inner) value = inner.Right;
          var here = element is null ? own && IsContext(set.Left) && set.Parent is not InitializerExpressionSyntax
              : own && Regex.IsMatch(set.Left.ToString(), $@"^(this\.)?(\w+\.)?{element}\.(DataContext|BindingContext)$");
          if (element is null && set.Parent is InitializerExpressionSyntax { Parent: ObjectCreationExpressionSyntax made } && IsContext(set.Left))
            here = SymbolEqualityComparer.Default.Equals(model.GetTypeInfo(made).Type, page);
          if (here && model.GetTypeInfo(value).Type is { TypeKind: not TypeKind.Error } found) types.Add(found);
        } else if (element is null && own && node is CastExpressionSyntax cast && IsContext(cast.Expression) && model.GetTypeInfo(cast.Type).Type is { } target) casts.Add(target);
      }
    }
    var all = types.Count > 0 ? types : casts;
    return all.Count == 1 ? new(all.First(), false) : default;
  }

  List<(SemanticModel, List<SyntaxNode>)>? stated;

  INamedTypeSymbol? Type(XName name) {
    var space = Markup.ClrNamespace(name.NamespaceName);
    return space is null ? null : project.Code.GetTypeByMetadataName($"{space}.{name.LocalName}") ?? project.Code.GetTypeByMetadataName($"{space}.{name.LocalName}`1");
  }

  /// `prefix:Name` at an element.
  INamedTypeSymbol? Type(XElement at, string text) {
    var parts = text.Trim().Split(':');
    if (parts.Length != 2 || at.GetNamespaceOfPrefix(parts[0]) is not { } space) return null;
    return Type(space + parts[1].Split('(')[0]) is { } found ? found : null;
  }

  static string? Text(object? value) => value switch {
    string text => text,
    Extension { Name: "x:Type", First: [string text] } => text,
    Extension { Name: "x:Type" } type => type.Value("TypeName") as string ?? type.Value("Type") as string,
    _ => null,
  };

  INamedTypeSymbol? TypeRef(XElement at, object? value, int line) {
    if (Text(value) is not { } text || Type(at, text) is not { } type) return null;
    output.Use("type", true, file, line, "", Code.Places(projects, type), type.Name);
    return type;
  }

  static ISymbol? Member(ITypeSymbol type, string name) {
    for (ITypeSymbol? above = type; above is not null; above = above.BaseType)
      if (Own(above, name) is { } found) return found;
    return type.AllInterfaces.Select(one => Own(one, name)).FirstOrDefault(one => one is not null);
    static bool Marked(ISymbol symbol, string attribute) => symbol.DeclaringSyntaxReferences.Any(at => {
      var node = at.GetSyntax();
      return node.AncestorsAndSelf().OfType<MemberDeclarationSyntax>().First().AttributeLists.ToString().Contains(attribute);
    });
    static ISymbol? Own(ITypeSymbol type, string name) {
      if (type.GetMembers(name).FirstOrDefault(one => one is IPropertySymbol or IFieldSymbol or IEventSymbol or IMethodSymbol) is { } found) return found;
      // CommunityToolkit.Mvvm writes `Name` for a marked field `_name` and `SaveCommand` for a marked `Save`.
      if (type.GetMembers().OfType<IFieldSymbol>().FirstOrDefault(one => one.Name.TrimStart('_') is { Length: > 0 } bare
          && (char.ToUpperInvariant(bare[0]) + bare[1..] == name || bare.StartsWith("m_") && char.ToUpperInvariant(bare[2]) + bare[3..] == name) && Marked(one, "ObservableProperty")) is { } field) return field;
      return name.EndsWith("Command") ? type.GetMembers().OfType<IMethodSymbol>().FirstOrDefault(one => (one.Name == name[..^7] || one.Name == name[..^7] + "Async") && Marked(one, "RelayCommand")) : null;
    }
  }

  static ITypeSymbol? TypeOf(ISymbol? member) => member switch {
    IPropertySymbol one => one.Type, IFieldSymbol one => one.Type, IMethodSymbol one => one.ReturnType, _ => null,
  };

  static ITypeSymbol? Item(ITypeSymbol? type) => type switch {
    null => null,
    IArrayTypeSymbol array => array.ElementType,
    INamedTypeSymbol { Name: "IEnumerable", TypeArguments: [var one] } => one,
    _ => (type.AllInterfaces.FirstOrDefault(one => one is { Name: "IEnumerable", TypeArguments.Length: 1 })
        ?? Bases(type).FirstOrDefault(one => one.TypeArguments.Length == 1))?.TypeArguments[0],
  };
  static IEnumerable<INamedTypeSymbol> Bases(ITypeSymbol type) { for (var one = type as INamedTypeSymbol; one is not null; one = one.BaseType) yield return one; }

  /// Walks `A.B[0].(p:T.C)` over the types and states every member of the sources.
  ITypeSymbol? Walk(ITypeSymbol? type, string path, XElement at, int line, string form, bool exact) {
    path = path.Trim().TrimStart('!');
    if (path is "" or ".") return type;
    foreach (Match step in Regex.Matches(path, @"\(([^()]*)\)|\[([^\]]*)\]|([A-Za-z_]\w*)")) {
      if (step.Groups[2].Success) {
        type = type is IArrayTypeSymbol array ? array.ElementType : Member2(type, "this[]") is IPropertySymbol { } index ? index.Type : Item(type);
        continue;
      }
      if (step.Groups[1].Success) {
        var cut = step.Groups[1].Value.LastIndexOf('.');
        if (cut < 0) { type = TypeRef(at, step.Groups[1].Value, line); continue; }
        var owner = Type(at, step.Groups[1].Value[..cut]);
        if (owner is null) return null;
        type = Attached(owner, step.Groups[1].Value[(cut + 1)..], line, exact);
        continue;
      }
      if (type is null) return null;
      var member = Member(type, step.Groups[3].Value);
      // The object behind an interface with one class has the members of that class.
      if (member is null && !exact && type.TypeKind == TypeKind.Interface && Only(type) is { } real) member = Member(real, step.Groups[3].Value);
      if (member is null) { if (type.TypeKind != TypeKind.Error && type.Locations.Any(one => one.IsInSource)) { output.Skip($"{form} members outside the sources"); if (Environment.GetEnvironmentVariable("TRACE") is not null) Console.WriteLine($"TRACE {projects.Relative(file)}:{line} {form} {type.Name}.{step.Groups[3].Value}"); } return null; }
      output.Use(form, exact, file, line, "", Code.Places(projects, member), member.Name);
      type = TypeOf(member);
    }
    return type;
    static ISymbol? Member2(ITypeSymbol? type, string name) => type is null ? null : Bases(type).SelectMany(one => one.GetMembers(name)).FirstOrDefault();
  }

  INamedTypeSymbol? Only(ITypeSymbol contract) {
    if (!only.TryGetValue(contract, out var made)) {
      var all = Every(project.Code.Assembly.GlobalNamespace).Where(one => one.TypeKind == TypeKind.Class && !one.IsAbstract && one.AllInterfaces.Contains(contract, SymbolEqualityComparer.Default)).Take(2).ToList();
      only[contract] = made = all.Count == 1 ? all[0] : null;
    }
    return made;
    static IEnumerable<INamedTypeSymbol> Every(INamespaceSymbol space) => space.GetTypeMembers().Concat(space.GetNamespaceMembers().SelectMany(Every));
  }
  readonly Dictionary<ITypeSymbol, INamedTypeSymbol?> only = new(SymbolEqualityComparer.Default);

  ITypeSymbol? Attached(INamedTypeSymbol owner, string name, int line, bool exact) {
    var member = Member(owner, name + "Property") ?? Member(owner, "Set" + name) ?? Member(owner, "Get" + name) ?? Member(owner, name);
    if (member is null) return null;
    output.Use("attached", exact, file, line, "", Code.Places(projects, member), member.Name);
    return TypeOf(Member(owner, name)) ?? TypeOf(Member(owner, "Get" + name));
  }

  /// An argument or path of `x:Bind`.
  ITypeSymbol? Bound(string text, XElement at, int line) {
    text = text.Trim();
    if (text.Length == 0 || text[0] is '\'' or '"' || char.IsDigit(text[0]) || text.StartsWith("x:")) return null;
    var call = Regex.Match(text, @"^([\w:.]+)\((.*)\)(.*)$", RegexOptions.Singleline);
    if (call.Success) {
      foreach (var argument in Extension.Split(call.Groups[2].Value, ',')) Bound(argument, at, line);
      return Bound(call.Groups[1].Value, at, line);
    }
    var cast = Regex.Match(text, @"^\(\(([\w:]+)\)([\w.\[\]]+)\)\.?(.*)$|^\(([\w:]+)\)([\w.\[\]]*)$");
    if (cast.Success) {
      var type = TypeRef(at, cast.Groups[1].Success ? cast.Groups[1].Value : cast.Groups[4].Value, line);
      Bound(cast.Groups[1].Success ? cast.Groups[2].Value : cast.Groups[5].Value, at, line);
      return Walk(type, cast.Groups[3].Value, at, line, "bind", true);
    }
    var prefixed = Regex.Match(text, @"^(\w+:\w+)\.(.*)$");
    if (prefixed.Success) return Walk(TypeRef(at, prefixed.Groups[1].Value, line), prefixed.Groups[2].Value, at, line, "bind", true);
    var template = Markup.TemplateOf(at);
    if (template is not null) {
      var stated = template.Attributes().FirstOrDefault(one => Markup.IsX(one, "DataType"))?.Value ?? (string?)template.Attribute("TargetType");
      if (Type(template, stated ?? "") is { } data) return Walk(data, text, at, line, "bind", true);
      return null;
    }
    return Walk(page, text, at, line, "bind", true);
  }

  static string? Key(XElement element) {
    var key = Markup.X(element, "Key");
    if (key is null && element.Name.LocalName == "Style" && (string?)element.Attribute("TargetType") is { } target) return "type:" + Bare(target);
    if (key is null && element.Parent?.Name.LocalName is { } parent && (parent.EndsWith("ResourceDictionary") || parent.EndsWith(".Resources"))) key = Markup.X(element, "Name");
    return key is null ? null : key.StartsWith("{x:Type") ? "type:" + Bare(key) : key;
  }
  static string Bare(string type) => type.Trim('{', '}').Replace("x:Type", "").Trim().Split(':')[^1];
  static int KeyLine(XElement element) => element.Attributes().FirstOrDefault(one => Markup.IsX(one, "Key")) is { } key ? Markup.Line(key) : Markup.Line(element);

  static readonly Regex Ending = new(@"\.(xaml|axaml|png|jpe?g|gif|ico|svg|bmp|webp|ttf|otf|json|mp3|wav|html)$", RegexOptions.IgnoreCase);

  /// The file behind a `Source`: `ms-appx:///`, `avares://`, `pack://`, `/Assembly;component/`, rooted or relative.
  string? Target(string from, string value) {
    value = value.Split('#')[0].Trim().Replace('\\', '/');
    if (!Ending.IsMatch(value)) return null;
    var home = project.Folder;
    var other = Regex.Match(value, @"^(?:avares://([\w.\-]+)/|(?:pack://application:,,,)?/?([\w.\-]+);component/|ms-appx:///)(.*)$");
    if (other.Success) {
      var name = other.Groups[1].Success ? other.Groups[1].Value : other.Groups[2].Value;
      if (name.Length > 0) home = projects.All.Values.FirstOrDefault(one => one.Name == name || one.Code.AssemblyName == name)?.Folder ?? "";
      return home.Length == 0 ? null : Exists(home + other.Groups[3].Value);
    }
    value = value.Replace("pack://application:,,,", "").Replace("pack://siteoforigin:,,,", "");
    if (value.Contains("://")) return null;
    if (value.StartsWith('/')) return Exists(home + value[1..]);
    return Exists(Path.Combine(Path.GetDirectoryName(from)!, value)) ?? Exists(home + value) ?? (maui && !value.Contains('/') ? Image(value) : null);
  }
  static string? Exists(string path) => File.Exists(path) ? Path.GetFullPath(path) : null;
  /// MAUI flattens the images of a project; an SVG is asked for as PNG.
  string? Image(string name) {
    var folder = project.Folder + "Resources/Images";
    if (!Directory.Exists(folder)) return null;
    var all = Directory.GetFiles(folder, "*", SearchOption.AllDirectories);
    return all.FirstOrDefault(one => Path.GetFileName(one) == name) ?? all.FirstOrDefault(one => Path.GetFileNameWithoutExtension(one) == Path.GetFileNameWithoutExtension(name));
  }

  List<(string File, XElement Element)> Search(string from, XElement holder, string key, HashSet<XElement> seen) {
    if (!seen.Add(holder)) return [];
    var own = holder.Elements().Where(one => Key(one) == key).Select(one => (from, one)).ToList();
    if (own.Count > 0) return own;
    foreach (var child in holder.Elements().Where(one => one.Name.LocalName is "ResourceDictionary" && Markup.X(one, "Key") is null && holder.Name.LocalName != "MergedDictionaries"))
      if (Dictionary(from, child, key, seen) is { Count: > 0 } inner) return inner;
    foreach (var child in holder.Elements().Where(one => one.Name.LocalName.EndsWith(".MergedDictionaries")))
      foreach (var merged in child.Elements().Reverse())
        if (Dictionary(from, merged, key, seen) is { Count: > 0 } inner) return inner;
    foreach (var child in holder.Elements().Where(one => one.Name.LocalName.EndsWith(".ThemeDictionaries"))) {
      var variants = child.Elements().SelectMany(one => Dictionary(from, one, key, seen)).ToList();
      if (variants.Count > 0) return variants;
    }
    // Avalonia: styles carry resources and include other style files.
    foreach (var child in holder.Elements().Where(one => one.Name.LocalName is "Styles" or "Style" or "StyleInclude" or "ResourceInclude" or "MergeResourceInclude"))
      if (Dictionary(from, child, key, seen) is { Count: > 0 } inner) return inner;
    foreach (var child in holder.Elements().Where(one => one.Name.LocalName is "Style.Resources" or "Styles.Resources"))
      if (Search(from, child, key, seen) is { Count: > 0 } inner) return inner;
    return [];
  }

  List<(string, XElement)> Dictionary(string from, XElement element, string key, HashSet<XElement> seen) {
    if ((string?)element.Attribute("Source") is { } source && Target(from, source) is { } path && Load(path)?.Root is { } other
        && Search(path, other, key, seen) is { Count: > 0 } found) return found;
    return Search(from, element, key, seen);
  }

  (List<(string File, XElement Element)> Found, bool Exact) Resource(XElement at, string key) {
    foreach (var around in at.Ancestors()) {
      var holders = around.Elements().Where(one => one.Name.LocalName.EndsWith(".Resources") || one.Name.LocalName.EndsWith(".Styles")).ToList();
      if (around.Name.LocalName is "ResourceDictionary" or "Styles") holders.Add(around);
      foreach (var holder in holders) {
        var found = Search(file, holder, key, []);
        // An entry cannot name itself.
        found.RemoveAll(one => at.AncestorsAndSelf().Contains(one.Element));
        if (found.Count > 0) return (found, true);
      }
    }
    foreach (var app in project.Xaml.Where(one => Load(one)?.Root?.Name.LocalName == "Application" && one != file))
      foreach (var holder in Load(app)!.Root!.Elements().Where(one => one.Name.LocalName is "Application.Resources" or "Application.Styles"))
        if (Search(app, holder, key, []) is { Count: > 0 } found) return (found, true);
    // Dictionaries see their neighbours where both are merged: the only key in the dictionary files.
    var all = project.Xaml.Where(one => Load(one)?.Root?.Name.LocalName is "ResourceDictionary" or "Styles").SelectMany(one => Load(one)?.Root?.Descendants().Where(item => Key(item) == key).Select(item => (one, item)) ?? []).Where(one => !at.AncestorsAndSelf().Contains(one.item)).ToList();
    return all.Count == 1 && !key.StartsWith("type:") ? (all, false) : ([], false);
  }

  List<(string File, XElement Element)> ResourceRef(XElement at, object? value, int line) {
    var key = value switch { string text => text, Extension { Name: "x:Type" } type => "type:" + Bare(Text(type) ?? ""), _ => null };
    if (string.IsNullOrEmpty(key)) return [];
    var (found, exact) = Resource(at, key);
    if (found.Count == 0) { output.Skip("resources of the platform or a package"); return []; }
    output.Use("resource", exact, file, line, "", found.Select(one => $"{projects.Relative(one.File)}:{Markup.Line(one.Element)}:{KeyLine(one.Element)}"), key.Replace("type:", ""));
    return found;
  }

  /// A named element, from the own template outwards.
  XElement? Name(XElement at, string name, int line) {
    var all = Markup.Named(root).Where(one => one.Item1 == name).Select(one => one.Item2).ToList();
    for (var scope = Markup.TemplateOf(at); ; scope = Markup.TemplateOf(scope)) {
      if (all.FirstOrDefault(one => Markup.TemplateOf(one.Parent!) == scope) is { } found) {
        output.Use("name", true, file, line, "", [$"{projects.Relative(file)}:{Markup.Line(found.Parent!)}:{Markup.Line(found)}"], name);
        return found.Parent;
      }
      if (scope is null) return null;
    }
  }

  ITypeSymbol? Control(XElement? element) => element is null ? null : element == root && page is not null ? page : Type(element.Name);

  /// The type that a markup extension gives.
  ITypeSymbol? Value(Extension made, XElement at, int line, Context context) {
    foreach (var (key, nested) in made.Named)
      if (key is "Converter" or "ConverterParameter" or "FallbackValue" or "TargetNullValue" or "ConverterCulture" && nested is Extension inner) { if (nested is Extension one) Value(one, at, line, context); }
    switch (made.Name) {
      case "x:Bind": return Bound((made.Value("Path") ?? made.First.FirstOrDefault()) as string ?? "", at, line);
      case "Binding" or "CompiledBinding" or "ReflectionBinding": return Binding(made, at, line, context);
      case "TemplateBinding": {
        var target = at.Ancestors().FirstOrDefault(one => one.Name.LocalName == "ControlTemplate");
        var type = target is null ? null : Type(target, Text(Extension.Read((string?)target.Attribute("TargetType") ?? (string?)target.Ancestors().FirstOrDefault(one => one.Name.LocalName is "Style" or "ControlTheme")?.Attribute("TargetType") ?? "")) ?? "");
        return Walk(type, (made.Value("Property") ?? made.First.FirstOrDefault()) as string ?? "", at, line, "binding", true);
      }
      case "StaticResource" or "DynamicResource" or "ThemeResource": {
        var found = ResourceRef(at, made.Value("ResourceKey") ?? made.Value("Key") ?? made.First.FirstOrDefault(), line);
        return found.Count == 1 ? Type(found[0].Element.Name) : null;
      }
      case "x:Static": {
        var text = (made.Value("Member") ?? made.First.FirstOrDefault()) as string ?? "";
        var cut = text.LastIndexOf('.');
        if (cut < 0 || Type(at, text[..cut]) is not { } type || Member(type, text[(cut + 1)..]) is not { } member) return null;
        output.Use("static", true, file, line, "", Code.Places(projects, member), member.Name);
        return TypeOf(member);
      }
      case "x:Type": return TypeRef(at, made, line);
      case "x:Reference": return Control(Name(at, (made.Value("Name") ?? made.First.FirstOrDefault()) as string ?? "", line));
      case "DataTemplate": return TypeRef(at, made.First.FirstOrDefault(), line);
      case "d:DesignInstance": return TypeRef(at, made.Value("Type") ?? made.First.FirstOrDefault(), line);
      default:
        foreach (var one in made.First.Concat(made.Named.Values).OfType<Extension>()) Value(one, at, line, context);
        if (made.Name.Contains(':') && (Type(at, made.Name + "Extension") ?? Type(at, made.Name)) is { } own) {
          output.Use("tag", true, file, line, "", Code.Places(projects, own), own.Name);
          foreach (var key in made.Named.Keys) if (Member(own, key) is { } set) output.Use("property", true, file, line, "", Code.Places(projects, set), key);
        }
        return null;
    }
  }

  ITypeSymbol? Binding(Extension made, XElement at, int line, Context context) {
    var path = (made.Value("Path") ?? made.First.FirstOrDefault()) as string ?? "";
    var named = Regex.Match(path, @"^!?#(\w+)\.?(.*)$");
    var source = made.Value("Source") ?? made.Value("RelativeSource");
    if (made.Value("x:DataType") is { } stated) context = new(TypeRef(at, stated, line), maui);
    else if (made.Value("ElementName") is string element || named.Success && (element = named.Groups[1].Value) is not null) {
      if (named.Success) path = named.Groups[2].Value;
      return From(Name(at, element, line), true);
    } else if (source is Extension { Name: "RelativeSource" } relative) {
      var mode = relative.Value("Mode") as string ?? relative.First.FirstOrDefault() as string;
      if (relative.Value("AncestorType") is { } ancestor) {
        var type = TypeRef(at, ancestor, line);
        var around = at.Ancestors().FirstOrDefault(one => one.Name.LocalName == Bare(Text(ancestor) ?? "") || type is not null && SymbolEqualityComparer.Default.Equals(Control(one), type));
        if (around is not null) return From(around, true);
        return path.StartsWith("DataContext") || path.StartsWith("BindingContext") ? null : Walk(type, path, at, line, "binding", true);
      }
      if (mode == "Self") return From(at, true);
      if (mode == "TemplatedParent") {
        var template = at.Ancestors().FirstOrDefault(one => one.Name.LocalName == "ControlTemplate");
        return Walk(template is null ? null : Type(template, Text(Extension.Read((string?)template.Attribute("TargetType") ?? "")) ?? ""), path, at, line, "binding", true);
      }
      return null;
    } else if (source is Extension given) context = new(Value(given, at, line, context), false);
    else if (source is not null) return null;
    if (path is "" or ".") return context.Type;
    if (path.StartsWith("$")) { output.Skip("bindings with a runtime source"); return null; }
    if (context.Type is null) { if (Environment.GetEnvironmentVariable("TRACE") is not null) Console.WriteLine($"TRACE {projects.Relative(file)}:{line} nocontext {path}"); output.Skip("bindings without a stated data context"); return null; }
    return Walk(context.Type, path, at, line, "binding", context.Exact);

    ITypeSymbol? From(XElement? element, bool exact) {
      var rest = Regex.Match(path, @"^(?:DataContext|BindingContext)(?:\.(.*))?$");
      if (!rest.Success) return Walk(Control(element), path, at, line, "binding", exact);
      var held = element is null ? default : contexts.GetValueOrDefault(element);
      if (held.Type is null) output.Skip("bindings without a stated data context");
      return Walk(held.Type, rest.Groups[1].Value, at, line, "binding", held.Exact);
    }
  }

  void Visit(XElement element, Context context) {
    var name = element.Name.LocalName;
    var line = Markup.Line(element);
    var own = Type(element.Name);
    var dot = name.IndexOf('.');
    if (own is not null) output.Use("tag", true, file, line, "", Code.Places(projects, own), own.Name);
    else if (dot > 0 && Type(element.Name.Namespace + name[..dot]) is { } owner) {
      if (element.Parent is { } parent && Control(parent) is { } around && Member(around, name[(dot + 1)..]) is { } property) output.Use("property", true, file, line, "", Code.Places(projects, property), property.Name);
      else Attached(owner, name[(dot + 1)..], line, true);
    }

    // The data context of the element.
    context = Here(element, name, context);
    contexts[element] = context;
    ITypeSymbol? items = null;
    foreach (var attribute in element.Attributes().Where(one => !one.IsNamespaceDeclaration)) {
      var at = Markup.Line(attribute);
      var key = attribute.Name.LocalName;
      var self = own ?? (element == root ? page : null);
      if (attribute.Name.NamespaceName.Length == 0 && self is not null && !key.Contains('.') && Member(self, key) is { } member) output.Use("property", true, file, at, "", Code.Places(projects, member), member.Name);
      if (Markup.ClrNamespace(attribute.Name.NamespaceName) is not null && key.Split('.') is [var holder, var set] && Type(attribute.Name.Namespace + holder) is { } attached) Attached(attached, set, at, true);
      if (Markup.IsX(attribute, "Class") || Markup.IsX(attribute, "Name") || Markup.IsX(attribute, "Key")) {
        if (Markup.IsX(attribute, "Key") && Extension.Read(attribute.Value) is Extension typed) Value(typed, element, at, context);
        continue;
      }
      var value = Extension.Read(attribute.Value);
      if (value is Extension made) {
        // `DataContext="{Binding Child}"` starts from the context around the element.
        var from = key is "DataContext" or "BindingContext" && element.Parent is { } outer ? contexts.GetValueOrDefault(outer) : context;
        var type = Value(made, element, at, from);
        if (key is "ItemsSource" or "Items") items = Item(type);
        continue;
      }
      var text = (string)value;
      if (key is "TargetType" or "DataType" or "TypeArguments" or "AncestorType") TypeRef(element, text, at);
      else if (key is "TargetName" or "Storyboard.TargetName" or "SourceName" or "ElementName") Name(element, text, at);
      else if (key == "Target" && name == "Setter") { if (Name(element, text.Split('.')[0], at) is { } styled && text.Split('.') is [_, var changed] && Control(styled) is { } type) Walk(type, changed, element, at, "property", true); }
      else if (key == "Property" && name is "Setter" or "Trigger" or "Condition" && key == "Property") {
        if (text.Contains(':') && text.LastIndexOf('.') is > 0 and var cut) { if (Type(element, text[..cut]) is { } changed) Attached(changed, text[(cut + 1)..], at, true); }
        else if (element.Ancestors().FirstOrDefault(one => one.Name.LocalName is "Style" or "ControlTemplate" or "ControlTheme" && one.Attribute("TargetType") is not null) is { } style
            && Type(style, Text(Extension.Read((string)style.Attribute("TargetType")!)) ?? "") is { } type) Walk(type, text, element, at, "property", true);
      }
      else if (page is not null && Regex.IsMatch(text, @"^[A-Za-z_]\w*$") && key is not ("Name" or "Text" or "Title" or "Content" or "Header" or "Tag") && Member(page, text) is IMethodSymbol { Parameters.Length: 2 } method)
        output.Use("handler", true, file, at, "", Code.Places(projects, method), text);
      if (Target(file, text) is { } path && path != file) output.Use("file", true, file, at, "", [Code.Whole(projects, path)], Path.GetFileName(path));
      else if (Ending.IsMatch(text.Split('#')[0]) && key != "Name") output.Skip("files outside the tree");
    }
    // Property elements: `<Grid.DataContext>`, `<Foo.ItemsSource><Binding/>`.
    foreach (var child in element.Elements()) {
      var inside = context;
      if (child.Name.LocalName.EndsWith(".Columns") || child.Name.LocalName.EndsWith(".ItemContainerStyle")) inside = new(items, false);
      if (child.Name.LocalName is var slot && slot.Contains('.') && slot.EndsWith("Template") && !slot.EndsWith(".Template"))
        foreach (var template in child.Elements()) given[template] = new(slot.Contains("Item") || slot.Contains("Cell") || slot.Contains("Row") ? items ?? (slot.Contains("Cell") ? context.Type : null) : null, avalonia && context.Exact);
      Visit(child, inside);
    }
  }
  readonly Dictionary<XElement, Context> given = [];

  Context Here(XElement element, string name, Context context) {
    bool Compiles() => maui || avalonia && (compiled || element.AncestorsAndSelf().Select(one => Markup.X(one, "CompileBindings")).FirstOrDefault(one => one is not null) == "True");
    if (name is "DataTemplate" or "HierarchicalDataTemplate" or "TreeDataTemplate") {
      context = given.GetValueOrDefault(element);
      if (Text(Extension.Read((string?)element.Attribute("DataType") ?? "")) is { Length: > 0 } text && Type(element, text) is { } item) context = new(item, avalonia && Compiles());
    } else if (name is "Style" or "ControlTheme" && element.Parent is { } slot && !slot.Name.LocalName.EndsWith("Style")) context = default;
    if (Markup.X(element, "DataType") is { } stated) {
      var type = Text(Extension.Read(stated)) is { } typed ? TypeRef(element, typed, Markup.Line(element.Attributes().First(one => Markup.IsX(one, "DataType")))) : null;
      return new(type, Compiles());
    }
    foreach (var attribute in element.Attributes().Where(one => one.Name.LocalName is "DataContext" or "BindingContext").OrderBy(one => one.Name.NamespaceName.Length))
      if (Extension.Read(attribute.Value) is Extension made) {
        if (made is { Name: "Binding", First: [], Named.Count: 0 }) continue;
        var type = Value(made, element, Markup.Line(attribute), context);
        if (type is not null) return new(type, false);
        if (attribute.Name.NamespaceName.Length == 0) context = default;
      }
    foreach (var child in element.Elements().Where(one => one.Name.LocalName.EndsWith(".DataContext") || one.Name.LocalName.EndsWith(".BindingContext")))
      if (child.Elements().FirstOrDefault() is { } held && Type(held.Name) is { } type) return new(type, false);
    var named = Markup.X(element, "Name") ?? (string?)element.Attribute("Name");
    if (named is not null && element != root && Markup.TemplateOf(element) is null && Root(named) is { Type: not null } set) return set;
    return context;
  }
}
