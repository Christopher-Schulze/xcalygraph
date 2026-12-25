// Lists the declarations and references of Razor (.razor, .cshtml) and XAML (.xaml, .axaml) files.
// Usage: markup-uses ROOT USES.tsv DECLARATIONS.tsv REFERENCE_PACKS
//   REFERENCE_PACKS: folders with the framework's reference assemblies, separated by ':'.
//   Razor files go through the Razor compiler of the SDK and Roslyn binds the C# it writes; view, page
//   and action names follow the lookup rules of ASP.NET Core. XAML is read as XML; its paths are walked
//   over the types that Roslyn reads from the project. No package is needed: names of missing
//   packages are left out. Sources are compiled in memory and never run.
//   USES: form, certainty (exact, inferred), source file, line, member around it ("" for the markup),
//   declarations that it means (file:first:last joined by ';'), name.
//   DECLARATIONS: kind, file, line, name.
using Microsoft.CodeAnalysis;

if (args.Length < 4) { Console.Error.WriteLine("usage: markup-uses ROOT USES.tsv DECLARATIONS.tsv REFERENCE_PACKS"); return 2; }
var projects = new Projects(args[0], args[3]);
var output = new Output(projects);
foreach (var project in projects.All.Values) {
  new RazorReader(projects, project, output).Read();
  new XamlReader(projects, project, output).Read();
}
output.Save(args[1], args[2]);
foreach (var (what, count) in output.Skipped.OrderBy(one => one.Key, StringComparer.Ordinal)) Console.WriteLine($"  left out, {what}: {count}");
return 0;

sealed class Output(Projects projects) {
  readonly HashSet<string> uses = [], declarations = [];
  public readonly Dictionary<string, int> Skipped = [];
  public void Skip(string what) => Skipped[what] = Skipped.GetValueOrDefault(what) + 1;

  public void Use(string form, bool exact, string file, int line, string holder, IEnumerable<string> places, string name) {
    var all = places.Distinct().Order(StringComparer.Ordinal).ToList();
    if (all.Count > 0) uses.Add($"{form}\t{(exact ? "exact" : "inferred")}\t{projects.Relative(file)}\t{line}\t{holder}\t{string.Join(';', all)}\t{name}");
  }
  public void Declare(string kind, string file, int line, string name) => declarations.Add($"{kind}\t{projects.Relative(file)}\t{line}\t{name}");
  public void Save(string to, string declared) {
    File.WriteAllLines(to, uses.Order(StringComparer.Ordinal));
    File.WriteAllLines(declared, declarations.Order(StringComparer.Ordinal));
  }
}

static class Code {
  public static bool IsMarkup(string path) => path.EndsWith(".razor") || path.EndsWith(".cshtml") || path.EndsWith(".xaml") || path.EndsWith(".axaml");
  public static string Whole(Projects projects, string path) => $"{projects.Relative(path)}:0:1";

  /// Where a symbol is declared in the sources: file, first line, line where its body starts.
  public static List<string> Places(Projects projects, ISymbol symbol) {
    var places = new List<string>();
    symbol = symbol.OriginalDefinition;
    if (symbol is IMethodSymbol { ReducedFrom: { } reduced }) symbol = reduced;
    if (symbol is IMethodSymbol { MethodKind: MethodKind.Constructor } made && made.IsImplicitlyDeclared) symbol = made.ContainingType;
    if (symbol is IMethodSymbol { AssociatedSymbol: { } property }) symbol = property;
    foreach (var reference in symbol.DeclaringSyntaxReferences) {
      var tree = reference.SyntaxTree;
      var node = reference.GetSyntax();
      var owner = projects.All.Values.FirstOrDefault(one => one.Generated.ContainsKey(tree));
      if (owner is not null && symbol is INamedTypeSymbol && node.Parent is Microsoft.CodeAnalysis.CSharp.Syntax.BaseNamespaceDeclarationSyntax) {
        places.Add(Whole(projects, owner.Generated[tree]));
        continue;
      }
      var name = node switch {
        Microsoft.CodeAnalysis.CSharp.Syntax.MethodDeclarationSyntax one => one.Identifier,
        Microsoft.CodeAnalysis.CSharp.Syntax.BaseTypeDeclarationSyntax one => one.Identifier,
        Microsoft.CodeAnalysis.CSharp.Syntax.PropertyDeclarationSyntax one => one.Identifier,
        Microsoft.CodeAnalysis.CSharp.Syntax.VariableDeclaratorSyntax one => one.Identifier,
        Microsoft.CodeAnalysis.CSharp.Syntax.EnumMemberDeclarationSyntax one => one.Identifier,
        _ => node.GetFirstToken(),
      };
      var at = tree.GetMappedLineSpan(name.Span);
      var path = at.HasMappedPath ? at.Path : tree.FilePath;
      if (!path.StartsWith(projects.Root) || path.EndsWith(".g") || path.EndsWith(".g.cs") || (IsMarkup(path) && !at.HasMappedPath)) continue;
      var last = at.StartLinePosition.Line + 1;
      var first = at.HasMappedPath ? last : tree.GetLineSpan(node.Span).StartLinePosition.Line + 1;
      places.Add($"{projects.Relative(path)}:{first}:{last}");
    }
    return places;
  }
}
