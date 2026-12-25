// References of Razor files: the C# that the Razor compiler writes, component tags, and the names of
// views, pages, handlers and actions.
using System.Text.RegularExpressions;
using Microsoft.AspNetCore.Razor.Language.Intermediate;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;

sealed class RazorReader(Projects projects, Project project, Output output) {
  readonly Dictionary<string, List<(string Name, int First, int Last)>> members = [];
  readonly Dictionary<string, SyntaxTree> trees = project.Generated.GroupBy(one => one.Value).ToDictionary(one => one.Key, one => one.First().Key);

  readonly HashSet<string> declared = [];

  public void Read() {
    if (project.Razor.Count > 0) {
      foreach (var (tree, file) in project.Generated) Declarations(tree, file);
      foreach (var (tree, file) in project.Generated) Bound(tree, file);
      foreach (var file in project.Razor) {
        if (project.Documents.TryGetValue(file, out var document)) Nodes(file, Document(document), Document(document));
        Names(file);
      }
    }
    // Only names that markup declares can lead into markup.
    foreach (var one in project.References.Prepend(project)) {
      foreach (var path in one.Razor) declared.Add(Path.GetFileName(path).Split('.')[0]);
      foreach (var tree in one.Generated.Keys)
        foreach (var token in tree.GetRoot().DescendantTokens().Where(token => token.Parent is MemberDeclarationSyntax or VariableDeclaratorSyntax)) declared.Add(token.ValueText);
      foreach (var path in one.Xaml)
        try { declared.UnionWith(Markup.Named(Markup.Load(path).Root!).Select(item => item.Item1)); } catch (System.Xml.XmlException) { }
    }
    foreach (var tree in project.Code.SyntaxTrees)
      if (tree.FilePath.StartsWith(projects.Root) && tree.FilePath.EndsWith(".cs") && !project.Generated.ContainsKey(tree)) CodeBehind(tree);
  }

  static IntermediateNode Document(object document) =>
      (IntermediateNode)document.GetType().GetMethod("GetDocumentNode", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.Public | System.Reflection.BindingFlags.NonPublic)!.Invoke(document, null)!;

  static (string Path, int Line)? Mapped(SyntaxNodeOrToken node) {
    var at = node.SyntaxTree!.GetMappedLineSpan(node.Span);
    return at.HasMappedPath && Code.IsMarkup(at.Path) ? (at.Path, at.StartLinePosition.Line + 1) : null;
  }

  void Declarations(SyntaxTree tree, string file) {
    if (!members.TryGetValue(file, out var list)) list = members[file] = [];
    foreach (var node in tree.GetRoot().DescendantNodes().OfType<MemberDeclarationSyntax>()) {
      var names = node switch {
        MethodDeclarationSyntax one => [one.Identifier],
        PropertyDeclarationSyntax one => [one.Identifier],
        BaseTypeDeclarationSyntax one => [one.Identifier],
        BaseFieldDeclarationSyntax one => one.Declaration.Variables.Select(item => item.Identifier).ToArray(),
        _ => Array.Empty<SyntaxToken>(),
      };
      foreach (var name in names) {
        if (Mapped(name) is not { } at || at.Path != file) continue;
        var kind = node switch { MethodDeclarationSyntax => "method", PropertyDeclarationSyntax => "property", BaseTypeDeclarationSyntax => "type", _ => "field" };
        if (node is PropertyDeclarationSyntax injected && injected.AttributeLists.ToString().Contains("InjectAttribute") && Mapped(injected.AttributeLists[0]) is null) kind = "inject";
        output.Declare(kind, file, at.Line, name.ValueText);
        if (kind is "method" or "type") list.Add((name.ValueText, at.Line, Mapped(node.GetLastToken()) is { } end ? end.Line : at.Line));
        else if (node is PropertyDeclarationSyntax { AccessorList: not null } full && kind == "property") list.Add((name.ValueText, at.Line, Mapped(full.GetLastToken())?.Line ?? at.Line));
      }
    }
    output.Declare("component", file, 1, Path.GetFileName(file).Split('.')[0]);
  }

  string Holder(string file, int line) =>
      members.GetValueOrDefault(file)?.Where(one => one.First <= line && line <= one.Last).OrderBy(one => one.Last - one.First).Select(one => one.Name).FirstOrDefault() ?? "";

