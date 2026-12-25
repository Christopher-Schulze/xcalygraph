// The C# projects of a tree: sources, project references, Razor output and the fields that XAML declares.
using System.Collections.Immutable;
using System.Text;
using System.Text.RegularExpressions;
using System.Xml.Linq;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Diagnostics;
using Microsoft.CodeAnalysis.Text;
using Microsoft.NET.Sdk.Razor.SourceGenerators;

sealed class Project {
  public required string File, Folder, Name, Space, Xml;
  public required CSharpCompilation Code;
  public required List<string> Razor, Xaml;
  public required List<Project> References;
  /// Generated tree -> Razor file, and the compiler's document of a Razor file.
  public Dictionary<SyntaxTree, string> Generated = [];
  public Dictionary<string, object> Documents = [];
}

sealed class Projects {
  public readonly string Root;
  public readonly Dictionary<string, Project> All = [];
  readonly List<MetadataReference> platform;
  readonly List<string> files, folders;

  public Projects(string root, string packs) {
    Root = Path.GetFullPath(root).TrimEnd('/') + "/";
    platform = packs.Split(':').SelectMany(pack => Directory.GetFiles(pack, "*.dll"))
        .Select(path => (MetadataReference)MetadataReference.CreateFromFile(path)).ToList();
    files = Directory.GetFiles(Root, "*", SearchOption.AllDirectories)
        .Where(path => !path[Root.Length..].Split('/').Any(part => part is "bin" or "obj" or "node_modules" or ".git")).Order(StringComparer.Ordinal).ToList();
    var projects = files.Where(path => path.EndsWith(".csproj")).ToList();
    folders = projects.Select(path => Path.GetDirectoryName(path) + "/").ToList();
    foreach (var project in projects) Build(project, []);
  }

  public string Relative(string path) => path.StartsWith(Root) ? path[Root.Length..] : path;

