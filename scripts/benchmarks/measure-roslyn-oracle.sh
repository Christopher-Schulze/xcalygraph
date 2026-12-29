#!/usr/bin/env bash
# Measure call precision and recall for C# and VB.NET corpora against the methods Roslyn binds.
# Usage: scripts/benchmarks/measure-roslyn-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (mediatr), or a directory with projects.
#   Every project is compiled with its own sources, project references, root namespace and
#   implicit usings, without packages: a call Roslyn cannot bind, or whose argument has an
#   unknown type, is left out; a call it binds into the sources names its target for certain.
#   Output: .cache/roslyn-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: a .NET SDK (DOTNET_ROOT, or Homebrew dotnet), python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${DOTNET_PROCESSOR_COUNT:-}" != 1 ]]; then export DOTNET_PROCESSOR_COUNT=2; fi
(( $# > 0 )) || { echo "usage: measure-roslyn-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
sdk="${DOTNET_ROOT:-/opt/homebrew/opt/dotnet/libexec}"
roslyn="$(find -L "${sdk}/sdk" -type d -path '*/Roslyn/bincore' 2>/dev/null | sort | tail -n 1)"
[[ -x "${sdk}/dotnet" && -n "${roslyn}" ]] || { echo "measure-roslyn-oracle.sh: no .NET SDK (set DOTNET_ROOT)" >&2; exit 1; }
framework="$("${sdk}/dotnet" --version | cut -d. -f1).0"
packs="$(find -L "${sdk}/packs" -type d -path "*.Ref/*/ref/net${framework}" | paste -sd: -)"
export DOTNET_ROOT="${sdk}" DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_CLI_HOME="${REPO_ROOT}/.cache/roslyn-oracle/home"
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-roslyn-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/roslyn-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/roslyn-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

mkdir "${WORK}/oracle"
cat > "${WORK}/oracle/Oracle.csproj" <<XML
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net${framework}</TargetFramework>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
    <SatelliteResourceLanguages>en</SatelliteResourceLanguages>
  </PropertyGroup>
  <ItemGroup>
    <Reference Include="${roslyn}/Microsoft.CodeAnalysis.dll" />
    <Reference Include="${roslyn}/Microsoft.CodeAnalysis.CSharp.dll" />
    <Reference Include="${roslyn}/Microsoft.CodeAnalysis.VisualBasic.dll" />
  </ItemGroup>
</Project>
XML
cat > "${WORK}/oracle/Oracle.cs" <<'CSHARP'
using System.Xml.Linq;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.Text;
using CS = Microsoft.CodeAnalysis.CSharp;
using CSS = Microsoft.CodeAnalysis.CSharp.Syntax;
using VB = Microsoft.CodeAnalysis.VisualBasic;
using VBS = Microsoft.CodeAnalysis.VisualBasic.Syntax;

var root = Path.GetFullPath(args[0]).TrimEnd('/') + "/";
var packs = args[3].Split(':');
var platform = packs.SelectMany(pack => Directory.GetFiles(pack, "*.dll"))
    .Select(path => (MetadataReference)MetadataReference.CreateFromFile(path)).ToList();
bool Built(string path) => path[root.Length..].Split('/').Any(part => part is "bin" or "obj" or "node_modules");
List<string> Find(string folder, string pattern) =>
    Directory.GetFiles(folder, pattern, SearchOption.AllDirectories).Where(path => !Built(path)).Order(StringComparer.Ordinal).ToList();

var projects = Find(root, "*.csproj").Concat(Find(root, "*.vbproj")).ToList();
var folders = projects.Select(path => Path.GetDirectoryName(path) + "/").ToList();
var shared = string.Concat(Find(root, "Directory.Build.props").Select(File.ReadAllText));
var built = new Dictionary<string, Compilation>();
var closures = new Dictionary<string, HashSet<string>>();
foreach (var project in projects) Build(project);
// Sources without a project are read together.
var covered = built.Values.SelectMany(one => one.SyntaxTrees).Select(tree => tree.FilePath).ToHashSet();
foreach (var language in new[] { ".cs", ".vb" }) {
  var rest = Find(root, "*" + language).Where(path => !covered.Contains(path)).ToList();
  if (rest.Count > 0) built[language] = Compile(language, rest, "", [], [], language);
}

using var calls = new StreamWriter(args[1]);
using var methods = new StreamWriter(args[2]);
var written = new HashSet<string>();
foreach (var compilation in built.Values) {
  foreach (var tree in compilation.SyntaxTrees.Where(tree => tree.FilePath.StartsWith(root))) {
    var model = compilation.GetSemanticModel(tree);
    foreach (var node in tree.GetRoot().DescendantNodes()) Visit(model, node);
  }
}

void Build(string project) {
  if (built.ContainsKey(project)) return;
  var folder = Path.GetDirectoryName(project) + "/";
  var xml = XDocument.Load(project);
  IEnumerable<string> Items(string kind) => xml.Descendants().Where(item => item.Name.LocalName == kind)
      .Select(item => item.Attribute("Include")?.Value.Replace('\\', '/')).OfType<string>();
  var closure = new HashSet<string>();
  closures[project] = closure;
  foreach (var item in Items("ProjectReference")) {
    var other = Path.GetFullPath(folder + item);
    if (!File.Exists(other) || closures.ContainsKey(other) && !built.ContainsKey(other)) continue;
    Build(other);
    closure.Add(other);
    closure.UnionWith(closures[other]);
  }
  var language = project.EndsWith(".vbproj") ? ".vb" : ".cs";
  var sources = Find(folder, "*" + language)
      .Where(path => !folders.Any(other => other != folder && other.StartsWith(folder) && path.StartsWith(other))).ToList();
  sources.AddRange(Items("Compile").Where(item => item.StartsWith("..") && !item.Contains('*'))
      .Select(item => Path.GetFullPath(folder + item)).Where(File.Exists));
  var space = xml.Descendants().FirstOrDefault(item => item.Name.LocalName == "RootNamespace")?.Value
      ?? Path.GetFileNameWithoutExtension(project);
  built[project] = Compile(language, sources.Distinct().ToList(), space, Items("Using").Concat(Items("Import")).ToList(),
      closure.Select(other => Reference(built[other], language)).ToList(), project);
}

// Another language is read through its metadata.
MetadataReference Reference(Compilation other, string language) {
  if (other is CS.CSharpCompilation == (language == ".cs")) return other.ToMetadataReference();
  using var image = new MemoryStream();
  other.Emit(image, options: new Microsoft.CodeAnalysis.Emit.EmitOptions(metadataOnly: true, tolerateErrors: true));
  return image.Length == 0 ? other.References.First() : MetadataReference.CreateFromImage(image.ToArray());
}

Compilation Compile(string language, List<string> sources, string space, List<string> usings, List<MetadataReference> references, string name) {
  var all = platform.Concat(references);
  if (language == ".cs") {
    string[] common = ["System", "System.Collections.Generic", "System.IO", "System.Linq", "System.Net.Http", "System.Threading", "System.Threading.Tasks",
        "Microsoft.AspNetCore.Builder", "Microsoft.AspNetCore.Hosting", "Microsoft.AspNetCore.Http", "Microsoft.AspNetCore.Routing",
        "Microsoft.Extensions.Configuration", "Microsoft.Extensions.DependencyInjection", "Microsoft.Extensions.Hosting", "Microsoft.Extensions.Logging"];
    var lines = string.Concat(common.Concat(usings).Distinct().Select(one => $"global using {one};\n"));
    // The first branch of a condition is read, as SilphScope does.
    var symbols = sources.SelectMany(File.ReadLines).Select(line => line.Trim()).Where(line => line.StartsWith("#if"))
        .SelectMany(line => System.Text.RegularExpressions.Regex.Matches(line, @"(?<!!)\b[A-Za-z_]\w*").Skip(1).Select(one => one.Value)).Distinct();
    var options = CS.CSharpParseOptions.Default.WithLanguageVersion(CS.LanguageVersion.Preview).WithPreprocessorSymbols(symbols);
    var trees = sources.Select(path => CS.CSharpSyntaxTree.ParseText(File.ReadAllText(path), options, path))
        .Append(CS.CSharpSyntaxTree.ParseText(lines, options, "global"));
    return CS.CSharpCompilation.Create(Path.GetFileNameWithoutExtension(name), trees, all,
        new CS.CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary, allowUnsafe: true));
  }
  string[] imports = ["Microsoft.VisualBasic", "System", "System.Collections", "System.Collections.Generic", "System.Diagnostics", "System.IO",
      "System.Linq", "System.Threading.Tasks", "System.Xml.Linq"];
  return VB.VisualBasicCompilation.Create(Path.GetFileNameWithoutExtension(name),
      sources.Select(path => VB.VisualBasicSyntaxTree.ParseText(File.ReadAllText(path), path: path)), all,
      new VB.VisualBasicCompilationOptions(OutputKind.DynamicallyLinkedLibrary, rootNamespace: space,
          globalImports: imports.Concat(usings).Distinct().Select(one => VB.GlobalImport.Parse(one))));
}

void Visit(SemanticModel model, SyntaxNode node) {
  switch (node) {
    case CSS.InvocationExpressionSyntax call:
      Call(model, call, Name(call.Expression), call.ArgumentList.Arguments.Select(one => (SyntaxNode)one.Expression));
      break;
    case CSS.ObjectCreationExpressionSyntax made:
      Call(model, made, Name(made.Type), made.ArgumentList?.Arguments.Select(one => (SyntaxNode)one.Expression) ?? []);
      break;
    case VBS.InvocationExpressionSyntax call when call.Expression is not null:
      Call(model, call, Name(call.Expression), Arguments(call.ArgumentList));
      break;
    case VBS.ObjectCreationExpressionSyntax made:
      Call(model, made, Name(made.Type), Arguments(made.ArgumentList));
      break;
    // `list.Clear` calls without parentheses.
    case VBS.MemberAccessExpressionSyntax or VBS.IdentifierNameSyntax
        when node.Parent is not (VBS.InvocationExpressionSyntax or VBS.MemberAccessExpressionSyntax or VBS.GenericNameSyntax)
        && !node.Parent.IsKind(VB.SyntaxKind.AddressOfExpression)
        && !node.Ancestors().Any(one => one is VBS.ImplementsClauseSyntax or VBS.HandlesClauseSyntax):
      Call(model, node, Name(node), []);
      break;
    case CSS.BaseMethodDeclarationSyntax or CSS.LocalFunctionStatementSyntax or VBS.MethodStatementSyntax:
      if (model.GetDeclaredSymbol(node) is IMethodSymbol method) Declare(method);
      break;
  }
}

IEnumerable<SyntaxNode> Arguments(VBS.ArgumentListSyntax? list) =>
    list?.Arguments.OfType<VBS.SimpleArgumentSyntax>().Select(one => (SyntaxNode)one.Expression) ?? [];

SyntaxToken? Name(SyntaxNode? node) => node switch {
  CSS.SimpleNameSyntax name => name.Identifier,
  CSS.MemberAccessExpressionSyntax member => member.Name.Identifier,
  CSS.MemberBindingExpressionSyntax member => member.Name.Identifier,
  CSS.QualifiedNameSyntax name => name.Right.Identifier,
  CSS.AliasQualifiedNameSyntax name => name.Name.Identifier,
  VBS.SimpleNameSyntax name => name.Identifier,
  VBS.MemberAccessExpressionSyntax member => member.Name.Identifier,
  VBS.QualifiedNameSyntax name => name.Right.Identifier,
  _ => null,
};

// An argument of a type that is not at hand makes the choice of the compiler a guess.
bool Broken(ITypeSymbol? type) => type is IErrorTypeSymbol
    || type is INamedTypeSymbol named && named.TypeArguments.Any(Broken) || type is IArrayTypeSymbol array && Broken(array.ElementType);

// So does a parent of the argument, or a parameter of any overload, that is not at hand.
bool Open(ITypeSymbol? type) {
  for (var above = type; above is not null; above = above.BaseType) if (Broken(above)) return true;
  return type?.AllInterfaces.Any(Broken) ?? false;
}

bool Guessed(IMethodSymbol method, IEnumerable<ITypeSymbol?> arguments) {
  var overloads = method.ContainingType.GetMembers(method.Name).OfType<IMethodSymbol>().ToList();
  return arguments.Any(Broken)
      || overloads.Count > 1 && (arguments.Any(Open) || overloads.Any(one => one.Parameters.Any(parameter => Broken(parameter.Type))));
}

void Call(SemanticModel model, SyntaxNode node, SyntaxToken? name, IEnumerable<SyntaxNode> arguments) {
  if (name is not { } token || model.GetSymbolInfo(node).Symbol is not IMethodSymbol method) return;
  if (method.MethodKind == MethodKind.DelegateInvoke || Guessed(method, arguments.Select(one => model.GetTypeInfo(one).Type))) return;
  method = (method.ReducedFrom ?? method).OriginalDefinition;
  // SilphScope names the class that `new` creates.
  ISymbol target = method.MethodKind == MethodKind.Constructor ? method.ContainingType : method;
  var line = model.SyntaxTree.GetLineSpan(token.Span).StartLinePosition.Line + 1;
  foreach (var place in Places(target))
    Write(calls, $"call\t{model.SyntaxTree.FilePath[root.Length..]}\t{line}\t{place}\t{token.ValueText}");
}

void Declare(IMethodSymbol method) {
  var over = new HashSet<string>();
  for (var above = method.OverriddenMethod; above is not null; above = above.OverriddenMethod) over.UnionWith(Places(above.OriginalDefinition));
  // Two variants of a class, each behind its own `#if`, both have the member.
  foreach (var member in method.ExplicitInterfaceImplementations) over.UnionWith(Places(member.OriginalDefinition));
  foreach (var contract in method.ContainingType?.AllInterfaces ?? [])
    foreach (var member in contract.GetMembers().OfType<IMethodSymbol>())
      if (SymbolEqualityComparer.Default.Equals(method.ContainingType!.FindImplementationForInterfaceMember(member), method))
        over.UnionWith(Places(member.OriginalDefinition));
  if (over.Count == 0) return;
  foreach (var place in Places(method))
    Write(methods, $"{place}\t{method.Name.Split('.')[^1]}\t{string.Join(';', over.Select(one => one.Replace('\t', ':')))}");
}

void Write(StreamWriter file, string line) {
  if (written.Add(line)) file.WriteLine(line);
}

// File, first line and the line where the body starts.
IEnumerable<string> Places(ISymbol symbol) {
  if (symbol.DeclaringSyntaxReferences.IsEmpty && symbol.GetDocumentationCommentId() is { } id) {
    symbol = built.Values.Where(one => one.AssemblyName == symbol.ContainingAssembly?.Name)
        .Select(one => DocumentationCommentId.GetFirstSymbolForDeclarationId(id, one)).FirstOrDefault(one => one is not null) ?? symbol;
  }
  foreach (var reference in symbol.DeclaringSyntaxReferences) {
    var tree = reference.SyntaxTree;
    if (!tree.FilePath.StartsWith(root)) continue;
    var node = reference.GetSyntax();
    var body = node switch {
      CSS.BaseMethodDeclarationSyntax method => method.Body?.SpanStart ?? method.ExpressionBody?.SpanStart ?? method.Span.End,
      CSS.LocalFunctionStatementSyntax method => method.Body?.SpanStart ?? method.ExpressionBody?.SpanStart ?? method.Span.End,
      CSS.BaseTypeDeclarationSyntax type => type.OpenBraceToken.Span.Length > 0 ? type.OpenBraceToken.SpanStart : type.Span.End,
      _ => node.Span.End,
    };
    int Line(int at) => tree.GetText().Lines.GetLineFromPosition(at).LineNumber + 1;
    yield return $"{tree.FilePath[root.Length..]}\t{Line(node.SpanStart)}\t{Line(body)}";
  }
}
CSHARP
if ! "${sdk}/dotnet" build "${WORK}/oracle" -c Release -o "${WORK}/oracle/out" -nodeReuse:false -p:UseSharedCompilation=false > "${WORK}/build.log" 2>&1; then
  echo "measure-roslyn-oracle.sh: the oracle does not build, see ${WORK}/build.log" >&2
  exit 1
fi

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-roslyn-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  "${WORK}/oracle/out/Oracle" "${root}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" "${packs}"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .cs .vb
done