  /// Every name in the C# of a Razor file that Roslyn binds to a declaration of the sources.
  void Bound(SyntaxTree tree, string file) {
    var model = project.Code.GetSemanticModel(tree);
    foreach (var node in tree.GetRoot().DescendantNodes().OfType<SimpleNameSyntax>()) {
      if (Mapped(node.Identifier) is not { } at || at.Path != file) continue;
      Bind(model, node, file, at.Line, Holder(file, at.Line), false);
    }
  }

  void Bind(SemanticModel model, SimpleNameSyntax node, string file, int line, string holder, bool markupOnly) {
    var info = model.GetSymbolInfo(node);
    var symbol = info.Symbol ?? (info.CandidateSymbols.Length == 1 ? info.CandidateSymbols[0] : null);
    if (symbol is null) {
      if (!markupOnly && node.Identifier.ValueText != "var") output.Skip(info.CandidateSymbols.Length > 1 ? "several candidates" : "C# names of missing packages");
      return;
    }
    if (node.Identifier.ValueText == "var") return;
    if (symbol is INamespaceSymbol or ILocalSymbol or IParameterSymbol or IRangeVariableSymbol or ITypeParameterSymbol or ILabelSymbol or IAliasSymbol or IDiscardSymbol) return;
    if (symbol.ContainingType is { IsAnonymousType: true }) return;
    // `new Item()` names the type.
    var places = Code.Places(projects, symbol);
    if (markupOnly && !places.Any(place => Code.IsMarkup(place.Split(':')[0]))) return;
    var form = markupOnly ? "code" : symbol switch {
      IMethodSymbol { MethodKind: MethodKind.Constructor } => "type",
      IMethodSymbol when node.Parent is InvocationExpressionSyntax || node.Parent is MemberAccessExpressionSyntax { Parent: InvocationExpressionSyntax call } access && call.Expression == access && access.Name == node
          || node.Parent is MemberBindingExpressionSyntax { Parent: InvocationExpressionSyntax } => "call",
      IMethodSymbol => "handler",
      ITypeSymbol => "type",
      _ when node.Ancestors().OfType<InvocationExpressionSyntax>().FirstOrDefault() is { Expression: IdentifierNameSyntax { Identifier.ValueText: "nameof" } } named && Mapped(named.Expression) is null => "parameter",
      _ => "member",
    };
    output.Use(form, info.Symbol is not null, file, line, holder, places, node.Identifier.ValueText);
  }

  /// C# files that name a component, a member of its `@code` or a named XAML element.
  void CodeBehind(SyntaxTree tree) {
    var model = project.Code.GetSemanticModel(tree);
    foreach (var node in tree.GetRoot().DescendantNodes()) {
      var line = tree.GetLineSpan(node.Span).StartLinePosition.Line + 1;
      if (node is SimpleNameSyntax name) {
        if (!declared.Contains(name.Identifier.ValueText)) continue;
        line = tree.GetLineSpan(name.Identifier.Span).StartLinePosition.Line + 1;
        Bind(model, name, tree.FilePath, line, Around(node), true);
      } else if (node is InvocationExpressionSyntax call) Results(call, tree.FilePath, line);
    }
  }

  static string Around(SyntaxNode node) {
    foreach (var one in node.Ancestors()) {
      switch (one) {
        case MethodDeclarationSyntax method: return method.Identifier.ValueText;
        case ConstructorDeclarationSyntax made: return made.Identifier.ValueText;
        case PropertyDeclarationSyntax property: return property.Identifier.ValueText;
        case BaseTypeDeclarationSyntax type: return type.Identifier.ValueText;
      }
    }
    return "";
  }