  Project? Build(string path, HashSet<string> open) {
    if (All.TryGetValue(path, out var done)) return done;
    if (!File.Exists(path) || !open.Add(path)) return null;
    var folder = Path.GetDirectoryName(path) + "/";
    var text = File.ReadAllText(path);
    var xml = XDocument.Parse(text);
    IEnumerable<string> Items(string kind) => xml.Descendants().Where(item => item.Name.LocalName == kind)
        .Select(item => item.Attribute("Include")?.Value.Replace('\\', '/')).OfType<string>();
    string? Value(string kind) => xml.Descendants().FirstOrDefault(item => item.Name.LocalName == kind)?.Value;
    var direct = Items("ProjectReference").Select(item => Build(Path.GetFullPath(folder + item), open)).OfType<Project>().ToList();
    var closure = direct.Concat(direct.SelectMany(one => one.References)).Distinct().ToList();
    var name = Path.GetFileNameWithoutExtension(path);
    var space = Value("RootNamespace") ?? name.Replace('-', '_').Replace(' ', '_');
    if (space.Contains('$')) space = name;
    var own = files.Where(file => file.StartsWith(folder) && !folders.Any(other => other.Length > folder.Length && other.StartsWith(folder) && file.StartsWith(other))).ToList();
    var removed = xml.Descendants().Where(item => item.Name.LocalName == "Compile").Select(item => item.Attribute("Remove")?.Value.Replace('\\', '/'))
        .OfType<string>().Select(item => new Regex("^" + Regex.Escape(folder + item).Replace(@"\*\*/", "(.*/)?").Replace(@"\*\*", ".*").Replace(@"\*", "[^/]*") + "$")).ToList();
    var sources = own.Where(file => file.EndsWith(".cs") && !removed.Any(one => one.IsMatch(file))).ToList();
    sources.AddRange(Items("Compile").Where(item => item.StartsWith("..") && !item.Contains('*')).Select(item => Path.GetFullPath(folder + item)).Where(File.Exists));
    var razor = own.Where(file => file.EndsWith(".razor") || file.EndsWith(".cshtml")).ToList();
    var xaml = own.Where(file => file.EndsWith(".xaml") || file.EndsWith(".axaml")).ToList();

    string[] common = ["System", "System.Collections.Generic", "System.IO", "System.Linq", "System.Net.Http", "System.Net.Http.Json", "System.Threading", "System.Threading.Tasks",
        "Microsoft.AspNetCore.Builder", "Microsoft.AspNetCore.Hosting", "Microsoft.AspNetCore.Http", "Microsoft.AspNetCore.Routing",
        "Microsoft.Extensions.Configuration", "Microsoft.Extensions.DependencyInjection", "Microsoft.Extensions.Hosting", "Microsoft.Extensions.Logging"];
    var global = string.Concat(common.Concat(Items("Using")).Distinct().Select(one => $"global using {one};\n"));
    var symbols = sources.SelectMany(File.ReadLines).Select(line => line.Trim()).Where(line => line.StartsWith("#if"))
        .SelectMany(line => Regex.Matches(line, @"(?<!!)\b[A-Za-z_]\w*").Skip(1).Select(one => one.Value)).Distinct();
    var options = CSharpParseOptions.Default.WithLanguageVersion(LanguageVersion.Preview).WithPreprocessorSymbols(symbols);
    var trees = sources.Distinct().Select(file => CSharpSyntaxTree.ParseText(File.ReadAllText(file), options, file)).ToList();
    trees.Add(CSharpSyntaxTree.ParseText(global, options, "global"));
    trees.AddRange(xaml.Select(file => Fields(file, options)).OfType<SyntaxTree>());
    var code = CSharpCompilation.Create(Value("AssemblyName") is { } set && !set.Contains('$') ? set : name, trees,
        platform.Concat(closure.Select(one => one.Code.ToMetadataReference())), new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary, allowUnsafe: true, nullableContextOptions: NullableContextOptions.Enable));
    var project = new Project { File = path, Folder = folder, Name = name, Space = space, Xml = text, Code = code, Razor = razor, Xaml = xaml, References = closure };
    if (razor.Count > 0) Generate(project, options);
    return All[path] = project;
  }

  /// Runs the Razor source generator of the SDK, as a build does.
  static void Generate(Project project, CSharpParseOptions options) {
    var texts = project.Razor.Select(path => (AdditionalText)new Text(path)).ToImmutableArray();
    var driver = CSharpGeneratorDriver.Create([new RazorSourceGenerator().AsSourceGenerator()], texts, options, new Settings(project));
    var ran = driver.RunGeneratorsAndUpdateCompilation(project.Code, out var code, out _);
    project.Code = (CSharpCompilation)code;
    var result = ran.GetRunResult().Results[0];
    if (result.Exception is not null) throw result.Exception;
    // A generated file names its source in its checksum pragma; the members of a component stand in a
    // second file next to it.
    var sources = result.GeneratedSources.ToDictionary(made => made.HintName, made => Regex.Match(made.SourceText.ToString(), "#pragma checksum \"([^\"]+)\"").Groups[1].Value);
    foreach (var made in result.GeneratedSources) {
      var source = sources.GetValueOrDefault(made.HintName.Replace(".decl.g.cs", ".g.cs"), "");
      if (source.Length > 0) project.Generated[made.SyntaxTree] = source;
    }
    foreach (var held in result.HostOutputs.Values) {
      var get = held.GetType().GetMethod("GetCodeDocument");
      foreach (var path in project.Razor)
        if (get?.Invoke(held, [path]) is { } document) project.Documents[path] = document;
    }
  }

  /// The part of a page class that the XAML compiler writes: one field per named element.
  static SyntaxTree? Fields(string path, CSharpParseOptions options) {
    XDocument xml;
    try { xml = Markup.Load(path); } catch (System.Xml.XmlException) { return null; }
    var full = (string?)xml.Root!.Attributes().FirstOrDefault(one => Markup.IsX(one, "Class"));
    if (full is null) return null;
    var cut = full.LastIndexOf('.');
    var text = new StringBuilder(cut > 0 ? $"namespace {full[..cut]} {{ " : "").Append($"partial class {full[(cut + 1)..]} {{ void InitializeComponent() {{}}\n");
    foreach (var (name, attribute) in Markup.Named(xml.Root)) {
      if (Markup.TemplateOf(attribute.Parent!) is not null) continue;
      var space = Markup.ClrNamespace(attribute.Parent!.Name.NamespaceName);
      var type = space is null ? "dynamic" : $"global::{space}.{attribute.Parent.Name.LocalName}";
      text.Append($"#line {Markup.Line(attribute)} \"{path}\"\ninternal {type} {name};\n#line default\n");
    }
    text.Append(cut > 0 ? "} }" : "}");
    return CSharpSyntaxTree.ParseText(text.ToString(), options, path + ".g");
  }

  sealed class Text(string path) : AdditionalText {
    public override string Path => path;
    public override SourceText GetText(CancellationToken cancel = default) => SourceText.From(File.ReadAllText(path), Encoding.UTF8);
  }

  sealed class Settings(Project project) : AnalyzerConfigOptionsProvider {
    public override AnalyzerConfigOptions GlobalOptions { get; } = new Values(new() {
        ["build_property.RazorLangVersion"] = "Latest", ["build_property.RazorConfiguration"] = "Default", ["build_property.RootNamespace"] = project.Space,
        ["build_property.MSBuildProjectDirectory"] = project.Folder.TrimEnd('/'), ["build_property.GenerateRazorMetadataSourceChecksumAttributes"] = "true" });
    public override AnalyzerConfigOptions GetOptions(SyntaxTree tree) => new Values([]);
    public override AnalyzerConfigOptions GetOptions(AdditionalText text) => new Values(new() {
        ["build_metadata.AdditionalFiles.TargetPath"] = Convert.ToBase64String(Encoding.UTF8.GetBytes(text.Path[project.Folder.Length..])) });
  }

  sealed class Values(Dictionary<string, string> values) : AnalyzerConfigOptions {
    public override bool TryGetValue(string key, [System.Diagnostics.CodeAnalysis.NotNullWhen(true)] out string? value) => values.TryGetValue(key, out value);
  }
}