  /// `return View("Name")`, `RedirectToPage("/Index")`: the view a C# action answers with.
  void Results(InvocationExpressionSyntax call, string file, int line) {
    if (call.Expression is not IdentifierNameSyntax { Identifier.ValueText: var method } || method is not ("View" or "PartialView" or "RedirectToPage" or "Page")) return;
    var type = call.Ancestors().OfType<ClassDeclarationSyntax>().FirstOrDefault();
    var action = call.Ancestors().OfType<MethodDeclarationSyntax>().FirstOrDefault();
    if (type is null || action is null) return;
    var first = call.ArgumentList.Arguments.FirstOrDefault()?.Expression;
    var literal = first is LiteralExpressionSyntax { Token.Value: string text } ? text
        : first is InvocationExpressionSyntax { Expression: IdentifierNameSyntax { Identifier.ValueText: "nameof" } } named ? named.ArgumentList.Arguments[0].Expression.ToString().Split('.')[^1] : null;
    var name = type.Identifier.ValueText;
    if (method == "Page") {
      if (file.EndsWith(".cshtml.cs") && File.Exists(file[..^3])) output.Use("view", true, file, line, action.Identifier.ValueText, [Code.Whole(projects, file[..^3])], Path.GetFileNameWithoutExtension(file[..^3]));
      return;
    }
    if (method == "RedirectToPage") {
      if (literal is not null && PageFile(literal, file, null) is { } page) output.Use("page", true, file, line, action.Identifier.ValueText, [Code.Whole(projects, page)], literal);
      return;
    }
    // A model as the only argument leaves the name of the action.
    if (first is not null && literal is null && call.ArgumentList.Arguments.Count > 1) return;
    var area = Regex.Match(type.AttributeLists.ToString(), "Area\\(\"(\\w+)\"").Groups[1].Value;
    if (ComponentName(type) is { } component) {
      if (Views($"Components/{component}/{literal ?? "Default"}", null, area) is { Count: > 0 } found) output.Use("view", found.Count == 1, file, line, action.Identifier.ValueText, found.Select(one => Code.Whole(projects, one)), literal ?? "Default");
    } else if (name.EndsWith("Controller")) {
      var renamed = Regex.Match(action.AttributeLists.ToString(), "ActionName\\(\"(\\w+)\"").Groups[1].Value;
      var wanted = literal ?? (renamed.Length > 0 ? renamed : Regex.Replace(action.Identifier.ValueText, "Async$", ""));
      if (Views(wanted, name[..^10], area) is [var view, ..]) output.Use("view", true, file, line, action.Identifier.ValueText, [Code.Whole(projects, view)], wanted);
    }
  }

  static string? ComponentName(ClassDeclarationSyntax type) {
    var name = type.Identifier.ValueText;
    var set = Regex.Match(type.AttributeLists.ToString(), "ViewComponent\\([^)]*\"(\\w+)\"").Groups[1].Value;
    if (set.Length > 0) return set;
    if (name.EndsWith("ViewComponent")) return name[..^13];
    return type.BaseList?.ToString().Contains("ViewComponent") == true ? name : null;
  }

  /// The view of a name for a controller, in the order the view engine asks for it.
  List<string> Views(string name, string? controller, string area) {
    if (name.StartsWith('/') || name.StartsWith("~/")) return Existing([name.TrimStart('~', '/')]);
    var folders = new List<string>();
    if (area.Length > 0) { if (controller is not null) folders.Add($"Areas/{area}/Views/{controller}/"); folders.Add($"Areas/{area}/Views/Shared/"); }
    if (controller is not null) folders.Add($"Views/{controller}/");
    folders.Add("Views/Shared/"); folders.Add("Pages/Shared/");
    return Existing(folders.Select(folder => $"{folder}{name}.cshtml")).Take(1).ToList();
  }

  List<string> Existing(IEnumerable<string> paths) => paths.Select(path => Path.GetFullPath(project.Folder + path))
      .Select(path => project.Razor.FirstOrDefault(one => one.Equals(path, StringComparison.OrdinalIgnoreCase))).OfType<string>().Distinct().ToList();

  /// The view or partial that a Razor file names, searched from its own page or controller.
  (List<string> Found, bool Exact) ViewFrom(string file, string name) {
    var own = file[project.Folder.Length..];
    if (name.StartsWith('/') || name.StartsWith("~/")) return (Existing([name.TrimStart('~', '/')]), true);
    if (name.EndsWith(".cshtml")) return (Existing([Path.Combine(Path.GetDirectoryName(own)!, name)]), true);
    var parts = own.Split('/').SkipLast(1).ToList();
    var area = parts.Count > 1 && parts[0] == "Areas" ? parts[1] : "";
    var shared = parts.Contains("Shared");
    var folders = new List<string>();
    var root = parts.LastIndexOf("Pages");
    if (root >= 0 && !shared) {
      for (var depth = parts.Count; depth > root; depth--) folders.Add(string.Join('/', parts.Take(depth)) + "/");
      if (area.Length > 0) { folders.Add($"Areas/{area}/Pages/Shared/"); folders.Add($"Areas/{area}/Views/Shared/"); }
      folders.Add("Pages/Shared/"); folders.Add("Views/Shared/");
    } else {
      if (!shared) folders.Add(string.Join('/', parts) + "/");
      if (area.Length > 0) { folders.Add($"Areas/{area}/Views/Shared/"); folders.Add($"Areas/{area}/Pages/Shared/"); }
      folders.Add("Views/Shared/"); folders.Add("Pages/Shared/");
    }
    var found = Existing(folders.Select(folder => $"{folder}{name}.cshtml")).Take(1).ToList();
    if (!shared || found.Count > 0) return (found, !shared);
    // A shared view asks from the page that shows it, so any folder may answer.
    return (project.Razor.Where(one => one.EndsWith($"/{name}.cshtml")).ToList(), false);
  }

  /// The nearest `_ViewStart` that sets a layout.
  string? ViewStart(string file) {
    for (var folder = Path.GetDirectoryName(file)!; folder.Length + 1 >= project.Folder.Length; folder = Path.GetDirectoryName(folder)!) {
      var start = Path.Combine(folder, "_ViewStart.cshtml");
      if (project.Razor.Contains(start) && Layout.IsMatch(Hidden.Replace(File.ReadAllText(start), Blank))) return start;
    }
    return null;
  }

  string? PageFile(string name, string file, string? area) {
    var own = file[project.Folder.Length..].Split('/').ToList();
    var root = own.LastIndexOf("Pages");
    var home = area is { Length: > 0 } ? $"Areas/{area}/Pages" : area is null && own[0] == "Areas" && root == 2 ? $"Areas/{own[1]}/Pages" : "Pages";
    if (name.StartsWith('/')) return Existing([$"{home}{name}.cshtml"]).FirstOrDefault();
    return root < 0 ? null : Existing([string.Join('/', own.SkipLast(1)) + $"/{name}.cshtml"]).FirstOrDefault();
  }

  /// Component tags, directives and sections, from the compiler's own tree.
  void Nodes(string file, IntermediateNode node, IntermediateNode parent) {
    var line = (node.Source ?? parent.Source)?.LineIndex + 1 ?? 1;
    switch (node) {
      case ComponentIntermediateNode component when component.Component is { } tag: {
        var type = Type(tag.TypeName ?? tag.Name);
        if (type is not null) output.Use("component", true, file, line, Holder(file, line), Code.Places(projects, type), component.TagName);
        break;
      }
      case TagHelperIntermediateNode helper:
        foreach (var tag in helper.TagHelpers)
          if (Type(tag.TypeName ?? "") is { } type) {
            var places = Code.Places(projects, type);
            output.Use("taghelper", true, file, line, "", places, helper.TagName);
          }
        break;
      case Microsoft.AspNetCore.Razor.Language.Extensions.SectionIntermediateNode section:
        output.Declare("section", file, line, section.SectionName);
        break;
    }
    foreach (var child in node.Children) Nodes(file, child, node.Source is null ? parent : node);
  }

  INamedTypeSymbol? Type(string name) {
    name = name.Replace("global::", "");
    var generic = name.IndexOf('<');
    if (generic >= 0) name = $"{name[..generic]}`{name[generic..].Count(one => one == ',') + 1}";
    return name.Length == 0 ? null : project.Code.GetTypeByMetadataName(name);
  }

  static readonly Regex Hidden = new(@"@\*.*?\*@|<!--.*?-->", RegexOptions.Singleline);
  // A quoted value may hold quotes inside `@Name["key"]` and `@(...)`.
  const string Quoted = @"""(?>(?:@[\w.]+\[[^\]]*\]|@\((?>(?:[^()]|\((?>(?:[^()]|\([^()]*\))*)\))*)\)|[^""])*)""";
  static readonly Regex Tag = new($@"<([A-Za-z][\w:.\-]*)((?:\s+[^\s=>""'/]+(?:\s*=\s*(?:{Quoted}|'[^']*'|[^\s""'>]+))?|\s*/(?!>)|\s+@\([^)]*\))*)\s*/?>");
  static readonly Regex Attribute = new($@"([^\s=>""'/]+)\s*=\s*(?:({Quoted})|'([^']*)')");
  static readonly Regex Layout = new(@"\bLayout\s*=\s*""([^""]+)""");
  static readonly Regex Rendered = new(@"\bRenderSection(?:Async)?\(\s*""(\w+)""");
  static string Blank(Match found) => Regex.Replace(found.Value, @"[^\n]", " ");

  /// Names in attributes and strings that ASP.NET Core looks up: partials, layouts, pages, handlers, actions.
  void Names(string file) {
    var text = Hidden.Replace(File.ReadAllText(file), Blank);
    int Line(int at) => text.AsSpan(0, at).Count('\n') + 1;
    void Found(string form, bool exact, int at, IEnumerable<string> files, string name) =>
        output.Use(form, exact, file, Line(at), Holder(file, Line(at)), files.Select(one => Code.Whole(projects, one)), name);
    foreach (Match page in Regex.Matches(text, @"^\uFEFF?[ \t]*@page\b(?:[ \t]+""([^""]*)"")?", RegexOptions.Multiline)) output.Declare("route", file, Line(page.Index), page.Groups[1].Value);
    if (file.EndsWith(".cshtml")) {
      foreach (Match call in Regex.Matches(text, @"\b(?:Render)?Partial(?:Async)?\(\s*""([^""]+)""")) {
        var (views, exact) = ViewFrom(file, call.Groups[1].Value);
        Found("partial", exact, call.Groups[1].Index, views, call.Groups[1].Value);
      }
      var start = Path.GetFileName(file) == "_ViewStart.cshtml";
      if (Layout.Match(text) is { Success: true } set) {
        // `_ViewStart` runs for every page below it, which looks for the name itself.
        var pages = start ? project.Razor.Where(one => one.EndsWith(".cshtml") && !Path.GetFileName(one).StartsWith('_') && ViewStart(one) == file).ToList() : [file];
        var found = pages.SelectMany(one => ViewFrom(one, set.Groups[1].Value).Found).Distinct().ToList();
        foreach (var one in found) Found("layout", found.Count == 1 && (start || ViewFrom(file, set.Groups[1].Value).Exact), set.Groups[1].Index, [one], set.Groups[1].Value);
      } else if (!start && !Path.GetFileName(file).StartsWith('_') && !file.Contains("/Components/") && ViewStart(file) is { } above && !Regex.IsMatch(text, @"\bLayout\s*=")
          && Layout.Match(Hidden.Replace(File.ReadAllText(above), Blank)) is { Success: true } inherited) {
        Found("viewstart", true, 0, ViewFrom(file, inherited.Groups[1].Value).Found, inherited.Groups[1].Value);
      }
      var around = Layout.Match(text) is { Success: true } own ? ViewFrom(file, own.Groups[1].Value).Found
          : ViewStart(file) is { } first ? ViewFrom(file, Layout.Match(Hidden.Replace(File.ReadAllText(first), Blank)).Groups[1].Value).Found : [];
      foreach (Match section in Regex.Matches(text, @"@section\s+(\w+)"))
        foreach (var shown in around) {
          var places = Rendered.Matches(Hidden.Replace(File.ReadAllText(shown), Blank)).Where(one => one.Groups[1].Value.Equals(section.Groups[1].Value, StringComparison.OrdinalIgnoreCase))
              .Select(one => File.ReadAllText(shown).AsSpan(0, one.Index).Count('\n') + 1);
          output.Use("section", true, file, Line(section.Index), "", places.Select(one => $"{projects.Relative(shown)}:{one}:{one}"), section.Groups[1].Value);
        }
      foreach (Match call in Regex.Matches(text, @"\bComponent\.InvokeAsync\(\s*(?:""(\w+)""|nameof\((\w+)\)|typeof\(([\w.]+)\))")) {
        var name = call.Groups[1].Success ? call.Groups[1].Value : call.Groups[2].Success ? call.Groups[2].Value : "";
        if (name.Length > 0) ViewComponent(file, Line(call.Index), name);
      }
      foreach (Match call in Rendered.Matches(text)) output.Declare("rendersection", file, Line(call.Index), call.Groups[1].Value);
    }
    foreach (Match script in Regex.Matches(text, @"\(\s*""import""\s*,\s*""([^""]+)"""))
      if (Asset(script.Groups[1].Value) is { } imported) Found("asset", true, script.Groups[1].Index, [imported], script.Groups[1].Value);
    var form = "";
    foreach (Match tag in Tag.Matches(text)) {
      var name = tag.Groups[1].Value;
      var values = new Dictionary<string, (string Value, int At)>();
      foreach (Match one in Attribute.Matches(tag.Groups[2].Value))
        values[one.Groups[1].Value] = (one.Groups[2].Success ? one.Groups[2].Value[1..^1] : one.Groups[3].Value, tag.Groups[2].Index + one.Groups[2].Index);
      foreach (var asset in new[] { "src", "href", "asp-src-include", "asp-href-include" })
        if (values.TryGetValue(asset, out var written) && Asset(written.Value) is { } served) output.Use("asset", true, file, Line(written.At), Holder(file, Line(written.At)), [Code.Whole(projects, served)], written.Value);
      if (file.EndsWith(".razor")) continue;
      if (name == "form") form = values.GetValueOrDefault("method").Value?.ToLowerInvariant() ?? (values.Keys.Any(one => one.StartsWith("asp-")) ? "post" : "get");
      if (name == "partial" && values.TryGetValue("name", out var partial) && !partial.Value.Contains('@')) {
        var (views, exact) = ViewFrom(file, partial.Value);
        Found("partial", exact, partial.At, views, partial.Value);
      }
      if (name.StartsWith("vc:")) ViewComponent(file, Line(tag.Index), string.Concat(name[3..].Split('-').Select(one => char.ToUpperInvariant(one[0]) + one[1..])));
      var area = values.TryGetValue("asp-area", out var set) ? set.Value : null;
      if (area?.Contains('@') == true) continue;
      string? page = null;
      if (values.TryGetValue("asp-page", out var target) && !target.Value.Contains('@')) {
        page = target.Value.Length == 0 ? file : PageFile(target.Value, file, area);
        if (page is not null) Found("page", true, target.At, [page], target.Value);
        else if (target.Value.Length > 0) output.Skip("pages of a library or without a file");
      }
      if (values.TryGetValue("asp-page-handler", out var handler) && !handler.Value.Contains('@')) {
        var verb = name == "a" ? "get" : form == "get" ? "get" : "post";
        Handler(file, page ?? (target.Value is null ? file : null), Line(handler.At), handler.Value, verb);
      }
      if (values.TryGetValue("asp-action", out var action) && !action.Value.Contains('@')) {
        var controller = values.TryGetValue("asp-controller", out var named) ? named.Value : null;
        if (controller?.Contains('@') == true) continue;
        var own = file[project.Folder.Length..].Split('/');
        var view = Array.LastIndexOf(own, "Views");
        var exact = controller is not null || view >= 0 && own[view + 1] != "Shared";
        controller ??= view >= 0 ? own[view + 1] : null;
        Action(file, Line(action.At), controller, action.Value, name == "a" ? "get" : name == "form" ? form : form.Length > 0 ? form : "post", exact);
      }
    }
  }

  /// A static file: below `wwwroot` of the project or of a project it references, `_content/Name/` of that one.
  string? Asset(string value) {
    var named = Regex.Match(value, @"^@Assets\[""?([^""\]]+)");
    if (named.Success) value = named.Groups[1].Value;
    value = value.Split('?', '#')[0].TrimStart('~', '.').TrimStart('/');
    if (value.Length == 0 || value.Contains('@') || value.Contains(':') || !Path.HasExtension(value)) return null;
    var library = Regex.Match(value, @"^_content/([^/]+)/(.*)$");
    if (library.Success) return project.References.Where(one => one.Name == library.Groups[1].Value).Select(one => one.Folder + "wwwroot/" + library.Groups[2].Value).FirstOrDefault(File.Exists);
    // A script next to its component is served under the path of the component.
    return project.References.Prepend(project).Select(one => one.Folder + "wwwroot/" + value).Append(value.EndsWith(".razor.js") || value.EndsWith(".cshtml.js") ? project.Folder + value : "").FirstOrDefault(File.Exists);
  }

  IEnumerable<INamedTypeSymbol> Classes() => project.Code.SyntaxTrees.Where(tree => !project.Generated.ContainsKey(tree) && tree.FilePath.EndsWith(".cs"))
      .SelectMany(tree => tree.GetRoot().DescendantNodes().OfType<ClassDeclarationSyntax>().Select(one => (INamedTypeSymbol)project.Code.GetSemanticModel(tree).GetDeclaredSymbol(one)!));

  void ViewComponent(string file, int line, string name) {
    var all = projects.All.Values.Where(one => one == project || project.References.Contains(one)).SelectMany(one => one.Code.SyntaxTrees.Where(tree => tree.FilePath.StartsWith(projects.Root) && tree.FilePath.EndsWith(".cs")))
        .SelectMany(tree => tree.GetRoot().DescendantNodes().OfType<ClassDeclarationSyntax>()).Where(type => ComponentName(type) == name);
    foreach (var type in all) {
      var tree = type.SyntaxTree;
      output.Use("viewcomponent", true, file, line, "", [$"{projects.Relative(tree.FilePath)}:{tree.GetLineSpan(type.Span).StartLinePosition.Line + 1}:{tree.GetLineSpan(type.Identifier.Span).StartLinePosition.Line + 1}"], name);
    }
  }

  void Handler(string file, string? page, int line, string name, string verb) {
    if (page is null || !trees.TryGetValue(page, out var tree)) return;
    // The page model is the type of `Model`.
    var type = tree.GetRoot().DescendantNodes().OfType<ClassDeclarationSyntax>().First();
    var self = (INamedTypeSymbol)project.Code.GetSemanticModel(tree).GetDeclaredSymbol(type)!;
    var model = self.GetMembers("Model").OfType<IPropertySymbol>().FirstOrDefault()?.Type as INamedTypeSymbol;
    foreach (var owner in new[] { model, self })
      for (var above = owner; above is not null; above = above.BaseType) {
        var found = above.GetMembers().OfType<IMethodSymbol>().Where(one => Regex.IsMatch(one.Name, $"^On{verb}{Regex.Escape(name)}(Async)?$", RegexOptions.IgnoreCase)).ToList();
        if (found.Count == 0) continue;
        output.Use("pagehandler", found.Count == 1, file, line, "", found.SelectMany(one => Code.Places(projects, one)), name);
        return;
      }
    output.Skip("page handlers without a method");
  }

  void Action(string file, int line, string? controller, string name, string verb, bool exact) {
    var type = Classes().FirstOrDefault(one => one.Name.Equals(controller + "Controller", StringComparison.OrdinalIgnoreCase));
    if (type is null) { output.Skip("actions without a controller"); return; }
    var found = new List<IMethodSymbol>();
    for (var above = type; above is not null && found.Count == 0; above = above.BaseType)
      found = above.GetMembers().OfType<IMethodSymbol>().Where(one => one.DeclaredAccessibility == Accessibility.Public
          && (one.Name.Equals(name, StringComparison.OrdinalIgnoreCase) || one.Name.Equals(name + "Async", StringComparison.OrdinalIgnoreCase))).ToList();
    bool Answers(IMethodSymbol one, string kind) => one.DeclaringSyntaxReferences.Any(at => at.GetSyntax() is MethodDeclarationSyntax method && method.AttributeLists.ToString().Contains("Http" + kind, StringComparison.OrdinalIgnoreCase));
    if (found.Count > 1) {
      var fit = verb == "post" ? found.Where(one => Answers(one, "Post")).ToList() : found.Where(one => !Answers(one, "Post")).ToList();
      if (fit.Count > 0) found = fit;
    }
    if (found.Count == 0) output.Skip("actions without a method");
    output.Use("action", exact && found.Count == 1, file, line, "", found.SelectMany(one => Code.Places(projects, one)), name);
  }
}
