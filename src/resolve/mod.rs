//! Global resolution: facts of all files to the symbol graph (`docs/documentation.md`,
//! Resolution, steps 1 to 8). Pure; recomputed from cached facts on every change (D6).

mod apex;
mod bash;
mod beam;
mod blade;
mod cfamily;
mod chains;
mod cobol;
#[cfg(feature = "lang-cpp")]
mod cpp_spaces;
#[cfg(feature = "lang-cpp")]
mod cpp_values;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
mod dart_flow;
mod dbt;
pub mod derive;
mod dotnet;
mod dotnet_projects;
#[cfg(feature = "lang-csharp")]
mod dotnet_receivers;
mod ejs;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
mod flow;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
mod flow_expression;
#[cfg(feature = "lang-fortran")]
mod fortran;
#[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
mod function_pointers;
mod go;
mod go_values;
mod handed;
mod imports;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-kotlin",
    feature = "lang-scala",
    feature = "lang-groovy",
    feature = "lang-dart"
))]
mod java_receivers;
#[cfg(feature = "lang-java")]
mod jdk;
mod jinja;
mod js;
mod julia;
#[cfg(feature = "lang-julia")]
mod julia_methods;
mod jvm;
mod known;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
mod kotlin_flow;
mod lisp;
mod messages;
pub mod modules;
#[cfg(feature = "lang-ocaml")]
mod ocaml;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-kotlin",
    feature = "lang-scala",
    feature = "lang-groovy",
    feature = "lang-dart"
))]
mod overloads;
#[cfg(feature = "lang-pascal")]
mod pascal;
mod php;
mod powershell;
mod python;
mod python_types;
mod r;
mod razor;
mod registrations;
mod requests;
mod robot;
mod routes;
mod ruby;
mod rust;
#[cfg(feature = "lang-rust")]
mod rust_flow;
#[cfg(feature = "lang-rust")]
mod rust_text;
mod rust_values;
mod salesforce;
#[cfg(feature = "lang-solidity")]
mod solidity;
mod surface;
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
mod swift_flow;
mod swift_overloads;
mod swift_types;
mod swift_values;
mod terraform;
#[cfg(feature = "lang-typescript")]
mod typescript;
#[cfg(feature = "lang-typescript")]
mod typescript_groups;
#[cfg(feature = "lang-typescript")]
mod typescript_narrowing;
#[cfg(feature = "lang-typescript")]
mod typescript_values;
mod values;
mod xaml;

use crate::domain::name::Name;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::domain::hash::FastMap as HashMap;
use crate::domain::hash::FastSet as HashSet;

use rayon::prelude::*;

use crate::domain::corpus::FileRecord;
use crate::domain::facts::{
    self, Binding, Coverage, FLAG_DECLARATION, Facts, Ref, RefKind, SourceIdentityKind, SymKind,
};
use crate::domain::filetype::FileType;
use crate::domain::graph::{
    self, Confidence, Edge, EdgeKind, EnvSite, External, FieldList, Graph, GraphFile, GraphSymbol,
    NONE, SiteKind,
};
use crate::domain::role::Role;
use modules::ModuleMap;
use surface::Surface;

pub use ruby::declare_made;
pub use surface::surface_hash;

/// Bumped whenever resolution or derived data change; a mismatch re-derives the index.
pub const RESOLVE_VERSION: u32 = 362;

/// Maximum implementations a dispatched call fans out to (resolution step 6).
const MAX_DISPATCH: usize = 10;
const JULIA_BASE_MODULE: &str = "Base";

pub struct Input<'a> {
    pub files: &'a [FileRecord],
    /// References parallel to `files`, apart from the facts: each file's resolution takes and
    /// frees its own, which lowers the peak of a large tree by a third.
    pub refs: &'a [Mutex<Vec<Ref>>],
    /// Facts parallel to `files`; `None` for files indexed by path only.
    pub facts: &'a [Option<Box<Facts>>],
    /// Surfaces parallel to `files`: the only view resolution has of other files.
    pub surfaces: &'a [Option<Surface<'a>>],
}

/// `python_offers` results per (module, re-export depth), then name.
type PythonExports = HashMap<(u32, usize), HashMap<Box<str>, (Ids, bool)>>;

/// Indexes over all symbols, shared by every file's resolution.
struct Index<'a> {
    input: &'a Input<'a>,
    modules: ModuleMap,
    /// First global symbol id of each file.
    base: Vec<u32>,
    symbols: Vec<GraphSymbol>,
    /// Tells one index from the next for what a thread remembers.
    generation: u64,
    /// The file-based routes, per application.
    applications: Vec<routes::Application<'a>>,
    /// Physical interface declaration to the first declaration of its verified group.
    interface_canonical: HashMap<u32, u32>,
    /// All parts of each .NET class that several `partial` declarations make up; the one that
    /// stands for the class is the first.
    dotnet_parts: HashMap<u32, std::sync::Arc<[u32]>>,
    /// Each part of an Objective-C class with the one that stands for it.
    #[cfg(feature = "lang-objc")]
    objc_parts: Vec<(u32, u32)>,
    /// `.d.ts` function declaration to its unique, source-identity-matched implementation.
    #[cfg(feature = "lang-typescript")]
    typescript_declaration_pairs: HashMap<u32, u32>,
    /// Top-level, non-method symbols per (module, name).
    by_module: HashMap<(u32, &'a str), Ids>,
    /// Per file with many declarations: local indices sorted by name.
    named: Vec<FileNames>,
    /// Rust files with `pub use` or `pub extern crate`, per module.
    rust_reexporting: HashMap<u32, Ids>,
    /// Methods per (method scope, owner type name, method name).
    methods: HashMap<(u32, &'a str, &'a str), Ids>,
    /// Method scope id per module (modules sharing a crate share one).
    scope_ids: Vec<u32>,
    /// Declared Go package name per module.
    package_names: Vec<Option<String>>,
    /// Required module paths of all `go.mod` files, longest first.
    go_requires: Vec<String>,
    implementation_pairs: Vec<(u32, u32, Confidence, u32)>,
    /// Methods of interface-annotated object literals per implemented interface.
    literal_implementations: HashMap<u32, Ids>,
    literal_pairs: Vec<(u32, u32, Confidence, u32)>,
    /// Import environment per file, for resolving names written in other files.
    file_imports: Vec<Imports>,
    js_tables: js::JsTables,
    dotnet_projects: dotnet_projects::DotnetProjects,
    #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
    function_pointers: function_pointers::FunctionPointers,
    /// What the calls hand over as parameters without a type.
    handed: handed::Handed<'a>,
    /// The names among them, without the member of `options.store`: most receivers are none.
    handed_heads: HashSet<&'a str>,
    python_handed: python_types::PythonHanded<'a>,
    takes: handed::Takes<'a>,
    /// Root-relative path -> file index.
    path_index: HashMap<&'a str, u32>,
    /// Folders with a manifest, with a trailing `/`.
    manifest_folders: HashSet<&'a str>,
    /// File name -> files carrying it.
    name_index: HashMap<&'a str, Ids>,
    /// Types per (module, name).
    types: HashMap<(u32, &'a str), Ids>,
    /// Rust function type parameters, keyed by file, function scope and parameter name.
    rust_generic_parameters: HashMap<(u32, u32), Vec<Box<str>>>,
    /// Line, type and single type argument of the `impl` headers of a Rust file.
    rust_impl_arguments: HashMap<u32, Vec<rust::ImplHeader>>,
    /// Types with an `impl` block for one argument: `impl Builder<Ready>`.
    rust_specialized: HashSet<(u32, Name)>,
    /// The traits of the `impl` blocks of a Rust file with the type each is for, by line.
    rust_impl_traits: HashMap<u32, Vec<rust::ImplTrait>>,
    /// The same as pairs of trait and type for the whole root.
    #[cfg(feature = "lang-rust")]
    rust_implemented: HashSet<(Name, Name)>,
    /// The Rust types whose fields have names: `struct Row { id: u32 }`.
    rust_named_fields: HashSet<(u32, u32)>,
    /// Traits that a type of another crate or every type with a bound has: `impl Ext for File`,
    /// `impl<R: Read> Ext for R`.
    rust_extension_traits: HashSet<u32>,
    /// Source-backed trait bounds for Rust function type parameters.
    rust_generic_bounds: HashMap<(u32, u32), Vec<RustGenericBound>>,
    /// The `#[path]` reference of a Rust `mod` declaration, by file and symbol.
    rust_path_refs: HashMap<(u32, u32), u32>,
    rust_suite_roots: HashMap<u32, Option<u32>>,
    /// Every symbol per name, for the unique-name fallback.
    by_name: HashMap<&'a str, Ids>,
    /// The types among them.
    types_by_name: HashMap<&'a str, Ids>,
    /// Names of variables, constants and enum cases.
    value_names: HashSet<&'a str>,
    /// Declared result type of callables (bindings named "").
    returns: HashMap<u32, &'a str>,
    /// Field types per (type symbol, field name).
    field_types: HashMap<(u32, &'a str), &'a str>,
    /// The types that declare a field, per field name, ascending.
    field_owners: HashMap<&'a str, Ids>,
    /// Declaration file for a field contributed by a cross-file TypeScript augmentation.
    augmentation_field_files: HashMap<(u32, &'a str), u32>,
    /// Every (type symbol, field name), typed or not.
    field_names: HashSet<(u32, &'a str)>,
    /// Module each Python import names, per file and import index; `None` outside the root.
    python_import_sources: Vec<Box<[Option<u32>]>>,
    /// Memoized `python_offers` per (module, depth) and name; cleared with the tables.
    python_exports: Mutex<PythonExports>,
    /// What each Python file states about its values, read when a receiver needs it.
    python_files: Vec<std::sync::OnceLock<python_types::PythonFile<'a>>>,
    /// The modules that the imports of a JavaScript file lead to, found at the first question.
    js_reached: Vec<std::sync::OnceLock<HashSet<u32>>>,
    /// `use Store` per Elixir file, found at the first question: the symbol around it and the
    /// module it names.
    elixir_uses: Vec<std::sync::OnceLock<Vec<(u32, u32)>>>,
    /// The files that a Dart library shows with its exports, itself first.
    dart_exports: Vec<std::sync::OnceLock<Box<[u32]>>>,
    /// Per module its declaration file, see [`Index::js_declaration_module`].
    js_declarations: std::sync::OnceLock<Box<[u32]>>,
    ruby: std::sync::OnceLock<ruby::RubyClasses<'a>>,
    ruby_below: std::sync::OnceLock<ruby::RubyBelow>,
    robot: std::sync::OnceLock<robot::Robot>,
    apex: std::sync::OnceLock<apex::Apex<'a>>,
    blade: std::sync::OnceLock<blade::Blade<'a>>,
    ejs: std::sync::OnceLock<ejs::Ejs<'a>>,
    jinja: std::sync::OnceLock<jinja::Jinja<'a>>,
    cobol: std::sync::OnceLock<cobol::Cobol<'a>>,
    xaml: std::sync::OnceLock<xaml::Xaml<'a>>,
    config_keys: std::sync::OnceLock<HashSet<&'a str>>,
    /// The Lua methods of a name, which get the object as their first argument.
    lua_methods: std::sync::OnceLock<HashMap<&'a str, Ids>>,
    /// Members that an extension of Swift adds to a type, by the name of the type and their own.
    #[cfg(feature = "lang-swift")]
    swift_added: std::sync::OnceLock<HashMap<(&'a str, &'a str), Ids>>,
    /// Properties that Swift extensions add, by their name.
    swift_properties: std::sync::OnceLock<HashMap<&'a str, Vec<swift_types::Property<'a>>>>,
    /// What the lists of the classes of PHP hold, by class and `rows` or `rows()`.
    php_items: std::sync::OnceLock<HashMap<(u32, &'a str), &'a str>>,
    /// Lua members that are functions of another name, per file and member.
    lua_members: std::sync::OnceLock<HashMap<(u32, &'a str), Vec<LuaMember<'a>>>>,
    /// What the Lua files say about their tables.
    lua_tables: std::sync::OnceLock<LuaTables<'a>>,
    /// Fields of Java and C# whose type has arguments, as they are written.
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-kotlin",
        feature = "lang-swift",
        feature = "lang-rust"
    ))]
    written_fields: std::sync::OnceLock<HashMap<(u32, &'a str), &'a str>>,
    by_cics: std::sync::OnceLock<HashMap<String, Ids>>,
    /// Shell scripts by the script that they load.
    bash_loaders: std::sync::OnceLock<HashMap<u32, Ids>>,
    powershell: std::sync::OnceLock<powershell::PowerShell<'a>>,

    /// The local module that a `module` block of a file calls.
    terraform_calls: std::sync::OnceLock<HashMap<(u32, &'a str), u32>>,
    r_generics: std::sync::OnceLock<r::RGenerics<'a>>,
    #[cfg(feature = "lang-fortran")]
    fortran: std::sync::OnceLock<fortran::Fortran<'a>>,
    #[cfg(feature = "lang-pascal")]
    pascal: std::sync::OnceLock<pascal::Pascal<'a>>,
    #[cfg(feature = "lang-ocaml")]
    ocaml: std::sync::OnceLock<ocaml::Ocaml<'a>>,
    #[cfg(feature = "lang-solidity")]
    solidity: std::sync::OnceLock<solidity::Solidity<'a>>,
    /// Per project of Solidity the import prefixes and the directories they stand for.
    solidity_remappings: std::sync::OnceLock<Vec<(&'a str, &'a str, &'a str)>>,
    #[cfg(feature = "lang-julia")]
    julia: std::sync::OnceLock<julia_methods::JuliaModules<'a>>,
    #[cfg(feature = "lang-cpp")]
    cpp_files: Vec<std::sync::OnceLock<cpp_values::CppFile<'a>>>,
    #[cfg(feature = "lang-cpp")]
    cpp_names: std::sync::OnceLock<cpp_spaces::Twins<'a>>,
    /// Implementations of abstract types and supertypes of concrete ones.
    implementations: HashMap<u32, Ids>,
    supertypes: HashMap<u32, Ids>,
    /// Name of a type to the Dart extensions `extension X on Type`.
    dart_extensions: HashMap<&'a str, Ids>,
    /// The names of the extension methods of C#.
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy"
    ))]
    csharp_extensions: std::sync::OnceLock<HashSet<Name>>,
    /// Where the files of the packages of Dart stand.
    dart_libraries: std::sync::OnceLock<imports::DartLibraries<'a>>,
    dbt_projects: std::sync::OnceLock<dbt::Projects<'a>>,
    /// .NET `global using` directives with their file: visible in every file of the language.
    global_usings: Vec<(u32, &'a facts::Import)>,
    /// Each `Module` of VB.NET, whose members need no qualifier.
    vb_modules: Vec<u32>,
    /// Lower-case name to the spelling of its .NET declarations; VB.NET ignores case.
    vb_spellings: HashMap<String, Name>,
    /// C-family include directories (root-relative) and direct includes per file.
    include_dirs: Vec<String>,
    includes: Vec<Vec<u32>>,
    /// Call-like identifiers in C-family macro bodies, keyed by global macro symbol.
    macro_calls: HashMap<u32, Vec<MacroBodyCall>>,
    /// Bare identifier arguments passed at C-family call sites, keyed by file, call byte, position.
    macro_arguments: HashMap<(u32, u32, u8), Name>,
    /// SQL tables and views per lowercase name (SQL identifiers ignore case).
    tables: HashMap<String, Ids>,
    /// The same for SQL functions, procedures and triggers.
    sql_routines: HashMap<String, Ids>,
}

/// One bare identifier argument of a call in a macro body; `Parameter` refers to the
/// enclosing macro's parameter position.
#[derive(Clone, Debug)]
enum MacroArgValue {
    Identifier(Name),
    Parameter(u8),
}

#[derive(Clone, Debug)]
struct MacroBodyCall {
    name: Name,
    qualifier: Option<Name>,
    parameter: Option<u8>,
    arguments: Vec<(u8, MacroArgValue)>,
}

fn decode_macro_body_arguments(
    qualifier: Option<Name>,
) -> (Option<Name>, Vec<(u8, MacroArgValue)>) {
    let Some(rest) = qualifier
        .as_deref()
        .and_then(|qualifier| qualifier.strip_prefix(facts::MACRO_BODY_ARGUMENTS))
    else {
        return (qualifier, Vec::new());
    };
    let mut arguments = Vec::new();
    for entry in rest.split(',') {
        let Some((position, value)) = entry.split_once(':') else {
            continue;
        };
        let Ok(position) = position.parse::<u8>() else {
            continue;
        };
        let value = if let Some(parameter) = value.strip_prefix('$') {
            parameter.parse::<u8>().ok().map(MacroArgValue::Parameter)
        } else if !value.is_empty() {
            Some(MacroArgValue::Identifier(Name::from(value)))
        } else {
            None
        };
        if let Some(value) = value {
            arguments.push((position, value));
        }
    }
    (None, arguments)
}

fn compose_body_arguments(
    body_arguments: &[(u8, MacroArgValue)],
    parent_arguments: &HashMap<u8, Name>,
) -> HashMap<u8, Name> {
    let mut composed = HashMap::default();
    for (position, value) in body_arguments {
        match value {
            MacroArgValue::Identifier(name) => {
                composed.insert(*position, *name);
            }
            MacroArgValue::Parameter(parameter) => {
                if let Some(name) = parent_arguments.get(parameter) {
                    composed.insert(*position, *name);
                }
            }
        }
    }
    composed
}

/// Where an import or path leads.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    Module(u32),
    Symbols(Ids),
    External(String),
}

/// `const Config = httpz.Config;` or, inside of a type, `pub const State = Self.State;`: a name for
/// a path that other files complete.
#[derive(Debug, Clone)]
struct ZigAlias {
    /// The type around it, `NONE` for the file.
    class: u32,
    /// The module that the path starts in; without one it starts in the file of the alias.
    module: Option<u32>,
    path: String,
}

/// Per-file import environment.
#[derive(Default, Clone)]
struct Imports {
    /// Local name -> target (Go package aliases, Rust `use` leaves).
    names: HashMap<String, Target>,
    /// Zig names of the file and of its types by their last word.
    zig_aliases: HashMap<String, Vec<ZigAlias>>,
    /// Zig names that a function of the file binds or may bind: they end with it.
    zig_locals: HashSet<String>,
    /// Modules whose names are all visible (Rust globs).
    globs: Vec<u32>,
    /// Modules the file imports (fallback scope of step 7).
    modules: Vec<u32>,
    externals: Vec<String>,
    /// Files the file imports with the first line that names each (file -> file `imports` edges).
    files: Vec<(u32, u32)>,
    /// Line of the statement that is read.
    line: u32,
    /// Modules of Python with the lines that name them.
    module_lines: Vec<(u32, u32)>,
    /// Possible file targets whose runtime context is not proven; never used for name resolution.
    inferred_files: Option<Box<Ids>>,
    /// Possible direct named targets; never used for type or receiver resolution.
    inferred_names: Option<Box<HashMap<String, (Ids, bool)>>>,
    /// Python import candidates retain lexical ownership and visibility.
    python_names: Option<Box<HashMap<String, Vec<python::PythonImport>>>>,
    /// Rust names that several `use` lines of one file bind to different targets, by line.
    rust_names: Option<Box<HashMap<String, Vec<RustUseLine>>>>,
    /// Rust enums whose variants a glob opens (`use Color::*`), by line; 0 for a glob that
    /// another module passes on.
    rust_variants: Vec<RustUseLine>,
    /// Modules behind `export * as Kind` where a type `Kind` has the name in `names`.
    js_namespaces: Option<Box<HashMap<String, u32>>>,
    bash: Option<Box<bash::Sources>>,
}

impl Imports {
    /// The statement at the current line leads to a file.
    fn file(&mut self, target: u32) {
        let line = self.line.max(1);
        match self.files.iter_mut().find(|(_, known)| *known == target) {
            Some(known) => known.0 = known.0.min(line),
            None => self.files.push((line, target)),
        }
    }

    /// The statement at the current line leads to a module of Python.
    fn module(&mut self, module: u32) {
        self.modules.push(module);
        self.module_lines.push((module, self.line));
    }

    fn has_file(&self, target: u32) -> bool {
        self.files.iter().any(|&(_, known)| known == target)
    }
}

/// Line of a `use` and the target it binds.
type RustUseLine = (u32, Target);

struct Resolved {
    edges: Vec<Edge>,
    /// Requests whose route is only known when all routers are joined.
    requests: Vec<requests::Request>,
    /// Calls that hand an object to a framework.
    messages: Vec<messages::Message>,
    evidence: Vec<(u32, u32, Name, SiteKind)>,
    ambiguous_names: Vec<Name>,
    stale: Vec<(u32, u32, Name)>,
    /// Modules this file imports (module import graph).
    imported_modules: Vec<u32>,
    ambiguous: u32,
    externals: Vec<String>,
}

pub fn build(files: &[FileRecord], mut facts: Vec<Option<Box<Facts>>>) -> Graph {
    let (refs, modules) = input_parts(files, &mut facts);
    let surfaces: Vec<Option<Surface<'_>>> = facts
        .iter()
        .map(|facts| facts.as_deref().map(Surface::new))
        .collect();
    let graph = resolve(
        &Input {
            files,
            refs: &refs,
            facts: &facts,
            surfaces: &surfaces,
        },
        modules,
        None,
    );
    finish(graph, &mut facts)
}

/// Rebuilds the graph resolving only `dirty` files; every other file's outcome is
/// reconstructed from the previous image through `clean` (TASK 217). The
/// caller guarantees the conditions (same file set, unchanged surfaces), under
/// which clean outcomes are identical to a full resolution.
pub fn build_with_clean(
    files: &[FileRecord],
    mut facts: Vec<Option<Box<Facts>>>,
    dirty: &BTreeSet<u32>,
    clean: &dyn CleanResolution,
) -> Graph {
    let (refs, modules) = input_parts(files, &mut facts);
    let surfaces: Vec<Option<Surface<'_>>> = facts
        .iter()
        .map(|facts| facts.as_deref().map(Surface::new))
        .collect();
    let graph = resolve(
        &Input {
            files,
            refs: &refs,
            facts: &facts,
            surfaces: &surfaces,
        },
        modules,
        Some((dirty, clean)),
    );
    finish(graph, &mut facts)
}

fn input_parts(
    files: &[FileRecord],
    facts: &mut [Option<Box<Facts>>],
) -> (Vec<Mutex<Vec<Ref>>>, modules::ModuleMap) {
    declare_made(files, facts);
    let modules = modules::assign(files, facts);
    let refs: Vec<Mutex<Vec<Ref>>> = facts
        .iter_mut()
        .map(|facts| {
            Mutex::new(
                facts
                    .as_mut()
                    .map_or_else(Vec::new, |facts| std::mem::take(&mut facts.refs)),
            )
        })
        .collect();
    (refs, modules)
}

fn finish(mut graph: Graph, facts: &mut Vec<Option<Box<Facts>>>) -> Graph {
    move_search_text(&mut graph, facts);
    // Before the caller builds anything from the graph: the facts are the largest allocation.
    std::mem::take(facts).into_par_iter().for_each(drop);
    graph.sites.sort_unstable_by(|left, right| {
        (&left.2, left.3, left.0, left.1).cmp(&(&right.2, right.3, right.0, right.1))
    });
    graph.sites.dedup();
    graph
}

/// Clean files' resolution outcomes, reconstructed from the previous image by the
/// caller (TASK 217). `imported_modules` and `externals` are not part of the
/// reconstruction: they come from the file's import environment, which this
/// path rebuilds exactly like the full path.
pub trait CleanResolution: Send + Sync {
    fn edges(&self, file: u32) -> Vec<Edge>;
    fn evidence(&self, file: u32) -> Vec<(u32, u32, Name, SiteKind)>;
    fn ambiguous_names(&self, file: u32) -> Vec<Name>;
    fn stale(&self, file: u32) -> Vec<(u32, u32, Name)>;
    fn ambiguous(&self, file: u32) -> u32;
}

fn clean_resolved(file: u32, imports: &Imports, clean: &dyn CleanResolution) -> Resolved {
    Resolved {
        edges: clean.edges(file),
        // Their relations stand among the edges: a changed route resolves every file again.
        requests: Vec::new(),
        messages: Vec::new(),
        evidence: clean.evidence(file),
        ambiguous_names: clean.ambiguous_names(file),
        stale: clean.stale(file),
        imported_modules: imports.modules.clone(),
        ambiguous: clean.ambiguous(file),
        externals: imports.externals.clone(),
    }
}

/// Moves the text only the search index reads from the facts into the graph, so it exists once
/// while resolving (symbols keep the order of their file's facts).
fn move_search_text(graph: &mut Graph, facts: &mut [Option<Box<Facts>>]) {
    for (file, facts) in graph.files.iter_mut().zip(facts) {
        let Some(facts) = facts else { continue };
        file.doc = std::mem::take(&mut facts.doc);
        file.terms = std::mem::take(&mut facts.terms);
        let first = file.first_symbol as usize;
        for (symbol, graph_symbol) in facts.symbols.iter_mut().zip(&mut graph.symbols[first..]) {
            graph_symbol.terms = std::mem::take(&mut symbol.terms).into_string();
            if !is_titled(symbol.kind(), symbol.name.as_str()) {
                graph_symbol.doc = std::mem::take(&mut symbol.doc).into_string();
            }
        }
    }
}

/// Headings are found by title, routes by kind and path (`GET /api/users`, `action addToCart`);
/// their file path locates them.
fn is_titled(kind: SymKind, name: &str) -> bool {
    kind == SymKind::Heading || (kind == SymKind::Op && name.contains(' '))
}

fn resolve(
    input: &Input,
    modules: modules::ModuleMap,
    clean: Option<(&BTreeSet<u32>, &dyn CleanResolution)>,
) -> Graph {
    let mut index = Index::new(input, modules);
    crate::infra::alloc_stats::stage("resolve-index");
    let imports: Vec<Imports> = (0..input.files.len())
        .into_par_iter()
        .map(|file| index.imports(file as u32))
        .collect();
    index.file_imports = imports;
    crate::infra::alloc_stats::stage("resolve-imports");
    #[cfg(feature = "lang-typescript")]
    {
        let augmentations = index.link_typescript_augmentations();
        if augmentations == Some(true) {
            index.rebuild_tables_and_imports();
        }
        if augmentations.is_some() && index.link_typescript_imported_groups() {
            index.rebuild_tables_and_imports();
        }
        if index.link_typescript_global_interfaces() {
            index.rebuild_tables_and_imports();
        }
    }
    index.link_implementations();
    #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
    {
        index.function_pointers = index.function_pointers();
    }
    index.link_handed();
    crate::infra::alloc_stats::stage("resolve-link");
    let mut resolved: Vec<Resolved> = (0..input.files.len())
        .into_par_iter()
        .map(|file| {
            let file = file as u32;
            match clean {
                Some((dirty, source)) if !dirty.contains(&file) => {
                    clean_resolved(file, &index.file_imports[file as usize], source)
                }
                _ => index.resolve_file(file, &index.file_imports[file as usize]),
            }
        })
        .collect();
    index.join_registrations(&mut resolved);
    index.join_messages(&mut resolved);
    crate::infra::alloc_stats::stage("resolve-files");
    let graph = index.into_graph(resolved);
    crate::infra::alloc_stats::stage("resolve-graph");
    graph
}

impl<'a> Index<'a> {
    /// The key paths of all configuration files.
    fn config_keys(&self) -> &HashSet<&'a str> {
        self.config_keys.get_or_init(|| {
            let files = self.input.files.iter().zip(self.input.surfaces);
            let configured = files.filter(|(file, _)| file.role != Role::Doc);
            let keys = configured.filter_map(|(_, surface)| Some(surface.as_ref()?.config_keys));
            keys.flatten().map(|key| key.path.as_str()).collect()
        })
    }

    #[cfg(feature = "lang-typescript")]
    fn rebuild_tables_and_imports(&mut self) {
        self.by_module.clear();
        self.ruby = std::sync::OnceLock::new();
        self.ruby_below = std::sync::OnceLock::new();
        self.rust_reexporting.clear();
        self.methods.clear();
        self.types.clear();
        self.by_name.clear();
        self.types_by_name.clear();
        self.value_names.clear();
        self.returns.clear();
        self.field_types.clear();
        self.field_owners.clear();
        self.augmentation_field_files.clear();
        self.field_names.clear();
        self.python_exports
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.global_usings.clear();
        self.vb_modules.clear();
        self.tables.clear();
        self.sql_routines.clear();
        self.build_tables();
        self.file_imports = (0..self.input.files.len())
            .into_par_iter()
            .map(|file| self.imports(file as u32))
            .collect();
    }

    fn new(input: &'a Input<'a>, modules: modules::ModuleMap) -> Self {
        let python_import_sources = python::import_sources(input.files, input.surfaces, &modules);
        let mut rust_generic_parameters: HashMap<(u32, u32), Vec<Box<str>>> = HashMap::default();
        let mut rust_generic_bounds: HashMap<(u32, u32), Vec<RustGenericBound>> =
            HashMap::default();
        let mut rust_path_refs: HashMap<(u32, u32), u32> = HashMap::default();
        let mut rust_impl_arguments = HashMap::default();
        let mut rust_specialized = HashSet::default();
        let mut rust_impl_traits = HashMap::default();
        let mut rust_named_fields = HashSet::default();
        #[cfg(feature = "lang-rust")]
        let mut rust_implemented = HashSet::default();
        for (file, surface) in input.surfaces.iter().enumerate() {
            if input.files[file].file_type != Some(FileType::Rust) {
                continue;
            }
            let Some(surface) = surface else {
                continue;
            };
            let references = lock(&input.refs[file]);
            let headers = rust::impl_headers(&references);
            rust_specialized.extend(
                headers
                    .iter()
                    .filter(|(.., argument)| argument.is_some())
                    .map(|(_, owner, _)| (file as u32, *owner)),
            );
            let named = surface.fields.iter().filter(|field| {
                let mut names = field.names.iter();
                names.any(|name| !name.token().starts_with(|ch: char| ch.is_ascii_digit()))
            });
            rust_named_fields.extend(named.map(|field| (file as u32, field.owner)));
            let mut traits = rust::impl_traits(&references);
            rust_impl_arguments.insert(file as u32, headers);
            for (index, reference) in references.iter().enumerate() {
                let Some(scope) = reference.scope else {
                    continue;
                };
                let key = (file as u32, scope);
                if reference.kind == RefKind::Path {
                    if reference
                        .qualifier
                        .as_deref()
                        .and_then(facts::rust_module_path_ref_context)
                        .is_some()
                    {
                        rust_path_refs.entry(key).or_insert(index as u32);
                    }
                } else if reference.kind == RefKind::Implement {
                    if let Some(parameter) = reference.qualifier.as_deref() {
                        let bounds = rust_generic_bounds.entry(key).or_default();
                        if !bounds.iter().any(|(known, bound)| {
                            **known == *parameter && **bound == *reference.name
                        }) {
                            bounds.push((parameter.into(), reference.name.as_str().into()));
                        }
                    } else {
                        // The reader repeats the impl parameters for each method. Mark the
                        // header here so empty impls never scan ahead to the next method.
                        let method = &surface.symbols[scope as usize];
                        if method.owner == reference.name {
                            let behind = traits.partition_point(|block| block.line <= method.line);
                            if let Some(block) = traits[..behind].last_mut()
                                && block.line <= reference.line
                                && block.owner == reference.name
                            {
                                block.parameter = true;
                            }
                        }
                        rust_generic_parameters
                            .entry(key)
                            .or_default()
                            .push(reference.name.as_str().into());
                    }
                }
            }
            #[cfg(feature = "lang-rust")]
            rust_implemented.extend(
                traits
                    .iter()
                    .filter(|block| !block.parameter)
                    .map(|block| (block.name, block.owner)),
            );
            rust_impl_traits.insert(file as u32, traits);
        }
        let mut base = Vec::with_capacity(input.files.len());
        let symbol_total = input
            .surfaces
            .iter()
            .flatten()
            .map(|s| s.symbols.len())
            .sum();
        let mut symbols = Vec::with_capacity(symbol_total);
        for (file, surface) in input.surfaces.iter().enumerate() {
            base.push(symbols.len() as u32);
            let Some(surface) = surface else { continue };
            let module = &modules.modules[modules.file_module[file] as usize];
            let start = symbols.len() as u32;
            for symbol in &surface.symbols {
                let parent = symbol.parent.map_or(NONE, |parent| start + parent);
                let mut path = Vec::new();
                let mut current = symbol.parent;
                while let Some(index) = current {
                    let enclosing = &surface.symbols[index as usize];
                    path.push(enclosing.name.as_ref());
                    current = enclosing.parent;
                    // A Rust method names its type through the `impl`, which is no symbol.
                    let in_type = current
                        .is_some_and(|parent| surface.symbols[parent as usize].kind().is_type());
                    if !in_type && enclosing.kind() == SymKind::Method {
                        path.extend(Some(enclosing.owner.as_ref()).filter(|o| !o.is_empty()));
                    }
                }
                // The owner of an out-of-line member (`Type::name` inside a namespace) is its
                // innermost qualifier; of a lexically nested item it is the outermost one.
                if !symbol.owner.is_empty() && path.first() != Some(&symbol.owner.as_ref()) {
                    let nested_in_fn = symbol.parent.is_some_and(|parent| {
                        matches!(
                            surface.symbols[parent as usize].kind(),
                            SymKind::Fn | SymKind::Method
                        )
                    });
                    if nested_in_fn {
                        if path.last() != Some(&symbol.owner.as_ref()) {
                            path.push(symbol.owner.as_ref());
                        }
                    } else {
                        path.insert(0, symbol.owner.as_ref());
                    }
                }
                path.reverse();
                if is_titled(symbol.kind(), symbol.name.as_str()) {
                    let role = input.files[file].role;
                    symbols.push(GraphSymbol {
                        file: file as u32,
                        kind: symbol.kind(),
                        name: symbol.name,
                        qualified: symbol.name,
                        parent,
                        line: symbol.line,
                        end_line: symbol.end_line,
                        signature: String::new().into(),
                        doc: String::new(),
                        terms: String::new(),
                        exported: true,
                        flags: if role == Role::Test {
                            facts::FLAG_TEST
                        } else {
                            0
                        },
                        rank: 0.0,
                    });
                    continue;
                }
                let mut qualified = module.name.clone();
                for part in path.iter().chain(std::iter::once(&symbol.name.as_ref())) {
                    if !qualified.is_empty() && qualified != "." {
                        qualified.push_str(module.separator);
                    } else {
                        qualified.clear();
                    }
                    qualified.push_str(part);
                }
                let role = input.files[file].role;
                let mut flags = symbol.flags;
                if role == Role::Test {
                    flags |= facts::FLAG_TEST;
                }
                if role == Role::Gen {
                    flags |= facts::FLAG_GENERATED;
                }
                symbols.push(GraphSymbol {
                    file: file as u32,
                    kind: symbol.kind(),
                    name: symbol.name,
                    qualified: qualified.into(),
                    parent,
                    line: symbol.line,
                    end_line: symbol.end_line,
                    signature: symbol.signature,
                    doc: String::new(),
                    terms: String::new(),
                    exported: symbol.exported,
                    flags,
                    rank: 0.0,
                });
            }
        }
        let mut scope_names: HashMap<&str, u32> = HashMap::default();
        let scope_ids: Ids = modules
            .modules
            .iter()
            .map(|module| {
                let next = scope_names.len() as u32;
                *scope_names
                    .entry(module.method_scope.as_str())
                    .or_insert(next)
            })
            .collect();
        let mut package_names: Vec<Option<String>> = vec![None; modules.modules.len()];
        for (file, surface) in input.surfaces.iter().enumerate() {
            let module = modules.file_module[file] as usize;
            if let Some(package) = surface
                .as_ref()
                .and_then(|surface| surface.package.as_ref())
                && (package_names[module].is_none()
                    || package_names[module]
                        .as_ref()
                        .is_some_and(|p| p.ends_with("_test")))
            {
                package_names[module] = Some(package.clone());
            }
        }
        let mut go_requires: Vec<String> = input
            .surfaces
            .iter()
            .filter_map(|surface| surface.as_ref()?.manifest.as_ref())
            .flat_map(|manifest| manifest.deps.iter().map(|(name, _)| name.clone()))
            .collect();
        go_requires.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        go_requires.dedup();
        let mut interface_canonical = HashMap::default();
        for (file, surface) in input.surfaces.iter().enumerate() {
            let Some(surface) = surface else { continue };
            for identity in surface.source_identities.unwrap_or_default() {
                if identity.kind == SourceIdentityKind::InterfaceGroup
                    && let Ok(canonical) = identity.identity.parse::<u32>()
                    && let (Some(part), Some(canonical)) = (
                        base[file].checked_add(identity.index),
                        base[file].checked_add(canonical),
                    )
                {
                    interface_canonical.insert(part, canonical);
                }
            }
        }
        let mut macro_calls: HashMap<u32, Vec<MacroBodyCall>> = HashMap::default();
        let mut macro_arguments: HashMap<(u32, u32, u8), Name> = HashMap::default();
        for (file, facts) in input.facts.iter().enumerate() {
            let Some(facts) = facts else { continue };
            if !cfamily::is_cfamily(input.files[file].file_type) {
                continue;
            }
            for reference in lock(&input.refs[file]).iter() {
                if reference.kind != RefKind::Call {
                    continue;
                }
                if reference.qualifier.as_deref() == Some(facts::MACRO_CALL_ARGUMENT) {
                    macro_arguments.insert(
                        (file as u32, reference.byte, reference.arity),
                        reference.name,
                    );
                    continue;
                }
                let Some(scope) = reference.scope else {
                    continue;
                };
                if facts
                    .symbols
                    .get(scope as usize)
                    .is_none_or(|symbol| symbol.kind() != SymKind::Macro)
                {
                    continue;
                }
                let key = base[file] + scope;
                let parameter = (reference.qualifier.as_deref()
                    == Some(facts::MACRO_BODY_PARAMETER))
                .then_some(reference.arity);
                let (qualifier, arguments) = if parameter.is_some() {
                    (None, Vec::new())
                } else {
                    decode_macro_body_arguments(reference.qualifier)
                };
                macro_calls.entry(key).or_default().push(MacroBodyCall {
                    name: reference.name,
                    qualifier,
                    parameter,
                    arguments,
                });
            }
        }
        let applications = routes::applications(input);
        let mut index = Self {
            input,
            applications,
            modules,
            base,
            symbols,
            interface_canonical,
            #[cfg(feature = "lang-typescript")]
            typescript_declaration_pairs: HashMap::default(),
            scope_ids: scope_ids.into_vec(),
            package_names,
            go_requires,
            implementation_pairs: Vec::new(),
            literal_implementations: HashMap::default(),
            literal_pairs: Vec::new(),
            file_imports: Vec::new(),
            js_tables: js::tables(input.files, input.surfaces),
            dotnet_projects: dotnet_projects::DotnetProjects::new(input),
            #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
            function_pointers: function_pointers::FunctionPointers::default(),
            handed: handed::Handed::default(),
            handed_heads: HashSet::default(),
            python_handed: python_types::PythonHanded::default(),
            takes: handed::Takes::default(),
            python_import_sources,
            python_files: Self::python_files(input.files.len()),
            js_reached: std::iter::repeat_with(std::sync::OnceLock::new)
                .take(input.files.len())
                .collect(),
            dart_exports: std::iter::repeat_with(std::sync::OnceLock::new)
                .take(input.files.len())
                .collect(),
            elixir_uses: std::iter::repeat_with(std::sync::OnceLock::new)
                .take(input.files.len())
                .collect(),
            #[cfg(feature = "lang-cpp")]
            cpp_files: Self::cpp_files(input.files.len()),
            #[cfg(feature = "lang-cpp")]
            cpp_names: std::sync::OnceLock::new(),
            python_exports: Mutex::default(),
            manifest_folders: input
                .files
                .iter()
                .filter(|record| record.role == Role::Manifest)
                .filter_map(|record| {
                    let end = record.path.rfind('/')?;
                    Some(&record.path[..=end])
                })
                .collect(),
            path_index: input
                .files
                .iter()
                .enumerate()
                .map(|(file, record)| (record.path.as_str(), file as u32))
                .collect(),
            name_index: {
                let mut names: HashMap<&str, Ids> = HashMap::default();
                for (file, record) in input.files.iter().enumerate() {
                    names
                        .entry(role_file_name(&record.path))
                        .or_default()
                        .push(file as u32);
                }
                names
            },
            named: input
                .surfaces
                .par_iter()
                .map(|surface| {
                    surface
                        .as_ref()
                        .map_or_else(FileNames::default, FileNames::from_surface)
                })
                .collect(),
            by_module: HashMap::default(),
            js_declarations: std::sync::OnceLock::new(),
            ruby: std::sync::OnceLock::new(),
            ruby_below: std::sync::OnceLock::new(),
            robot: std::sync::OnceLock::new(),
            apex: std::sync::OnceLock::new(),
            blade: std::sync::OnceLock::new(),
            ejs: std::sync::OnceLock::new(),
            jinja: std::sync::OnceLock::new(),
            cobol: std::sync::OnceLock::new(),
            xaml: std::sync::OnceLock::new(),
            config_keys: std::sync::OnceLock::new(),
            lua_methods: std::sync::OnceLock::new(),
            #[cfg(feature = "lang-swift")]
            swift_added: std::sync::OnceLock::new(),
            swift_properties: std::sync::OnceLock::new(),
            php_items: std::sync::OnceLock::new(),
            lua_members: std::sync::OnceLock::new(),
            lua_tables: std::sync::OnceLock::new(),
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-dart",
                feature = "lang-kotlin",
                feature = "lang-swift",
                feature = "lang-rust"
            ))]
            written_fields: std::sync::OnceLock::new(),
            by_cics: std::sync::OnceLock::new(),
            bash_loaders: std::sync::OnceLock::new(),
            powershell: std::sync::OnceLock::new(),

            terraform_calls: std::sync::OnceLock::new(),
            r_generics: std::sync::OnceLock::new(),
            #[cfg(feature = "lang-fortran")]
            fortran: std::sync::OnceLock::new(),
            #[cfg(feature = "lang-pascal")]
            pascal: std::sync::OnceLock::new(),
            #[cfg(feature = "lang-ocaml")]
            ocaml: std::sync::OnceLock::new(),
            #[cfg(feature = "lang-solidity")]
            solidity: std::sync::OnceLock::new(),
            solidity_remappings: std::sync::OnceLock::new(),
            #[cfg(feature = "lang-julia")]
            julia: std::sync::OnceLock::new(),
            rust_reexporting: HashMap::default(),
            methods: HashMap::default(),
            types: HashMap::default(),
            rust_generic_parameters,
            rust_impl_arguments,
            rust_specialized,
            rust_impl_traits,
            rust_named_fields,
            #[cfg(feature = "lang-rust")]
            rust_implemented,
            rust_extension_traits: HashSet::default(),
            rust_generic_bounds,
            rust_path_refs,
            rust_suite_roots: HashMap::default(),
            by_name: HashMap::default(),
            types_by_name: HashMap::default(),
            value_names: HashSet::default(),
            returns: HashMap::default(),
            field_types: HashMap::default(),
            dotnet_parts: HashMap::default(),
            #[cfg(feature = "lang-objc")]
            objc_parts: Vec::new(),
            field_owners: HashMap::default(),
            augmentation_field_files: HashMap::default(),
            field_names: HashSet::default(),
            implementations: HashMap::default(),
            supertypes: HashMap::default(),
            generation: GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            dart_extensions: HashMap::default(),
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-kotlin",
                feature = "lang-scala",
                feature = "lang-groovy"
            ))]
            csharp_extensions: std::sync::OnceLock::new(),
            dart_libraries: std::sync::OnceLock::new(),
            dbt_projects: std::sync::OnceLock::new(),
            global_usings: Vec::new(),
            vb_modules: Vec::new(),
            vb_spellings: HashMap::default(),
            include_dirs: cfamily::include_dirs(input.files, input.surfaces),
            includes: Vec::new(),
            macro_calls,
            macro_arguments,
            tables: HashMap::default(),
            sql_routines: HashMap::default(),
        };
        index.rust_suite_roots = index.rust_suite_roots();
        index.build_tables();
        #[cfg(feature = "lang-typescript")]
        {
            let pairs = index.pair_typescript_declarations();
            index.typescript_declaration_pairs = pairs;
        }
        index.includes = (0..input.files.len() as u32)
            .map(|file| match index.surface(file) {
                Some(surface) if cfamily::is_cfamily(index.file_type(file)) => surface
                    .imports
                    .iter()
                    .filter_map(|import| index.include_target(file, &import.spec))
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        index
    }

    /// An interface or type alias next to a value of the same name (`const Api = ...; type Api`)
    /// is never what an expression names.
    fn retain_values(&self, js_like: bool, wants_type: bool, candidates: &mut Ids) {
        let is_value = |symbol: u32| {
            !matches!(
                self.symbols[symbol as usize].kind,
                SymKind::Iface | SymKind::Alias
            )
        };
        if js_like && !wants_type && candidates.iter().any(|&symbol| is_value(symbol)) {
            candidates.retain(|symbol| is_value(*symbol));
        }
    }

    /// Leaves of `const NAME` and `type NAME` behind `Kind.NAME` the one the place asks for.
    fn retain_named(&self, file: u32, kind: RefKind, found: &mut Ids) {
        // `Limits::max()` in PHP never names the constant `max`.
        if kind == RefKind::Call && self.file_type(file) == Some(FileType::Php) {
            found.retain(|symbol| self.symbols[*symbol as usize].kind != SymKind::Const);
            return;
        }
        if found.len() < 2 || !self.is_ecmascript(file) {
            return;
        }
        let is_type = |symbol: &u32| self.symbols[*symbol as usize].kind.is_type();
        if kind == RefKind::Type && found.iter().any(is_type) {
            found.retain(|symbol| is_type(symbol));
        }
        self.retain_values(true, kind == RefKind::Type, found);
    }

    #[cfg(feature = "lang-typescript")]
    fn is_typescript_declaration_file(&self, file: u32) -> bool {
        self.file_type(file) == Some(FileType::TypeScript)
            && [".d.ts", ".d.mts", ".d.cts", ".d.ets"]
                .iter()
                .any(|suffix| self.input.files[file as usize].path.ends_with(suffix))
    }

    fn build_tables(&mut self) {
        let input = self.input;
        if input
            .files
            .iter()
            .any(|record| record.file_type == Some(FileType::VbNet))
        {
            for symbol in &self.symbols {
                if jvm::is_dotnet(input.files[symbol.file as usize].file_type) {
                    self.vb_spellings
                        .entry(symbol.name.to_ascii_lowercase())
                        .or_insert(symbol.name);
                }
            }
        }
        for (file, surface) in input.surfaces.iter().enumerate() {
            let Some(surface) = surface else { continue };
            let record_type = input.files[file].file_type;
            if jvm::is_dotnet(input.files[file].file_type)
                || dotnet_projects::is_project(&input.files[file].path)
            {
                self.global_usings.extend(
                    surface
                        .imports
                        .iter()
                        .filter(|import| import.reexport)
                        .map(|import| (file as u32, import)),
                );
            }
            let module = self.modules.file_module[file];
            let scope = self.scope_ids[module as usize];
            let base = self.base[file];
            if record_type == Some(FileType::Rust)
                && surface.imports.iter().any(|import| import.reexport)
            {
                self.rust_reexporting
                    .entry(module)
                    .or_default()
                    .push(file as u32);
            }
            for (local, symbol) in surface.symbols.iter().enumerate() {
                let id = base + local as u32;
                if self.canonical_interface(id) != id {
                    continue;
                }
                let kind = symbol.kind();
                let name = symbol.name.as_ref();
                if record_type == Some(FileType::VbNet)
                    && kind == SymKind::Class
                    && symbol.signature.split(' ').any(|word| word == "Module")
                {
                    self.vb_modules.push(id);
                }
                // `@overload` states a signature of the definition that follows in its scope.
                if record_type == Some(FileType::Python)
                    && symbol.flags & FLAG_DECLARATION != 0
                    && surface.symbols[local + 1..]
                        .iter()
                        .any(|next| next.parent == symbol.parent && *next.name == *symbol.name)
                {
                    continue;
                }
                self.by_name.entry(name).or_default().push(id);
                if matches!(kind, SymKind::Var | SymKind::Const) {
                    self.value_names.insert(name);
                }
                if kind.is_type() {
                    self.types_by_name.entry(name).or_default().push(id);
                }
                if matches!(kind, SymKind::Table | SymKind::View) {
                    self.tables
                        .entry(name.to_ascii_lowercase())
                        .or_default()
                        .push(id);
                }
                // A trigger is called by its table, never by name.
                if record_type == Some(FileType::Sql)
                    && kind == SymKind::Fn
                    && !symbol
                        .signature
                        .split(' ')
                        .any(|word| word.eq_ignore_ascii_case("trigger"))
                {
                    self.sql_routines
                        .entry(name.to_ascii_lowercase())
                        .or_default()
                        .push(id);
                }
                let owner = if !symbol.owner.is_empty() {
                    Some(symbol.owner.as_ref())
                } else {
                    symbol
                        .parent
                        .map(|parent| &surface.symbols[parent as usize])
                        .filter(|parent| parent.kind().is_type())
                        .map(|parent| parent.name.as_ref())
                };
                // The methods of `extension Row.Cell` are looked up by `Cell`.
                let owner = owner.map(|owner| match record_type {
                    Some(FileType::Swift) => owner.rsplit('.').next().unwrap_or(owner),
                    // `int net::Row::size()` is looked up by `Row`.
                    Some(FileType::Cpp) if !owner.contains('<') => {
                        owner.rsplit("::").next().unwrap_or(owner)
                    }
                    _ => owner,
                });
                match owner {
                    Some(owner)
                        if kind == SymKind::Method
                            || kind.is_callable()
                            || matches!(kind, SymKind::Const | SymKind::Var) =>
                    {
                        let method_scope = symbol
                            .parent
                            .map(|parent| self.canonical_interface(base + parent))
                            .filter(|&parent| {
                                symbol.parent.is_some_and(|local| parent != base + local)
                            })
                            .map_or(scope, |parent| {
                                self.scope_ids
                                    [self.module_of(self.symbols[parent as usize].file) as usize]
                            });
                        self.methods
                            .entry((method_scope, owner_base(owner), name))
                            .or_default()
                            .push(id);
                    }
                    _ => {
                        // A Julia `module` block wrapping the file is the module unit itself.
                        let in_file_module = symbol.parent.is_some_and(|parent| {
                            let parent = &surface.symbols[parent as usize];
                            parent.kind() == SymKind::Mod
                                && parent.parent.is_none()
                                && matches!(record_type, Some(FileType::Julia | FileType::Fortran))
                        });
                        // C++ namespaces span files: a function inside `namespace a { ... }`
                        // is a module-level name of its file like one outside any namespace.
                        let in_namespaces = record_type == Some(FileType::Cpp) && {
                            let mut parent = symbol.parent;
                            let mut only_namespaces = parent.is_some();
                            while let Some(index) = parent {
                                let enclosing = &surface.symbols[index as usize];
                                if enclosing.kind() != SymKind::Mod {
                                    only_namespaces = false;
                                    break;
                                }
                                parent = enclosing.parent;
                            }
                            only_namespaces
                        };
                        if symbol.parent.is_none() || in_file_module || in_namespaces {
                            self.by_module.entry((module, name)).or_default().push(id);
                        }
                        if kind.is_type() {
                            self.types.entry((module, name)).or_default().push(id);
                        }
                        // A Zig file that is a type itself, by the word that names it.
                        if record_type == Some(FileType::Zig)
                            && kind == SymKind::Struct
                            && symbol.signature.ends_with(facts::ZIG_FILE_TYPE)
                        {
                            self.by_module
                                .entry((module, facts::ZIG_FILE_TYPE))
                                .or_default()
                                .push(id);
                        }
                    }
                }
            }
            for &(scope, type_name) in &surface.returns {
                self.returns.insert(base + scope, type_name);
            }
            for fields in surface.fields {
                let owner = self.canonical_interface(base + fields.owner);
                for name in fields.names.iter().filter_map(|name| name.text()) {
                    self.field_owners.entry(name).or_default().push(owner);
                }
                // Python instance writes are alternatives, independent of method order.
                // A previously seen name without a type stays unknown after a conflict.
                if record_type == Some(FileType::Python) {
                    for (field, kind) in fields.names.iter().zip(&fields.types) {
                        let Some(name) = field.text() else { continue };
                        let key = (owner, name);
                        if self.field_names.insert(key) {
                            if !kind.is_empty() {
                                self.field_types.insert(key, kind.as_str());
                            }
                        } else if self
                            .field_types
                            .get(&key)
                            .is_some_and(|known| *known != kind)
                        {
                            self.field_types.remove(&key);
                        }
                    }
                    continue;
                }
                for name in fields.names.iter().filter_map(|name| name.text()) {
                    self.field_names.insert((owner, name));
                }
                // Two different values leave a field of JavaScript without a type.
                let mut assigned: HashMap<&str, &str> = HashMap::default();
                if record_type == Some(FileType::JavaScript) {
                    for (name, kind) in fields.names.iter().zip(&fields.types) {
                        let kind = kind.strip_prefix(facts::JSDOC_TYPE_PREFIX).unwrap_or(kind);
                        if let Some(name) = name.text().filter(|_| !kind.is_empty()) {
                            let known = assigned.entry(name).or_insert(kind);
                            if *known != kind {
                                *known = "";
                            }
                        }
                    }
                }
                for (name, kind) in fields.names.iter().zip(&fields.types) {
                    if !kind.is_empty()
                        && let Some(name) = name.text()
                        && assigned.get(name) != Some(&"")
                    {
                        // `this.rows = new Map()` says less than `rows: Map<string, Row>`.
                        if record_type == Some(FileType::TypeScript) {
                            self.field_types.entry((owner, name)).or_insert(kind);
                        } else {
                            self.field_types.insert((owner, name), kind.as_str());
                        }
                        if surface
                            .symbols
                            .get(fields.owner as usize)
                            .is_some_and(|symbol| {
                                symbol.flags & facts::FLAG_TYPESCRIPT_AUGMENTATION != 0
                            })
                            && owner != base + fields.owner
                        {
                            self.augmentation_field_files
                                .insert((owner, name), file as u32);
                        }
                    }
                }
            }
        }
        for owners in self.field_owners.values_mut() {
            owners.sort_unstable();
            owners.dedup();
        }
        self.dotnet_parts = self.dotnet_partials();
        #[cfg(feature = "lang-objc")]
        {
            self.objc_parts = self.objc_groups();
        }
        self.dart_extensions = self.dart_extended();
    }

    fn canonical_interface(&self, symbol: u32) -> u32 {
        self.interface_canonical
            .get(&symbol)
            .copied()
            .unwrap_or(symbol)
    }

    fn facts(&self, file: u32) -> Option<&'a Facts> {
        self.input.facts[file as usize].as_deref()
    }

    /// Surface of any file: the only legal cross-file view during resolution.
    fn surface(&self, file: u32) -> Option<&'a Surface<'a>> {
        self.input.surfaces[file as usize].as_ref()
    }

    /// The language whose rules a file follows: a Razor file is a C# class, a
    /// Blade template a PHP script.
    fn file_type(&self, file: u32) -> Option<FileType> {
        match self.input.files[file as usize].file_type {
            Some(FileType::Razor | FileType::Xaml) => Some(FileType::CSharp),
            Some(FileType::Blade) => Some(FileType::Php),
            Some(FileType::Ejs) => Some(FileType::JavaScript),
            file_type => file_type,
        }
    }

    fn module_of(&self, file: u32) -> u32 {
        self.modules.file_module[file as usize]
    }

    fn is_test(&self, symbol: u32) -> bool {
        self.symbols[symbol as usize].flags & facts::FLAG_TEST != 0
    }

    // ---------------------------------------------------------------- imports

    fn imports(&self, file: u32) -> Imports {
        let mut imports = Imports::default();
        let Some(facts) = self.facts(file) else {
            return imports;
        };
        match self.file_type(file) {
            Some(FileType::Go) => self.go_imports(file, facts, &mut imports),
            Some(FileType::Rust) => self.rust_imports(file, facts, &mut imports),
            Some(FileType::Python) => self.python_imports(file, facts, &mut imports),
            Some(FileType::Bash) => self.bash_imports(file, &mut imports),
            file_type if jvm::is_jvm(file_type) || file_type == Some(FileType::Php) => {
                self.jvm_imports(file, facts, &mut imports)
            }
            Some(FileType::CSharp | FileType::VbNet) => {
                self.dotnet_imports(file, facts, &mut imports)
            }
            file_type if cfamily::is_cfamily(file_type) => {
                self.cfamily_imports(file, facts, &mut imports)
            }
            Some(FileType::Swift) => self.swift_imports(file, facts, &mut imports),
            Some(FileType::Terraform) => self.terraform_imports(file, facts, &mut imports),
            Some(FileType::Ruby) => self.ruby_imports(file, facts, &mut imports),
            Some(FileType::Dart) => self.dart_imports(file, facts, &mut imports),
            Some(FileType::Elixir) => self.elixir_imports(file, facts, &mut imports),
            Some(FileType::Erlang) => self.erlang_imports(file, facts, &mut imports),
            Some(FileType::Lua) => self.lua_imports(file, facts, &mut imports),
            Some(FileType::Zig) => self.zig_imports(file, facts, &mut imports),
            Some(FileType::Julia) => self.julia_imports(file, facts, &mut imports),
            Some(FileType::R) => self.r_imports(file, facts, &mut imports),
            Some(FileType::OCaml) => self.ocaml_imports(facts, &mut imports),
            Some(FileType::Fortran) => self.fortran_imports(file, facts, &mut imports),
            Some(FileType::Pascal) => self.pascal_imports(file, facts, &mut imports),
            Some(FileType::Lisp) => self.lisp_imports(file, facts, &mut imports),
            Some(FileType::Solidity) => self.solidity_imports(file, facts, &mut imports),
            Some(FileType::PowerShell) => self.powershell_imports(file, &mut imports),
            Some(FileType::Robot) => self.robot_imports(file, facts, &mut imports),
            Some(
                FileType::TypeScript
                | FileType::JavaScript
                | FileType::Vue
                | FileType::Svelte
                | FileType::Astro,
            ) => self.js_imports(file, facts, &mut imports),
            _ => {}
        }
        imports
    }

    /// Solidity imports: relative paths, remappings (`remappings.txt`, `foundry.toml`), then
    /// `lib/` and `node_modules/`; the imported file's contracts become visible.
    fn solidity_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            let spec = import.spec.as_str();
            let target = self
                .solidity_file(file, spec)
                .filter(|&target| target != file);
            match target {
                Some(target) => {
                    imports.file(target);
                    let module = self.module_of(target);
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None if !spec.starts_with('.') => {
                    imports
                        .externals
                        .push(spec.split('/').next().unwrap_or(spec).to_owned());
                }
                None => {}
            }
        }
    }

    /// The file that an import path names.
    fn solidity_file(&self, file: u32, spec: &str) -> Option<u32> {
        let remappings = self.solidity_remappings.get_or_init(|| {
            self.input
                .files
                .iter()
                .enumerate()
                .filter(|(_, record)| {
                    let name = record.path.rsplit('/').next().unwrap_or(&record.path);
                    matches!(name, "remappings.txt" | "foundry.toml")
                })
                .filter_map(|(index, record)| {
                    let manifest = self.facts(index as u32)?.manifest.as_ref()?;
                    let dir = modules::parent_dir(&record.path);
                    Some(
                        manifest
                            .deps
                            .iter()
                            .map(move |(prefix, target)| (dir, prefix.as_str(), target.as_str())),
                    )
                })
                .flatten()
                .collect()
        });
        let path = &self.input.files[file as usize].path;
        // The project around the file decides, then the longest prefix.
        let around = |dir: &str| {
            dir.is_empty()
                || path
                    .strip_prefix(dir)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        let mut fitting: Vec<_> = remappings
            .iter()
            .filter(|(_, prefix, _)| spec.starts_with(prefix))
            .map(|&(dir, prefix, target)| {
                let project = around(dir).then_some(dir.len());
                (project, prefix.len(), dir, target)
            })
            .collect();
        fitting.sort_by_key(|&(project, prefix, ..)| std::cmp::Reverse((project, prefix)));
        fitting
            .into_iter()
            .find_map(|(_, prefix, dir, target)| {
                let path = format!("{dir}/{target}{}", &spec[prefix..]);
                self.path_index.get(normalize_path(&path).as_str()).copied()
            })
            .or_else(|| self.file_by_path(file, spec))
            .or_else(|| {
                ["lib/", "node_modules/"].iter().find_map(|base| {
                    self.path_index
                        .get(format!("{base}{spec}").as_str())
                        .copied()
                })
            })
    }

    /// `use m` makes the procedures of module `m` visible; `include` files likewise.
    fn fortran_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            let spec = import.spec.trim_matches(['"', '\'']);
            if spec.contains('.') {
                if let Some(target) = self
                    .file_by_path(file, spec)
                    .filter(|&target| target != file)
                {
                    imports.file(target);
                    let module = self.module_of(target);
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                continue;
            }
            let modules = self.module_symbols(spec, FileType::Fortran);
            if modules.is_empty() {
                imports.externals.push(spec.to_owned());
                continue;
            }
            for &module in &modules {
                let target = self.symbols[module as usize].file;
                if target != file {
                    imports.file(target);
                }
                let target_module = self.module_of(target);
                imports.globs.push(target_module);
                imports.modules.push(target_module);
            }
        }
    }

    /// `uses A, B`: units of the root become visible (case-insensitive); a form imports its
    /// unit by file name; other units are the runtime library or packages.
    fn pascal_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            imports.line = import.line;
            let unit = import.spec.trim_end_matches(".pas");
            let module = self
                .modules
                .get(&format!("pas:{}", unit.to_ascii_lowercase()));
            match module {
                Some(module) => {
                    if let Some(target) = self.modules.file_module.iter().position(|&m| m == module)
                    {
                        let target = target as u32;
                        if target != file {
                            imports.file(target);
                        }
                    }
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None => imports.externals.push(unit.to_owned()),
            }
        }
    }

    /// `(:use :x)` of the `defpackage` defining the file's package (in any file) makes package
    /// `x` visible (`:cl` is the language); ASDF `(:file "x")` components import `x.lisp`
    /// relative to the system file.
    fn lisp_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        let package = facts.package.as_deref().map(modules::lisp_package);
        let mut uses: Vec<&facts::Import> = Vec::new();
        if let Some(package) = &package {
            for (other, record) in self.input.files.iter().enumerate() {
                if record.file_type != Some(FileType::Lisp) {
                    continue;
                }
                let Some(other_facts) = self.facts(other as u32) else {
                    continue;
                };
                uses.extend(other_facts.imports.iter().filter(|import| {
                    import.alias.as_deref().map(modules::lisp_package).as_ref() == Some(package)
                }));
            }
        }
        for import in facts
            .imports
            .iter()
            .filter(|import| import.alias.is_none())
            .chain(uses)
        {
            imports.line = import.line;
            let spec = import.spec.trim_matches('"');
            if import.spec.starts_with('"')
                || self.input.files[file as usize].path.ends_with(".asd")
            {
                let path = format!("{spec}.lisp");
                if let Some(target) = self
                    .file_by_path(file, &path)
                    .filter(|&target| target != file)
                {
                    imports.file(target);
                }
                continue;
            }
            let package = modules::lisp_package(spec);
            if matches!(package.as_str(), "cl" | "common-lisp") {
                continue;
            }
            match self.modules.get(&format!("lisp:{package}")) {
                Some(module) => {
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None => imports.externals.push(package),
            }
        }
    }

    /// `module` symbols of a language named `name` (Julia, OCaml nested modules).
    fn module_symbols(&self, name: &str, file_type: FileType) -> Ids {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                let symbol = &self.symbols[symbol as usize];
                symbol.kind == SymKind::Mod && self.file_type(symbol.file) == Some(file_type)
            })
            .collect()
    }

    /// Julia `Util.check`, OCaml `Store.find` and `Repo.find` (file or nested module), R
    /// `pkg::f`: members of the named module; modules outside the root are external.
    fn module_qualified(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<Outcome> {
        let file_type = self.file_type(file)?;
        if !matches!(
            file_type,
            FileType::Julia | FileType::OCaml | FileType::R | FileType::Pascal | FileType::Lisp
        ) || imports.names.contains_key(qualifier)
        {
            return None;
        }
        // R `self$load()` and `account$pay()`: an object of a class, no package.
        if file_type == FileType::R
            && (matches!(qualifier, "self" | "super")
                || self
                    .binding(
                        file,
                        reference.scope,
                        qualifier,
                        reference.line,
                        reference.byte,
                    )
                    .is_some())
        {
            return None;
        }
        let name = reference.name.as_str();
        let last = qualifier.rsplit('.').next().unwrap_or(qualifier);
        let mut found: Ids = self
            .module_symbols(last, file_type)
            .iter()
            .flat_map(|&module| {
                self.by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(move |&member| self.symbols[member as usize].parent == module)
            })
            .collect();
        let module_key = match file_type {
            FileType::OCaml => Some(format!("ocaml:{last}")),
            FileType::Pascal => Some(format!("pas:{}", last.to_ascii_lowercase())),
            FileType::Lisp => Some(format!("lisp:{}", modules::lisp_package(qualifier))),
            FileType::R => self
                .r_package_dir(qualifier)
                .map(|dir| format!("dir:{dir}")),
            _ => None,
        };
        if found.is_empty()
            && let Some(module) = module_key.and_then(|key| self.modules.get(&key))
        {
            found = self.module_symbol(module, name, None);
        }
        if found.is_empty() && file_type == FileType::Julia && reference.kind != RefKind::Call {
            found = self.julia_member_type(file, imports, name, last);
        }
        if found.is_empty() {
            // `List.map`, `Base.println`, `dplyr::filter`: outside the root; a lowercase Julia
            // or OCaml qualifier is a value whose field is called.
            let module_like = match file_type {
                FileType::R | FileType::Lisp => true,
                // `FRows.Load`: a typed receiver, resolved by the member rules.
                FileType::Pascal => false,
                _ => qualifier.starts_with(|ch: char| ch.is_ascii_uppercase()),
            };
            return module_like.then_some(Outcome::External);
        }
        Some(pick_members(
            self,
            found,
            Confidence::Exact,
            reference.arity,
        ))
    }

    /// Elixir `Store.Repo.get` and Erlang `store_repo:get`: the module by its full name; a module
    /// outside the root (`Map`, `GenServer`, `maps`, `gen_server`) is external.
    fn beam_qualified(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Option<Outcome> {
        let stated = (self.file_type(file) == Some(FileType::Elixir))
            .then(|| self.elixir_stated(file, reference, qualifier))
            .flatten();
        let qualifier = stated.as_deref().unwrap_or(qualifier);
        match self.file_type(file) {
            // `:binary.match`: an Erlang module.
            Some(FileType::Elixir) if qualifier.starts_with(':') => Some(Outcome::External),
            Some(FileType::Elixir) if qualifier.starts_with(|ch: char| ch.is_ascii_uppercase()) => {
                if let Some(target) = imports.names.get(qualifier) {
                    // Behind `alias Shop.Store` the members of `Store` are found like others, but
                    // not what `use` writes into it.
                    let Target::Symbols(modules) = target else {
                        return None;
                    };
                    let &[module] = modules.as_slice() else {
                        return None;
                    };
                    if !self.members(module, &reference.name).is_empty() {
                        return None;
                    }
                    let (written, confidence) = self.elixir_written(module, &reference.name);
                    return (!written.is_empty())
                        .then(|| pick_members(self, written, confidence, reference.arity));
                }
                // `Conn.Utils.token(x)` behind `alias Plug.Conn`
                let full = qualifier.split_once('.').and_then(|(first, rest)| {
                    let Some(Target::Symbols(modules)) = imports.names.get(first) else {
                        return None;
                    };
                    Some(format!(
                        "{}.{rest}",
                        self.elixir_full_name(*modules.first()?)
                    ))
                });
                let modules = self.elixir_modules(full.as_deref().unwrap_or(qualifier), file);
                if modules.is_empty() {
                    return Some(Outcome::External);
                }
                let mut members: Ids = modules
                    .iter()
                    .flat_map(|&m| self.members(m, &reference.name))
                    .collect();
                let mut confidence = Confidence::Exact;
                if members.is_empty()
                    && let &[module] = modules.as_slice()
                {
                    (members, confidence) = self.elixir_written(module, &reference.name);
                }
                Some(pick_members(self, members, confidence, reference.arity))
            }
            Some(FileType::Erlang) => {
                let own;
                let qualifier = if qualifier == "?MODULE" {
                    let path = self.input.files[file as usize].path.as_str();
                    let name = path.rsplit('/').next().unwrap_or(path);
                    own = name.split('.').next().unwrap_or(name).to_owned();
                    &own
                } else {
                    qualifier.trim_matches('\'')
                };
                if !qualifier.starts_with(|ch: char| ch.is_ascii_lowercase()) {
                    // `Module:load()`: which module is known only when it runs.
                    return Some(Outcome::Unresolved);
                }
                let Some(module) = self.modules.get(&format!("erl:{qualifier}")) else {
                    return Some(Outcome::External);
                };
                // `-define(limit, 5)` is no function `limit`.
                let mut found = self.module_symbol(module, &reference.name, None);
                found.retain(|symbol| self.symbols[*symbol as usize].kind.is_callable());
                Some(pick_members(
                    self,
                    found,
                    Confidence::Exact,
                    reference.arity,
                ))
            }
            _ => None,
        }
    }

    /// File of a Dart URI relative to `file`; unknown packages are recorded as external.
    fn dart_target(&self, file: u32, spec: &str, imports: &mut Imports) -> Option<u32> {
        if spec.starts_with("dart:") {
            return None;
        }
        let target = match spec.strip_prefix("package:") {
            Some(rest) => {
                let (package, path) = rest.split_once('/').unwrap_or((rest, ""));
                match self.dart_library(package, path) {
                    Some(found) => Some(found),
                    None => {
                        imports.externals.push(package.to_owned());
                        None
                    }
                }
            }
            None => self.file_by_path(file, spec),
        };
        target.filter(|&target| target != file)
    }

    /// Package name of a Go module: the declared `package` of its non-test files.
    fn go_package_name(&self, module: u32) -> String {
        self.package_names[module as usize]
            .clone()
            .unwrap_or_else(|| {
                let key = &self.modules.modules[module as usize].key;
                key.rsplit('/').next().unwrap_or(key).to_owned()
            })
    }

    /// External dependency name of an unresolved Go import: the required module it belongs to,
    /// or `std:` for the standard library (no dot in the first path element).
    fn go_external(&self, spec: &str) -> String {
        let first = spec.split('/').next().unwrap_or(spec);
        if !first.contains('.') {
            return format!("std:{spec}");
        }
        let required = self
            .go_requires
            .iter()
            .find(|name| spec == name.as_str() || spec.starts_with(&format!("{name}/")));
        format!("ext:{}", required.map_or(spec, String::as_str))
    }

    /// A single-segment `use name;`: a workspace crate or an external crate.
    fn rust_root_segment(&self, file: u32, name: &str) -> Option<Target> {
        let _ = file;
        if let Some(module) = self.rust_crate_root(name) {
            return Some(Target::Module(module));
        }
        Some(Target::External(name.to_owned()))
    }

    fn rust_crate_root(&self, crate_name: &str) -> Option<u32> {
        self.modules.get(&format!("{crate_name}::"))
    }

    fn rust_child(&self, key: &str, name: &str) -> Option<u32> {
        let (crate_name, path) = key.split_once("::")?;
        let child = if path.is_empty() || path.contains('/') || path.starts_with("tests::") {
            format!("{crate_name}::{name}")
        } else {
            format!("{crate_name}::{path}::{name}")
        };
        self.modules.get(&child)
    }

    /// Top-level symbols named `name` in a module, optionally restricted by kind.
    fn module_symbol(&self, module: u32, name: &str, want: Option<fn(SymKind) -> bool>) -> Ids {
        let mut found: Ids = self
            .by_module
            .get(&(module, name))
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                want.is_none_or(|want| want(self.symbols[symbol as usize].kind))
                    && !self
                        .source_identity_of_symbol(symbol)
                        .is_some_and(|identity| {
                            identity.starts_with("js-expression:")
                                || identity.starts_with("ts-local:")
                        })
            })
            .collect();
        // .NET projects say which of several they see (`retain_seen`).
        let dotnet = found.first().is_some_and(|&symbol| {
            jvm::is_dotnet(self.file_type(self.symbols[symbol as usize].file))
        });
        if found.len() > 1 && !dotnet {
            let non_test: Ids = found
                .iter()
                .copied()
                .filter(|&s| !self.is_test(s))
                .collect();
            if !non_test.is_empty() {
                found = non_test;
            }
        }
        found
    }

    /// The visible modules that can have a name, in their order. A Dart file sees hundreds of
    /// libraries through one export; who declares the name tells which of them to ask.
    fn globs_with<'g>(
        &self,
        file: u32,
        globs: &'g [u32],
        named: Option<&Ids>,
    ) -> std::borrow::Cow<'g, [u32]> {
        const FEW: usize = 16;
        if globs.len() <= FEW || self.file_type(file) != Some(FileType::Dart) {
            return globs.into();
        }
        let modules = named
            .into_iter()
            .flatten()
            .map(|&symbol| self.module_of(self.symbols[symbol as usize].file));
        let mut places: Vec<usize> = modules
            .filter_map(|module| globs.iter().position(|&glob| glob == module))
            .collect();
        places.sort_unstable();
        places.dedup();
        places.into_iter().map(|at| globs[at]).collect()
    }

    /// Methods and associated items `name` of a type, including those of its supertypes.
    fn members(&self, type_symbol: u32, name: &str) -> Ids {
        if self.file_type(self.symbols[type_symbol as usize].file) == Some(FileType::Ruby) {
            return self.ruby_members(type_symbol, name);
        }
        let mut found = self.members_beside_aliases(type_symbol, name);
        if found.is_empty() {
            found = self.alias_members(type_symbol, name);
        }
        // A nested class has its methods by its full name.
        if found.is_empty()
            && self.symbols[type_symbol as usize].parent != NONE
            && let Some(parts) = self.dotnet_parts.get(&type_symbol)
        {
            let declared = parts.iter().map(|&part| self.declared_members(part, name));
            found = declared.flatten().collect();
        }
        if found.is_empty() && !self.dart_extensions.is_empty() {
            found = self.dart_added(type_symbol, name);
        }
        found.sort_unstable();
        found.dedup();
        if found.len() > 1
            && self.file_type(self.symbols[type_symbol as usize].file) == Some(FileType::Rust)
        {
            self.rust_prefer_inherent(&mut found);
        }
        found
    }

    /// [`Self::members`] without what the type is an alias of.
    fn members_beside_aliases(&self, type_symbol: u32, name: &str) -> Ids {
        let mut found = self.members_direct(type_symbol, name);
        // Zig `const Names = Map(u8);` has the members of `Map`.
        if found.is_empty()
            && self.symbols[type_symbol as usize].kind == SymKind::Alias
            && let file = self.symbols[type_symbol as usize].file
            && self.file_type(file) == Some(FileType::Zig)
            && let Some(written) = self.returns.get(&type_symbol)
            && let Some((types, _)) = self.resolve_type(file, None, None, written)
        {
            for target in types {
                if self.symbols[target as usize].kind != SymKind::Alias {
                    found.extend(self.members_direct(target, name));
                }
            }
        }
        if found.is_empty()
            && self.symbols[type_symbol as usize].kind == SymKind::Alias
            && self.file_type(self.symbols[type_symbol as usize].file) == Some(FileType::Cpp)
        {
            for target in self.cpp_alias_targets(type_symbol) {
                if target != type_symbol && self.symbols[target as usize].kind != SymKind::Alias {
                    found.extend(self.members(target, name));
                }
            }
        }
        if self.file_type(self.symbols[type_symbol as usize].file) == Some(FileType::Php) {
            return self.php_members(type_symbol, name, found);
        }
        if found.is_empty() {
            if self.file_type(self.symbols[type_symbol as usize].file) == Some(FileType::Python) {
                found = self.python_inherited(type_symbol, name);
            } else if self.file_type(self.symbols[type_symbol as usize].file) == Some(FileType::Go)
            {
                // A declared field shadows every promoted member; otherwise the
                // shallowest unique embedding depth decides (`go.rs`).
                if !self.field_names.contains(&(type_symbol, name)) {
                    found = self.go_promoted_ids(type_symbol, name);
                }
            } else {
                let supertypes = if self.interface_canonical.contains_key(&type_symbol) {
                    self.interface_ancestors(type_symbol)
                        .into_iter()
                        .skip(1)
                        .collect()
                } else {
                    self.supertypes
                        .get(&type_symbol)
                        .cloned()
                        .unwrap_or_default()
                };
                // The nearest level that declares the member wins.
                let mut visited: Ids = smallvec::smallvec![type_symbol];
                let mut level = supertypes;
                while found.is_empty() && !level.is_empty() {
                    let mut next = Ids::new();
                    for supertype in level {
                        if visited.contains(&supertype) {
                            continue;
                        }
                        visited.push(supertype);
                        found.extend(self.members_direct(supertype, name));
                        next.extend(
                            self.supertypes
                                .get(&supertype)
                                .into_iter()
                                .flatten()
                                .copied(),
                        );
                    }
                    // A class or trait answers before the interface beside it.
                    let stated = |member: &u32| {
                        let parent = self.symbols[*member as usize].parent;
                        parent != NONE && self.symbols[parent as usize].kind == SymKind::Iface
                    };
                    if found.iter().any(stated) && !found.iter().all(stated) {
                        found.retain(|member| !stated(member));
                    }
                    level = next;
                }
            }
        }
        found
    }

    /// Members reached through `type Range = Match;` or `type Client = Base & Extra`.
    fn alias_members(&self, symbol: u32, name: &str) -> Ids {
        let mut found = Ids::new();
        // Aliases can name each other in a circle.
        let mut aliases: Ids = smallvec::smallvec![symbol];
        let mut cursor = 0;
        while cursor < aliases.len() {
            for target in self.alias_targets(aliases[cursor]) {
                if aliases.contains(&target) {
                    continue;
                }
                let members = self.members_beside_aliases(target, name);
                if members.is_empty() {
                    aliases.push(target);
                }
                found.extend(members);
            }
            cursor += 1;
        }
        found
    }

    /// Named types that an alias of Rust, Swift, TypeScript or a language of the C family stands
    /// for.
    fn alias_targets(&self, symbol: u32) -> Ids {
        let record = &self.symbols[symbol as usize];
        if self.file_type(record.file) == Some(FileType::Dart) {
            return self.dart_extends(symbol);
        }
        if record.kind != SymKind::Alias {
            return Ids::new();
        }
        let typescript = match self.file_type(record.file) {
            Some(FileType::Swift) => {
                let Some(_guard) = DepthGuard::enter() else {
                    return Ids::new();
                };
                return self.swift_alias_targets(symbol);
            }
            Some(FileType::Rust) => false,
            Some(FileType::TypeScript) => true,
            // `typedef struct row row_t, *row_p;`
            language if cfamily::is_cfamily(language) => {
                let Some(_guard) = DepthGuard::enter() else {
                    return Ids::new();
                };
                let mut targets = self.cpp_alias_targets(symbol);
                targets.retain(|target| *target != symbol);
                return targets;
            }
            _ => return Ids::new(),
        };
        let Some(_guard) = DepthGuard::enter() else {
            return Ids::new();
        };
        let targets: smallvec::SmallVec<[String; 2]> = if typescript {
            crate::domain::typescript_text::alias_targets(&record.signature)
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            let Some((_, aliased)) = record.signature.split_once('=') else {
                return Ids::new();
            };
            smallvec::smallvec![crate::extract::engine::type_name(
                aliased.trim().trim_end_matches(';')
            )]
        };
        let scope = typescript.then(|| symbol - self.base[record.file as usize]);
        targets
            .iter()
            .filter_map(|target| self.resolve_type(record.file, None, scope, target))
            .flat_map(|(types, _)| types)
            .filter(|&target| target != symbol)
            .collect()
    }

    /// The type, what it is an alias of, and its supertypes, nearest first.
    fn declaring_types(&self, type_symbol: u32) -> Ids {
        let mut types: Ids = smallvec::smallvec![type_symbol];
        // A `partial` class can have hundreds of parts.
        let mut seen: HashSet<u32> = HashSet::default();
        let mut cursor = 0;
        while cursor < types.len() {
            let current = types[cursor];
            let parents = self.supertypes.get(&current).into_iter().flatten().copied();
            let user = self.php_trait_user(current);
            let above = self.alias_targets(current).into_iter().chain(parents);
            for parent in above.chain(user) {
                if !types.contains(&parent) {
                    types.push(parent);
                }
            }
            if let Some(parts) = self.dotnet_parts.get(&current)
                && seen.insert(parts[0])
            {
                types.extend(parts.iter().copied().filter(|&part| part != current));
            }
            cursor += 1;
        }
        types
    }

    /// The locally verified interface group may have a transitive, multi-base hierarchy.
    fn interface_ancestors(&self, type_symbol: u32) -> Ids {
        let mut ancestors = vec![type_symbol];
        let mut visited = HashSet::default();
        visited.insert(type_symbol);
        let mut cursor = 0;
        while cursor < ancestors.len() {
            for &parent in self
                .supertypes
                .get(&ancestors[cursor])
                .into_iter()
                .flatten()
            {
                if visited.insert(parent) {
                    ancestors.push(parent);
                }
            }
            cursor += 1;
        }
        ancestors.into()
    }

    /// Whether [`Self::members_direct`] of the type has `method`.
    fn is_member_direct(&self, type_symbol: u32, method: u32) -> bool {
        let owner = &self.symbols[type_symbol as usize];
        let name = self.symbols[method as usize].name.as_str();
        if self.file_type(owner.file) != Some(FileType::Rust) || owner.kind == SymKind::Mod {
            return self.members_direct(type_symbol, name).contains(&method);
        }
        // Many types of one name (`struct Print` in every function) need one owner checked.
        let scope = self.scope_ids[self.module_of(owner.file) as usize];
        self.methods
            .get(&(scope, owner.name.as_str(), name))
            .is_some_and(|methods| methods.contains(&method))
            && self.rust_impl_owner(type_symbol, method).is_some()
    }

    fn members_direct(&self, type_symbol: u32, name: &str) -> Ids {
        let symbol = &self.symbols[type_symbol as usize];
        if symbol.kind == SymKind::Mod {
            // Module blocks (Julia, OCaml): every symbol declared in the body.
            return self
                .by_name
                .get(name)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&member| self.symbols[member as usize].parent == type_symbol)
                .collect();
        }
        if jvm::is_jvm(self.file_type(symbol.file))
            || self.file_type(symbol.file) == Some(FileType::Python)
        {
            return self.declared_members(type_symbol, name);
        }
        if jvm::is_dotnet(self.file_type(symbol.file)) {
            // Partial types: every part of the same name and nesting contributes members, but
            // `Handler<A>` is no part of `Handler<A, B>`.
            let module = self.module_of(symbol.file);
            let count = |class: u32| self.type_parameter_count(class);
            let own = count(type_symbol);
            let parts = self
                .types
                .get(&(module, symbol.name.as_str()))
                .cloned()
                .unwrap_or_default();
            let mut found: Ids = parts
                .iter()
                .filter(|&&part| {
                    part == type_symbol
                        || self.symbols[part as usize].parent == NONE
                            && self
                                .dotnet_projects
                                .same(symbol.file, self.symbols[part as usize].file)
                            && count(part) == own
                })
                .flat_map(|&part| self.declared_members(part, name))
                .collect();
            if found.is_empty() {
                found = self.declared_members(type_symbol, name);
            }
            return found;
        }
        let scope = self.scope_ids[self.module_of(symbol.file) as usize];
        let methods = self
            .methods
            .get(&(scope, symbol.name.as_str(), name))
            .cloned()
            .unwrap_or_default();
        // `Cell` of one Swift type has nothing of the `Cell` in another one.
        if self.file_type(symbol.file) == Some(FileType::Swift) {
            let own = methods
                .into_iter()
                .filter(|&method| self.swift_member_of(type_symbol, method));
            #[cfg(feature = "lang-swift")]
            let own = own.chain(self.swift_from_modules(type_symbol, name));
            return own.collect();
        }
        // A Dart class has one declaration, whatever other libraries call theirs.
        // A Zig function belongs to the container it stands in.
        if matches!(
            self.file_type(symbol.file),
            Some(FileType::Dart | FileType::Zig)
        ) {
            return methods
                .into_iter()
                .filter(|&method| self.symbols[method as usize].parent == type_symbol)
                .collect();
        }
        if self.file_type(symbol.file) == Some(FileType::Rust) {
            let mut direct = Ids::new();
            let mut shared = Ids::new();
            for method in methods {
                match self.rust_impl_owner(type_symbol, method) {
                    Some(rust::ImplOwner::Direct) => direct.push(method),
                    Some(rust::ImplOwner::Shared) => shared.push(method),
                    None => {}
                }
            }
            // Sharing a declaration does not choose between overloads
            // such as IntoIterator for Row and for &Row.
            if direct.is_empty() && shared.len() == 1 {
                return shared;
            }
            return direct;
        }
        if cfamily::is_cfamily(self.file_type(symbol.file)) {
            // C++ nested and local classes can share a simple name (`Handler` inside a test
            // function versus `WriteBatch::Handler`): only methods owned by this type match.
            let wanted_owner = self.type_chain_name(type_symbol);
            // What a class in a function has stands in its body.
            let inside = self.is_local_class(type_symbol);
            #[allow(unused_mut, reason = "narrowed for C++ alone")]
            let mut owned: Ids = methods
                .into_iter()
                .filter(|&method| {
                    let class = self.symbols[method as usize].parent;
                    class == type_symbol || !inside && !self.is_local_class(class)
                })
                .filter(|&method| {
                    #[cfg(feature = "lang-cpp")]
                    if self.cpp_of_twin(type_symbol, method) {
                        return false;
                    }
                    let owner = self.owner_name(method);
                    #[cfg(feature = "lang-cpp")]
                    if self.cpp_defines(type_symbol, method, &owner) {
                        return true;
                    }
                    owner == wanted_owner
                })
                .collect();
            #[cfg(feature = "lang-cpp")]
            self.cpp_retain_space(type_symbol, &mut owned);
            return owned;
        }
        if self.file_type(symbol.file) != Some(FileType::TypeScript) {
            return methods;
        }
        let owner = self.canonical_interface(type_symbol);
        let candidates: HashSet<_> = if methods
            .iter()
            .any(|&method| self.symbols[method as usize].parent == NONE)
        {
            self.types
                .get(&(self.module_of(symbol.file), symbol.name.as_str()))
                .into_iter()
                .flatten()
                .map(|&candidate| self.canonical_interface(candidate))
                .collect()
        } else {
            HashSet::default()
        };
        methods
            .into_iter()
            .filter(|&method| {
                let parent = self.symbols[method as usize].parent;
                if parent == NONE {
                    return candidates.len() == 1 && candidates.contains(&owner);
                }
                self.canonical_interface(parent) == owner
            })
            .collect()
    }

    /// Nested classes can share a simple name. Keep the declaring identity through
    /// constructor and method lookup, including Python's `self.Inner().method()`.
    fn declared_members(&self, type_symbol: u32, name: &str) -> Ids {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&member| {
                let symbol = &self.symbols[member as usize];
                symbol.parent == type_symbol
                    && (symbol.kind.is_callable()
                        || matches!(symbol.kind, SymKind::Const | SymKind::Var)
                        || (symbol.kind == SymKind::Class
                            && self.file_type(symbol.file) == Some(FileType::Python)))
            })
            .collect()
    }

    /// Resolves a type name as written in `file` (`T`, `pkg.T`, `a::b::T`, `Self`). A file asks
    /// for the same few types at most of its references.
    fn resolve_type(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        name: &str,
    ) -> Option<(Ids, Confidence)> {
        // Imports narrowed for one place give answers for that place only.
        let own = imports.is_none_or(|imports| {
            let whole = self.file_imports.get(file as usize);
            whole.is_some_and(|whole| std::ptr::eq(whole, imports))
        });
        let resolved = || {
            let (types, confidence) = self.resolve_type_name(file, imports, scope, name)?;
            // `Handler` can be `Handler<A>` or `Handler<A, B>`.
            let open = types.len() > 1
                && jvm::is_dotnet(self.file_type(file))
                && self.of_several_counts(&types);
            let confidence = if open {
                Confidence::Inferred
            } else {
                confidence
            };
            Some((types, confidence))
        };
        if !own || !RESOLVING.get() {
            return resolved();
        }
        known::text_remembered(&NAMED_TYPES, (file, scope.unwrap_or(NONE)), name, resolved)
    }

    fn resolve_type_name(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        name: &str,
    ) -> Option<(Ids, Confidence)> {
        if name.starts_with(facts::HANDED_PREFIX) {
            return self
                .handed_value(file, scope, name)
                .map(|types| (types, Confidence::Inferred));
        }
        if let Some(documented) = name.strip_prefix(facts::JSDOC_TYPE_PREFIX) {
            return self.documented_type(file, imports, scope, documented);
        }
        // `global::Shop.Row` of C#
        let name = name.strip_prefix("global::").unwrap_or(name);
        // A type kept with its arguments is found by its own name.
        let container = name.strip_prefix(facts::FULL_TYPE_PREFIX).map(|text| {
            // `Box<Row>` and `Result<Row>` are types of their own in TypeScript.
            #[cfg(feature = "lang-typescript")]
            if self.is_ecmascript(file)
                && let Some(name) = crate::domain::typescript_text::plain_name(text)
            {
                return name.to_owned();
            }
            crate::extract::engine::type_name(text)
        });
        #[cfg(feature = "lang-typescript")]
        if container.is_some()
            && let Some(types) = self.kept_type(file, scope, name)
        {
            return (!types.is_empty()).then_some((types, Confidence::Exact));
        }
        let written = name;
        let name = container.as_deref().unwrap_or(name);
        if self.file_type(file) == Some(FileType::Ruby) {
            if let Some(found) = self.ruby_constant(file, scope, name) {
                return Some((found, Confidence::Exact));
            }
            if self.ruby_of_scripts(file, name) {
                return None;
            }
        }
        if self.file_type(file) == Some(FileType::Zig)
            && let Some(mut found) = self.zig_type(file, scope, name)
        {
            found.retain(|symbol| self.symbols[*symbol as usize].kind.is_type());
            if !found.is_empty() {
                return Some((found, Confidence::Exact));
            }
        }
        if self.file_type(file) == Some(FileType::Dart)
            && let Some((alias, last)) = name.split_once('.')
            && let Some(mut found) = self.dart_alias_member(file, alias, last)
        {
            found.retain(|symbol| self.symbols[*symbol as usize].kind.is_type());
            return (!found.is_empty()).then_some((found, Confidence::Exact));
        }
        // Forward declarations (Pascal `TCore = class;`, C `struct s;` prototypes) stand for the
        // definition next to them.
        self.resolve_type_candidates(file, imports, scope, name)
            .or_else(|| self.inherited_type(file, scope, name))
            .or_else(|| self.module_type(file, name))
            .or_else(|| self.julia_package_type(file, imports, name))
            .map(|(mut types, confidence)| {
                let declared = |s: &u32| self.symbols[*s as usize].flags & FLAG_DECLARATION != 0;
                if types.iter().any(declared) && !types.iter().all(declared) {
                    types.retain(|s| !declared(s));
                }
                #[cfg(feature = "lang-cpp")]
                self.cpp_retain_visible(file, scope, name, &mut types);
                if types.len() > 1 && jvm::is_dotnet(self.file_type(file)) {
                    self.retain_seen(file, &mut types);
                    // The type arguments that a type is written with choose `Handler<A, B>`.
                    if container.is_some() {
                        let count = crate::domain::type_text::parts(written).1.len();
                        let fits = |class: &u32| self.type_parameter_count(*class) == count;
                        if types.iter().any(fits) {
                            types.retain(|class| fits(class));
                        }
                    }
                }
                (types, confidence)
            })
    }

    /// `new Stopped()` where a class above the enclosing one declares the nested `Stopped`.
    fn inherited_type(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
    ) -> Option<(Ids, Confidence)> {
        if !jvm::is_class_based(self.file_type(file)) || self.supertypes.is_empty() {
            return None;
        }
        let nested: Ids = self
            .types_by_name
            .get(name)?
            .iter()
            .copied()
            .filter(|&symbol| self.symbols[symbol as usize].parent != NONE)
            .collect();
        if nested.is_empty() {
            return None;
        }
        let base = self.base[file as usize];
        let mut above: Vec<u32> = scope_chain(self.facts(file)?, scope)
            .map(|local| base + local)
            .filter(|&symbol| self.symbols[symbol as usize].kind.is_type())
            .collect();
        above.extend(self.static_usings(file));
        for class in above.clone() {
            above.extend(
                self.dotnet_parts
                    .get(&class)
                    .into_iter()
                    .flat_map(|it| it.iter()),
            );
        }
        let mut at = 0;
        while at < above.len() {
            let class = above[at];
            at += 1;
            let found: Ids = nested
                .iter()
                .copied()
                .filter(|&symbol| self.symbols[symbol as usize].parent == class)
                .collect();
            if !found.is_empty() {
                return Some((found, Confidence::Exact));
            }
            for &parent in self.supertypes.get(&class).into_iter().flatten() {
                if !above.contains(&parent) {
                    above.push(parent);
                }
            }
        }
        None
    }

    /// A `type` item of an `impl` or trait.
    fn rust_associated_type(&self, symbol: u32) -> bool {
        let record = &self.symbols[symbol as usize];
        let local = (symbol - self.base[record.file as usize]) as usize;
        record.kind == SymKind::Alias
            && self
                .facts(record.file)
                .and_then(|facts| facts.symbols.get(local))
                .is_some_and(|symbol| !symbol.owner.is_empty())
    }

    fn resolve_type_candidates(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        name: &str,
    ) -> Option<(Ids, Confidence)> {
        let imports = imports.or_else(|| self.file_imports.get(file as usize));
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        if name == "Self" || name == "self" {
            return self
                .owner_type(file, scope)
                .map(|types| (types, Confidence::Exact));
        }
        if self.file_type(file) == Some(FileType::Swift)
            && let Some(bounds) = self.swift_bounds(file, scope, name)
        {
            // A type parameter hides every type of its name and has what its constraints have.
            let types: Ids = bounds
                .iter()
                .filter_map(|(bound, home)| self.resolve_type(*home, None, None, bound))
                .flat_map(|(types, _)| types)
                .collect();
            return (!types.is_empty()).then_some((types, Confidence::Exact));
        }
        // `this.suite = new exports.Suite()`
        if self.is_ecmascript(file)
            && let Some(exported) = name
                .strip_prefix("module.exports.")
                .or_else(|| name.strip_prefix("exports."))
        {
            let types = self.js_exported(self.module_of(file), exported);
            return (!types.is_empty()).then_some((types, Confidence::Exact));
        }
        #[cfg(feature = "lang-typescript")]
        if self.file_type(file) == Some(FileType::TypeScript)
            && let Some(bound) = self.typescript_bound(file, scope, name)
        {
            return bound.map(|types| (types, Confidence::Exact));
        }
        if self.file_type(file) == Some(FileType::Swift)
            && let Some((home, rest)) = self.swift_module_path(file, scope, name)
        {
            return self.resolve_type(home, None, None, rest);
        }
        if self.file_type(file) == Some(FileType::Swift)
            && scope.is_some()
            && self
                .types_by_name
                .get(name)
                .is_some_and(|named| named.len() > 1)
        {
            // What the types around a place declare hides the types of the module, also in an
            // extension of another file.
            let nested = self.swift_nested(&self.swift_around(file, scope), name);
            if !nested.is_empty() {
                return Some((nested, Confidence::Exact));
            }
        }
        if name.starts_with('\\') && self.file_type(file) == Some(FileType::Php) {
            let mut types = self.php_absolute(file, name);
            types.retain(|symbol| self.symbols[*symbol as usize].kind.is_type());
            return (!types.is_empty()).then_some((types, Confidence::Exact));
        }
        let module = self.module_of(file);
        // C-family nested types are visible unqualified only inside their enclosing type
        // (`SkipList<K,C>::Iterator` is not `leveldb::Iterator` in an unrelated file).
        let cfamily = cfamily::is_cfamily(self.file_type(file));
        let (scope_types, scope_owner): (Vec<u32>, Option<String>) = if cfamily {
            self.facts(file)
                .map(|facts| {
                    let types: Vec<u32> = scope_chain(facts, scope)
                        .map(|local| self.base[file as usize] + local)
                        .collect();
                    let owner = scope_chain(facts, scope).find_map(|local| {
                        let symbol = facts.symbols.get(local as usize)?;
                        (!symbol.owner.is_empty()).then(|| symbol.owner.to_string())
                    });
                    (types, owner)
                })
                .unwrap_or_default()
        } else {
            (Vec::new(), None)
        };
        let swift = self.file_type(file) == Some(FileType::Swift);
        let rust = self.file_type(file) == Some(FileType::Rust);
        let closed = rust.then(|| self.rust_closed_module(file, scope)).flatten();
        let nested_visible = |symbol: u32| {
            if closed.is_some_and(|module| !self.declared_inside(symbol, module)) {
                return false;
            }
            // A bare name never reaches an associated type (`Self::Error`): `I` is a generic
            // parameter, `Error` the type in scope.
            if rust && self.rust_associated_type(symbol) {
                return false;
            }
            // An inline module's private type cannot hide a type imported by its parent.
            if rust
                && let Some(local) = scope
                && let Some(module) = self.rust_item_module(file, symbol)
                && !self.declared_inside(self.base[file as usize] + local, module)
                && imports.is_some_and(|imports| imports.names.contains_key(name))
            {
                return false;
            }
            if swift {
                return self.swift_visible_type(file, scope, symbol);
            }
            if !cfamily {
                return true;
            }
            let Some(record) = self.symbols.get(symbol as usize) else {
                return true;
            };
            if record.parent == NONE {
                return true;
            }
            let around = self.symbols[record.parent as usize].kind;
            if !around.is_type() {
                // A class in a function has its name there alone.
                return !around.is_callable() || scope_types.contains(&record.parent);
            }
            if scope_types.contains(&record.parent) {
                return true;
            }
            scope_owner.as_deref().is_some_and(|owner| {
                let chain = self.type_chain_name(record.parent);
                chain == owner || owner.ends_with(&format!("::{chain}"))
            })
        };
        // JVM and .NET nested types are visible by simple name only inside their enclosing
        // type; another class's nested type never shadows a package type or an external import.
        let class_nested_visible = |symbol: u32| {
            if !jvm::is_class_based(self.file_type(file)) {
                return true;
            }
            let Some(record) = self.symbols.get(symbol as usize) else {
                return true;
            };
            if record.parent == NONE {
                return true;
            }
            // Every part of a `partial` class sees what the other ones declare.
            let parts = self.dotnet_parts.get(&record.parent);
            (record.file == file || parts.is_some())
                && self.facts(file).is_some_and(|facts| {
                    let base = self.base[file as usize];
                    scope_chain(facts, scope).any(|local| {
                        base + local == record.parent
                            || parts.is_some_and(|parts| parts.contains(&(base + local)))
                    })
                })
        };
        if let Some((qualifier, last)) = split_qualified(name) {
            let found = self
                .qualified_symbols(file, imports, scope, qualifier, last)
                .unwrap_or_default();
            let mut types: Ids = found
                .into_iter()
                .filter(|&s| self.symbols[s as usize].kind.is_type())
                .collect();
            if types.is_empty() {
                // Nested type `Outer.Inner`.
                types = self.nested_types(file, imports, scope, qualifier, last);
            }
            if types.is_empty()
                && let Some(mut found) =
                    self.typescript_global_member(file, imports, qualifier, last)
            {
                found.retain(|symbol| self.symbols[*symbol as usize].kind.is_type());
                return (!found.is_empty()).then_some((found, Confidence::Inferred));
            }
            return (!types.is_empty()).then_some((types, Confidence::Exact));
        }
        if let Some(facts) = self.facts(file) {
            if self.file_type(file) == Some(FileType::TypeScript) {
                if !matches!(
                    facts.source_identity(SourceIdentityKind::TypeScriptScope, 0),
                    Some("clear" | "augmentation" | "augmentations")
                ) {
                    return None;
                }
                let chain: smallvec::SmallVec<[u32; 8]> = scope_chain(facts, scope).collect();
                // Inside an ambient block its own declarations hide those of the file.
                let in_ambient = chain
                    .last()
                    .is_some_and(|&outer| typescript_ambient(facts, outer).is_some());
                if in_ambient
                    && self
                        .named_symbols(file, facts, name)
                        .any(|(local, symbol)| {
                            *symbol.name == *name
                                && typescript_ambient(facts, local as u32).is_some()
                        })
                {
                    return None;
                }
                if chain.iter().any(|&scope| {
                    facts
                        .symbols
                        .get(scope as usize)
                        .is_some_and(|symbol| typescript_generic_parameter_may_shadow(symbol, name))
                }) {
                    return None;
                }
                for parent in chain.iter().copied().map(Some).chain(std::iter::once(None)) {
                    let mut local: Ids = self
                        .named_symbols(file, facts, name)
                        .filter(|(local, symbol)| {
                            symbol.parent == parent
                                && *symbol.name == *name
                                && symbol.kind().is_type()
                                && !typescript_hidden(facts, *local as u32, name, imports)
                        })
                        .map(|(local, _)| {
                            self.canonical_interface(self.base[file as usize] + local as u32)
                        })
                        .collect();
                    local.sort_unstable();
                    local.dedup();
                    if !local.is_empty() {
                        return Some((local, Confidence::Exact));
                    }
                }
            } else {
                let mut local: Ids = self
                    .named_symbols(file, facts, name)
                    .filter(|(_, symbol)| *symbol.name == *name && symbol.kind().is_type())
                    .filter(|(local, _)| nested_visible(self.base[file as usize] + *local as u32))
                    .filter(|(local, _)| {
                        class_nested_visible(self.base[file as usize] + *local as u32)
                    })
                    .map(|(local, _)| {
                        self.canonical_interface(self.base[file as usize] + local as u32)
                    })
                    .collect();
                local.sort_unstable();
                local.dedup();
                if !local.is_empty() {
                    return Some((local, Confidence::Exact));
                }
            }
        }
        // A receiver can be named differently from its declared type. Resolve the
        // type alias in the declaring scope even if the receiver had no competing import.
        let imported = imports.and_then(|imports| {
            if let Some(lines) = imports
                .rust_names
                .as_ref()
                .and_then(|names| names.get(name))
            {
                let line = self.facts(file)?.symbols.get(scope? as usize)?.line;
                return self.rust_use_at(file, lines, line);
            }
            imports.names.get(name)
        });
        if let Some(Target::Symbols(symbols)) = imported {
            let types: Ids = symbols
                .iter()
                .copied()
                .filter(|&s| {
                    let symbol = &self.symbols[s as usize];
                    symbol.kind.is_type()
                        && (self.file_type(file) != Some(FileType::TypeScript)
                            || (symbol.exported && !self.ambient_declaration(s)))
                })
                .collect();
            if !types.is_empty() {
                return Some((types, Confidence::Exact));
            }
        }
        // An import from outside shadows every wider fallback in that file: `use tree_sitter::Node`
        // and `const Config = require('@npmcli/config')` name the external type, never a project
        // type found by its bare name. In Python it can also be the package around the root.
        let language = self.file_type(file);
        if (matches!(language, Some(FileType::Rust | FileType::JavaScript))
            || jvm::is_class_based(language))
            && matches!(imported, Some(Target::External(_)))
        {
            return None;
        }
        if self.file_type(file) == Some(FileType::JavaScript)
            && let Some(function) = self.js_constructor(file, imported, name)
        {
            return Some((smallvec::smallvec![function], Confidence::Exact));
        }
        if let Some(types) = self.types.get(&(module, name)) {
            let visible: Vec<_> = types
                .iter()
                .copied()
                .filter(|&symbol| nested_visible(symbol))
                .filter(|&symbol| class_nested_visible(symbol))
                .filter(|&symbol| !swift || !self.swift_hidden(file, symbol))
                .filter(|&symbol| {
                    self.file_type(file) != Some(FileType::TypeScript)
                        || (self.symbols[symbol as usize].parent == NONE
                            && !self.ambient_declaration(symbol)
                            && self
                                .facts(self.symbols[symbol as usize].file)
                                .and_then(|facts| {
                                    facts.source_identity(SourceIdentityKind::TypeScriptScope, 0)
                                })
                                .is_some_and(|scope| {
                                    matches!(scope, "clear" | "augmentation" | "augmentations")
                                }))
                })
                .collect();
            if !visible.is_empty() {
                return Some((visible.into(), Confidence::Exact));
            }
        }
        if let Some(imports) = imports {
            let named = self.types_by_name.get(name);
            for &glob in self.globs_with(file, &imports.globs, named).iter() {
                if let Some(types) = self.types.get(&(glob, name)) {
                    let visible: Vec<_> = types
                        .iter()
                        .copied()
                        .filter(|&symbol| nested_visible(symbol))
                        .filter(|&symbol| class_nested_visible(symbol))
                        .filter(|&symbol| !swift || !self.swift_hidden(file, symbol))
                        .filter(|&symbol| {
                            self.file_type(file) != Some(FileType::TypeScript)
                                || (self.symbols[symbol as usize].parent == NONE
                                    && self.symbols[symbol as usize].exported
                                    && !self.ambient_declaration(symbol))
                        })
                        .collect();
                    if !visible.is_empty() {
                        return Some((visible.into(), Confidence::Exact));
                    }
                }
            }
        }
        // TypeScript and JVM types are not made visible by unrelated root-wide declarations.
        if self.file_type(file) == Some(FileType::TypeScript)
            || jvm::is_class_based(self.file_type(file))
        {
            return None;
        }
        let candidates: Ids = self
            .types_by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&s| nested_visible(s))
            .filter(|&s| !swift || !self.swift_hidden(file, s))
            .filter(|&s| {
                self.file_type(file) != Some(FileType::Rust)
                    || self.file_type(self.symbols[s as usize].file) == Some(FileType::Rust)
            })
            .collect();
        // The program does not know what only its tests declare.
        let own =
            self.input.files[file as usize].role == Role::Test || self.caller_is_test(file, scope);
        unique(&candidates, |s| self.is_test(s))
            .filter(|&symbol| own || !self.is_test(symbol))
            .map(|symbol| (smallvec::smallvec![symbol], Confidence::Inferred))
    }

    /// Types `name` declared inside the type `outer`.
    fn nested_types(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        outer: &str,
        name: &str,
    ) -> Ids {
        let Some((mut outers, _)) = self.resolve_type(file, imports, scope, outer) else {
            return Ids::new();
        };
        if self.file_type(file) == Some(FileType::Swift) {
            return self.swift_nested(&outers, name);
        }
        if cfamily::is_cfamily(self.file_type(file)) {
            let aliases: Vec<u32> = outers
                .iter()
                .copied()
                .filter(|&symbol| self.symbols[symbol as usize].kind == SymKind::Alias)
                .collect();
            for alias in aliases {
                outers.extend(self.cpp_alias_targets(alias));
            }
            outers.sort_unstable();
            outers.dedup();
        }
        self.types_inside(&outers, name).unwrap_or_default()
    }

    fn cpp_alias_targets(&self, alias: u32) -> Ids {
        let symbol = &self.symbols[alias as usize];
        if !cfamily::is_cfamily(self.file_type(symbol.file)) {
            return Ids::new();
        }
        let signature = symbol.signature.as_ref();
        let target = if let Some(rest) = signature.strip_prefix("typedef ") {
            let mut words = rest.split_whitespace();
            let mut target = words.next();
            while target.is_some_and(|word| {
                matches!(word, "const" | "volatile" | "struct" | "class" | "union")
            }) {
                target = words.next();
            }
            target
        } else if let Some(index) = signature.find('=') {
            signature[index + 1..].split_whitespace().next()
        } else {
            None
        };
        let Some(target) = target
            .and_then(|target| target.split('<').next())
            .map(str::trim)
            .filter(|target| !target.is_empty())
        else {
            return Ids::new();
        };
        let imports = self.imports(symbol.file);
        let local = alias.checked_sub(self.base[symbol.file as usize]);
        self.resolve_type(symbol.file, Some(&imports), local, target)
            .map(|(types, _)| types)
            .unwrap_or_default()
    }

    /// Module tables: Lua `array2d.reshape(...)` and `self:read()` name functions this file
    /// defines as `function array2d.reshape` and `function SR:read`; JavaScript `app.render()`
    /// and `this.enabled()` name `app.render = function` and `app.enabled = function` (for
    /// `self`/`this`, the table of the enclosing member function).
    fn lua_table_member(&self, file: u32, reference: &Ref, qualifier: &str) -> Option<Outcome> {
        let owner_of: for<'s> fn(&'s str, &str) -> Option<(&'s str, char)> =
            match self.file_type(file) {
                Some(FileType::Lua) => lua_owner,
                Some(FileType::JavaScript | FileType::TypeScript) => js_owner,
                _ => return None,
            };
        if !is_identifier(qualifier) {
            return None;
        }
        let facts = self.facts(file)?;
        let base = self.base[file as usize];
        // An object literal of this file: `const config = { total() {} }`, `config.total()`.
        if let Some(object) = self
            .named_symbols(file, facts, qualifier)
            .find(|(_, symbol)| symbol.parent.is_none() && *symbol.name == *qualifier)
            .map(|(local, _)| local)
        {
            let members: Ids = self
                .named_symbols(file, facts, &reference.name)
                .filter(|(_, symbol)| {
                    symbol.parent == Some(object as u32)
                        && *symbol.name == *reference.name
                        && symbol.kind() != SymKind::Option
                })
                .map(|(local, _)| base + local as u32)
                .collect();
            if !members.is_empty() {
                return Some(pick_members(
                    self,
                    members,
                    Confidence::Exact,
                    reference.arity,
                ));
            }
        }
        let table = if matches!(qualifier, "self" | "this") {
            let mut scope = reference.scope;
            let mut owner = None;
            while let Some(local) = scope {
                let symbol = &facts.symbols[local as usize];
                if let Some((table, _)) = owner_of(&symbol.signature, &symbol.name) {
                    owner = Some(table);
                    break;
                }
                scope = symbol.parent;
            }
            owner?
        } else {
            qualifier
        };

        let mut found: Ids = self
            .named_symbols(file, facts, &reference.name)
            .filter(|(_, symbol)| {
                *symbol.name == *reference.name
                    && owner_of(&symbol.signature, &symbol.name)
                        .is_some_and(|(owner, _)| owner == table)
            })
            .map(|(local, _)| base + local as u32)
            .collect();
        // `Store.open = function` beside `Store.prototype.open = function`.
        if found.len() > 1 && self.file_type(file) == Some(FileType::JavaScript) {
            let instance = self.js_instance(file, reference.scope, qualifier);
            if found
                .iter()
                .any(|&id| self.js_assigned_static(id) != instance)
            {
                found.retain(|id| self.js_assigned_static(*id) != instance);
            }
        }
        if found.is_empty() && self.file_type(file) == Some(FileType::Lua) {
            if let Some(function) = self.lua_assigned(file, Some(table), &reference.name) {
                return Some(pick(&[function], Confidence::Exact));
            }
            let found = self.lua_class_member(file, table, &reference.name, LUA_DEPTH);
            return (!found.is_empty())
                .then(|| pick_members(self, found, Confidence::Inferred, reference.arity));
        }
        (!found.is_empty()).then(|| pick_members(self, found, Confidence::Exact, reference.arity))
    }

    /// Several callables of one name (overloads in Swift, C++, Dart and other languages
    /// without class-bound lookup): the argument count may pick one.
    fn overload_set(&self, candidates: &[u32]) -> bool {
        candidates.len() > 1
            && candidates.iter().all(|&s| {
                let symbol = &self.symbols[s as usize];
                symbol.kind.is_callable()
                    && symbol.name == self.symbols[candidates[0] as usize].name
            })
    }

    /// `setup.md#install`, `#usage`: the heading whose GitHub-style slug equals the fragment;
    /// a document without that heading leaves the link unresolved (a stale anchor); other files
    /// (`main.rs#L10`) stand for themselves.
    fn resolve_anchor(&self, file: u32, path: &str, fragment: &str) -> Outcome {
        let target_file = if path.is_empty() {
            file
        } else {
            match self.resolve_path(file, path) {
                Outcome::Targets(targets, _) => match targets.first() {
                    Some(&(node, _)) if node >= self.symbols.len() as u32 => {
                        node - self.symbols.len() as u32
                    }
                    _ => return Outcome::Targets(targets, Confidence::Exact),
                },
                other => return other,
            }
        };
        let file_node = self.symbols.len() as u32 + target_file;
        let start = self.base[target_file as usize];
        let end = self
            .base
            .get(target_file as usize + 1)
            .copied()
            .unwrap_or(self.symbols.len() as u32);
        let mut headings: Ids = (start..end)
            .filter(|&symbol| self.symbols[symbol as usize].kind == SymKind::Heading)
            .collect();
        // Sections that continue a long one stand behind the headings.
        headings.sort_by_key(|&heading| self.symbols[heading as usize].line);
        if fragment.is_empty() || headings.is_empty() {
            return if target_file == file {
                Outcome::Unresolved
            } else {
                exact(file_node)
            };
        }
        let wanted = fragment.to_lowercase();
        // The second `Limits` of a page is `#limits-1`, unless a heading has that name itself.
        let mut taken: HashMap<String, usize> = HashMap::default();
        for heading in headings {
            let base = heading_slug(&self.symbols[heading as usize].name);
            let mut slug = base.clone();
            while taken.contains_key(&slug) {
                let count = taken.entry(base.clone()).or_default();
                *count += 1;
                slug = format!("{base}-{count}");
            }
            if slug == wanted {
                return exact(heading);
            }
            taken.insert(slug, 0);
        }
        Outcome::Unresolved
    }

    /// Names of the namespaces enclosing a symbol, outermost first.
    fn namespaces(&self, symbol: u32) -> Vec<&str> {
        let mut names = Vec::new();
        let mut current = self.symbols[symbol as usize].parent;
        while current != NONE {
            let enclosing = &self.symbols[current as usize];
            if enclosing.kind == SymKind::Mod {
                names.push(enclosing.name.as_str());
            }
            current = enclosing.parent;
        }
        names.reverse();
        names
    }

    /// The parts of each Objective-C class with the one that stands for it: its `@interface`. With
    /// several classes of one name (`AppDelegate` of two samples) a part belongs to the one of its
    /// own file, else to the header of the same name.
    #[cfg(feature = "lang-objc")]
    fn objc_groups(&self) -> Vec<(u32, u32)> {
        let mut classes: BTreeMap<&str, Vec<(u32, bool)>> = BTreeMap::new();
        for (id, symbol) in self.symbols.iter().enumerate() {
            if symbol.kind == SymKind::Class && self.file_type(symbol.file) == Some(FileType::ObjC)
            {
                // `@interface Row (Sorting)` and `@interface Row ()` add to a class.
                let signature = symbol.signature.as_str();
                let declares = signature.starts_with("@interface") && !signature.contains('(');
                let parts = classes.entry(symbol.name.as_str()).or_default();
                parts.push((id as u32, declares));
            }
        }
        let place = |id: u32| {
            let file = self.symbols[id as usize].file;
            let path = self.input.files[file as usize].path.as_str();
            (file, path.rsplit_once('.').map_or(path, |(stem, _)| stem))
        };
        let mut groups = Vec::new();
        for parts in classes.values().filter(|parts| parts.len() > 1) {
            let heads: Vec<u32> = parts
                .iter()
                .filter(|(_, declares)| *declares)
                .map(|&(id, _)| id)
                .collect();
            for &(part, _) in parts {
                let (file, stem) = place(part);
                let head = match heads.as_slice() {
                    [] => Some(parts[0].0),
                    [only] => Some(*only),
                    _ => heads
                        .iter()
                        .find(|&&head| head == part)
                        .or_else(|| heads.iter().find(|&&head| place(head).0 == file))
                        .or_else(|| heads.iter().find(|&&head| place(head).1 == stem))
                        .copied(),
                };
                groups.extend(head.map(|head| (part, head)));
            }
        }
        groups
    }

    /// Every part of the Objective-C classes in `types`: the `@interface`, class extensions,
    /// categories and the `@implementation` are separate symbols of one class.
    fn objc_class_parts(&self, types: &[u32]) -> Ids {
        let mut parts: Ids = Ids::from_slice(types);
        for &type_symbol in types {
            let name = self.symbols[type_symbol as usize].name.as_str();
            parts.extend(
                self.by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&part| {
                        let symbol = &self.symbols[part as usize];
                        matches!(symbol.kind, SymKind::Class | SymKind::Iface)
                            && self.file_type(symbol.file) == Some(FileType::ObjC)
                    }),
            );
        }
        parts.sort_unstable();
        parts.dedup();
        parts
    }

    /// The class in `types` with the interfaces TypeScript merges into it: same name, same file,
    /// same enclosing declaration. A `field` is looked up in one type, so only its declaring part
    /// remains.
    fn merged_class(&self, types: &[u32], field: Option<&str>) -> Ids {
        let mut parts = Ids::from_slice(types);
        let &[class] = types else { return parts };
        let owner = &self.symbols[class as usize];
        if owner.kind != SymKind::Class {
            return parts;
        }
        let parent = |id: u32| {
            let file = self.symbols[id as usize].file;
            let local = id - self.base[file as usize];
            self.facts(file)
                .and_then(|facts| facts.symbols[local as usize].parent)
        };
        let enclosing = parent(class);
        parts.extend(
            self.types_by_name
                .get(owner.name.as_str())
                .into_iter()
                .flatten()
                .copied()
                .filter(|&part| {
                    let symbol = &self.symbols[part as usize];
                    symbol.kind == SymKind::Iface
                        && symbol.file == owner.file
                        && parent(part) == enclosing
                }),
        );
        if let Some(field) = field
            && parts.len() > 1
        {
            let declaring = parts
                .iter()
                .copied()
                .find(|&part| self.field_types.contains_key(&(part, field)))
                .unwrap_or(class);
            parts = Ids::from_slice(&[declaring]);
        }
        parts
    }

    /// Owner text without template arguments (`SkipList<K, C>::Iterator` -> `SkipList::Iterator`).
    fn strip_template_args(owner: &str) -> String {
        let mut out = String::with_capacity(owner.len());
        let mut depth = 0usize;
        for ch in owner.chars() {
            match ch {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                _ if depth == 0 => out.push(ch),
                _ => {}
            }
        }
        out
    }

    /// Whether a place in JavaScript or TypeScript lies in a static method.
    fn is_static_place(&self, file: u32, scope: Option<u32>) -> bool {
        let Some(facts) = self.facts(file) else {
            return false;
        };
        let method = scope_chain(facts, scope)
            .map(|local| &facts.symbols[local as usize])
            .find(|symbol| symbol.kind() == SymKind::Method);
        method.is_some_and(|method| static_modifier(&method.signature, &method.name))
    }

    /// Owner type of the method enclosing `scope`.
    fn owner_type(&self, file: u32, scope: Option<u32>) -> Option<Ids> {
        let facts = self.facts(file)?;
        let mut current = scope;
        while let Some(local) = current {
            let symbol = &facts.symbols[local as usize];
            // A type that an extension of Swift declares has that one as its owner.
            if symbol.kind().is_type() && self.file_type(file) == Some(FileType::Swift) {
                return Some(vec![self.base[file as usize] + local].into());
            }
            // The enclosing type itself when it carries the owner name (Elixir `Store.Repo`
            // would otherwise resolve as a qualified name).
            if let Some(parent) = symbol.parent
                && facts.symbols[parent as usize].kind().is_type()
                && facts.symbols[parent as usize].name == symbol.owner
            {
                return Some(vec![self.base[file as usize] + parent].into());
            }
            if !symbol.owner.is_empty() {
                let owner = if cfamily::is_cfamily(self.file_type(file)) {
                    Self::strip_template_args(&symbol.owner)
                } else {
                    symbol.owner.to_string()
                };
                if self.file_type(file) == Some(FileType::Rust)
                    && self.rust_owner_is_parameter(self.base[file as usize] + local, &owner)
                {
                    return self
                        .rust_owner_bound(file, Some(local), &owner)
                        .filter(|types| !types.is_empty());
                }
                if let Some(types) = self
                    .resolve_type(file, None, None, &owner)
                    .map(|(types, _)| types)
                {
                    return Some(types);
                }
                if self.file_type(file) == Some(FileType::Rust)
                    && let Some(imports) = self.file_imports.get(file as usize)
                {
                    let parameter = crate::extract::engine::type_name(&symbol.owner);
                    let mut current_scope = Some(local);
                    while let Some(scope) = current_scope {
                        if let Some(types) =
                            self.rust_generic_bound_types(file, imports, Some(scope), &parameter)
                            && !types.is_empty()
                        {
                            return Some(types);
                        }
                        current_scope = facts
                            .symbols
                            .get(scope as usize)
                            .and_then(|symbol| symbol.parent);
                    }
                }
            }
            if symbol.kind().is_type() {
                return Some(vec![self.base[file as usize] + local].into());
            }
            current = symbol.parent;
        }
        None
    }

    /// The type that the declaration of a plain receiver states: `string` of `string text`.
    fn written_receiver(&self, file: u32, reference: &Ref, chain: &[&str]) -> Option<String> {
        let &[head] = chain else {
            return None;
        };
        let whole = |written: &str| {
            let whole = written.strip_prefix(facts::FULL_TYPE_PREFIX);
            whole.unwrap_or(written).to_owned()
        };
        let bound = self.binding(file, reference.scope, head, reference.line, reference.byte);
        if let Some(binding) = bound {
            // `Box<Cell> box` is bound to the cell, which the box may hold.
            #[cfg(feature = "lang-csharp")]
            if self.file_type(file) == Some(FileType::CSharp)
                && let Some(written) = self.written_local(file, binding)
            {
                return Some(written);
            }
            return binding.declared.then(|| whole(&binding.type_name));
        }
        if self.file_type(file) != Some(FileType::CSharp) {
            return None;
        }
        // `template.Format(1)` with a field `string template` of the class, or behind `using static`
        let around = self.enclosing_type_chain(file, reference.scope);
        let mut classes = around.unwrap_or_default();
        classes.extend(self.static_usings(file));
        let written = classes.iter().find_map(|&class| {
            #[cfg(feature = "lang-csharp")]
            if let Some(written) = self.written_field(class, head) {
                return Some(written);
            }
            let field = self.field_types.get(&(class, head)).copied();
            field.or_else(|| {
                // `const string template = "{0}";`
                let constant = *self.members(class, head).first()?;
                let signature = &self.symbols[constant as usize].signature;
                let (before, _) = signature.split_once(&format!(" {head}"))?;
                let constant = before.split_whitespace().any(|word| word == "const");
                before.rsplit(' ').next().filter(|_| constant)
            })
        })?;
        Some(whole(written))
    }

    /// Owning type of `scope` and every enclosing type, innermost first. Nested Java, Kotlin,
    /// Scala, C# and VB.NET classes see members of all their enclosing classes without a
    /// qualifier.
    fn enclosing_type_chain(&self, file: u32, scope: Option<u32>) -> Option<Ids> {
        let facts = self.facts(file)?;
        let base = self.base[file as usize];
        let mut types = Ids::new();
        let mut current = scope;
        while let Some(local) = current {
            let symbol = facts.symbols.get(local as usize)?;
            if symbol.kind().is_type() {
                types.push(base + local);
            }
            current = symbol.parent;
        }
        if let Some(owner) = self.owner_type(file, scope) {
            let more = owner.into_iter().filter(|owner| !types.contains(owner));
            let more: Ids = more.collect();
            types.extend(more);
        }
        (!types.is_empty()).then_some(types)
    }

    /// Symbols `name` reached through a qualifier (`pkg`, `a::b`, `Type`).
    fn qualified_symbols(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        qualifier: &str,
        name: &str,
    ) -> Option<Ids> {
        let imports = imports.or_else(|| self.file_imports.get(file as usize));
        if matches!(self.file_type(file), Some(FileType::Cpp | FileType::Ruby))
            && let Some(found) = self.cpp_qualified(qualifier, name)
        {
            return Some(found);
        }
        // Ruby `self.class::MAX`.
        if qualifier == "self.class" && self.file_type(file) == Some(FileType::Ruby) {
            return Some(self.enclosing_members(file, scope, name));
        }
        if self.file_type(file) == Some(FileType::Python)
            && let Some(found) =
                imports.and_then(|imports| self.python_qualified(imports, qualifier, name))
        {
            return Some(found);
        }
        if jvm::is_class_based(self.file_type(file))
            && imports.is_none_or(|imports| !imports.names.contains_key(qualifier))
            && let Some(module) = self.namespace(file, qualifier)
        {
            // A package of the root (`com.example.Type`, Scala `os.read`).
            let found = self.module_symbol(module, name, None);
            return (!found.is_empty()).then_some(found);
        }
        if jvm::is_class_based(self.file_type(file)) && qualifier.contains('.') {
            // Fully qualified name outside the root.
            let head = qualifier.split('.').next().unwrap_or_default();
            if head.starts_with(|ch: char| ch.is_ascii_lowercase())
                && imports.is_none_or(|imports| !imports.names.contains_key(head))
                && self
                    .facts(file)
                    .is_some_and(|facts| !self.binds(file, facts, head))
            {
                return None;
            }
        }
        let rust = self.file_type(file) == Some(FileType::Rust);
        // A type declared in an inline module shadows an import of its parent in paths
        // (`Counter::new()`) just as it does in type annotations.
        if rust
            && let Some(local) = scope
            && imports.is_some_and(|imports| imports.names.contains_key(qualifier))
            && is_identifier(qualifier)
            && let Some((types, Confidence::Exact)) =
                self.resolve_type(file, imports, scope, qualifier)
            && types.iter().all(|&id| {
                self.rust_item_module(file, id).is_some_and(|module| {
                    self.declared_inside(self.base[file as usize] + local, module)
                })
            })
        {
            let found: Ids = types
                .iter()
                .flat_map(|&id| self.members(id, name))
                .collect();
            return (!found.is_empty()).then_some(found);
        }
        // Inline modules of this file (`mod convert { pub fn usize() }`, `convert::usize(v)`).
        if rust && let Some(found) = self.rust_inline_module(file, qualifier, name) {
            return Some(found);
        }
        if rust && matches!(qualifier, "self::" | "super" | "crate") {
            return self.rust_relative_member(file, scope, qualifier, name);
        }
        if rust && qualifier.contains("::") {
            let segments: Vec<&str> = qualifier.split("::").collect();
            // `super::inner::f` from `mod tests` reaches the inline module `inner` of this file.
            let supers = segments
                .iter()
                .take_while(|segment| **segment == "super")
                .count();
            if supers > 0
                && supers == self.rust_inline_depth(file, scope)
                && let Some(found) =
                    self.rust_inline_module(file, &segments[supers..].join("::"), name)
            {
                return Some(found);
            }
            let base = self.rust_scoped_path(file, scope, &segments).or_else(|| {
                imports.and_then(|imports| {
                    let first = imports.names.get(segments[0])?.clone();
                    segments[1..].iter().try_fold(first, |target, segment| {
                        self.rust_member(file, &target, segment)
                    })
                })
            })?;
            return match self.rust_value_member(file, &base, name)? {
                Target::Symbols(symbols) => Some(symbols),
                _ => None,
            };
        }
        if rust
            && !qualifier.contains("::")
            && qualifier != "self"
            // A parameter in an unrelated function cannot hide a module's re-exports.
            && self
                .binding(file, scope, qualifier, u32::MAX, facts::NO_BYTE)
                .is_none()
        {
            // A module named by one segment re-exports like one named by a path; a value of that
            // name is a receiver instead.
            let module = imports
                .and_then(|imports| imports.names.get(qualifier).cloned())
                .or_else(|| self.rust_path(file, &[qualifier]));
            let is_module = |target: &Target| match target {
                Target::Module(_) => true,
                // `mod index { pub use super::rows::*; }`
                Target::Symbols(found) => {
                    matches!(found.as_slice(), &[one] if self.symbols[one as usize].kind == SymKind::Mod)
                }
                Target::External(_) => false,
            };
            if let Some(module) = module.filter(is_module)
                && let Some(Target::Symbols(symbols)) = self.rust_value_member(file, &module, name)
            {
                return Some(symbols);
            }
        }
        // `ast::visit(ast)`: a value never hides the module in front of `::`.
        if rust
            && let Some(module @ Target::Module(_)) =
                imports.and_then(|imports| imports.names.get(qualifier))
        {
            return match self.rust_value_member(file, module, name)? {
                Target::Symbols(symbols) => Some(symbols),
                _ => None,
            };
        }
        if let Some(imports) = imports
            && let Some(target) = imports.names.get(qualifier)
        {
            return match target {
                Target::Module(module) => {
                    let mut found = self.module_symbol(*module, name, None);
                    if found.is_empty()
                        && self.modules.modules[*module as usize]
                            .key
                            .starts_with("js:")
                    {
                        found = self.js_exported(*module, name);
                    }
                    (!found.is_empty()).then_some(found)
                }
                Target::Symbols(symbols) => {
                    let mut found: Ids = symbols
                        .iter()
                        .flat_map(|&s| match self.symbols[s as usize].kind {
                            SymKind::Fn => self.js_function_members(s, name, false),
                            _ => self.members(s, name),
                        })
                        .collect();
                    if found.is_empty() {
                        found = self.js_object_members(symbols, name);
                    }
                    if found.is_empty() {
                        found = self.commonjs_member(file, qualifier, name);
                    }
                    if found.is_empty()
                        && let Some(spaces) = &imports.js_namespaces
                        && let Some(&space) = spaces.get(qualifier)
                    {
                        found = self.js_exported(space, name);
                    }
                    (!found.is_empty()).then_some(found)
                }
                Target::External(_) => None,
            };
        }
        // `new exports.Row()` in the module that exports it
        if matches!(qualifier, "exports" | "module.exports") && self.is_ecmascript(file) {
            let found = self.js_exported(self.module_of(file), name);
            return (!found.is_empty()).then_some(found);
        }
        // `api.kinds.load()`
        if qualifier.contains('.')
            && self.is_ecmascript(file)
            && let Some(module) = imports.and_then(|it| self.js_module_path(it, qualifier))
        {
            let found = self.js_exported(module, name);
            return (!found.is_empty()).then_some(found);
        }
        // A type parameter of Swift is known only at its place.
        let place = scope.filter(|_| self.file_type(file) == Some(FileType::Swift));
        let (types, _) = self.resolve_type(file, imports, place, qualifier)?;
        if let [function] = types.as_slice()
            && self.symbols[*function as usize].kind == SymKind::Fn
        {
            let instance = self.js_instance(file, scope, qualifier);
            let found = self.js_function_members(*function, name, instance);
            return (!found.is_empty()).then_some(found);
        }
        let found: Ids = types.iter().flat_map(|&s| self.members(s, name)).collect();
        (!found.is_empty()).then_some(found)
    }

    // ---------------------------------------------------------------- references

    fn macro_expansion_targets(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        targets: &[(u32, Confidence)],
    ) -> Vec<(u32, Confidence)> {
        let mut expanded = Vec::new();
        let mut top_arguments: HashMap<u8, Name> = HashMap::default();
        if reference.arity != facts::NO_ARITY {
            for position in 0..reference.arity {
                if let Some(argument) = self.macro_arguments.get(&(file, reference.byte, position))
                {
                    top_arguments.insert(position, *argument);
                }
            }
        }
        let mut pending: Vec<(u32, HashMap<u8, Name>)> = targets
            .iter()
            .filter(|&&(target, _)| {
                self.symbols
                    .get(target as usize)
                    .is_some_and(|symbol| symbol.kind == SymKind::Macro)
            })
            .map(|&(target, _)| (target, top_arguments.clone()))
            .collect();
        let mut visited: Vec<u32> = Vec::new();
        while let Some((macro_id, arguments)) = pending.pop() {
            if visited.contains(&macro_id) {
                continue;
            }
            visited.push(macro_id);
            let Some(calls) = self.macro_calls.get(&macro_id) else {
                continue;
            };
            for call in calls {
                let (name, qualifier) = if let Some(position) = call.parameter {
                    let Some(argument) = arguments.get(&position).copied() else {
                        continue;
                    };
                    (argument, None)
                } else {
                    (call.name, call.qualifier)
                };
                let body = Ref {
                    kind: RefKind::Call,
                    name,
                    qualifier,
                    scope: reference.scope,
                    line: reference.line,
                    byte: reference.byte,
                    arity: facts::NO_ARITY,
                };
                if let Outcome::Targets(found, confidence) = self.resolve_ref(file, imports, &body)
                {
                    let nested = compose_body_arguments(&call.arguments, &arguments);
                    for (target, target_confidence) in found {
                        expanded.push((target, target_confidence.max(confidence)));
                        if self
                            .symbols
                            .get(target as usize)
                            .is_some_and(|symbol| symbol.kind == SymKind::Macro)
                        {
                            pending.push((target, nested.clone()));
                        }
                    }
                }
            }
        }
        expanded
    }

    fn resolve_file(&self, file: u32, imports: &Imports) -> Resolved {
        let mut resolved = Resolved {
            edges: Vec::new(),
            requests: Vec::new(),
            messages: Vec::new(),
            evidence: Vec::new(),
            ambiguous_names: Vec::new(),
            stale: Vec::new(),
            imported_modules: imports.modules.clone(),
            ambiguous: 0,
            externals: imports.externals.clone(),
        };
        let Some(facts) = self.facts(file) else {
            return resolved;
        };
        let file_node = self.symbols.len() as u32 + file;
        let is_document = self.input.files[file as usize].role == Role::Doc;
        // Loop-invariant: loading it per reference repeated the bounds check and indexed
        // load for every ref of this file (TASK 223 profile).
        let file_type = self.file_type(file);
        let written = self.is_razor(file) || self.is_blade(file);
        let _memory = FileMemory::start();
        let call_arguments = facts.call_arguments();
        let call_chains = facts.call_chains();
        // The method that a call with another one behind it was found to run.
        let mut called: HashMap<u32, (u32, Confidence)> = HashMap::default();
        #[cfg(any(
            feature = "lang-java",
            feature = "lang-groovy",
            feature = "lang-kotlin"
        ))]
        let bodies = self.anonymous_bodies(file);
        let styled = facts
            .imports
            .iter()
            .any(|import| is_stylesheet(&import.spec));
        // Method chains of other languages are followed by the same rules.
        rust_values::start_file();
        #[cfg(any(
            feature = "lang-java",
            feature = "lang-csharp",
            feature = "lang-dart",
            feature = "lang-kotlin",
            feature = "lang-swift"
        ))]
        flow::start();
        #[cfg(any(
            feature = "lang-java",
            feature = "lang-csharp",
            feature = "lang-dart",
            feature = "lang-kotlin",
            feature = "lang-swift"
        ))]
        let has_flow = self.has_flow(file);
        if file_type == Some(FileType::Rust) {
            rust::start_file();
        }
        if !is_document {
            for key in &facts.config_keys {
                resolved.evidence.push((
                    file_node,
                    key.line,
                    Name::new(&key.path),
                    SiteKind::Definition,
                ));
            }
        }
        let base = self.base[file as usize];
        let file_is_test = self.input.files[file as usize].role == Role::Test;
        let mut mention_owner: Option<(u32, u32)> = None;
        // Taken, not borrowed: dropped when this file is done.
        let mut references = std::mem::take(&mut *lock(&self.input.refs[file as usize]));
        // The calls `List(1)` of a file of Java, which are no `new List(1)`.
        let mut bare: HashSet<u32> = HashSet::default();
        if file_type == Some(FileType::Java) {
            for reference in &mut references {
                if reference.qualifier.as_deref() == Some(facts::JAVA_BARE) {
                    reference.qualifier = None;
                    bare.insert(reference.byte);
                }
            }
        }
        if file_type == Some(FileType::VbNet) {
            for reference in &mut references {
                if !self.by_name.contains_key(reference.name.as_str())
                    && let Some(&name) = self.vb_spellings.get(&reference.name.to_ascii_lowercase())
                {
                    reference.name = name;
                }
            }
        }
        // A call comes before the ones on its result and in its lambda.
        #[cfg(any(
            feature = "lang-java",
            feature = "lang-csharp",
            feature = "lang-dart",
            feature = "lang-kotlin",
            feature = "lang-swift"
        ))]
        if has_flow && file_type != Some(FileType::Swift) {
            flow::order_calls(&mut references);
        }
        let linked_chains = (file_type == Some(FileType::Rust))
            .then(|| self.linked_rust_chains(file, imports, &references));
        // A type named only by a `use` line (a re-export, a trait in scope for its methods) is
        // used there, and so is a function that `pub use inner::run;` hands on. Every other
        // reference of the file is better evidence, so imports come last and add only targets the
        // file, or the function around the `use`, does not reach otherwise.
        let first_import = references.len();
        if file_type == Some(FileType::Rust) {
            for import in &facts.imports {
                let handed = import.reexport && !import.spec.is_empty();
                let mut scope = None;
                // `use walk::State::*` uses the enum whose variants it names.
                if import.names.iter().any(|name| name == "*")
                    && let Some((path, name)) = import.spec.rsplit_once("::")
                    && name.starts_with(|ch: char| ch.is_ascii_uppercase())
                {
                    references.push(Ref {
                        kind: RefKind::Type,
                        name: name.into(),
                        qualifier: Some(path.into()),
                        scope: *scope.get_or_insert_with(|| enclosing_item(facts, import.line)),
                        line: import.line,
                        byte: facts::NO_BYTE,
                        arity: facts::NO_ARITY,
                    });
                }
                for name in &import.names {
                    let kind = if name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
                        RefKind::Type
                    } else if handed {
                        RefKind::Value
                    } else {
                        continue;
                    };
                    references.push(Ref {
                        kind,
                        name: *name,
                        qualifier: (!import.spec.is_empty())
                            .then(|| Name::new(import.spec.as_str())),
                        scope: *scope.get_or_insert_with(|| enclosing_item(facts, import.line)),
                        line: import.line,
                        byte: facts::NO_BYTE,
                        arity: facts::NO_ARITY,
                    });
                }
            }
        }
        if self.is_ecmascript(file) {
            // `export { load as open } from './rows'` uses `load`.
            for import in facts.imports.iter().filter(|import| import.reexport) {
                let Some(alias) = import.alias.filter(|_| !import.spec.is_empty()) else {
                    continue;
                };
                if import.names.iter().any(|name| name != "*") {
                    references.push(Ref {
                        kind: RefKind::Value,
                        name: alias,
                        qualifier: None,
                        scope: None,
                        line: import.line,
                        byte: facts::NO_BYTE,
                        arity: facts::NO_ARITY,
                    });
                }
            }
        }
        let mut reached: Option<HashSet<(u32, u32)>> = None;
        // `const b = a.next(), c = b.next()` on one line: the value of `b` is asked for before the
        // one of `c`, which then finds the answer instead of following the whole chain again.
        let mut order: Vec<usize> = Vec::new();
        if self.is_ecmascript(file) {
            order.extend(0..references.len());
            order.sort_by_key(|&index| (references[index].line, references[index].byte));
        }
        // The labels of a call of Swift stand by the number of its reference.
        #[cfg(feature = "lang-swift")]
        if file_type == Some(FileType::Swift) {
            order = flow::call_order(&references);
        }
        #[cfg(feature = "lang-rust")]
        let rust_flow = (file_type == Some(FileType::Rust))
            .then(|| rust_flow::RustFlow::new(self, file, imports, &references));
        for place in 0..references.len() {
            let reference_index = order.get(place).copied().unwrap_or(place);
            let reference = &references[reference_index];
            let local_reference = u32::try_from(reference_index).ok();
            let mut source = reference.scope.map_or(file_node, |scope| base + scope);
            // The bytes of Razor and Blade count in the code that was written out from them.
            let mut byte = if written {
                facts::NO_BYTE
            } else {
                reference.byte
            };
            // A bound of an `impl` header holds in every method below it: its owner is the type.
            if file_type == Some(FileType::Rust)
                && reference.kind == RefKind::Implement
                && let Some(method) = self.symbols.get(source as usize)
                && method.line > reference.line
            {
                let generic = self
                    .rust_owner(source)
                    .is_some_and(|name| self.rust_owner_is_parameter(source, name));
                source = match self.owner_type(file, reference.scope).as_deref() {
                    Some(&[owner]) if !generic => owner,
                    _ => file_node,
                };
                // Extraction repeats the bound for each method, at the byte of the method.
                byte = facts::NO_BYTE;
            }
            if reference.kind == RefKind::Call
                && reference.qualifier.as_deref() == Some(facts::MACRO_CALL_ARGUMENT)
            {
                continue;
            }
            if cfamily::is_cfamily(file_type)
                && reference.kind == RefKind::Call
                && source < self.symbols.len() as u32
                && self.symbols[source as usize].kind == SymKind::Macro
            {
                continue;
            }
            if is_document
                && (reference.kind == RefKind::EnvMention
                    || (reference.kind == RefKind::Mention
                        && reference.name.len() >= 3
                        && reference.name.bytes().any(|byte| byte.is_ascii_uppercase())
                        && reference.name.bytes().all(|byte| {
                            byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                        })))
            {
                resolved.evidence.push((
                    source,
                    reference.line,
                    Name::new(&reference.name),
                    SiteKind::Document,
                ));
            }
            if reference.kind == RefKind::EnvMention {
                continue;
            }
            if let Some(alias) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::JSON_READ))
            {
                if let Some(key) = self.json_key(file, facts, reference, alias) {
                    let site = (source, reference.line, key, SiteKind::Read);
                    resolved.evidence.push(site);
                }
                continue;
            }
            if reference.qualifier.as_deref() == Some(facts::CONFIG_READ) {
                if self.config_keys().contains(reference.name.as_str()) {
                    let site = (source, reference.line, reference.name, SiteKind::NamedRead);
                    resolved.evidence.push(site);
                }
                continue;
            }
            let source_rust_cfg =
                if file_type == Some(FileType::Rust) && source < self.symbols.len() as u32 {
                    self.symbols[source as usize].flags
                        & (facts::FLAG_RUST_CFG_UNIX | facts::FLAG_RUST_CFG_NOT_UNIX)
                } else {
                    0
                };
            let source_identity = local_reference
                .and_then(|index| facts.source_identity(SourceIdentityKind::Reference, index));
            let julia_builtin = local_reference.filter(|&index| {
                file_type == Some(FileType::Julia) && facts.is_julia_builtin_call(index)
            });
            let python_shadowed = (file_type == Some(FileType::Python))
                .then_some(local_reference)
                .flatten()
                .and_then(|index| {
                    facts.source_identity(SourceIdentityKind::PythonShadowedImport, index)
                });
            let python_fallback = (file_type == Some(FileType::Python))
                .then(|| {
                    local_reference.and_then(|index| {
                        facts.source_identity(
                            SourceIdentityKind::PythonCallableImportFallback,
                            index,
                        )
                    })
                })
                .flatten()
                .map(|identity| self.python_callable_import_fallback(facts, imports, identity));
            let python_import = if python_fallback.is_some() {
                python_fallback
            } else if let Some(shadowed) = python_shadowed {
                let receiver_bound = reference
                    .qualifier
                    .as_deref()
                    .and_then(|qualifier| qualifier.split('.').next())
                    .is_some_and(|head| {
                        self.binding(file, reference.scope, head, reference.line, reference.byte)
                            .is_some()
                    });
                (!receiver_bound).then_some(if shadowed == "local" {
                    Outcome::External
                } else {
                    Outcome::Ambiguous
                })
            } else {
                (file_type == Some(FileType::Python)
                    && source_identity != Some("python-list-global"))
                .then(|| self.python_import_reference(file, facts, imports, reference))
                .flatten()
            };
            if reference.qualifier.as_deref() == Some(facts::MESSAGE) {
                if let Some(class) = self.message_class(file, imports, reference) {
                    resolved.messages.push(messages::Message {
                        source,
                        line: reference.line,
                        byte: reference.byte,
                        test: file_is_test || (source < file_node && self.is_test(source)),
                        class,
                    });
                }
                continue;
            }
            let mut outcome = if let Some(purpose) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::ROUTE_USE))
            {
                let outcome = self.route_use(file, reference, purpose);
                if matches!(outcome, Outcome::External)
                    && !matches!(purpose, "" | "?" | "page" | "page?")
                {
                    resolved.requests.push(requests::Request {
                        source,
                        line: reference.line,
                        byte: reference.byte,
                        test: file_is_test || (source < file_node && self.is_test(source)),
                        method: purpose.into(),
                        path: reference.name,
                    });
                }
                outcome
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::RAZOR_NAME))
            {
                self.razor_name(file, Some(imports), reference.scope, form, &reference.name)
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::BLADE_NAME))
            {
                self.blade_name(file, form, &reference.name)
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::EJS_NAME))
            {
                self.ejs_name(file, form, &reference.name)
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::JINJA_NAME))
            {
                self.jinja_name(file, form, reference)
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::DBT_NAME))
            {
                self.dbt_name(file, form, &reference.name)
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::COBOL_NAME))
            {
                self.cobol_name(file, form, reference)
            } else if let Some(form) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::XAML_NAME))
            {
                self.xaml_name(file, form, reference)
            } else if let Some(outcome) = self.php_qualified(file, reference) {
                outcome
            } else if jvm::is_dotnet(file_type) && self.dotnet_platform(file, reference) {
                Outcome::External
            } else if let Some(place) = reference
                .qualifier
                .as_deref()
                .and_then(|qualifier| qualifier.strip_prefix(facts::IMPLICIT_MEMBER))
            {
                let forms = call_arguments.get(&reference.byte).copied();
                self.swift_implicit_member(file, imports, reference, place, forms)
            } else if styled
                && let Some(rules) = self.stylesheet_member(file, file_type, facts, reference)
            {
                rules
            } else if file_type == Some(FileType::Lua)
                && let Some(alias) = reference
                    .qualifier
                    .as_deref()
                    .and_then(|q| q.strip_prefix(facts::LUA_LOCAL_PREFIX))
            {
                self.lua_call(file, imports, reference, alias)
            } else if file_type == Some(FileType::Python)
                && reference.qualifier.as_deref() == Some(facts::PYTEST_FIXTURE)
            {
                self.python_fixture(&reference.name, file, reference.scope)
                    .map_or(Outcome::External, |(fixture, _)| {
                        let targets = smallvec::smallvec![(fixture, Confidence::Inferred)];
                        Outcome::Targets(targets, Confidence::Inferred)
                    })
            } else if let Some(outcome) = python_import {
                outcome
            } else if let Some(reference_index) = julia_builtin {
                self.resolve_julia_base_call(file, imports, facts, reference_index, reference)
            } else {
                #[cfg(feature = "lang-rust")]
                GUESSED.set(false);
                match reference.kind {
                    RefKind::Call | RefKind::Type => linked_chains
                        .as_ref()
                        .and_then(|chains| chains.get(&reference.byte))
                        .and_then(|state| self.linked_chain_outcome(state, &reference.name))
                        .unwrap_or_else(|| {
                            source_identity.map_or_else(
                                || {
                                    let named = (file_type == Some(FileType::Java)
                                        && reference.kind == RefKind::Call
                                        && reference.qualifier.is_none()
                                        && reference.name.starts_with(char::is_uppercase))
                                    .then(|| {
                                        let called = bare.contains(&reference.byte);
                                        self.java_named_like_a_class(
                                            file, imports, reference, called,
                                        )
                                    });
                                    named.flatten().unwrap_or_else(|| {
                                        self.resolve_ref(file, imports, reference)
                                    })
                                },
                                |identity| {
                                    self.resolve_source_identity(file, imports, reference, identity)
                                },
                            )
                        }),
                    // A value reference only counts when it certainly names a symbol: no fallback,
                    // no ambiguity count (most identifiers are locals).
                    RefKind::Value | RefKind::Write | RefKind::Delete | RefKind::ReadWrite => {
                        match source_identity {
                            Some(identity) => {
                                self.resolve_source_identity(file, imports, reference, identity)
                            }
                            None => match self.resolve_value(file, imports, reference) {
                                Outcome::Targets(targets, confidence) => {
                                    Outcome::Targets(targets, confidence)
                                }
                                Outcome::External => Outcome::External,
                                // Never counted as ambiguity (most value identifiers are locals), but the
                                // name stays uncertain for dead-code checks.
                                Outcome::Ambiguous | Outcome::Unresolved => Outcome::Unresolved,
                            },
                        }
                    }
                    RefKind::Inherit => self.resolve_supertype(file, imports, reference),
                    // `T: Bound` of a Rust function or `impl`: a use of the trait. An `impl Trait
                    // for Type` line has no scope: an implements relation when the type is
                    // declared here, a use otherwise (`impl Trait for &str`).
                    RefKind::Implement
                        if file_type == Some(FileType::Rust)
                            && reference.qualifier.as_deref().is_some_and(|target| {
                                reference.scope.is_some()
                                    || self
                                        .resolve_type(
                                            file,
                                            Some(imports),
                                            None,
                                            target.trim_start_matches('&'),
                                        )
                                        .is_none()
                                    || self.rust_blanket_impl(file, reference)
                            }) =>
                    {
                        self.rust_impl_type(file, imports, reference, &reference.name)
                            .map_or(Outcome::Unresolved, |(targets, confidence)| {
                                Outcome::Targets(
                                    targets.into_iter().map(|id| (id, confidence)).collect(),
                                    confidence,
                                )
                            })
                    }
                    RefKind::Path
                        if reference
                            .qualifier
                            .as_deref()
                            .and_then(facts::rust_module_path_ref_context)
                            .is_some() =>
                    {
                        match local_reference
                            .and_then(|index| self.modules.rust_path_target(file, index))
                        {
                            Some(target) => exact(self.symbols.len() as u32 + target),
                            None => Outcome::Unresolved,
                        }
                    }
                    RefKind::Path | RefKind::Run
                        if matches!(
                            reference.qualifier.as_deref(),
                            Some(facts::HOST_REQUIRED | facts::HOST_OPTIONAL | facts::UNIT_NAME)
                        ) =>
                    {
                        self.resolve_host(file, reference)
                    }
                    RefKind::Path => match self.resolve_path(file, &reference.name) {
                        Outcome::Targets(targets, _)
                            if reference.qualifier.as_deref() == Some(facts::COMPUTED_BASE) =>
                        {
                            Outcome::Targets(
                                targets
                                    .into_iter()
                                    .map(|(target, _)| (target, Confidence::Inferred))
                                    .collect(),
                                Confidence::Inferred,
                            )
                        }
                        outcome => outcome,
                    },
                    RefKind::Mention => self.resolve_mention(
                        file,
                        &references,
                        reference.scope,
                        &reference.name,
                        mention_owner
                            .filter(|&(scope, _)| scope == source)
                            .map(|(_, owner)| owner),
                    ),
                    RefKind::Run => self.resolve_run(file, reference),
                    RefKind::Query => self.resolve_table(file, reference),
                    _ => Outcome::Unresolved,
                }
            };
            if file_type == Some(FileType::Python)
                && reference.kind == RefKind::Call
                && reference.byte != facts::NO_BYTE
                && let Some(rebound) = self.python_rebound(file, reference, &outcome)
            {
                outcome = rebound;
            } else if file_type == Some(FileType::Python)
                && (reference.kind == RefKind::Call || reference.kind.is_value_access())
                && reference.byte != facts::NO_BYTE
                && (!matches!(outcome, Outcome::Targets(_, Confidence::Exact))
                    || self.python_narrowed(file, reference))
                && let Some((typed, library)) = self.python_typed_or_library(file, reference)
                && (library
                    || matches!(typed, Outcome::Targets(..))
                    || !matches!(outcome, Outcome::Targets(..)))
                && !confirms(&typed, &outcome)
            {
                outcome = typed;
            }
            if file_type == Some(FileType::Python)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && source_identity.is_none()
                && matches!(outcome, Outcome::Targets(_, Confidence::Inferred))
                && self.python_unbound(file, imports, reference)
            {
                outcome = Outcome::External;
            }
            // `def load(stream, Loader)` behind `from .loader import *`.
            if file_type == Some(FileType::Python)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && !imports.globs.is_empty()
                && matches!(outcome, Outcome::Targets(_, Confidence::Exact))
                && self.python_binds(file, reference)
            {
                outcome = self
                    .python_typed(file, reference)
                    .unwrap_or(Outcome::Unresolved);
            }
            if file_type == Some(FileType::Python)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && python_shadowed.is_none_or(|kind| kind == "shadowed")
                && let Some(choices) = self.python_choices(file, imports, reference, &outcome)
            {
                outcome = choices;
            }
            // Only `new` calls a class.
            if reference.kind == RefKind::Call
                && source_identity.is_none()
                && reference.qualifier.is_none()
                && file_type == Some(FileType::JavaScript)
                && imports.names.contains_key(reference.name.as_str())
                && let Outcome::Targets(targets, _) = &outcome
                && targets.iter().all(|&(target, _)| {
                    (target as usize) < self.symbols.len()
                        && self.symbols[target as usize].kind == SymKind::Class
                })
            {
                outcome = Outcome::External;
            }
            if matches!(outcome, Outcome::External | Outcome::Unresolved)
                && matches!(reference.kind, RefKind::Call | RefKind::Type)
                && reference.qualifier.is_none()
                && (source_identity.is_none() || source_identity == Some("js:new"))
                && let Some((targets, type_only)) = imports
                    .inferred_names
                    .as_ref()
                    .and_then(|names| names.get(reference.name.as_str()))
                && let [target] = targets.as_slice()
                && self
                    .binding(
                        file,
                        reference.scope,
                        &reference.name,
                        reference.line,
                        reference.byte,
                    )
                    .is_none()
            {
                let kind = self.symbols[*target as usize].kind;
                let allowed = if reference.kind == RefKind::Type {
                    kind.is_type()
                } else {
                    !type_only
                        && (kind.is_callable()
                            || (kind == SymKind::Class && source_identity == Some("js:new")))
                };
                if allowed {
                    outcome = Outcome::Targets(
                        smallvec::smallvec![(*target, Confidence::Inferred)],
                        Confidence::Inferred,
                    );
                }
            }
            #[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
            if reference.kind == RefKind::Call
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(pointed) = self.pointed_calls(file, imports, reference)
            {
                if let Some(Outcome::Targets(held, _)) =
                    self.held_function(file, imports, reference)
                {
                    resolved
                        .edges
                        .extend(held.iter().map(|&(target, confidence)| Edge {
                            source,
                            target,
                            kind: EdgeKind::Uses,
                            confidence,
                            line: reference.line,
                            byte,
                            owner: 0,
                        }));
                }
                outcome = pointed;
            }
            #[cfg(feature = "lang-cpp")]
            if reference.qualifier.is_none()
                && let Outcome::Targets(targets, confidence) = &mut outcome
            {
                self.cpp_retain_made(file, reference, targets, *confidence);
            }
            #[cfg(feature = "lang-cpp")]
            if reference.kind == RefKind::Call {
                // A variable with a templated or deduced type hides whatever else has its name.
                let known = self.cpp_known_local(file, reference);
                if known || !matches!(outcome, Outcome::Targets(_, Confidence::Exact)) {
                    match self.cpp_call(file, imports, reference) {
                        Some(member) => outcome = member,
                        None if known => outcome = Outcome::External,
                        None => {}
                    }
                }
                if let Some(chosen) = self.cpp_overload(file, imports, reference, &outcome) {
                    outcome = chosen;
                }
            }
            if file_type == Some(FileType::VbNet)
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && reference.qualifier.is_none()
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(found) = self.module_method(file, &reference.name)
            {
                outcome = found;
            }
            // `verify(row)` behind `import static shop.Checks.*` and `using static Shop.Checks`
            if matches!(file_type, Some(FileType::Java | FileType::CSharp))
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && !matches!(outcome, Outcome::Targets(_, Confidence::Exact))
            {
                let mut found: Ids = self
                    .static_usings(file)
                    .into_iter()
                    .flat_map(|class| self.members(class, &reference.name))
                    .filter(|&member| {
                        let symbol = &self.symbols[member as usize];
                        symbol.kind.is_callable() && self.takes_count(member, reference.arity)
                    })
                    .collect();
                found.sort_unstable();
                found.dedup();
                // The arguments choose between overloads that are known already.
                let known = matches!(&outcome, Outcome::Targets(targets, _)
                    if targets.iter().any(|(target, _)| found.contains(target)));
                if !found.is_empty() && !known {
                    outcome = pick_members(self, found, Confidence::Exact, reference.arity);
                }
            }
            if self.is_xaml(file) {
                outcome = self.xaml_certainty(file, imports, reference, outcome);
            }
            if self.is_ejs(file) && reference.byte != facts::NO_BYTE {
                outcome = self.ejs_program(file, reference, outcome);
            }
            // `new Shop.Row(1)` names the class, not its constructor.
            if reference.kind == RefKind::Call
                && jvm::is_dotnet(file_type)
                && let Outcome::Targets(targets, _) = &mut outcome
            {
                for (target, _) in targets.iter_mut() {
                    let parent = self
                        .symbols
                        .get(*target as usize)
                        .map_or(NONE, |s| s.parent);
                    // `Sub New` is a constructor, a method named like its class is none.
                    let made = file_type == Some(FileType::CSharp)
                        || self
                            .symbols
                            .get(*target as usize)
                            .is_some_and(|symbol| symbol.signature.contains("Sub New"));
                    if parent != NONE
                        && made
                        && self.symbols[parent as usize].name == reference.name
                        && self.symbols[parent as usize].kind.is_type()
                    {
                        *target = parent;
                    }
                }
                targets.dedup_by_key(|(target, _)| *target);
            }
            // `Settings.MaxItems` with a static property, which is no symbol: the class is used.
            if reference.kind == RefKind::Value
                && file_type == Some(FileType::CSharp)
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(types) = self.static_owner(file, imports, reference)
            {
                outcome = pick(&whole_classes(self, &types), Confidence::Exact);
            }
            // `new Tests.PipelineTests.Logger()`: namespaces and classes around a nested class.
            if reference.kind == RefKind::Call
                && jvm::is_dotnet(file_type)
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(qualifier) = reference.qualifier.as_deref()
                && qualifier.split('.').all(is_identifier)
                && let Some((types, confidence)) = self.resolve_type(
                    file,
                    Some(imports),
                    reference.scope,
                    &format!("{qualifier}.{}", reference.name),
                )
            {
                outcome = pick(&whole_classes(self, &types), confidence);
            }
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(sibling) = self.swift_sibling(file, reference)
            {
                outcome = sibling;
            }
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && !matches!(outcome, Outcome::Targets(_, Confidence::Exact))
                && let Some(found) = self.swift_extended(file, reference)
            {
                outcome = found;
            }
            if file_type == Some(FileType::Swift)
                && let Outcome::Targets(targets, _) = &mut outcome
            {
                if reference.qualifier.is_none() {
                    self.swift_retain_named(file, reference, targets);
                } else if self.swift_unbound(file, reference) {
                    targets.clear();
                }
                if targets.is_empty() {
                    outcome = Outcome::Unresolved;
                }
            }
            // The written type `Row.Cell`.
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Type
                && let Some(qualifier) = reference.qualifier.as_deref()
            {
                let written = format!("{qualifier}.{}", reference.name);
                outcome = self
                    .resolve_type(file, Some(imports), reference.scope, &written)
                    .map_or(Outcome::Unresolved, |(types, confidence)| {
                        pick(&types, confidence)
                    });
            }
            // Swift `Macro.EndList()` of a nested type and `Name.long(x)` of an enum case.
            if file_type == Some(FileType::Swift)
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(qualifier) = reference.qualifier.as_deref()
                && qualifier.split('.').all(is_identifier)
                && qualifier.starts_with(|ch: char| ch.is_ascii_uppercase())
            {
                let nested = format!("{qualifier}.{}", reference.name);
                if let Some((types, confidence)) =
                    self.resolve_type(file, Some(imports), reference.scope, &nested)
                {
                    outcome = pick(&types, confidence);
                } else if let Some((types, confidence)) =
                    self.resolve_type(file, Some(imports), reference.scope, qualifier)
                {
                    let found = self.swift_type_members(&types, &reference.name);
                    if !found.is_empty() {
                        outcome = pick_members(self, found, confidence, reference.arity);
                    }
                }
            }
            // `Self(1)` in `extension Store.Row` or where `Self == Row`.
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && *reference.name == *"Self"
                && reference.qualifier.is_none()
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(own) = self.swift_own(file, reference)
                && let Some(types) = self.swift_written_types(&own)
            {
                outcome = pick(&types, Confidence::Exact);
            }
            // `index.moved(in: x)` of `extension Int`, `rows[0].show()`.
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && matches!(
                    outcome,
                    Outcome::External | Outcome::Ambiguous | Outcome::Unresolved
                )
                && !reference
                    .qualifier
                    .as_deref()
                    .is_some_and(|qualifier| qualifier.starts_with(facts::IMPLICIT_MEMBER))
                && let Some(member) =
                    self.swift_value_member(file, imports, reference, source_identity)
            {
                outcome = member;
            }
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && matches!(
                    outcome,
                    Outcome::External | Outcome::Ambiguous | Outcome::Unresolved
                )
                && let Some(member) = self.swift_outer_member(file, reference, source_identity)
            {
                outcome = member;
            }
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && let Outcome::Targets(targets, _) = &mut outcome
            {
                self.swift_retain_visible(file, imports, reference, targets);
                if targets.is_empty() {
                    outcome = Outcome::Unresolved;
                }
            }
            // `stack.pop().open()` of a `Stack<Row>`: the type arguments tell the receiver.
            #[cfg(feature = "lang-rust")]
            if let Some(flow) = &rust_flow
                && reference.kind == RefKind::Call
                && reference.qualifier.is_some()
                && let Some(found) = flow.path_outcome(reference, &outcome)
            {
                outcome = found;
            } else if let Some(flow) = &rust_flow
                && reference.kind == RefKind::Call
                && reference.qualifier.is_some()
                && let Some(found) = flow.narrowed(reference, &outcome)
            {
                outcome = found;
            } else if let Some(flow) = &rust_flow
                && reference.kind == RefKind::Call
                && reference.qualifier.is_some()
                && (!matches!(outcome, Outcome::Targets(..))
                    || flow.is_newer(reference)
                    || rust::is_pinned(reference))
                && let Some(found) = flow.outcome(reference)
            {
                outcome = found;
            }
            // `result.map_err(S::Error::config)`
            #[cfg(feature = "lang-rust")]
            if let Some(flow) = &rust_flow
                && reference.kind == RefKind::Value
                && !matches!(outcome, Outcome::Targets(..))
                && let Some(found) = flow.path_value(reference)
            {
                outcome = found;
            }
            if file_type == Some(FileType::Rust) && reference.kind == RefKind::Call {
                if self.rust_of_pin(file, reference) {
                    outcome = Outcome::External;
                }
                #[cfg(feature = "lang-rust")]
                if let Some(flow) = &rust_flow
                    && GUESSED.get()
                    && let Outcome::Targets(targets, Confidence::Inferred) = &outcome
                    && flow.refutes(reference, targets)
                {
                    outcome = Outcome::External;
                }
                if let Outcome::Targets(targets, _) = &mut outcome {
                    if let Some(caller) = reference.scope.map(|scope| base + scope)
                        && self.symbols[caller as usize].name == reference.name
                        && reference
                            .qualifier
                            .is_some_and(|path| path.starts_with("self."))
                        && let Some(bound) = self.rust_trait_of(caller)
                    {
                        targets.retain(|(method, _)| !self.rust_derived_instead(*method, bound));
                    }
                    targets.retain(|(target, _)| {
                        self.rust_takes(*target, reference.arity)
                            && !self.rust_hidden_method(file, *target)
                    });
                    if targets.is_empty() {
                        outcome = Outcome::Unresolved;
                    }
                }
            }
            let handed = reference.qualifier.as_deref() == Some(facts::HANDED_PREFIX);
            if handed || !matches!(outcome, Outcome::Targets(..) | Outcome::Ambiguous) {
                match self.handed_functions(file, reference) {
                    // Each of them is what some call hands over.
                    Some(functions) => {
                        let functions = functions.iter();
                        outcome = Outcome::Targets(
                            functions.map(|&it| (it, Confidence::Inferred)).collect(),
                            Confidence::Inferred,
                        );
                    }
                    None if handed => outcome = Outcome::External,
                    None => {}
                }
            }
            if reference.kind == RefKind::Call
                && matches!(file_type, Some(FileType::Elixir | FileType::Erlang))
            {
                outcome = self.beam_call(file, imports, reference, outcome);
            }
            // `cut = function(a)` of a table that a Lua file returns is no global `cut`.
            if file_type == Some(FileType::Lua)
                && reference.qualifier.is_none()
                && let Outcome::Targets(targets, _) = &outcome
                && targets.iter().any(|&(target, _)| {
                    let symbol = self.symbols.get(target as usize);
                    symbol.is_some_and(|symbol| {
                        symbol.signature.starts_with('{')
                            || symbol.parent != NONE
                                && self.symbols[symbol.parent as usize].kind == SymKind::Const
                    })
                })
            {
                outcome = Outcome::Unresolved;
            }
            if file_type == Some(FileType::Ruby)
                && reference.qualifier.is_none()
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && !reference
                    .name
                    .starts_with(|ch: char| ch.is_ascii_uppercase())
                && self.ruby_bare_call(file, reference).is_none()
            {
                outcome = self.ruby_guess(file, reference, outcome);
            }
            // `count + 1`: most signs belong to the language, an open one is no gap.
            if file_type == Some(FileType::Ruby)
                && reference.kind == RefKind::Call
                && ruby::is_sign(&reference.name)
                && !matches!(outcome, Outcome::Targets(..))
            {
                outcome = Outcome::External;
            }
            if file_type == Some(FileType::Dart) {
                outcome = self.dart_private(file, &reference.name, outcome);
            }
            // `new Stopped()` of a nested class that a class above declares.
            if reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some((types, confidence)) =
                    self.inherited_type(file, reference.scope, &reference.name)
            {
                outcome = pick(&types, confidence);
            }
            if file_type == Some(FileType::Php)
                && reference.kind == RefKind::Call
                && !matches!(outcome, Outcome::Targets(..))
                && let Some(member) = self.php_enum_member(file, imports, reference)
            {
                outcome = member;
            }
            #[cfg(feature = "lang-kotlin")]
            if file_type == Some(FileType::Kotlin)
                && reference.kind == RefKind::Call
                && let Some(member) = self.anonymous_member(file, imports, reference, &bodies)
            {
                outcome = member;
            }
            #[cfg(any(feature = "lang-java", feature = "lang-groovy"))]
            if matches!(file_type, Some(FileType::Java | FileType::Groovy))
                && reference.kind == RefKind::Call
            {
                if let Some(member) = self
                    .anonymous_member(file, imports, reference, &bodies)
                    .or_else(|| self.body_member(file, reference))
                {
                    outcome = member;
                } else if !matches!(outcome, Outcome::Targets(_, Confidence::Exact))
                    && let Some(member) = self.constant_member(file, imports, reference)
                {
                    outcome = member;
                }
                let is_type =
                    |&(id, _): &(u32, Confidence)| self.symbols[id as usize].kind.is_type();
                if bare.contains(&reference.byte)
                    && matches!(&outcome, Outcome::Targets(targets, _) if targets.iter().any(is_type))
                {
                    outcome = Outcome::External;
                }
            }
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-kotlin",
                feature = "lang-scala",
                feature = "lang-groovy"
            ))]
            if reference.kind == RefKind::Call
                && let Some(&(before, confidence)) = call_chains
                    .get(&reference.byte)
                    .and_then(|before| called.get(before))
                && let Some(member) = self.chained_member(reference, before, confidence)
            {
                outcome = member;
            }
            // `injector.getInstance(Row.class).go()`, `rows.get(0).go()`, `rows.forEach(row -> row.go())`
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-dart",
                feature = "lang-kotlin",
                feature = "lang-swift"
            ))]
            if has_flow
                && reference.kind == RefKind::Call
                && reference.qualifier.is_some()
                && !matches!(outcome, Outcome::Targets(_, Confidence::Exact))
            {
                let before = call_chains.get(&reference.byte).copied();
                let receiver = self.flow_receiver(file, imports, reference, before);
                let found = receiver.as_deref().and_then(|receiver| {
                    self.flow_targets(reference, receiver)
                        .or_else(|| self.flow_extension(receiver, &outcome))
                });
                let found = found.or_else(|| {
                    self.dart_extension((file, imports), reference, receiver.as_deref(), &outcome)
                });
                if let Some(found) = found {
                    outcome = found;
                }
            }
            #[cfg(feature = "lang-csharp")]
            if file_type == Some(FileType::CSharp)
                && reference.kind == RefKind::Call
                && self.extends_a_class(&reference.name)
                && let before = call_chains.get(&reference.byte).copied()
                && let Some(found) =
                    self.receiving_extensions((file, imports, reference), before, &outcome)
            {
                outcome = found;
            }
            if jvm::is_dotnet(file_type) {
                outcome = self.seen_targets(file, outcome);
            }
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-kotlin",
                feature = "lang-scala",
                feature = "lang-groovy"
            ))]
            if matches!(file_type, Some(FileType::Kotlin | FileType::CSharp))
                && let Outcome::Targets(targets, _) = &outcome
                && let Some(extension) = self.extension_beside(file, imports, reference, targets)
            {
                outcome = extension;
            }
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-kotlin",
                feature = "lang-scala",
                feature = "lang-groovy"
            ))]
            if file_type == Some(FileType::CSharp)
                && reference.kind == RefKind::Call
                && let Outcome::Targets(targets, _) = &outcome
                && let forms = call_arguments.get(&reference.byte).copied()
                && let Some(class) =
                    self.made_class((file, imports), &reference.name, forms, targets)
            {
                outcome = exact(class);
            }
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-kotlin",
                feature = "lang-scala",
                feature = "lang-groovy"
            ))]
            if matches!(file_type, Some(FileType::Java | FileType::CSharp))
                && reference.kind == RefKind::Call
                && reference.arity != facts::NO_ARITY
                && let Outcome::Targets(targets, _) = &mut outcome
            {
                let forms = call_arguments.get(&reference.byte).copied();
                self.retain_callable(file, imports, reference, forms, targets);
                if targets.is_empty() {
                    outcome = Outcome::Unresolved;
                }
            }
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-kotlin",
                feature = "lang-scala",
                feature = "lang-groovy"
            ))]
            if reference.kind == RefKind::Call
                && !matches!(
                    file_type,
                    Some(FileType::Cpp | FileType::Swift | FileType::Dart)
                )
                && let Outcome::Targets(targets, confidence) = &outcome
                && (targets.len() > 1
                    || file_type == Some(FileType::CSharp)
                        && (reference.qualifier.is_some() && self.extends_a_class(&reference.name)
                            || targets.first().is_some_and(|&(target, _)| {
                                self.symbols[target as usize]
                                    .signature
                                    .contains("override ")
                            })))
                && let unknown = (file_type == Some(FileType::CSharp)
                    && (1..8).contains(&reference.arity))
                .then(|| vec!["?"; usize::from(reference.arity)].join(","))
                && let Some(forms) = call_arguments
                    .get(&reference.byte)
                    .copied()
                    // No argument with a type that is known.
                    .or(unknown.as_deref())
                    // `Row::class.asTypeName()`: the receiver tells extensions apart.
                    .or_else(|| (file_type == Some(FileType::Kotlin)).then_some(""))
                    // `Policy.NoOp()` is no `NoOp<T>()`.
                    .or_else(|| {
                        (file_type == Some(FileType::CSharp) && reference.arity == 0).then_some("")
                    })
                && let Some(chosen) =
                    self.matching_overloads(file, imports, reference, forms, targets, *confidence)
            {
                outcome = chosen;
            }
            if file_type == Some(FileType::Swift)
                && reference.kind == RefKind::Call
                && let Outcome::Targets(targets, _) = &mut outcome
                && let Some(forms) = call_arguments
                    .get(&reference.byte)
                    .copied()
                    .or_else(|| (reference.arity == 0).then_some(""))
            {
                let all = targets.clone();
                let given = self.swift_closures(file, reference, forms);
                targets.retain(|&mut (target, _)| self.swift_takes_labels(target, &given));
                if targets.is_empty() {
                    *targets = self.swift_above(&given, &all);
                }
                if targets.is_empty() {
                    outcome = Outcome::Unresolved;
                } else if targets.len() > 1
                    && let Some(chosen) =
                        self.swift_overloads(file, imports, reference, forms, targets)
                {
                    outcome = chosen;
                }
                if let Outcome::Targets(targets, _) = &mut outcome {
                    self.swift_dispatch(file, imports, reference, targets);
                }
            }
            #[cfg(any(
                feature = "lang-java",
                feature = "lang-csharp",
                feature = "lang-dart",
                feature = "lang-kotlin",
                feature = "lang-swift"
            ))]
            if has_flow && reference.kind == RefKind::Call && reference.byte != facts::NO_BYTE {
                let before = call_chains.get(&reference.byte).copied();
                flow::keep_call(reference, before, &outcome);
            }
            if !call_chains.is_empty()
                && reference.kind == RefKind::Call
                && let Outcome::Targets(targets, confidence) = &outcome
                && let [(target, _)] = targets.as_slice()
            {
                called.insert(reference.byte, (*target, *confidence));
            }
            if file_type == Some(FileType::Lisp)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(made) = self.lisp_made(file, imports, reference)
            {
                outcome = made;
            }
            #[cfg(feature = "lang-ocaml")]
            if file_type == Some(FileType::OCaml)
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && let Some(line) = call_arguments.get(&reference.byte)
                && let Some(chosen) = self.ocaml_value(file, reference, line)
            {
                outcome = chosen;
            }
            if file_type == Some(FileType::Apex)
                && let Some(line) = call_arguments.get(&reference.byte)
            {
                outcome = self.apex_use(file, reference, line);
            }
            if file_type == Some(FileType::PowerShell)
                && let Some(line) = call_arguments.get(&reference.byte)
            {
                outcome = self.powershell_use(file, line);
            }
            if file_type == Some(FileType::Xml)
                && let Some(form) = reference
                    .qualifier
                    .as_deref()
                    .and_then(|qualifier| qualifier.strip_prefix(facts::SALESFORCE_NAME))
            {
                outcome = self.salesforce_name(file, form, &reference.name);
            }
            #[cfg(feature = "lang-solidity")]
            if file_type == Some(FileType::Solidity)
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && let Some(line) = call_arguments.get(&reference.byte)
                && let Some(chosen) = self.solidity_use(file, reference, line)
            {
                outcome = chosen;
            }
            #[cfg(feature = "lang-pascal")]
            if file_type == Some(FileType::Pascal)
                && matches!(reference.kind, RefKind::Call | RefKind::Value)
                && let Some(line) = call_arguments.get(&reference.byte)
                && let Some(chosen) = self.pascal_call(file, reference, line, &outcome)
            {
                outcome = chosen;
            }
            #[cfg(feature = "lang-fortran")]
            if file_type == Some(FileType::Fortran)
                && reference.kind == RefKind::Call
                && let Some(line) = call_arguments.get(&reference.byte)
                && let Some(chosen) = self.fortran_call(file, reference, line, &outcome)
            {
                outcome = chosen;
            }
            // `map(keys, rows)`: only the arguments of a call tell a deprecated name from the
            // function of Julia.
            #[cfg(feature = "lang-julia")]
            if file_type == Some(FileType::Julia)
                && reference.kind == RefKind::Value
                && let Outcome::Targets(targets, _) = &outcome
                && targets.iter().any(|&(target, _)| {
                    let symbol = self.symbols.get(target as usize);
                    symbol
                        .is_some_and(|symbol| symbol.signature.contains(julia_methods::DEPRECATED))
                })
            {
                outcome = Outcome::Unresolved;
            }
            #[cfg(feature = "lang-julia")]
            let mut followed = julia_methods::Followed::default();
            #[cfg(feature = "lang-julia")]
            if file_type == Some(FileType::Julia)
                && reference.kind == RefKind::Call
                && julia_builtin.is_none()
                && let forms = call_arguments.get(&reference.byte).copied()
                && let Some(chosen) = self.julia_methods(
                    file,
                    imports,
                    reference,
                    forms.unwrap_or(""),
                    &outcome,
                    &mut followed,
                )
            {
                outcome = chosen;
            }
            // `rep(x)` runs the function of R unless `x` is of the class that a `setMethod` names.
            if file_type == Some(FileType::R)
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && matches!(&outcome, Outcome::Targets(targets, _) if self.r_only_methods(targets))
            {
                outcome = Outcome::External;
            }
            // `hook(1)`, `handlers[Open](x)`: the function a variable holds is unknown, the
            // variable is used.
            // `#'load` names a Common Lisp function without calling it.
            let mut holds = file_type == Some(FileType::Lisp)
                && reference
                    .qualifier
                    .as_deref()
                    .is_some_and(|qualifier| qualifier.starts_with(facts::LISP_FUNCTION));
            // `new Shelf__c()` creates a row of a described object.
            holds |= file_type == Some(FileType::Apex)
                && matches!(&outcome, Outcome::Targets(targets, _)
                    if targets.iter().all(|(target, _)| *target >= self.symbols.len() as u32));
            #[cfg(feature = "lang-julia")]
            {
                holds |= followed.open;
            }
            // Ruby writes a constant like a class: `LIMIT`, `Limits::MAX`. PHP keeps functions and
            // constants apart: `limit()` never names a constant.
            if ((reference.kind == RefKind::Call
                && !matches!(file_type, Some(FileType::Php | FileType::Apex)))
                || (reference.kind == RefKind::Type && file_type == Some(FileType::Ruby)))
                && matches!(outcome, Outcome::External | Outcome::Unresolved)
                && let Some(held) = self.held_function(file, imports, reference)
            {
                outcome = held;
                holds = true;
            }
            // `mday <- day`: a call of `mday` runs `day`.
            if file_type == Some(FileType::R)
                && reference.kind == RefKind::Call
                && let Some(meant) = self.r_alias(&outcome)
                && let same = (Ref {
                    name: meant.into(),
                    ..reference.clone()
                })
                && let Outcome::Targets(targets, confidence) =
                    self.resolve_ref(file, imports, &same)
            {
                outcome = Outcome::Targets(targets, confidence);
                holds = false;
            }
            if reference.kind == RefKind::Path
                || (reference.kind == RefKind::Mention && reference.name.contains('/'))
            {
                mention_owner = None;
            }
            if matches!(reference.kind, RefKind::Path | RefKind::Mention)
                && let Outcome::Targets(targets, _) = &outcome
                && let [(target, _)] = targets.as_slice()
                && *target >= self.symbols.len() as u32
            {
                mention_owner = Some((source, *target - self.symbols.len() as u32));
            }
            match outcome {
                Outcome::Targets(mut targets, confidence) => {
                    if cfamily::is_cfamily(file_type) && reference.kind == RefKind::Call {
                        let expanded =
                            self.macro_expansion_targets(file, imports, reference, &targets);
                        targets.extend(expanded);
                    }
                    let source_is_test = if file_type == Some(FileType::Rust) && source < file_node
                    {
                        let flags = self.symbols[source as usize].flags;
                        flags & (facts::FLAG_TEST | facts::FLAG_ENTRY)
                            == facts::FLAG_TEST | facts::FLAG_ENTRY
                    } else {
                        file_is_test || (source < file_node && self.is_test(source))
                    };
                    let mut kind = match reference.kind {
                        RefKind::Call if holds => EdgeKind::Uses,
                        RefKind::Call => EdgeKind::Calls,
                        RefKind::Value => EdgeKind::Uses,
                        RefKind::Inherit => EdgeKind::Inherits,
                        RefKind::Path => EdgeKind::References,
                        // `class="card"` in markup uses the rule; prose only mentions it.
                        RefKind::Mention
                            if reference.name.starts_with(['.', '#', '@'])
                                && !matches!(file_type, Some(FileType::Markdown)) =>
                        {
                            EdgeKind::Uses
                        }
                        RefKind::Mention => EdgeKind::Mentions,
                        RefKind::Run => EdgeKind::Runs,
                        RefKind::Query => {
                            match facts::TableName::decode(reference.qualifier.as_deref()).access {
                                facts::TableAccess::Read => EdgeKind::Queries,
                                facts::TableAccess::Write => EdgeKind::Writes,
                                facts::TableAccess::Call => EdgeKind::Calls,
                            }
                        }
                        _ => EdgeKind::Uses,
                    };
                    if kind == EdgeKind::Calls && source_is_test {
                        kind = EdgeKind::Tests;
                    }
                    // C-family declarations stand for their definitions.
                    let targets: Vec<(u32, Confidence)> = targets
                        .into_iter()
                        .flat_map(|(target, target_confidence)| {
                            let mut meant = self.definitions_of(target);
                            if meant.is_empty() {
                                meant.push(target);
                            }
                            meant
                                .into_iter()
                                .map(move |target| (target, target_confidence))
                        })
                        .filter(|(target, _)| {
                            let Some(target_symbol) = self.symbols.get(*target as usize) else {
                                return true;
                            };
                            if source_rust_cfg == 0
                                || self.file_type(target_symbol.file) != Some(FileType::Rust)
                            {
                                return true;
                            }
                            let target_rust_cfg = target_symbol.flags
                                & (facts::FLAG_RUST_CFG_UNIX | facts::FLAG_RUST_CFG_NOT_UNIX);
                            !((source_rust_cfg & facts::FLAG_RUST_CFG_UNIX != 0
                                && target_rust_cfg & facts::FLAG_RUST_CFG_NOT_UNIX != 0)
                                || (source_rust_cfg & facts::FLAG_RUST_CFG_NOT_UNIX != 0
                                    && target_rust_cfg & facts::FLAG_RUST_CFG_UNIX != 0))
                        })
                        .collect();
                    // A Rust name can still have multiple definitions after cfg filtering.
                    // Inferred implementations do not compete with an exact trait declaration.
                    let mut direct = targets
                        .iter()
                        .filter(|(_, certainty)| *certainty == Confidence::Exact)
                        .map(|&(id, _)| id);
                    let confidence = if file_type == Some(FileType::Rust)
                        && confidence == Confidence::Exact
                        && targets.len() > 1
                        && matches!(
                            reference.kind,
                            RefKind::Call | RefKind::Type | RefKind::Value
                        )
                        && let Some(first) = direct.next()
                        && direct.any(|id| id != first)
                    {
                        Confidence::Inferred
                    } else {
                        confidence
                    };
                    for (target, target_confidence) in targets {
                        if reference_index >= first_import {
                            let local = self
                                .symbols
                                .get(source as usize)
                                .is_some_and(|scope| scope.kind != SymKind::Mod);
                            let user = if local { source } else { file_node };
                            if !reached
                                .get_or_insert_with(|| {
                                    let edges = resolved.edges.iter();
                                    edges
                                        .flat_map(|edge| {
                                            [(edge.source, edge.target), (file_node, edge.target)]
                                        })
                                        .collect()
                                })
                                .insert((user, target))
                            {
                                continue;
                            }
                        }
                        // Go T(x) converts a value when T resolves to a type; it does not call T.
                        let kind = if reference.kind == RefKind::Call
                            && self.symbols.get(target as usize).is_some_and(|s| {
                                (file_type == Some(FileType::Go) && s.kind.is_type())
                                    || (file_type == Some(FileType::Cpp)
                                        && matches!(s.kind, SymKind::Alias | SymKind::Enum))
                            }) {
                            // Go `T(x)` type conversion and a C++ functional cast to a typedef:
                            // a type use, not an invocation.
                            EdgeKind::Uses
                        } else {
                            kind
                        };
                        if target == source || self.is_trivial(source, target, kind, reference.kind)
                        {
                            continue;
                        }
                        // One base list names the superclass and the interfaces (Pascal
                        // `class(TBase, IRoute)`, Kotlin `: Base(), Route`): a class
                        // naming an interface implements it.
                        let kind = if kind == EdgeKind::Inherits
                            && source < file_node
                            && !matches!(self.symbols[source as usize].kind, SymKind::Iface)
                            && self.symbols[target as usize].kind == SymKind::Iface
                        {
                            EdgeKind::Implements
                        } else if kind == EdgeKind::Uses
                            && reference.kind == RefKind::Value
                            && matches!(file_type, Some(FileType::Pascal | FileType::Ruby))
                            && self.symbols[target as usize].kind.is_callable()
                            && (file_type != Some(FileType::Pascal)
                                || parameter_count(
                                    &self.symbols[target as usize].signature,
                                    &self.symbols[target as usize].name,
                                )
                                .is_none_or(|(required, _, _)| required == 0))
                        {
                            // Pascal and Ruby call parameterless routines without parentheses.
                            if source_is_test {
                                EdgeKind::Tests
                            } else {
                                EdgeKind::Calls
                            }
                        } else {
                            kind
                        };
                        // Julia `Base.length(q::Queue)` extends a generic function: a call of
                        // `length` reaches it only for arguments of that type.
                        let dispatch = file_type == Some(FileType::Julia)
                            && reference.qualifier.is_none()
                            && self.symbols[target as usize]
                                .signature
                                .contains(&format!("Base.{}(", reference.name));
                        // C++: an unqualified name reaches a namespace that encloses the
                        // reference; another namespace needs a `using` the graph does not track.
                        let foreign_namespace = file_type == Some(FileType::Cpp)
                            && reference.qualifier.is_none()
                            && source < file_node
                            && !self
                                .namespaces(source)
                                .starts_with(&self.namespaces(target));
                        // A file-level macro argument can name a precise method without
                        // proving that its expansion runs that method as a test.
                        let unowned_test = kind == EdgeKind::Tests
                            && file_type == Some(FileType::Rust)
                            && source == file_node;
                        let target_confidence = if dispatch || foreign_namespace || unowned_test {
                            Confidence::Inferred
                        } else {
                            target_confidence
                        };
                        resolved.edges.push(Edge {
                            source,
                            target,
                            kind,
                            confidence: confidence.max(target_confidence),
                            line: reference.line,
                            byte,
                            owner: 0,
                        });
                    }
                }
                Outcome::External => {}
                Outcome::Ambiguous => {
                    resolved.ambiguous += 1;
                    resolved.ambiguous_names.push(reference.name);
                }
                Outcome::Unresolved => {
                    // Literal paths in code may name generated or remote files; only documents
                    // promise that their references exist.
                    let from_doc = self.input.files[file as usize].role == Role::Doc;
                    let required = reference.qualifier.as_deref() == Some(facts::HOST_REQUIRED);
                    if required
                        || (from_doc || reference.kind != RefKind::Path) && self.is_stale(reference)
                    {
                        resolved
                            .stale
                            .push((source, reference.line, reference.name));
                    }
                    // An unresolved reference to a name some symbol carries may target it.
                    if matches!(reference.kind, RefKind::Call | RefKind::Value)
                        && self.by_name.contains_key(reference.name.as_str())
                    {
                        resolved.ambiguous_names.push(reference.name);
                    }
                }
            }
        }
        if let Some(sources) = imports.bash.as_deref() {
            resolved.edges.extend_from_slice(&sources.edges);
        }
        for &(line, to) in &imports.files {
            resolved.edges.push(Edge {
                source: file_node,
                target: self.symbols.len() as u32 + to,
                kind: EdgeKind::Imports,
                confidence: Confidence::Exact,
                line,
                byte: facts::NO_BYTE,
                owner: 0,
            });
        }
        if self.file_type(file) == Some(FileType::Go) {
            resolved.edges.extend(self.go_embed_edges(file));
        }
        if let Some(targets) = &imports.inferred_files {
            for &target in targets.iter() {
                if !imports.has_file(target) {
                    resolved.edges.push(Edge {
                        source: file_node,
                        target: self.symbols.len() as u32 + target,
                        kind: EdgeKind::Imports,
                        confidence: Confidence::Inferred,
                        line: 1,
                        byte: facts::NO_BYTE,
                        owner: 0,
                    });
                }
            }
        }
        resolved
    }

    /// A literal relative path: relative to the referring file, then to the root.
    /// Contract `implements` edges (inferred): code functions and methods whose normalized name
    /// equals an OpenAPI `operationId`, a Protobuf rpc or a GraphQL root field (`Query`,
    /// `Mutation`, `Subscription`). A Protobuf rpc additionally requires the handler's owning
    /// type to be named after the service; a GraphQL `resolve<Field>` handler additionally
    /// requires resolver evidence (an owner or a resolver-named file). Ambiguous or
    /// unevidenced matches produce no edge.
    fn contract_edges(&self) -> Vec<Edge> {
        let normalize = |name: &str| name.to_ascii_lowercase().replace(['_', '-'], "");
        // Identifier words for owner/service affinity: `UserServiceHandler` is
        // [user, service, handler], `NotUserService` is [not, user, service].
        let words = |name: &str| -> Vec<String> {
            let chars: Vec<char> = name.chars().collect();
            let mut words = Vec::new();
            let mut current = String::new();
            for (index, &ch) in chars.iter().enumerate() {
                if !ch.is_alphanumeric() {
                    if !current.is_empty() {
                        words.push(std::mem::take(&mut current));
                    }
                    continue;
                }
                let previous = index.checked_sub(1).and_then(|i| chars.get(i)).copied();
                let next = chars.get(index + 1).copied();
                let boundary = ch.is_uppercase()
                    && (previous.is_some_and(|p| p.is_lowercase() || p.is_numeric())
                        || (previous.is_some_and(|p| p.is_uppercase())
                            && next.is_some_and(|n| n.is_lowercase())));
                if boundary && !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
                current.push(ch);
            }
            if !current.is_empty() {
                words.push(current);
            }
            words.iter().map(|word| word.to_ascii_lowercase()).collect()
        };
        let contract_file = |file: u32| {
            matches!(
                self.file_type(file),
                Some(FileType::Proto | FileType::GraphQl)
            )
        };
        let mut handlers: HashMap<String, Vec<u32>> = HashMap::default();
        let mut resolvers: HashMap<String, Vec<u32>> = HashMap::default();
        for (id, symbol) in self.symbols.iter().enumerate() {
            let code = self
                .file_type(symbol.file)
                .is_some_and(|file_type| file_type.is_code())
                && self.file_type(symbol.file) != Some(FileType::Sql)
                && self.input.files[symbol.file as usize].role == Role::Src;
            if code
                && matches!(symbol.kind, SymKind::Fn | SymKind::Method)
                && !self
                    .source_identity_of_symbol(id as u32)
                    .is_some_and(|identity| identity.starts_with("js-expression:"))
            {
                handlers
                    .entry(normalize(&symbol.name))
                    .or_default()
                    .push(id as u32);
                let field = symbol
                    .name
                    .strip_prefix("resolve")
                    .or_else(|| symbol.name.strip_prefix("Resolve"))
                    .filter(|rest| rest.starts_with(char::is_uppercase));
                if let Some(field) = field {
                    let owner = self.owner_name(id as u32);
                    let path = &self.input.files[symbol.file as usize].path;
                    if !owner.is_empty() || path.to_ascii_lowercase().contains("resolver") {
                        resolvers
                            .entry(normalize(field))
                            .or_default()
                            .push(id as u32);
                    }
                }
            }
        }
        let mut edges = Vec::new();
        for (id, contract) in self.symbols.iter().enumerate() {
            let parent = (contract.parent != NONE).then(|| &self.symbols[contract.parent as usize]);
            let service = match (contract.kind, self.file_type(contract.file)) {
                (SymKind::Op, _) if !contract.name.contains(' ') => String::new(),
                (SymKind::Method, Some(FileType::Proto)) => parent
                    .map(|service| service.name)
                    .unwrap_or_default()
                    .to_string(),
                (SymKind::Method, Some(FileType::GraphQl))
                    if parent.is_some_and(|root| {
                        matches!(root.name.as_str(), "Query" | "Mutation" | "Subscription")
                    }) =>
                {
                    String::new()
                }
                _ => continue,
            };
            let key = normalize(&contract.name);
            let usable = |index: &HashMap<String, Vec<u32>>| -> Ids {
                index
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&handler| !contract_file(self.symbols[handler as usize].file))
                    .collect()
            };
            let candidates = usable(&handlers);
            let graphql = self.file_type(contract.file) == Some(FileType::GraphQl);
            let chosen: Ids = if !service.is_empty() {
                // Protobuf: the owning type's words must start with the service
                // words (`OrderServiceHandler` serves `OrderService`;
                // `NotOrderService` does not).
                let service_words = words(&service);
                let owned: Ids = candidates
                    .into_iter()
                    .filter(|&handler| {
                        let owner = self.owner_name(handler);
                        let owner_words = words(&owner);
                        let named = owner_words.len() >= service_words.len()
                            && owner_words
                                .iter()
                                .zip(&service_words)
                                .all(|(owner, service)| owner == service);
                        // A handler type that embeds a generated type named after
                        // the service (`server` embedding
                        // `UnimplementedUserServiceServer`) also serves it. The
                        // owning type comes from the parent symbol or, for
                        // languages whose methods carry no type parent, from the
                        // module's type index under the owner name.
                        let handler_symbol = &self.symbols[handler as usize];
                        let mut owner_types: Ids = Ids::new();
                        if handler_symbol.parent != NONE
                            && self.symbols[handler_symbol.parent as usize].kind.is_type()
                        {
                            owner_types.push(handler_symbol.parent);
                        }
                        if !owner.is_empty() {
                            let module = self.module_of(handler_symbol.file);
                            if let Some(types) = self.types.get(&(module, &*owner)) {
                                owner_types.extend(types.iter().copied());
                            }
                        }
                        owner_types.sort_unstable();
                        owner_types.dedup();
                        let embedded = !service_words.is_empty()
                            && owner_types.iter().any(|&owner_type| {
                                self.supertypes.get(&owner_type).into_iter().flatten().any(
                                    |&supertype| {
                                        let supertype_words =
                                            words(&self.symbols[supertype as usize].name);
                                        supertype_words
                                            .windows(service_words.len())
                                            .any(|window| window == service_words.as_slice())
                                    },
                                )
                            });
                        named || embedded
                    })
                    .collect();
                if owned.len() == 1 { owned } else { Ids::new() }
            } else if graphql && candidates.is_empty() {
                let resolvers = usable(&resolvers);
                if resolvers.len() == 1 {
                    resolvers
                } else {
                    Ids::new()
                }
            } else if candidates.len() == 1 {
                candidates
            } else {
                Ids::new()
            };
            for handler in chosen {
                edges.push(Edge {
                    source: handler,
                    target: id as u32,
                    kind: EdgeKind::Implements,
                    confidence: Confidence::Inferred,
                    line: self.symbols[handler as usize].line,
                    byte: facts::NO_BYTE,
                    owner: 0,
                });
            }
        }
        edges
    }

    /// What a task runs: a script path (a directory means its `main.go`, `main.rs`, `__main__.py`
    /// or `index` file), a task of the same file (`needs`, prerequisites, `depends_on`), or a
    /// Makefile target (`make t`) or package script (`npm run t`) elsewhere, nearest first.
    /// A path of the host or the name of a unit. The place of the definition proves where the root
    /// of the host lies: `etc/systemd/system/app.service` puts `/opt/app` at `opt/app`. A
    /// definition kept elsewhere, such as `deploy/app.service`, is installed later, so its
    /// program is only inferred from the end of the path and never missing.
    fn resolve_host(&self, file: u32, reference: &Ref) -> Outcome {
        let path = self.input.files[file as usize].path.as_str();
        let name = reference.name.as_str();
        if reference.qualifier.as_deref() == Some(facts::UNIT_NAME) {
            let folder = |symbol: u32| {
                let other = &self.input.files[self.symbols[symbol as usize].file as usize].path;
                modules::parent_dir(other)
            };
            let units: Ids = self
                .by_name
                .get(name)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&symbol| self.symbols[symbol as usize].kind == SymKind::Svc)
                .collect();
            // The own folder, or the one above a drop-in, before other places.
            let own = modules::parent_dir(path);
            let near = units
                .iter()
                .copied()
                .find(|&symbol| folder(symbol) == own)
                .or_else(|| {
                    let above = modules::parent_dir(own);
                    units
                        .iter()
                        .copied()
                        .find(|&symbol| folder(symbol) == above)
                });
            return match (near, units.as_slice()) {
                (Some(unit), _) | (None, &[unit]) => exact(unit),
                (None, []) => Outcome::External,
                _ => Outcome::Ambiguous,
            };
        }
        let files = self.symbols.len() as u32;
        if let Some(root) = facts::host_root(path) {
            let target = normalize_path(&format!("{root}{}", name.trim_start_matches('/')));
            return match self.path_index.get(target.as_str()) {
                Some(&found) if found != file => exact(files + found),
                Some(_) => Outcome::External,
                None if reference.qualifier.as_deref() == Some(facts::HOST_REQUIRED) => {
                    Outcome::Unresolved
                }
                None => Outcome::External,
            };
        }
        if reference.kind != RefKind::Run {
            return Outcome::External;
        }
        let parts: Vec<&str> = name.split('/').filter(|part| !part.is_empty()).collect();
        for skip in 0..parts.len().saturating_sub(1) {
            let end = parts[skip..].join("/");
            let mut found = self.input.files.iter().enumerate().filter(|(_, other)| {
                other
                    .path
                    .strip_suffix(end.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
            });
            match (found.next(), found.next()) {
                (Some((only, _)), None) => {
                    return Outcome::Targets(
                        smallvec::smallvec![(files + only as u32, Confidence::Inferred)],
                        Confidence::Inferred,
                    );
                }
                (Some(_), Some(_)) => return Outcome::Ambiguous,
                _ => {}
            }
        }
        Outcome::External
    }

    fn resolve_run(&self, file: u32, reference: &Ref) -> Outcome {
        let name = reference.name.as_str();
        let task_kind = |symbol: u32| {
            matches!(
                self.symbols[symbol as usize].kind,
                SymKind::Task | SymKind::Svc
            )
        };
        match reference.qualifier.as_deref() {
            Some(runner @ ("make" | "npm")) => {
                let manifest = if runner == "make" {
                    "Makefile"
                } else {
                    "package.json"
                };
                let candidates: Ids = self
                    .by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&symbol| {
                        task_kind(symbol)
                            && self.input.files[self.symbols[symbol as usize].file as usize]
                                .path
                                .rsplit('/')
                                .next()
                                .is_some_and(|file_name| {
                                    file_name == manifest
                                        || (runner == "make" && file_name.ends_with(".mk"))
                                })
                    })
                    .collect();
                let dir = modules::parent_dir(&self.input.files[file as usize].path);
                let nearest = candidates.iter().copied().max_by_key(|&symbol| {
                    let other = modules::parent_dir(
                        &self.input.files[self.symbols[symbol as usize].file as usize].path,
                    );
                    let shared = dir
                        .split('/')
                        .zip(other.split('/'))
                        .take_while(|(a, b)| a == b)
                        .count();
                    (shared, std::cmp::Reverse(other.len()))
                });
                match nearest {
                    Some(symbol) if candidates.len() == 1 => exact(symbol),
                    Some(symbol) => Outcome::Targets(
                        smallvec::smallvec![(symbol, Confidence::Inferred)],
                        Confidence::Inferred,
                    ),
                    None => Outcome::External,
                }
            }
            _ if name.contains('/') || name.contains('.') => {
                let path = name.trim_start_matches("./");
                for candidate in [
                    path.to_owned(),
                    format!("{path}/main.go"),
                    format!("{path}/main.rs"),
                    format!("{path}/__main__.py"),
                    format!("{path}/index.ts"),
                    format!("{path}/index.js"),
                ] {
                    if let Some(found) = self.file_by_path(file, &candidate)
                        && found != file
                    {
                        return exact(self.symbols.len() as u32 + found);
                    }
                }
                Outcome::Unresolved
            }
            _ => {
                let base = self.base[file as usize];
                let local: Ids = self
                    .facts(file)
                    .map(|facts| {
                        facts
                            .symbols
                            .iter()
                            .enumerate()
                            .filter(|(_, symbol)| *symbol.name == *name)
                            .map(|(position, _)| base + position as u32)
                            .filter(|&symbol| task_kind(symbol))
                            .collect()
                    })
                    .unwrap_or_default();
                pick(&local, Confidence::Exact)
            }
        }
    }

    /// An SQL table, view or routine named in a statement: a definition of its schema, then of its
    /// file, then the ones nearest to the file (longest shared directory prefix). One is exact,
    /// several (migrations recreating a table) are inferred.
    fn resolve_table(&self, file: u32, reference: &Ref) -> Outcome {
        let named = facts::TableName::decode(reference.qualifier.as_deref());
        let known = if named.access == facts::TableAccess::Call {
            &self.sql_routines
        } else {
            &self.tables
        };
        let Some(all) = known.get(&reference.name.to_ascii_lowercase()) else {
            return Outcome::External;
        };
        // `EXEC SQL DECLARE T TABLE` in COBOL repeats what a `CREATE TABLE` says.
        let repeats =
            |id: u32| self.file_type(self.symbols[id as usize].file) == Some(FileType::Cobol);
        let created: Ids;
        let all = if all.iter().any(|&id| repeats(id)) && !all.iter().all(|&id| repeats(id)) {
            created = all.iter().copied().filter(|&id| !repeats(id)).collect();
            &created
        } else {
            all
        };
        let owned = |schema: &str| -> Ids {
            all.iter()
                .copied()
                .filter(|&id| self.sql_schema(id).eq_ignore_ascii_case(schema))
                .collect()
        };
        let default = facts::is_default_schema(named.schema);
        let mut sure = named.sure;
        let in_file = |tables: &Ids| -> Ids {
            tables
                .iter()
                .copied()
                .filter(|&id| self.symbols[id as usize].file == file)
                .collect()
        };
        let mut tables = owned(if default { "" } else { named.schema });
        if tables.is_empty() {
            if named.stated && !default {
                // A schema that no definition states: one without a schema may be meant.
                tables = owned("");
                sure = false;
            } else if named.schema.is_empty() || !named.stated {
                tables = owned("");
                if tables.is_empty() {
                    // Only a search path set elsewhere can lead to another schema.
                    tables = all.clone();
                    sure = false;
                }
            }
        }
        if tables.is_empty() {
            return Outcome::External;
        }
        let here = in_file(&tables);
        if !here.is_empty() {
            tables = here;
        } else if (named.schema.is_empty() || !named.stated) && !in_file(all).is_empty() {
            // The file has a table of the name in another schema.
            sure = false;
        }
        self.sure_tables(sure, self.nearest_tables(file, &tables))
    }

    fn sure_tables(&self, sure: bool, outcome: Outcome) -> Outcome {
        match outcome {
            Outcome::Targets(targets, _) if !sure => Outcome::Targets(
                targets
                    .into_iter()
                    .map(|(target, _)| (target, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
            outcome => outcome,
        }
    }

    /// The schema that a definition states, empty for the default one.
    fn sql_schema(&self, id: u32) -> &str {
        let file = self.symbols[id as usize].file;
        let local = (id - self.base[file as usize]) as usize;
        self.facts(file)
            .map_or("", |facts| facts.symbols[local].owner.as_ref())
    }

    fn nearest_tables(&self, file: u32, tables: &Ids) -> Outcome {
        let dir = modules::parent_dir(&self.input.files[file as usize].path);
        let shared = |table: u32| {
            let other = modules::parent_dir(
                &self.input.files[self.symbols[table as usize].file as usize].path,
            );
            dir.split('/')
                .zip(other.split('/'))
                .take_while(|(a, b)| a == b)
                .count()
        };
        let best = tables
            .iter()
            .map(|&table| shared(table))
            .max()
            .unwrap_or_default();
        let nearest: Ids = tables
            .iter()
            .copied()
            .filter(|&table| shared(table) == best)
            .collect();
        match nearest.as_slice() {
            [only] => exact(*only),
            [first, rest @ ..]
                if best == 0
                    && rest.iter().any(|&table| {
                        modules::parent_dir(
                            &self.input.files[self.symbols[table as usize].file as usize].path,
                        ) != modules::parent_dir(
                            &self.input.files[self.symbols[*first as usize].file as usize].path,
                        )
                    }) =>
            {
                Outcome::Ambiguous
            }
            several => Outcome::Targets(
                several
                    .iter()
                    .take(MAX_DISPATCH)
                    .map(|&table| (table, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
        }
    }

    /// A file named from the root of a web server (`/img/a.png`, `~/img/a.png` in Razor) or
    /// behind the `@/` source alias: the application next to the file serves it, so the folders
    /// around the file are asked from the inside out.
    fn served_file(&self, file: u32, target: &str) -> Option<u32> {
        const SERVED: [&str; 6] = ["public/", "static/", "wwwroot/", "assets/", "www/", ""];
        let (bases, rest): (&[&str], &str) = match target.strip_prefix("@/") {
            Some(rest) => (&["src/", ""], rest),
            None => (
                &SERVED,
                target
                    .strip_prefix("~/")
                    .or_else(|| target.strip_prefix('/'))?,
            ),
        };
        // Most written paths name no file of the project.
        self.name_index.get(rest.rsplit('/').next()?)?;
        let mut folder = &*self.input.files[file as usize].path;
        loop {
            folder = folder.trim_end_matches('/');
            folder = folder.rfind('/').map_or("", |end| &folder[..=end]);
            let found = bases.iter().find_map(|base| {
                let path = format!("{folder}{base}{rest}");
                self.path_index.get(path.as_str()).copied()
            });
            if found.is_some() || folder.is_empty() {
                return found;
            }
        }
    }

    fn resolve_path(&self, file: u32, target: &str) -> Outcome {
        if let Some((path, fragment)) = target.split_once('#') {
            return self.resolve_anchor(file, path, fragment);
        }
        if self.is_razor(file)
            && target.starts_with("./")
            && let found @ Outcome::Targets(..) = self.web_asset(file, target)
        {
            return found;
        }
        if self.file_type(file) == Some(FileType::Terraform)
            && let Some(own) = target.strip_prefix("./")
        {
            // `${path.module}/user-data.sh` lies in the directory of the module or nowhere.
            return self
                .terraform_path(file, own)
                .and_then(|path| self.path_index.get(path.as_str()).copied())
                .map_or(Outcome::Unresolved, |found| {
                    exact(self.symbols.len() as u32 + found)
                });
        }
        let target = strip_line_suffix(target);
        let found = self
            .file_by_path(file, target)
            .or_else(|| self.served_file(file, target))
            .or_else(|| {
                // `@import "../variables"` names the partial `_variables.scss`.
                let (folder, name) = target.rsplit_once('/').unwrap_or((".", target));
                (self.file_type(file) == Some(FileType::Css) && name.ends_with(".scss"))
                    .then(|| self.file_by_path(file, &format!("{folder}/_{name}")))
                    .flatten()
            });
        if let Some(found) = found.filter(|&found| found != file) {
            return exact(self.symbols.len() as u32 + found);
        }
        Outcome::Unresolved
    }

    fn file_by_path(&self, file: u32, target: &str) -> Option<u32> {
        let dir = modules::parent_dir(&self.input.files[file as usize].path);
        let joined = if dir.is_empty() {
            target.to_owned()
        } else {
            format!("{dir}/{target}")
        };
        [normalize_path(&joined), normalize_path(target)]
            .iter()
            .find_map(|path| self.path_index.get(path.as_str()).copied())
    }

    /// A backticked mention: a path names a file (exact); an identifier or qualified suffix
    /// names the unique symbol carrying it (inferred).
    fn resolve_mention(
        &self,
        file: u32,
        references: &[Ref],
        scope: Option<u32>,
        mention: &str,
        owner: Option<u32>,
    ) -> Outcome {
        let mention = strip_line_suffix(mention);
        let in_stylesheet = self.file_type(file) == Some(FileType::Css);
        if mention.starts_with(['.', '#']) || in_stylesheet && mention.starts_with('@') {
            return self.resolve_css_selector(file, mention);
        }
        // A qualified name of the index (`internal/platform.Worker`, `store::Store::open`).
        let mut normalized = mention.replace("::", ".");
        if normalized.contains('.')
            && let Some(name) = normalized.rsplit('.').next()
        {
            let exact: Ids = self
                .by_name
                .get(name)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&symbol| {
                    let qualified = &self.symbols[symbol as usize].qualified;
                    let mut rest = normalized.as_str();
                    // The same name with `.` for each `::`, without a copy per candidate.
                    qualified.len() >= rest.len()
                        && qualified.split("::").enumerate().all(|(at, part)| {
                            let inner = if at == 0 {
                                Some(rest)
                            } else {
                                rest.strip_prefix('.')
                            };
                            let behind = inner.and_then(|inner| inner.strip_prefix(part));
                            rest = behind.unwrap_or("");
                            behind.is_some()
                        })
                        && rest.is_empty()
                })
                .collect();
            if let [only] = exact.as_slice() {
                return Outcome::Targets(
                    smallvec::smallvec![(*only, Confidence::Exact)],
                    Confidence::Exact,
                );
            }
        }
        // `path:name` and `path::name`: a symbol of that file.
        for separator in ["::", ":"] {
            if let Some((path, name)) = mention.rsplit_once(separator)
                && path.contains('.')
                && let Some(target_file) = self.file_by_path(file, path)
            {
                let surface = &self.input.surfaces[target_file as usize];
                let base = self.base[target_file as usize];
                let found = surface.as_ref().and_then(|surface| {
                    surface
                        .symbols
                        .iter()
                        .position(|symbol| *symbol.name == *name)
                        .map(|local| base + local as u32)
                });
                return match found {
                    Some(symbol) => Outcome::Targets(
                        smallvec::smallvec![(symbol, Confidence::Exact)],
                        Confidence::Exact,
                    ),
                    None => Outcome::Targets(
                        smallvec::smallvec![(
                            self.symbols.len() as u32 + target_file,
                            Confidence::Exact
                        )],
                        Confidence::Exact,
                    ),
                };
            }
        }
        if mention.contains('/') {
            return self.resolve_path(file, mention);
        }
        // A file name (`go.mod`, `cli.rs`): the unique file carrying it.
        let named_files: Ids = self.name_index.get(mention).cloned().unwrap_or_default();
        if mention.contains('.') && !named_files.is_empty() {
            return match named_files.as_slice() {
                [only] if *only != file => Outcome::Targets(
                    smallvec::smallvec![(self.symbols.len() as u32 + *only, Confidence::Inferred)],
                    Confidence::Inferred,
                ),
                [_] => Outcome::External,
                _ => Outcome::External,
            };
        }
        let name = normalized.rsplit('.').next().unwrap_or(&normalized);
        let unqualified = normalized == name;
        let plain_word = name.bytes().all(|byte| byte.is_ascii_lowercase());
        let mut candidates: Ids = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .collect();
        if unqualified && normalized.bytes().any(|byte| byte.is_ascii_uppercase()) {
            normalized.make_ascii_lowercase();
            candidates.extend(
                self.by_name
                    .get(normalized.as_str())
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&symbol| {
                        self.file_type(self.symbols[symbol as usize].file) == Some(FileType::Lisp)
                    }),
            );
        }
        candidates.retain(|&mut symbol| {
            let record = &self.symbols[symbol as usize];
            if record.kind == SymKind::Heading {
                return false;
            }
            // `local text = ".."` and a shell variable are names of their file only.
            let names_value = matches!(record.kind, SymKind::Const | SymKind::Var);
            let file_type = self.file_type(record.file);
            if names_value
                && (file_type == Some(FileType::Bash)
                    || file_type == Some(FileType::Lua) && !record.exported)
            {
                return false;
            }
            if !unqualified {
                let qualified = record.qualified.replace("::", ".");
                if qualified != normalized && !graph::has_qualified_suffix(&qualified, &normalized)
                {
                    return false;
                }
            }
            // File-level test classification is not evidence that prose names a fixture.
            // Keep named tests and helpers under a preceding file anchor of this section.
            if !unqualified || !self.is_test(symbol) || owner == Some(record.file) {
                return true;
            }
            self.facts(record.file)
                .and_then(|facts| {
                    facts
                        .symbols
                        .get((symbol - self.base[record.file as usize]) as usize)
                })
                .is_some_and(|declaration| {
                    declaration.flags & facts::FLAG_TEST != 0
                        && (declaration.parent.is_none()
                            || declaration.flags & facts::FLAG_ENTRY != 0)
                })
        });
        if unqualified && let Some(owner) = owner {
            let mut scoped = candidates.iter().copied().filter(|&symbol| {
                self.symbols[symbol as usize].file == owner && self.is_test(symbol)
            });
            match (scoped.next(), scoped.next()) {
                (Some(symbol), None) => {
                    return Outcome::Targets(
                        smallvec::smallvec![(symbol, Confidence::Inferred)],
                        Confidence::Inferred,
                    );
                }
                (Some(_), Some(_)) => return Outcome::Ambiguous,
                _ => {}
            }
        }
        // `Row` in a text means the class, not its constructor.
        let named = candidates.clone();
        candidates.retain(|symbol| !named.contains(&self.symbols[*symbol as usize].parent));
        // A text that names what is declared here and written there means one thing.
        if let Some(written) = prefer_definitions(self, &candidates) {
            candidates = written;
        }
        match unique(&candidates, |symbol| self.is_test(symbol)) {
            Some(symbol)
                if unqualified
                    && owner != Some(self.symbols[symbol as usize].file)
                    && !self.mention_has_evidence(file, references, scope, symbol, plain_word) =>
            {
                Outcome::Unresolved
            }
            Some(symbol) => Outcome::Targets(
                smallvec::smallvec![(symbol, Confidence::Inferred)],
                Confidence::Inferred,
            ),
            None if candidates.is_empty() => Outcome::Unresolved,
            None => Outcome::Ambiguous,
        }
    }

    /// Prose uses bare words such as `items` or `dir` for parameters and concepts as well. A word
    /// names a type's member only when the document shows that type, and a plain lowercase word
    /// names anything but a callable only when the document shows the file declaring it.
    fn mention_has_evidence(
        &self,
        file: u32,
        references: &[Ref],
        scope: Option<u32>,
        symbol: u32,
        plain_word: bool,
    ) -> bool {
        let record = &self.symbols[symbol as usize];
        let local = (symbol - self.base[record.file as usize]) as usize;
        let member_owner = self.facts(record.file).and_then(|facts| {
            let parent = facts
                .symbols
                .get(facts.symbols.get(local)?.parent? as usize)?;
            parent.kind().is_type().then_some(parent.name.as_ref())
        });
        if let Some(member_owner) = member_owner {
            return self.document_shows(file, references, scope, member_owner, true);
        }
        if record.kind.is_callable() || !plain_word {
            return true;
        }
        let path = &self.input.files[record.file as usize].path;
        let stem = path.rsplit('/').next().unwrap_or(path);
        self.document_shows(
            file,
            references,
            scope,
            stem.split('.').next().unwrap_or(stem),
            false,
        )
    }

    /// `word` appears as a whole word in the document's path, a heading above the scope or a
    /// reference of its scope. `standalone` also accepts a reference that is exactly `word`.
    fn document_shows(
        &self,
        file: u32,
        references: &[Ref],
        scope: Option<u32>,
        word: &str,
        standalone: bool,
    ) -> bool {
        let Some(document) = self.facts(file) else {
            return true;
        };
        let lowercase = word.to_ascii_lowercase();
        if has_word(
            &self.input.files[file as usize].path.to_ascii_lowercase(),
            &lowercase,
        ) {
            return true;
        }
        let mut heading = scope;
        while let Some(section) = heading.and_then(|index| document.symbols.get(index as usize)) {
            if has_word(&section.name, word) {
                return true;
            }
            heading = section.parent;
        }
        references.iter().any(|reference| {
            reference.scope == scope
                && matches!(reference.kind, RefKind::Mention | RefKind::Path)
                && (standalone || reference.name != word)
                && has_word(&reference.name, word)
        })
    }

    /// The key of the imported JSON file that `config.server.port` reads: the whole path, or the
    /// part of it that the file has (`config.names.length`).
    fn json_key(&self, file: u32, facts: &Facts, reference: &Ref, alias: &str) -> Option<Name> {
        let import = facts.imports.iter().find(|import| {
            import.alias.as_deref() == Some(alias) && import.spec.ends_with(".json")
        })?;
        let Outcome::Targets(found, _) = self.resolve_path(file, &import.spec) else {
            return None;
        };
        let json = found.first()?.0.checked_sub(self.symbols.len() as u32)?;
        let keys = self.surface(json)?.config_keys;
        let mut path = reference.name.as_str();
        loop {
            if keys.iter().any(|key| key.path == path) {
                return Some(Name::new(path));
            }
            path = path.rsplit_once('.')?.0;
        }
    }

    /// `styles.cardTitle` behind `import styles from "./card.module.css"`: the rules of
    /// `.cardTitle`, or of `.card-title`, which bundlers offer under that name.
    fn stylesheet_member(
        &self,
        file: u32,
        file_type: Option<FileType>,
        facts: &Facts,
        reference: &Ref,
    ) -> Option<Outcome> {
        let component = matches!(
            file_type,
            Some(
                FileType::TypeScript
                    | FileType::JavaScript
                    | FileType::Vue
                    | FileType::Svelte
                    | FileType::Astro
            )
        );
        if !component || reference.kind != RefKind::Value {
            return None;
        }
        let alias = reference.qualifier.as_deref()?;
        let import = facts
            .imports
            .iter()
            .find(|import| import.alias.as_deref() == Some(alias) && is_stylesheet(&import.spec))?;
        let Outcome::Targets(sheet, _) = self.resolve_path(file, &import.spec) else {
            return None;
        };
        let sheet = sheet.first()?.0.checked_sub(self.symbols.len() as u32)?;
        let written = format!(".{}", reference.name);
        let dashed = reference
            .name
            .chars()
            .fold(String::from("."), |mut name, ch| {
                if ch.is_ascii_uppercase() {
                    name.push('-');
                }
                name.push(ch.to_ascii_lowercase());
                name
            });
        let rules = |name: &str| -> Ids {
            let named = self.by_name.get(name).into_iter().flatten().copied();
            named
                .filter(|&symbol| self.symbols[symbol as usize].file == sheet)
                .collect()
        };
        let mut found = rules(&written);
        if found.is_empty() {
            found = rules(&dashed);
        }
        if found.is_empty() {
            return Some(Outcome::External);
        }
        let exact = |symbol| (symbol, Confidence::Exact);
        let targets = found.into_iter().map(exact).collect();
        Some(Outcome::Targets(targets, Confidence::Exact))
    }

    /// The innermost folder with a manifest around a file, with a trailing `/`; empty for the root.
    fn project_folder<'p>(&self, path: &'p str) -> &'p str {
        let mut folder = path;
        while let Some(end) = folder.trim_end_matches('/').rfind('/') {
            folder = &path[..=end];
            if self.manifest_folders.contains(folder) {
                return folder;
            }
        }
        ""
    }

    /// A CSS selector mention (`.class` or `#id`): the nearest rules of the root. Rules in
    /// the same directory or package win over unrelated apps; tied candidates stay ambiguous
    /// and produce no edge.
    fn resolve_css_selector(&self, file: u32, mention: &str) -> Outcome {
        let candidates: Ids = self
            .by_name
            .get(mention)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                self.file_type(self.symbols[symbol as usize].file) == Some(FileType::Css)
            })
            .collect();
        if candidates.is_empty() {
            return Outcome::Unresolved;
        }
        let path_of = |symbol: u32| {
            let file = self.symbols[symbol as usize].file;
            &*self.input.files[file as usize].path
        };
        // `card.css` and `card.min.css` next to `card.scss` are compiled from it.
        let compiled = |symbol: &u32| {
            let path = path_of(*symbol);
            let Some(stem) = path.strip_suffix(".css") else {
                return false;
            };
            let source = stem.strip_suffix(".min").unwrap_or(stem);
            candidates.iter().any(|&other| {
                let other = path_of(other);
                other
                    .strip_prefix(source)
                    .is_some_and(|rest| matches!(rest, ".scss" | ".less"))
                    || source != stem && other.strip_suffix(".css") == Some(source)
            })
        };
        let source = &self.input.files[file as usize].path;
        // Another application of the repository styles its own pages.
        let home = self.project_folder(source);
        let candidates: Ids = candidates
            .iter()
            .copied()
            .filter(|symbol| !compiled(symbol))
            .filter(|&symbol| {
                let folder = self.project_folder(path_of(symbol));
                folder.starts_with(home) || home.starts_with(folder)
            })
            .collect();
        if candidates.is_empty() {
            return Outcome::Unresolved;
        }
        let shared = |symbol: u32| -> usize {
            let candidate = &self.input.files[self.symbols[symbol as usize].file as usize].path;
            source
                .split('/')
                .zip(candidate.split('/'))
                .take_while(|(a, b)| a == b)
                .count()
        };
        let best = candidates
            .iter()
            .map(|&symbol| shared(symbol))
            .max()
            .unwrap_or(0);
        let nearest: Ids = candidates
            .into_iter()
            .filter(|&symbol| shared(symbol) == best)
            .collect();
        if best == 0
            && nearest
                .iter()
                .map(|&symbol| {
                    self.input.files[self.symbols[symbol as usize].file as usize]
                        .path
                        .split('/')
                        .next()
                        .unwrap_or_default()
                })
                .collect::<HashSet<_>>()
                .len()
                > 1
        {
            return Outcome::Ambiguous;
        }
        Outcome::Targets(
            nearest
                .into_iter()
                .map(|symbol| (symbol, Confidence::Inferred))
                .collect(),
            Confidence::Inferred,
        )
    }

    /// A doc reference that certainly points at nothing: a link or path mention with an
    /// extension or directory that matches no file, or a qualified mention whose head names a
    /// symbol or module of the root while the whole name matches nothing.
    fn is_stale(&self, reference: &Ref) -> bool {
        if reference.qualifier.as_deref() == Some(facts::COMPUTED_BASE) {
            return false;
        }
        let name = strip_line_suffix(&reference.name);
        if name.starts_with(['.', '#']) {
            return false;
        }
        // URLs, absolute or home paths, globs and ranges are no repository references.
        if name.contains("://")
            || name.starts_with(['/', '~', '$'])
            || name.contains("..")
            || name.contains(['*', '<', '>', '{', ' '])
        {
            return false;
        }
        match reference.kind {
            RefKind::Path => true,
            RefKind::Mention if name.contains('/') => name
                .rsplit('/')
                .next()
                .is_some_and(|last| last.contains('.')),
            RefKind::Mention => {
                let normalized = name.replace("::", ".");
                let Some((head, last)) = normalized.split_once('.') else {
                    return false;
                };
                // `go.mod`, `build.gradle`: a file name, not a member.
                if last.len() <= 6
                    && last
                        .chars()
                        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
                {
                    return false;
                }
                // Stale only when the head names a type of the root that has neither a member
                // nor a field of that name.
                let member = last.split('.').next().unwrap_or(last);
                let types: Ids = self
                    .by_name
                    .get(head)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&symbol| self.symbols[symbol as usize].kind.is_type())
                    .collect();
                !types.is_empty()
                    && types.iter().all(|&type_symbol| {
                        self.members(type_symbol, member).is_empty()
                            && !self.field_types.contains_key(&(type_symbol, member))
                            && !self.field_names.contains(&(type_symbol, member))
                    })
            }
            _ => false,
        }
    }

    /// The only candidate, or the declarations that the branches of one file have for a name.
    fn pick_branches(&self, found: &[u32]) -> Outcome {
        if self.branches(found) {
            return Outcome::Targets(
                found.iter().map(|&s| (s, Confidence::Inferred)).collect(),
                Confidence::Inferred,
            );
        }
        pick(found, Confidence::Exact)
    }

    /// `#if WIN` and `#else` each declare `struct row`: two types or values of one name side by
    /// side in one file. The build decides which one counts.
    fn branches(&self, found: &[u32]) -> bool {
        let [first, rest @ ..] = found else {
            return false;
        };
        let first = &self.symbols[*first as usize];
        let conditional = matches!(
            self.file_type(first.file),
            Some(
                FileType::C
                    | FileType::Cpp
                    | FileType::ObjC
                    | FileType::Pascal
                    | FileType::Swift
                    | FileType::CSharp
            )
        );
        conditional
            && !rest.is_empty()
            && !first.kind.is_callable()
            && rest.iter().all(|&other| {
                let other = &self.symbols[other as usize];
                other.file == first.file
                    && other.parent == first.parent
                    && other.name == first.name
                    && other.kind.is_type() == first.kind.is_type()
                    && !other.kind.is_callable()
            })
    }

    /// Same-kind symbols in different files whose names carry a build constraint suffix
    /// (`_darwin`, `_linux`, `_windows`, `_unix`, `_other`, `_js`, `_wasm`, architectures).
    fn build_variants(&self, symbols: &[u32]) -> bool {
        let constrained = |symbol: u32| {
            let path = &self.input.files[self.symbols[symbol as usize].file as usize].path;
            let stem = path
                .rsplit('/')
                .next()
                .unwrap_or(path)
                .trim_end_matches(".go");
            stem.rsplit('_').next().is_some_and(|suffix| {
                matches!(
                    suffix,
                    "darwin"
                        | "linux"
                        | "windows"
                        | "unix"
                        | "other"
                        | "freebsd"
                        | "openbsd"
                        | "netbsd"
                        | "js"
                        | "wasm"
                        | "amd64"
                        | "arm64"
                        | "386"
                        | "arm"
                        | "ios"
                        | "android"
                        | "plan9"
                        | "solaris"
                        | "illumos"
                        | "nounix"
                        | "nonunix"
                        | "stub"
                        | "nocgo"
                        | "cgo"
                )
            })
        };
        let kind = self.symbols[symbols[0] as usize].kind;
        symbols
            .iter()
            .all(|&symbol| constrained(symbol) && self.symbols[symbol as usize].kind == kind)
    }

    fn caller_is_test(&self, file: u32, scope: Option<u32>) -> bool {
        self.input.files[file as usize].role == Role::Test
            || scope.is_some_and(|scope| self.is_test(self.base[file as usize] + scope))
    }

    /// Edges that carry no information: file-level type annotations (impl headers) and a
    /// method using its own owner type.
    fn is_trivial(
        &self,
        source: u32,
        target: u32,
        kind: EdgeKind,
        reference_kind: RefKind,
    ) -> bool {
        let symbols = self.symbols.len() as u32;
        if source >= symbols {
            // Top-level script code calling its own functions is real control flow (Bash test
            // scripts, `if __name__ == "__main__": run()`). Passing its own callable as a value
            // is also real usage, even though it proves no invocation, where extraction records
            // the local bindings that could shadow it (Lua's `local f = load(...)` is not `f`).
            // OCaml decides every name by its scope (`ocaml_scopes`).
            let value_use = reference_kind.is_value_access()
                && self.file_type(source - symbols).is_some_and(|file_type| {
                    file_type == FileType::OCaml
                        || crate::extract::lang::records_local_bindings(file_type)
                });
            // `it("...", () => { create<State>() })`: callbacks of a file own no symbol, so the
            // file stands for them.
            let local_type = reference_kind == RefKind::Type
                && self.file_type(source - symbols) == Some(FileType::TypeScript);
            // `impl Render for str {}`: no symbol of the root stands for the implementing type.
            let foreign_impl = reference_kind == RefKind::Implement
                && self.file_type(source - symbols) == Some(FileType::Rust);
            return !value_use
                && !local_type
                && !foreign_impl
                && !matches!(kind, EdgeKind::Calls | EdgeKind::Tests)
                && target < symbols
                && self.symbols[target as usize].file == source - symbols;
        }
        if kind != EdgeKind::Uses {
            return false;
        }
        let method = &self.symbols[source as usize];
        method.parent == target
            || method.kind == SymKind::Method
                && self
                    .symbols
                    .get(target as usize)
                    .is_some_and(|target| target.kind.is_type())
                && self.is_member_direct(target, source)
    }

    fn resolve_supertype(&self, file: u32, imports: &Imports, reference: &Ref) -> Outcome {
        if let Some(outcome) = self.php_qualified(file, reference) {
            return outcome;
        }
        if self.file_type(file) == Some(FileType::Ruby)
            && let Some(outcome) = self.ruby_class_call(file, reference)
        {
            return outcome;
        }
        let name = match &reference.qualifier {
            Some(qualifier) if self.file_type(file) == Some(FileType::Rust) => {
                format!("{qualifier}::{}", reference.name)
            }
            Some(qualifier) => format!("{qualifier}.{}", reference.name),
            None => reference.name.to_string(),
        };
        let resolved = self
            .resolve_type(file, Some(imports), reference.scope, &name)
            .map(|(mut types, confidence)| {
                // Singleton objects (Scala and Kotlin companions) cannot be extended: a
                // `trait T` and its `object T` leave the trait.
                let singleton = |&s: &u32| {
                    let symbol = &self.symbols[s as usize];
                    symbol
                        .signature
                        .split(symbol.name.as_str())
                        .next()
                        .is_some_and(|head| head.split_whitespace().any(|word| word == "object"))
                };
                if types.len() > 1 && types.iter().any(singleton) && !types.iter().all(singleton) {
                    types.retain(|s| !singleton(s));
                }
                self.join_parts(&mut types);
                (types, confidence)
            });
        match resolved {
            Some((types, confidence)) if types.len() == 1 => {
                Outcome::Targets(smallvec::smallvec![(types[0], confidence)], confidence)
            }
            Some((types, confidence)) if reference.arity != facts::NO_ARITY => {
                // Generic overloads by type parameter count (`IRequest`, `IRequest<T>`).
                let matching: Ids = types
                    .into_iter()
                    .filter(|&candidate| {
                        self.type_parameter_count(candidate) == usize::from(reference.arity)
                    })
                    .collect();
                // Without the open count, which the reference states.
                let confidence = self
                    .resolve_type_name(file, Some(imports), reference.scope, &name)
                    .map_or(confidence, |(_, stated)| stated);
                match matching.as_slice() {
                    [only] => {
                        Outcome::Targets(smallvec::smallvec![(*only, confidence)], confidence)
                    }
                    _ => Outcome::Ambiguous,
                }
            }
            Some(_) => Outcome::Ambiguous,
            None => Outcome::Unresolved,
        }
    }

    fn resolve_ref(&self, file: u32, imports: &Imports, reference: &Ref) -> Outcome {
        if self.file_type(file) == Some(FileType::Dart)
            && let Some(alias) = reference.qualifier.as_deref()
            && self
                .binding(file, reference.scope, alias, reference.line, reference.byte)
                .is_none()
            && let Some(found) = self.dart_alias_member(file, alias, &reference.name)
        {
            return if found.is_empty() {
                Outcome::External
            } else {
                pick_members(self, found, Confidence::Exact, reference.arity)
            };
        }
        // `shop.Row.named(1)`: a class behind the alias of an import.
        if self.file_type(file) == Some(FileType::Dart)
            && let Some(path) = reference.qualifier.as_deref()
            && let Some((alias, class)) = path.split_once('.')
            && is_identifier(class)
            && self.facts(file).is_some_and(|facts| {
                let mut aliases = facts.imports.iter().filter_map(|import| import.alias);
                aliases.any(|known| known.as_str() == alias)
            })
            && self
                .binding(file, reference.scope, alias, reference.line, reference.byte)
                .is_none()
            && let Some((types, confidence)) =
                self.resolve_type(file, Some(imports), reference.scope, path)
        {
            let members = types
                .iter()
                .flat_map(|&class| self.members(class, &reference.name))
                .collect();
            return pick_members(self, members, confidence, reference.arity);
        }
        if reference.qualifier.as_deref() == Some(facts::R_DISPATCH) {
            return self.r_dispatch(file, &reference.name);
        }
        if reference.kind == RefKind::Call && self.file_type(file) == Some(FileType::Robot) {
            return self.robot_keyword(file, &reference.name);
        }
        if let Some(outcome) = self.lisp_marked(file, imports, reference) {
            return outcome;
        }
        if matches!(reference.kind, RefKind::Type | RefKind::Inherit)
            && reference.qualifier.is_none()
            && let Some((types, confidence)) =
                self.julia_package_type(file, Some(imports), &reference.name)
        {
            return pick(&types, confidence);
        }
        if self.file_type(file) == Some(FileType::Ruby)
            && let Some(outcome) = self
                .ruby_class_call(file, reference)
                .or_else(|| self.ruby_bare_call(file, reference))
        {
            return outcome;
        }
        // Zig `httpz.Request.init(x)`, from file to file to the type.
        if self.file_type(file) == Some(FileType::Zig)
            && reference.kind == RefKind::Call
            && let Some(path) = reference.qualifier.as_deref()
            && path
                .split('.')
                .all(|step| step == facts::ZIG_OWN_FILE || is_identifier(step))
            && self
                .binding(
                    file,
                    reference.scope,
                    path.split('.').next().unwrap_or_default(),
                    reference.line,
                    reference.byte,
                )
                .is_none()
            && let Some(found) = self.zig_member(file, reference.scope, path, &reference.name)
        {
            return pick_members(self, found, Confidence::Exact, reference.arity);
        }
        if reference.qualifier.as_deref() == Some(facts::CONSTRUCTED)
            && jvm::is_dotnet(self.file_type(file))
        {
            return self
                .resolve_type(file, Some(imports), reference.scope, &reference.name)
                .map_or(Outcome::External, |(mut types, confidence)| {
                    self.join_parts(&mut types);
                    // Any part stands for a `partial` class.
                    let place = |symbol: u32| {
                        let symbol = &self.symbols[symbol as usize];
                        (self.module_of(symbol.file), symbol.parent)
                    };
                    let parts = types.iter().all(|&part| place(part) == place(types[0]));
                    if parts {
                        pick(&[class_part(self, &types)], confidence)
                    } else {
                        pick(&types, confidence)
                    }
                });
        }
        let wants_type = reference.kind == RefKind::Type;
        if wants_type
            && reference.qualifier.is_none()
            && self.file_type(file) == Some(FileType::Rust)
            && let Some(scope) = reference.scope
            && self
                .rust_generic_parameters
                .get(&(file, scope))
                .is_some_and(|parameters| {
                    parameters
                        .iter()
                        .any(|name| **name == *reference.name.as_str())
                })
        {
            return Outcome::External;
        }
        if wants_type
            && reference.qualifier.is_none()
            && self.file_type(file) == Some(FileType::Elixir)
        {
            // Module names are global: `Store.Repo`, or the last segment bound by `alias`.
            let modules = match imports.names.get(reference.name.as_str()) {
                Some(Target::Symbols(symbols)) => symbols.clone(),
                _ => self.elixir_modules(&reference.name, file),
            };
            return if modules.is_empty() {
                Outcome::External
            } else {
                pick_members(self, modules, Confidence::Exact, facts::NO_ARITY)
            };
        }
        if let Some(command) = reference
            .qualifier
            .as_deref()
            .and_then(|qualifier| qualifier.strip_prefix(facts::BASH_ARGUMENT))
        {
            return self.bash_argument(file, imports, reference, command);
        }
        let visible = self.rust_visible_imports(file, imports, reference);
        let imports = visible.as_ref().unwrap_or(imports);
        if reference.arity == facts::RUST_OPERATOR
            && reference.kind == RefKind::Call
            && self.file_type(file) == Some(FileType::Rust)
        {
            return self.rust_operator(file, imports, reference);
        }
        let outcome = match reference.qualifier.as_deref() {
            None => self.resolve_plain(file, imports, reference, wants_type, false),
            Some(qualifier) => {
                let outcome = self.resolve_qualified(file, imports, reference, qualifier);
                #[cfg(feature = "lang-typescript")]
                let outcome = match outcome {
                    Outcome::External | Outcome::Unresolved | Outcome::Ambiguous => self
                        .contained_member(file, imports, reference, qualifier)
                        .unwrap_or(outcome),
                    // The members of an object literal are known, no other type has them.
                    Outcome::Targets(_, Confidence::Inferred)
                        if self.is_object_literal(file, reference, qualifier) =>
                    {
                        self.contained_member(file, imports, reference, qualifier)
                            .unwrap_or(match qualifier.contains(['.', '(', '[']) {
                                true => Outcome::Unresolved,
                                false => outcome,
                            })
                    }
                    _ => outcome,
                };
                outcome
            }
        };
        if self.file_type(file) == Some(FileType::Cpp)
            && reference.kind == RefKind::Call
            && reference.qualifier.is_none()
            && let Outcome::Targets(targets, confidence) = &outcome
        {
            let mut types = Targets::new();
            for &(symbol, conf) in targets {
                let candidate = &self.symbols[symbol as usize];
                if candidate.name != reference.name {
                    continue;
                }
                match candidate.kind {
                    SymKind::Class | SymKind::Struct => types.push((symbol, conf)),
                    SymKind::Alias => {
                        // `Key key;` uses the alias, and constructs what it stands for unless
                        // that is a pointer.
                        types.push((symbol, conf));
                        if candidate.signature.contains(['*', '(']) {
                            continue;
                        }
                        for target in self.cpp_alias_targets(symbol) {
                            let target_symbol = &self.symbols[target as usize];
                            if matches!(target_symbol.kind, SymKind::Class | SymKind::Struct) {
                                types.push((target, conf));
                            }
                        }
                    }
                    SymKind::Method | SymKind::Fn => {
                        let qualified = candidate.qualified.as_str();
                        for &class_symbol in self
                            .by_name
                            .get(reference.name.as_str())
                            .into_iter()
                            .flatten()
                        {
                            let class = &self.symbols[class_symbol as usize];
                            if matches!(class.kind, SymKind::Class | SymKind::Struct)
                                && qualified
                                    .strip_prefix(class.qualified.as_str())
                                    .is_some_and(|rest| {
                                        rest.starts_with("::") || rest.starts_with('.')
                                    })
                            {
                                types.push((class_symbol, conf));
                            }
                        }
                    }
                    _ => {}
                }
            }
            types.sort_unstable();
            types.dedup_by_key(|(symbol, _)| *symbol);
            if !types.is_empty() {
                return Outcome::Targets(types, *confidence);
            }
        }
        outcome
    }

    fn cfamily_include_visible(&self, file: u32, candidate: u32) -> bool {
        if candidate == file {
            return true;
        }
        let mut frontier: Vec<u32> = vec![file];
        let mut seen: Vec<u32> = vec![file];
        for _ in 0..16 {
            let mut next = Vec::new();
            for current in frontier {
                for &target in self.includes.get(current as usize).into_iter().flatten() {
                    if target == candidate {
                        return true;
                    }
                    if !seen.contains(&target) {
                        seen.push(target);
                        next.push(target);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        false
    }

    fn resolve_source_identity(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        identity: &str,
    ) -> Outcome {
        if identity == "python-list-global" {
            if self.file_type(file) != Some(FileType::Python)
                || reference.kind != RefKind::Value
                || reference.qualifier.is_some()
            {
                return Outcome::Unresolved;
            }
            let mut global = reference.clone();
            global.scope = None;
            return self.resolve_value(file, imports, &global);
        }
        if identity == "js:new" {
            if !matches!(
                self.file_type(file),
                Some(FileType::JavaScript | FileType::TypeScript)
            ) || reference.kind != RefKind::Call
            {
                return Outcome::Unresolved;
            }
            return match reference.qualifier.as_deref() {
                None => self.resolve_plain(file, imports, reference, false, false),
                Some(qualifier) => self.resolve_qualified(file, imports, reference, qualifier),
            };
        }
        if let Some(name) = identity.strip_prefix(facts::JS_PART_SYMBOL_IDENTITY) {
            let part = facts::JS_PART_IDENTITY;
            let outcome = self.resolve_source_identity(file, imports, reference, part);
            if matches!(outcome, Outcome::Targets(..)) {
                return outcome;
            }
            // Nothing is known about the owner, so the call reaches the declared name.
            let named = self.by_name.get(name).into_iter().flatten();
            let declared = named.copied().find(|&id| {
                let symbol = &self.symbols[id as usize];
                symbol.file == file && symbol.parent == u32::MAX && symbol.kind == SymKind::Const
            });
            return declared.map_or(outcome, |id| {
                Outcome::Targets(
                    smallvec::smallvec![(id, Confidence::Exact)],
                    Confidence::Exact,
                )
            });
        }
        if identity == facts::JS_PART_IDENTITY {
            let Some(owner) = reference.qualifier.as_deref() else {
                return Outcome::Unresolved;
            };
            let outcome = self.resolve_qualified(file, imports, reference, owner);
            // The name is a local variable: only its owner leads to a function, never the
            // spelling alone.
            let owned = || {
                chains::receiver_steps(owner)
                    .is_some_and(|steps| self.chain_type(file, imports, reference, &steps).is_ok())
                    || self
                        .typescript_global_member(file, Some(imports), owner, &reference.name)
                        .is_some()
            };
            return match outcome {
                Outcome::Targets(_, Confidence::Exact) => outcome,
                Outcome::Targets(..) if owned() => outcome,
                _ => {
                    // `({ turn }: Host)`: the owner is the type of the parameter.
                    let Some((types, confidence)) =
                        self.resolve_type(file, Some(imports), reference.scope, owner)
                    else {
                        return Outcome::Unresolved;
                    };
                    let members = types.iter().find_map(|&owner| {
                        let members = self.members(owner, &reference.name);
                        (!members.is_empty()).then_some(members)
                    });
                    members.map_or(Outcome::Unresolved, |members| {
                        let targets = members.iter().map(|&id| (id, confidence)).collect();
                        Outcome::Targets(targets, confidence)
                    })
                }
            };
        }
        if let Some(value) = identity.strip_prefix("js-local:") {
            let Ok(index) = value.parse::<u32>() else {
                return Outcome::Unresolved;
            };
            if !matches!(
                self.file_type(file),
                Some(
                    FileType::JavaScript
                        | FileType::TypeScript
                        | FileType::Vue
                        | FileType::Svelte
                        | FileType::Astro
                        | FileType::Html
                )
            ) {
                return Outcome::Unresolved;
            }
            let Some(symbol) = self
                .facts(file)
                .and_then(|facts| facts.symbols.get(index as usize))
            else {
                return Outcome::Unresolved;
            };
            if symbol.name != reference.name || !symbol.kind().is_callable() {
                return Outcome::Unresolved;
            }
            return exact(self.base[file as usize] + index);
        }
        if reference.kind == RefKind::Value && self.file_type(file) == Some(FileType::ObjC) {
            let Some(candidates) = self.by_name.get(reference.name.as_str()) else {
                return Outcome::Unresolved;
            };
            let mut targets: Ids = candidates
                .iter()
                .copied()
                .filter(|&symbol| self.symbols[symbol as usize].kind == SymKind::Method)
                .filter(|&symbol| self.source_identity_of_symbol(symbol) == Some(identity))
                .collect();
            if targets
                .iter()
                .any(|&symbol| self.symbols[symbol as usize].flags & FLAG_DECLARATION == 0)
            {
                targets.retain(|&mut symbol| {
                    self.symbols[symbol as usize].flags & FLAG_DECLARATION == 0
                });
            }
            targets.sort_unstable();
            targets.dedup();
            return match targets.as_slice() {
                [] => Outcome::Unresolved,
                [only] => Outcome::Targets(
                    smallvec::smallvec![(*only, Confidence::Inferred)],
                    Confidence::Inferred,
                ),
                _ => Outcome::Targets(
                    targets
                        .into_iter()
                        .map(|target| (target, Confidence::Inferred))
                        .collect(),
                    Confidence::Inferred,
                ),
            };
        }
        let mut lookup = reference.clone();
        // Rust identities distinguish namespaces, not argument labels; keep arity selection.
        lookup.arity = if self.file_type(file) == Some(FileType::Rust) {
            reference.arity
        } else {
            facts::NO_ARITY
        };
        let outcome = if self.file_type(file) == Some(FileType::Rust)
            && identity == "rust:macro"
            && lookup.qualifier.is_none()
        {
            self.resolve_plain(file, imports, &lookup, false, true)
        } else {
            self.resolve_ref(file, imports, &lookup)
        };
        let (candidates, confidence) = match outcome {
            Outcome::Targets(candidates, confidence) => (candidates, confidence),
            Outcome::External => return Outcome::External,
            Outcome::Ambiguous | Outcome::Unresolved => return Outcome::Unresolved,
        };
        let mut matching: Vec<(u32, Confidence)> = candidates
            .iter()
            .copied()
            .filter(|(symbol, _)| self.source_identity_matches(*symbol, reference, identity))
            .collect();
        if matching.len() > 1
            && let Some(side) = self.message_side(file, reference)
        {
            // `+ open:` and `- open:` of one class.
            let on_side = |&(symbol, _): &(u32, Confidence)| {
                self.symbols[symbol as usize].signature.starts_with(side)
            };
            if matching.iter().any(on_side) {
                matching.retain(on_side);
            }
        }
        if matching.is_empty() {
            let constructor = reference.kind == RefKind::Call
                && !candidates.is_empty()
                && candidates
                    .iter()
                    .all(|(symbol, _)| self.symbols[*symbol as usize].kind.is_type());
            return if constructor {
                self.resolve_ref(file, imports, reference)
            } else {
                Outcome::Unresolved
            };
        }
        if let [only] = matching.as_slice() {
            let confidence = if candidates.len() > 1 && self.same_overload_group(&candidates) {
                Confidence::Exact
            } else {
                confidence.max(only.1)
            };
            return Outcome::Targets(smallvec::smallvec![(only.0, confidence)], confidence);
        }
        Outcome::Targets(smallvec::SmallVec::from_vec(matching), confidence)
    }

    /// Whether a TypeScript symbol belongs to an ambient block instead of its file.
    fn ambient_declaration(&self, symbol: u32) -> bool {
        let record = &self.symbols[symbol as usize];
        record.flags & facts::FLAG_TYPESCRIPT_AUGMENTATION != 0
            || self.surface(record.file).is_some_and(|surface| {
                let local = symbol - self.base[record.file as usize];
                surface
                    .source_identity(SourceIdentityKind::TypeScriptAmbient, local)
                    .is_some()
            })
    }

    fn source_identity_of_symbol(&self, symbol: u32) -> Option<&str> {
        let graph_symbol = self.symbols.get(symbol as usize)?;
        let base = *self.base.get(graph_symbol.file as usize)?;
        let local = symbol.checked_sub(base)?;
        self.facts(graph_symbol.file)?
            .source_identity(SourceIdentityKind::Symbol, local)
    }

    /// `+` for an Objective-C message to a class, `-` to an instance, nothing for another call or
    /// a variable that holds a class.
    fn message_side(&self, file: u32, reference: &Ref) -> Option<char> {
        if self.file_type(file) != Some(FileType::ObjC) || reference.kind != RefKind::Call {
            return None;
        }
        let receiver = reference.qualifier.as_deref()?;
        if matches!(receiver, "self" | "super") {
            let method = reference.scope? + self.base[file as usize];
            let signature = &self.symbols[method as usize].signature;
            return signature
                .chars()
                .next()
                .filter(|side| matches!(side, '+' | '-'));
        }
        if receiver.ends_with(" class]") {
            return Some('+');
        }
        let binding = self.binding(
            file,
            reference.scope,
            receiver,
            reference.line,
            reference.byte,
        );
        match binding {
            Some(binding) if *binding.type_name == *"Class" => None,
            Some(_) => Some('-'),
            None => Some(if self.types_by_name.contains_key(receiver) {
                '+'
            } else {
                '-'
            }),
        }
    }

    fn source_identity_matches(&self, symbol: u32, reference: &Ref, identity: &str) -> bool {
        let Some(candidate) = self.source_identity_of_symbol(symbol) else {
            return false;
        };
        let graph_symbol = &self.symbols[symbol as usize];
        if reference.kind == RefKind::Call
            && self.file_type(graph_symbol.file) == Some(FileType::Swift)
        {
            swift_source_identity_matches(candidate, identity)
        } else {
            candidate == identity
        }
    }

    fn same_overload_group(&self, candidates: &[(u32, Confidence)]) -> bool {
        let Some((first, _)) = candidates.first() else {
            return false;
        };
        let first_symbol = &self.symbols[*first as usize];
        let owner = |id: u32| {
            let symbol = &self.symbols[id as usize];
            let owner = self.owner_name(id);
            let module =
                (symbol.parent == NONE && owner.is_empty()).then(|| self.module_of(symbol.file));
            (symbol.parent, owner, module)
        };
        let first_owner = owner(*first);
        candidates.iter().all(|(candidate, _)| {
            let symbol = &self.symbols[*candidate as usize];
            symbol.kind.is_callable()
                && symbol.name == first_symbol.name
                && owner(*candidate) == first_owner
        })
    }

    // A package can populate globals in init.lua or copy members of a required
    // table. Neither path proves runtime dispatch. Follow only one import hop.
    fn lua_imported_member(
        &self,
        file: u32,
        table: Option<&str>,
        member: &str,
        reference: &Ref,
    ) -> Outcome {
        let Some(facts) = self.surface(file) else {
            return Outcome::External;
        };
        let mut found = Ids::new();
        for import in facts.imports {
            if import.spec.ends_with(".lua") || import.spec.ends_with(".xml") {
                continue;
            }
            let module = if let Some(table) = table {
                format!("{}.{table}", import.spec)
            } else {
                import.spec.to_string()
            };
            let Some(target) = self.lua_module_file(file, &module) else {
                continue;
            };
            found.extend(
                self.module_symbol(self.module_of(target), member, Some(SymKind::is_callable))
                    .into_iter()
                    .filter(|&id| {
                        let s = &self.symbols[id as usize];
                        s.file == target
                            && s.exported
                            && lua_owner(&s.signature, &s.name)
                                .is_some_and(|(name, _)| table.is_none_or(|t| name == t))
                    }),
            );
        }
        pick_members(self, found, Confidence::Inferred, reference.arity)
    }

    /// `d:hour()` behind `local d = Date()` or `local d = xml.new()`: `made` is `@pl.Date/)hour`,
    /// what was called and the method. A table that makes objects declares their methods beside it.
    fn lua_object_member(&self, file: u32, made: &str, name: &str, depth: usize) -> Ids {
        let Some((made, _)) = made.split_once(')') else {
            return Ids::new();
        };
        // What a method of the object gave back can be a text or a file.
        let (made, kept) = match made.strip_suffix('~') {
            Some(made) => (made, true),
            None => (made, false),
        };
        let Some(depth) = depth
            .checked_sub(1)
            .filter(|_| !(kept && lua_standard_method(name)))
        else {
            return Ids::new();
        };
        if let Some((spec, member)) = made
            .strip_prefix('@')
            .and_then(|path| path.rsplit_once('/'))
        {
            let Some(target) = self.lua_module_file(file, spec) else {
                return Ids::new();
            };
            let tables = self.lua_tables();
            // `function stringio.open(s) return setmetatable({}, Reader) end`
            if let Some(object) = tables.gives.get(&(target, member)) {
                let object = object.strip_prefix('(').unwrap_or(object);
                let found = self.lua_object_member(target, object, name, depth);
                if !found.is_empty() {
                    return found;
                }
            }
            if !member.is_empty() {
                let found = self.lua_class_member(target, member, name, depth);
                if !found.is_empty() || tables.known.contains_key(&(target, member)) {
                    return found;
                }
            } else if let Some(&table) = tables.returned.get(&target) {
                // `setmetatable(shop, { __call = function() return Row() end })`
                let calls = tables.known.get(&(target, table)).map(|known| &known.calls);
                for &call in calls.into_iter().flatten() {
                    let object = call.strip_prefix('(').unwrap_or(call);
                    let found = self.lua_object_member(target, object, name, depth);
                    if !found.is_empty() {
                        return found;
                    }
                }
                let found = self.lua_class_member(target, table, name, depth);
                if !found.is_empty() {
                    return found;
                }
            }
            return self.lua_methods_of(target, None, name);
        }
        // `(#3=Row)`: the function says which table its objects have.
        let (maker, class) = match made.split_once('=') {
            Some((maker, class)) => (maker, Some(class)),
            None => (made, None),
        };
        let first = maker.split('.').next().filter(|_| !maker.starts_with('#'));
        let last = maker
            .rsplit('.')
            .next()
            .filter(|&last| first.is_some_and(|it| it != last));
        for table in [class, last, first].into_iter().flatten() {
            let found = self.lua_class_member(file, table, name, depth);
            if !found.is_empty() {
                return found;
            }
        }
        // `local file = open_file(name)`: what a function of this file gives back can be a file.
        if !maker.starts_with('#') || lua_standard_method(name) {
            return Ids::new();
        }
        self.lua_methods_of(file, None, name)
    }

    /// The function of this name in a table, in the tables that were handed over when it was made,
    /// or among those that its maker writes into every table (`made.is_a = is_a`).
    fn lua_class_member(&self, file: u32, table: &str, name: &str, depth: usize) -> Ids {
        let own = self.lua_methods_of(file, Some(table), name);
        let (true, Some(depth)) = (own.is_empty(), depth.checked_sub(1)) else {
            return own;
        };
        let Some(known) = self.lua_tables().known.get(&(file, table)) else {
            return own;
        };
        for &parent in &known.parents {
            let found = match parent
                .strip_prefix('@')
                .and_then(|path| path.rsplit_once('/'))
            {
                Some((spec, member)) => {
                    let Some(target) = self.lua_module_file(file, spec) else {
                        continue;
                    };
                    let returned = self.lua_tables().returned.get(&target).copied();
                    let table = if member.is_empty() {
                        returned
                    } else {
                        Some(member)
                    };
                    table.map_or_else(Ids::new, |table| {
                        self.lua_class_member(target, table, name, depth)
                    })
                }
                None => self.lua_class_member(file, parent, name, depth),
            };
            if !found.is_empty() {
                return found;
            }
        }
        for &maker in &known.makers {
            let maker = maker.split('=').next().unwrap_or(maker);
            let found = if let Some((spec, _)) = maker
                .strip_prefix('@')
                .and_then(|path| path.rsplit_once('/'))
            {
                self.lua_module_file(file, spec)
                    .map_or_else(Ids::new, |target| self.lua_methods_of(target, None, name))
            } else if let Some(function) = maker
                .strip_prefix('#')
                .and_then(|index| index.parse::<u32>().ok())
            {
                let function = self.base[file as usize] + function;
                let mut found = self.lua_methods_of(file, None, name);
                found.retain(|id| self.symbols[*id as usize].parent == function);
                found
            } else {
                Ids::new()
            };
            if !found.is_empty() {
                return found;
            }
        }
        own
    }

    fn lua_tables(&self) -> &LuaTables<'a> {
        self.lua_tables.get_or_init(|| {
            let mut tables = LuaTables::default();
            for (file, surface) in self.input.surfaces.iter().enumerate() {
                let Some(surface) = surface else { continue };
                if self.file_type(file as u32) != Some(FileType::Lua) {
                    continue;
                }
                let (file, base) = (file as u32, self.base[file]);
                for (local, symbol) in surface.symbols.iter().enumerate() {
                    if !symbol.kind().is_callable() {
                        continue;
                    }
                    // `local rows = { open = function() end }` or `function rows.open()`
                    let owner = lua_owner(&symbol.signature, &symbol.name).map(|(owner, _)| owner);
                    let around = symbol
                        .parent
                        .map(|parent| &surface.symbols[parent as usize]);
                    let table = owner.or_else(|| {
                        let table = around.filter(|around| around.kind() == SymKind::Const)?;
                        Some(table.name.as_str())
                    });
                    if let Some(table) = table {
                        let functions = tables.functions.entry((file, table)).or_default();
                        functions.push(base + local as u32);
                    }
                }
                let lines = surface.source_identity(SourceIdentityKind::LuaTables, 0);
                for line in lines.unwrap_or_default().lines() {
                    let mut parts = line.split('\t');
                    let (Some(table), Some(kind), Some(value)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    if kind == "r" {
                        tables.returned.insert(file, table);
                        continue;
                    }
                    if kind == "a" {
                        if let Some(target) = self.lua_module_file(file, table)
                            && let Some((place, value)) = value.split_once(' ')
                        {
                            let known = tables.arguments.entry((target, place)).or_default();
                            known.push((file, value));
                        }
                        continue;
                    }
                    if kind == "q" {
                        tables.inner.insert(file, table);
                        continue;
                    }
                    if kind == "g" {
                        tables.gives.insert((file, table), value);
                        continue;
                    }
                    let known = tables.known.entry((file, table)).or_default();
                    match kind {
                        "m" => known.makers.push(value),
                        "p" => known.parents.push(value),
                        _ => known.calls.push(value),
                    }
                }
            }
            tables
        })
    }

    /// The members of this name in a table of the file, without one in any of its tables.
    fn lua_methods_of(&self, target: u32, table: Option<&str>, name: &str) -> Ids {
        let Some(facts) = self.facts(target) else {
            return Ids::new();
        };
        let (mut members, mut fields) = (Ids::new(), Ids::new());
        for (local, symbol) in self.named_symbols(target, facts, name) {
            if *symbol.name != *name || !symbol.kind().is_callable() {
                continue;
            }
            let id = self.base[target as usize] + local as u32;
            match lua_owner(&symbol.signature, &symbol.name) {
                Some((owner, _)) if table.is_none_or(|table| owner == table) => members.push(id),
                // `local Row = { open = function(self) end }`
                None if table.is_none() && lua_takes_object(&symbol.signature) => fields.push(id),
                _ => {}
            }
        }
        if members.is_empty() && fields.is_empty() {
            // `m:keys()` with `Map.keys = tablex.keys`
            return self
                .lua_members()
                .get(&(target, name))
                .into_iter()
                .flatten()
                .filter(|known| table.is_none_or(|table| known.table == table))
                .filter_map(|known| self.lua_assigned(target, Some(known.table), name))
                .collect();
        }
        if members.is_empty() {
            return fields;
        }
        // `rows:count()` runs a method, not `function actions.count(rows)` beside it.
        let takes = |id: &u32| lua_takes_object(&self.symbols[*id as usize].signature);
        if members.iter().any(takes) {
            members.retain(|id| takes(&*id));
        }
        members
    }

    fn lua_members(&self) -> &HashMap<(u32, &'a str), Vec<LuaMember<'a>>> {
        self.lua_members.get_or_init(|| {
            let mut members: HashMap<(u32, &'a str), Vec<LuaMember<'a>>> = HashMap::default();
            for (file, surface) in self.input.surfaces.iter().enumerate() {
                let lines = surface
                    .as_ref()
                    .and_then(|surface| surface.source_identity(SourceIdentityKind::LuaMembers, 0));
                for line in lines.unwrap_or_default().lines() {
                    let mut parts = line.split('\t');
                    let (Some(returned), Some(table), Some(member), Some(value)) =
                        (parts.next(), parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    members
                        .entry((file as u32, member))
                        .or_default()
                        .push(LuaMember {
                            returned: returned == "1",
                            table,
                            value,
                        });
                }
            }
            members
        })
    }

    /// The function that `table.member` of a file is by its only assignment. Without a table the
    /// one that the file returns is meant.
    fn lua_assigned(&self, file: u32, table: Option<&str>, member: &str) -> Option<u32> {
        let (mut file, mut table, mut member) = (file, table, member);
        for _ in 0..4 {
            let known = self.lua_members().get(&(file, member))?;
            let mut stated = known
                .iter()
                .filter(|known| table.map_or(known.returned, |table| known.table == table));
            let value = stated.next()?.value;
            if value == "?" || stated.next().is_some() {
                return None;
            }
            if let Some(index) = value.strip_prefix('#') {
                let id = self.base[file as usize].checked_add(index.parse::<u32>().ok()?)?;
                let symbol = self.symbols.get(id as usize)?;
                return (symbol.file == file && symbol.kind.is_callable()).then_some(id);
            }
            (file, table, member) = match value.strip_prefix('@') {
                Some(path) => {
                    let (spec, member) = path.rsplit_once('/')?;
                    (self.lua_module_file(file, spec)?, None, member)
                }
                None => {
                    let (table, member) = value.rsplit_once('.')?;
                    (file, Some(table), member)
                }
            };
            let content = self.facts(file)?;
            let mut declared = self
                .named_symbols(file, content, member)
                .filter(|(_, symbol)| {
                    let owner = lua_owner(&symbol.signature, &symbol.name);
                    *symbol.name == *member
                        && symbol.kind().is_callable()
                        && match table {
                            Some(table) => owner.is_some_and(|(owner, _)| owner == table),
                            None => {
                                symbol.exported && symbol.flags & facts::FLAG_LUA_OTHER_TABLE == 0
                            }
                        }
                });
            if let Some((local, _)) = declared.next() {
                let id = self.base[file as usize] + local as u32;
                return declared.next().is_none().then_some(id);
            }
        }
        None
    }

    /// `Set.values(row)` of the table that a module returns, when another table or the maker of the
    /// table has the function, and a function that the module writes into a table it gets.
    fn lua_inherited(&self, target: u32, name: &str) -> Outcome {
        let returned = self.lua_tables().returned.get(&target);
        let mut found = returned.map_or_else(Ids::new, |table| {
            self.lua_class_member(target, table, name, LUA_DEPTH)
        });
        if found.is_empty() {
            found = self.lua_methods_of(target, None, name);
            found.retain(|id| self.symbols[*id as usize].parent != NONE);
        }
        pick_members(self, found, Confidence::Inferred, facts::NO_ARITY)
    }

    /// The tables that `return function(shop) .. end` gets at a place, also those that the caller
    /// got itself; none if they are many.
    fn lua_arguments<'q>(&'q self, file: u32, place: &'q str) -> Vec<(u32, &'q str)> {
        let arguments: &HashMap<(u32, &'q str), Vec<(u32, &'q str)>> = &self.lua_tables().arguments;
        let mut open = vec![(file, place)];
        let (mut at, mut found) = (0, Vec::new());
        while let Some(&asked) = open.get(at) {
            for &(caller, value) in arguments.get(&asked).into_iter().flatten() {
                let passed = value
                    .strip_prefix("@%")
                    .and_then(|value| value.strip_suffix('/'));
                match passed {
                    Some(place) if !open.contains(&(caller, place)) => open.push((caller, place)),
                    None if !found.contains(&(caller, value)) => found.push((caller, value)),
                    _ => {}
                }
            }
            if open.len() + found.len() > LUA_ALTERNATIVES {
                return Vec::new();
            }
            at += 1;
        }
        found
    }

    /// A member of what a module gives when it is called, `require "shop"().open()`, or the function
    /// that the module or its call gives, if `member` is empty.
    fn lua_given(&self, target: u32, called: bool, member: &str) -> Ids {
        let tables = self.lua_tables();
        let given = match called {
            true => tables.inner.get(&target),
            false => tables.returned.get(&target),
        };
        let Some(&given) = given else {
            return Ids::new();
        };
        if !member.is_empty() {
            return self.lua_class_member(target, given, member, LUA_DEPTH);
        }
        let Some(facts) = self.facts(target) else {
            return Ids::new();
        };
        self.named_symbols(target, facts, given)
            .filter(|(_, symbol)| {
                *symbol.name == *given
                    && symbol.kind().is_callable()
                    && lua_owner(&symbol.signature, &symbol.name).is_none()
            })
            .map(|(local, _)| self.base[target as usize] + local as u32)
            .collect()
    }

    /// A call whose receiver or name is a local; see [`facts::LUA_LOCAL_PREFIX`].
    fn lua_call(&self, file: u32, imports: &Imports, reference: &Ref, payload: &str) -> Outcome {
        let (known, elsewhere) = if let Some(receiver) = payload.strip_prefix('?') {
            let written = Ref {
                qualifier: Some(Name::from(receiver)),
                ..reference.clone()
            };
            let known = self.resolve_ref(file, imports, &written);
            // `shop.Row:open()` with `shop.Row = class(Base)` in this file
            if let Some((_, table)) = receiver.rsplit_once('.')
                && receiver.split('.').all(is_identifier)
                && !matches!(known, Outcome::Targets(..) | Outcome::Ambiguous)
            {
                let found = self.lua_class_member(file, table, &reference.name, LUA_DEPTH);
                if !found.is_empty() {
                    return pick_members(self, found, Confidence::Inferred, reference.arity);
                }
            }
            (known, false)
        } else if let Some(value) = payload.strip_prefix(':') {
            if let Some(called) = value.strip_prefix('&') {
                return self.lua_parameter_method(file, &reference.name, called);
            }
            // The object of another module has the methods of that module; what one of its methods
            // gave back can be anything of the project.
            let own = value
                .strip_prefix("(@")
                .and_then(|made| made.split_once("~)")?.0.rsplit_once('/'))
                .is_some_and(|(spec, _)| self.lua_module_file(file, spec).is_some());
            let known = self.lua_local_call(file, reference, value);
            (known, value.contains('@') && !own)
        } else {
            return self.lua_local_call(file, reference, payload);
        };
        if elsewhere || matches!(known, Outcome::Targets(..) | Outcome::Ambiguous) {
            return known;
        }
        self.lua_only_method(file, &reference.name)
            .map_or(known, |method| pick(&[method], Confidence::Inferred))
    }

    /// The method of this name when the project has only one; those of tests belong to their file.
    fn lua_only_method(&self, file: u32, name: &str) -> Option<u32> {
        match self.lua_named_methods(file, name).as_slice() {
            &[method] => Some(method),
            _ => None,
        }
    }

    fn lua_named_methods(&self, file: u32, name: &str) -> Ids {
        let methods = self.lua_methods().get(name);
        methods
            .into_iter()
            .flatten()
            .copied()
            .filter(|_| !lua_standard_method(name))
            .filter(|&id| self.symbols[id as usize].file == file || !self.is_test(id))
            .take(LUA_ALTERNATIVES)
            .collect()
    }

    /// `row:open()` on a parameter: the table that has every method which the function calls on it.
    /// Several are left only when they stand in the file of the call.
    fn lua_parameter_method(&self, file: u32, name: &str, called: &str) -> Outcome {
        let methods = self.lua_named_methods(file, name);
        if methods.len() < 2 || methods.len() == LUA_ALTERNATIVES {
            return if methods.len() == 1 {
                lua_any_of(&methods)
            } else {
                Outcome::Unresolved
            };
        }
        let has = |id: &u32| {
            let symbol = &self.symbols[*id as usize];
            let Some((table, _)) = lua_owner(&symbol.signature, &symbol.name) else {
                return true;
            };
            called.split(',').all(|other| {
                other == name
                    || lua_standard_method(other)
                    || !self.lua_methods().contains_key(other)
                    || !self
                        .lua_class_member(symbol.file, table, other, LUA_DEPTH)
                        .is_empty()
            })
        };
        let left: Ids = methods.iter().copied().filter(|id| has(id)).collect();
        let here = left
            .iter()
            .all(|&id| self.symbols[id as usize].file == file);
        if left.len() == 1 || here && left.len() <= 4 && !left.is_empty() {
            lua_any_of(&left)
        } else {
            Outcome::Unresolved
        }
    }

    fn lua_methods(&self) -> &HashMap<&'a str, Ids> {
        self.lua_methods.get_or_init(|| {
            let mut methods: HashMap<&'a str, Ids> = HashMap::default();
            for (file, surface) in self.input.surfaces.iter().enumerate() {
                let Some(surface) = surface else { continue };
                if self.file_type(file as u32) != Some(FileType::Lua) {
                    continue;
                }
                for (local, symbol) in surface.symbols.iter().enumerate() {
                    if symbol.kind().is_callable() && lua_takes_object(&symbol.signature) {
                        methods
                            .entry(symbol.name.as_str())
                            .or_default()
                            .push(self.base[file] + local as u32);
                    }
                }
            }
            methods
        })
    }

    fn lua_local_call(&self, file: u32, reference: &Ref, payload: &str) -> Outcome {
        let mut targets = Targets::new();
        let mut confidence = if payload.contains(facts::LUA_LOCAL_SEPARATOR) {
            Confidence::Inferred
        } else {
            Confidence::Exact
        };
        for alias in payload.split(facts::LUA_LOCAL_SEPARATOR) {
            if alias.is_empty() {
                continue;
            }
            let result = if let Some(table) = alias
                .strip_prefix('[')
                .and_then(|table| table.strip_suffix(']'))
            {
                // `actions[name](row)` runs one of the functions of the table.
                let functions = self.lua_tables().functions.get(&(file, table));
                functions
                    .filter(|_| reference.kind == RefKind::Call)
                    .map_or(Outcome::Unresolved, |functions| lua_any_of(functions))
            } else if let Some(made) = alias.strip_prefix('(') {
                let found = self.lua_object_member(file, made, &reference.name, LUA_DEPTH);
                pick_members(self, found, Confidence::Inferred, facts::NO_ARITY)
            } else if let Some(index) = alias.strip_prefix('#') {
                let Ok(index) = index.parse::<u32>() else {
                    continue;
                };
                let Some(id) = self.base[file as usize].checked_add(index) else {
                    continue;
                };
                if !self.symbols.get(id as usize).is_some_and(|sym| {
                    sym.file == file
                        && (sym.kind.is_callable()
                            || reference.kind == RefKind::Value && sym.kind == SymKind::Const)
                }) {
                    continue;
                }
                pick(&[id], confidence)
            } else if let Some((place, member)) =
                alias.strip_prefix("@%").and_then(|s| s.split_once('/'))
            {
                for (caller, value) in self.lua_arguments(file, place) {
                    let payload = format!("{value}{member}");
                    if let Outcome::Targets(found, _) =
                        self.lua_local_call(caller, reference, &payload)
                    {
                        targets.extend(found);
                        confidence = Confidence::Inferred;
                    }
                }
                continue;
            } else if let Some((spec, member)) =
                alias.strip_prefix('@').and_then(|s| s.rsplit_once('/'))
            {
                let (spec, called) = match spec.strip_suffix("()") {
                    Some(spec) => (spec, true),
                    None => (spec, false),
                };
                let Some(target) = self.lua_module_file(file, spec) else {
                    continue;
                };
                if called || member.is_empty() {
                    let found = self.lua_given(target, called, member);
                    if let Outcome::Targets(found, certainty) =
                        pick_members(self, found, confidence, reference.arity)
                    {
                        targets.extend(found);
                        confidence = confidence.max(certainty);
                    }
                    continue;
                }
                let found: Ids = self
                    .module_symbol(self.module_of(target), member, Some(SymKind::is_callable))
                    .into_iter()
                    .filter(|&id| {
                        let symbol = &self.symbols[id as usize];
                        symbol.file == target
                            && symbol.exported
                            && symbol.flags & facts::FLAG_LUA_OTHER_TABLE == 0
                    })
                    .collect();
                if let Some(function) = found
                    .is_empty()
                    .then(|| self.lua_assigned(target, None, member))
                    .flatten()
                {
                    pick(&[function], confidence)
                } else if found.is_empty() {
                    let outcome = self.lua_imported_member(target, None, member, reference);
                    if matches!(outcome, Outcome::Targets(..) | Outcome::Ambiguous) {
                        outcome
                    } else {
                        self.lua_inherited(target, member)
                    }
                } else {
                    pick_members(self, found, confidence, reference.arity)
                }
            } else if let Some((qualifier, member)) = alias.rsplit_once('.') {
                let qualifier = qualifier.trim();
                let member = member.trim();
                if !is_identifier(qualifier) || !is_identifier(member) {
                    continue;
                }
                let synthetic = Ref {
                    name: Name::from(member),
                    qualifier: Some(Name::from(qualifier)),
                    ..reference.clone()
                };
                self.lua_table_member(file, &synthetic, qualifier)
                    .unwrap_or_else(|| {
                        self.lua_imported_member(file, Some(qualifier), member, reference)
                    })
            } else if is_identifier(alias) && alias != reference.name.as_str() {
                let candidates: Ids = self
                    .by_name
                    .get(alias)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&id| {
                        let s = &self.symbols[id as usize];
                        s.exported
                            && s.parent == NONE
                            && s.kind.is_callable()
                            && self.file_type(s.file) == Some(FileType::Lua)
                            && lua_owner(&s.signature, &s.name).is_none()
                    })
                    .collect();
                pick(&candidates, Confidence::Inferred)
            } else {
                continue;
            };
            if let Outcome::Targets(found, certainty) = result {
                targets.extend(found);
                confidence = confidence.max(certainty);
            }
        }
        targets.sort_unstable_by_key(|&(id, _)| id);
        targets.dedup_by_key(|target| target.0);
        if targets.is_empty() {
            return Outcome::External;
        }
        for target in &mut targets {
            target.1 = confidence;
        }
        Outcome::Targets(targets, confidence)
    }

    /// Steps 1, 2, 4 and 7 for an unqualified name.
    fn resolve_plain(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        wants_type: bool,
        wants_macro: bool,
    ) -> Outcome {
        if reference.kind == RefKind::Call && self.file_type(file) == Some(FileType::Bash) {
            return self.bash_call(file, imports, reference);
        }
        let name = reference.name.as_str();
        if reference.kind == RefKind::Value && self.file_type(file) == Some(FileType::Bash) {
            return self.bash_variable(file, imports, name);
        }
        if reference.kind == RefKind::Value && self.file_type(file) == Some(FileType::Erlang) {
            return self
                .erlang_macro(file, name)
                .map_or(Outcome::Unresolved, exact);
        }
        if !wants_type
            && !wants_macro
            && reference.kind == RefKind::Call
            && self.file_type(file) == Some(FileType::Rust)
            && self
                .binding(file, reference.scope, name, reference.line, reference.byte)
                .is_some()
        {
            // A Rust local value shadows items in the call namespace even when its type is
            // unknown; do not bind a closure call to a same-named function elsewhere.
            return Outcome::External;
        }
        // JavaScript and TypeScript call constants holding functions (`const isFunction =
        // typeOfTest("function")`).
        let js_like = matches!(
            self.file_type(file),
            Some(FileType::JavaScript | FileType::TypeScript)
        );
        // Lisp lists also spell lambda lists, bindings and slots: only functions are called.
        let lisp_call =
            reference.kind == RefKind::Call && self.file_type(file) == Some(FileType::Lisp);
        let rust_call =
            reference.kind == RefKind::Call && self.file_type(file) == Some(FileType::Rust);
        let kind_ok = |symbol: u32| {
            let candidate = &self.symbols[symbol as usize];
            if rust_call && self.rust_has_no_constructor(symbol) {
                return false;
            }
            // Bare `Error` never means `Self::Error`, even inside a macro where
            // an identifier can stand for either a value or a type.
            if (wants_type || reference.kind == RefKind::Value)
                && self.file_type(file) == Some(FileType::Rust)
                && self.rust_associated_type(symbol)
            {
                return false;
            }
            if self.file_type(file) == Some(FileType::Lua)
                && candidate.file == file
                && !matches!(candidate.kind, SymKind::Const | SymKind::Var)
                && (!candidate.exported
                    || candidate.signature.starts_with("local ")
                    || lua_owner(&candidate.signature, &candidate.name).is_some())
            {
                return false;
            }
            if candidate.kind == SymKind::Macro
                && cfamily::is_cfamily(self.file_type(file))
                && !self.cfamily_include_visible(file, candidate.file)
            {
                return false;
            }
            let bounded = (self.file_type(candidate.file) != Some(FileType::Rust)
                || candidate.parent != NONE
                    && matches!(candidate.kind, SymKind::Const | SymKind::Var))
            .then(|| self.source_identity_of_symbol(symbol))
            .flatten();
            if let Some(bounds) = bounded.and_then(|identity| {
                identity
                    .strip_prefix("html-local:")
                    .or_else(|| identity.strip_prefix("js-expression:"))
                    .or_else(|| identity.strip_prefix("ts-local:"))
                    .or_else(|| identity.strip_prefix(facts::BLOCK_LOCAL))
            }) {
                let visible = bounds
                    .split_once(':')
                    .and_then(|(start, end)| {
                        Some((start.parse::<u32>().ok()?, end.parse::<u32>().ok()?))
                    })
                    .is_some_and(|(start, end)| {
                        candidate.file == file
                            && reference.byte != facts::NO_BYTE
                            && start <= reference.byte
                            && reference.byte < end
                    });
                if !visible {
                    return false;
                }
            }
            let kind = candidate.kind;
            // `low` alone never names the static field or enum member `Limits.low`.
            if js_like
                && reference.qualifier.is_none()
                && matches!(kind, SymKind::Const | SymKind::Var)
                && candidate.parent != NONE
                && matches!(
                    self.symbols[candidate.parent as usize].kind,
                    SymKind::Class | SymKind::Enum
                )
            {
                return false;
            }
            if wants_macro {
                kind == SymKind::Macro
            } else if wants_type {
                kind.is_type()
            } else if lisp_call {
                kind.is_callable() || kind == SymKind::Macro
            } else {
                kind.is_callable()
                    || kind.is_type()
                    || ((reference.kind == RefKind::Value || js_like)
                        && matches!(kind, SymKind::Const | SymKind::Var))
            }
        };
        // 0. JVM and .NET class bodies: methods and constants of the enclosing class and its
        // supertypes need no `this`. A Kotlin receiver lambda's implicit `this` takes
        // precedence over the outer class.
        let mut unsure = false;
        if !wants_type
            && self.file_type(file) == Some(FileType::Kotlin)
            && let Some(binding) =
                self.kotlin_receiver_binding(file, reference.scope, reference.line, reference.byte)
        {
            match self.kotlin_receiver_type(file, imports, reference, binding) {
                Receiver::Known(types, confidence) => {
                    let members: Ids = types
                        .iter()
                        .flat_map(|&type_symbol| self.members(type_symbol, name))
                        .filter(|&member| {
                            let symbol = &self.symbols[member as usize];
                            if reference.kind == RefKind::Value {
                                matches!(symbol.kind, SymKind::Const | SymKind::Var)
                            } else {
                                symbol.kind.is_callable()
                            }
                        })
                        .collect();
                    if !members.is_empty() {
                        return pick_members(self, members, confidence, reference.arity);
                    }
                }
                Receiver::External => return Outcome::External,
                _ => unsure = true,
            }
        }
        if !wants_type && jvm::has_implicit_this(self.file_type(file)) {
            let members: Ids = self
                .enclosing_members(file, reference.scope, name)
                .into_iter()
                .filter(|&member| {
                    let symbol = &self.symbols[member as usize];
                    let kind = symbol.kind;
                    // `new T()` names the class, not its constructor.
                    let constructor = symbol.parent != NONE
                        && self.symbols[symbol.parent as usize].name == symbol.name;
                    if constructor {
                        false
                    } else if reference.kind == RefKind::Value {
                        // C# and VB.NET method groups (`Register(Handle)`) name methods as values;
                        // a bare Pascal or Ruby method name in an expression calls it (`X := Count`).
                        matches!(kind, SymKind::Const | SymKind::Var)
                            || ((jvm::is_dotnet(self.file_type(file))
                                || matches!(
                                    self.file_type(file),
                                    Some(FileType::Pascal | FileType::Ruby)
                                ))
                                && kind.is_callable())
                    } else {
                        kind.is_callable()
                    }
                })
                .collect();
            let around = |member: &u32| {
                let parent = self.symbols[*member as usize].parent;
                let base = self.base[file as usize];
                self.facts(file).is_some_and(|facts| {
                    scope_chain(facts, reference.scope).any(|local| base + local == parent)
                })
            };
            let hidden = self.file_type(file) == Some(FileType::Dart)
                && !members.iter().any(around)
                && !self
                    .module_symbol(self.module_of(file), name, None)
                    .is_empty();
            if !members.is_empty() && !hidden {
                // The receiver of the lambda around the call may have the member as well.
                let confidence = if unsure {
                    Confidence::Inferred
                } else {
                    Confidence::Exact
                };
                return pick_members(self, members, confidence, reference.arity);
            }
            // `Header` with a property of that name and another type beside a class `Header`.
            if reference.kind == RefKind::Value
                && jvm::is_dotnet(self.file_type(file))
                && let Some(field) = self.enclosing_field_type(file, reference.scope, name)
                // A property `Clock` of the type `Clock` uses the class.
                && !field.is_some_and(|(types, _)| {
                    types
                        .iter()
                        .any(|&class| self.symbols[class as usize].name.as_str() == name)
                })
            {
                return Outcome::External;
            }
        }
        // The constants of an enum of C stand beside it: `case kTypeValue:`.
        if reference.kind == RefKind::Value
            && reference.qualifier.is_none()
            && cfamily::is_cfamily(self.file_type(file))
            && let Some(found) = self.enumerator(file, reference)
        {
            return found;
        }
        // Zig container functions call sibling declarations without a qualifier.
        if !wants_type
            && self.file_type(file) == Some(FileType::Zig)
            && reference.kind == RefKind::Call
        {
            let members: Ids = self
                .enclosing_members(file, reference.scope, name)
                .into_iter()
                .filter(|&member| self.symbols[member as usize].kind.is_callable())
                .collect();
            if !members.is_empty() {
                return pick_members(self, members, Confidence::Exact, reference.arity);
            }
        }
        if !wants_macro
            && self.file_type(file) == Some(FileType::Rust)
            && let Some(found) = self.rust_used_inside(file, imports, reference)
        {
            let wanted: Ids = found.iter().copied().filter(|&s| kind_ok(s)).collect();
            if self.rust_build_variants(&wanted) {
                let each = wanted.iter().map(|&id| (id, Confidence::Inferred));
                return Outcome::Targets(each.collect(), Confidence::Inferred);
            }
            if !wanted.is_empty() {
                return pick(&wanted, Confidence::Exact);
            }
        }
        // 1. Lexical scope: definitions of the file visible from the reference.
        let closed = (!wants_macro && self.file_type(file) == Some(FileType::Rust))
            .then(|| self.rust_closed_module(file, reference.scope))
            .flatten();
        if let Some(facts) = self.facts(file) {
            let base = self.base[file as usize];
            let chain: smallvec::SmallVec<[u32; 8]> = scope_chain(facts, reference.scope).collect();
            let mut best: Option<(usize, u32)> = None;
            let mut found: Vec<(usize, u32)> = Vec::new();
            let typescript = self.file_type(file) == Some(FileType::TypeScript);
            let in_ambient = typescript
                && chain
                    .last()
                    .is_some_and(|&outer| typescript_ambient(facts, outer).is_some());
            for (local, symbol) in self.named_symbols(file, facts, name) {
                if typescript
                    && !in_ambient
                    && typescript_hidden(facts, local as u32, name, Some(imports))
                {
                    continue;
                }
                let id = base + local as u32;
                // Methods are not unqualified values; a Python property getter still is
                // in the class body (`@name.setter` reads the getter): the reference scope
                // is the class, or the decorated companion whose decorator header (before
                // its `def` line) carries the reference. References inside method bodies
                // (parameters, locals) never name the property (TASK 264).
                let in_decorator = reference.scope.is_some_and(|scope| {
                    facts
                        .symbols
                        .get(scope as usize)
                        .is_some_and(|scope_symbol| {
                            scope_symbol.kind() == SymKind::Method
                                && scope_symbol.parent == symbol.parent
                                && reference.line < scope_symbol.line
                        })
                });
                let property_getter = self.file_type(file) == Some(FileType::Python)
                    && symbol.flags & facts::PYTHON_PROPERTY_MASK == facts::PYTHON_GETTER
                    && (reference.scope == symbol.parent || in_decorator);
                // `head = _refuse` in the body of a class reads a method defined above it.
                let class_name = self.file_type(file) == Some(FileType::Python)
                    && symbol.parent.is_some()
                    && reference.scope == symbol.parent
                    && symbol.line < reference.line;
                if *symbol.name != *name
                    || !kind_ok(id)
                    || (symbol.kind() == SymKind::Method && !property_getter && !class_name)
                    || closed.is_some_and(|module| !self.declared_inside(id, module))
                {
                    continue;
                }
                let depth = match symbol.parent {
                    None => 0,
                    Some(parent) => match chain.iter().position(|&p| p == parent) {
                        Some(position) => chain.len() - position,
                        None => continue,
                    },
                };
                // `drop(row)` is no `fn drop(&mut self)` of an `impl` around it.
                if rust_call && (!symbol.owner.is_empty() || self.rust_associated_type(id)) {
                    continue;
                }
                let canonical = self.canonical_interface(id);
                found.push((depth, canonical));
                if best.is_none_or(|(best_depth, _)| depth > best_depth) {
                    best = Some((depth, canonical));
                }
            }
            found.sort_unstable();
            found.dedup();
            if js_like && !wants_type && found.len() > 1 {
                let mut values: Ids = found.iter().map(|&(_, id)| id).collect();
                self.retain_values(js_like, wants_type, &mut values);
                found.retain(|(_, id)| values.contains(id));
                best = found.last().copied();
            }
            let mut count = found.len();
            // Forward declarations and prototypes announce a definition of the same file.
            let declared = |id: u32| self.symbols[id as usize].flags & FLAG_DECLARATION != 0;
            // `defgeneric` stands for the methods beside it.
            if self.file_type(file) == Some(FileType::Lisp)
                && reference.qualifier.is_none()
                && let Some(&(_, generic)) = found.iter().find(|&&(_, id)| declared(id))
            {
                return exact(generic);
            }
            if found.iter().any(|&(_, id)| declared(id))
                && !found.iter().all(|&(_, id)| declared(id))
            {
                found.retain(|&(_, id)| !declared(id));
                count = found.len();
                best = found.iter().copied().fold(None, |best, (depth, id)| {
                    if best.is_none_or(|(best_depth, _)| depth > best_depth) {
                        Some((depth, id))
                    } else {
                        best
                    }
                });
            }
            // An OCaml definition is visible behind itself, inside itself only with `rec` or `and`.
            if count > 1 && self.file_type(file) == Some(FileType::OCaml) {
                let visible = |id: u32| {
                    let symbol = &self.symbols[id as usize];
                    let recursive = || {
                        symbol.signature.starts_with("let rec ")
                            || symbol.signature.starts_with("and ")
                    };
                    symbol.line < reference.line && !chain.contains(&(id - base)) || recursive()
                };
                let nearest = found
                    .iter()
                    .copied()
                    .filter(|&(_, id)| visible(id))
                    .max_by_key(|&(_, id)| self.symbols[id as usize].line);
                if let Some((_, id)) = nearest {
                    return exact(id);
                }
            }
            if let Some((best_depth, id)) = best {
                if count == 1 {
                    let hidden = wants_type
                        && self.file_type(file) == Some(FileType::Rust)
                        && self.rust_glob_may_hide(file, reference.scope, chain.len() - best_depth);
                    return if hidden {
                        pick(&[id], Confidence::Inferred)
                    } else {
                        exact(id)
                    };
                }
                // A definition of an inner scope hides those outside.
                if best_depth > 0 {
                    let inner = found.iter().filter(|(depth, _)| *depth == best_depth);
                    if inner.count() == 1 {
                        return exact(id);
                    }
                    if self.file_type(file) == Some(FileType::Python) {
                        return Outcome::Ambiguous;
                    }
                }
                // Nested blocks share the scope of the function. Keep the innermost
                // visible item and every cfg alternative in that same block.
                if self.file_type(file) == Some(FileType::Rust) {
                    let block = |id| {
                        self.source_identity_of_symbol(id)?
                            .strip_prefix(facts::BLOCK_LOCAL)?
                            .split_once(':')?
                            .0
                            .parse::<u32>()
                            .ok()
                    };
                    let inner = if best_depth > 0 && reference.kind == RefKind::Value {
                        found
                            .iter()
                            .filter(|&&(depth, id)| {
                                depth == best_depth
                                    && self.symbols[id as usize].flags
                                        & facts::FLAG_RUST_CONDITIONAL_LOCAL
                                        == 0
                            })
                            .filter_map(|&(_, id)| block(id))
                            .max()
                    } else {
                        None
                    };
                    let variants: Vec<(u32, Confidence)> = found
                        .iter()
                        .filter(|&&(depth, id)| {
                            depth == best_depth && (inner.is_none() || block(id) >= inner)
                        })
                        .map(|&(_, id)| (id, Confidence::Exact))
                        .collect();
                    return Outcome::Targets(
                        smallvec::SmallVec::from_vec(variants),
                        Confidence::Exact,
                    );
                }
                // Objective-C: `@interface`, class extensions, categories and `@implementation`
                // are parts of one class; the first part stands for it.
                if self.file_type(file) == Some(FileType::ObjC)
                    && found.iter().all(|&(_, part)| {
                        let symbol = &self.symbols[part as usize];
                        symbol.kind.is_type() && symbol.name == name
                    })
                    && let Some(&(_, first)) = found.iter().min_by_key(|&&(_, part)| part)
                {
                    return exact(first);
                }
            }
        }
        if !wants_macro
            && !imports.rust_variants.is_empty()
            && (imports.names.get(name).is_none_or(|target| {
                rust_call
                    && matches!(target, Target::Symbols(symbols)
                    if symbols.iter().all(|&id| self.rust_has_no_constructor(id)))
            }) || self.rust_opened_inside(file, imports, reference))
            && let Some(variant) = self.rust_glob_variant(file, imports, name, reference.line)
        {
            return exact(variant);
        }
        // 2. Names bound by imports.
        if let Some(target) = imports.names.get(name) {
            return match target {
                Target::Symbols(symbols) => {
                    // The name of `module.exports = function name() {}` is private to its body, its
                    // value is what the module exports.
                    let exported = |symbol: u32| {
                        self.symbols[symbol as usize].file != file
                            && self
                                .source_identity_of_symbol(symbol)
                                .is_some_and(|identity| identity.starts_with("js-expression:"))
                    };
                    let mut wanted: Ids = symbols
                        .iter()
                        .copied()
                        .filter(|&s| kind_ok(s) || exported(s))
                        .collect();
                    self.retain_values(js_like, wants_type, &mut wanted);
                    if self.rust_build_variants(&wanted) {
                        let each = wanted.iter().map(|&id| (id, Confidence::Inferred));
                        Outcome::Targets(each.collect(), Confidence::Inferred)
                    } else if self.overload_set(&wanted) {
                        pick_members(self, wanted, Confidence::Exact, reference.arity)
                    } else {
                        pick(&wanted, Confidence::Exact)
                    }
                }
                // `use crate::wrap;` brings the function `wrap` beside the module of that name.
                Target::Module(_)
                    if !wants_type
                        && !wants_macro
                        && self.file_type(file) == Some(FileType::Rust) =>
                {
                    let found = self.rust_function_beside(file, name).unwrap_or_default();
                    let wanted: Ids = found.into_iter().filter(|&s| kind_ok(s)).collect();
                    match wanted.is_empty() {
                        true => Outcome::External,
                        false => pick(&wanted, Confidence::Exact),
                    }
                }
                Target::Module(_) | Target::External(_) => Outcome::External,
            };
        }
        if closed.is_some() {
            return Outcome::External;
        }
        // 4. Same module unit; Go build-tag variants (`x_darwin.go`, `x_other.go`) define the
        // same name in several files and are all targets.
        let module = self.module_of(file);
        let same: Ids = self
            .module_symbol(module, name, None)
            .into_iter()
            .filter(|&s| kind_ok(s))
            .collect();
        if !same.is_empty() {
            if self.file_type(file) == Some(FileType::Python)
                && reference.kind == RefKind::Call
                && same.len() > 1
            {
                // Function bodies look up module globals at call time, so the last definition
                // wins. Module and class bodies execute immediately and see only definitions so
                // far.
                let function_body = reference.scope.is_some_and(|scope| {
                    self.symbols[(self.base[file as usize] + scope) as usize]
                        .kind
                        .is_callable()
                });
                let latest = same
                    .iter()
                    .copied()
                    .filter(|&symbol| {
                        function_body || self.symbols[symbol as usize].line <= reference.line
                    })
                    .max_by_key(|&symbol| (self.symbols[symbol as usize].line, symbol));
                let Some(latest) = latest else {
                    return Outcome::Unresolved;
                };
                let confidence = if function_body {
                    Confidence::Inferred
                } else {
                    Confidence::Exact
                };
                return Outcome::Targets(smallvec::smallvec![(latest, confidence)], confidence);
            }
            if same.len() > 1
                && self.file_type(file) == Some(FileType::Go)
                && self.build_variants(&same)
            {
                return Outcome::Targets(
                    same.iter().map(|&s| (s, Confidence::Exact)).collect(),
                    Confidence::Exact,
                );
            }
            if jvm::is_class_based(self.file_type(file))
                || has_declarations(self.file_type(file))
                || self.overload_set(&same)
            {
                return pick_members(self, same, Confidence::Exact, reference.arity);
            }
            return self.pick_branches(&same);
        }
        let python = self.file_type(file) == Some(FileType::Python);
        let globs = self.globs_with(file, &imports.globs, self.by_name.get(name));
        let count = globs.len();
        for at in 0..count {
            // The last `from .. import *` of Python that offers a name wins.
            let glob = globs[if python { count - 1 - at } else { at }];
            if python && !self.python_star_offers(glob, name) {
                continue;
            }
            let found: Ids = self
                .module_symbol(glob, name, None)
                .into_iter()
                .filter(|&s| kind_ok(s))
                .collect();
            if !found.is_empty() {
                if jvm::is_class_based(self.file_type(file))
                    || has_declarations(self.file_type(file))
                    || self.overload_set(&found)
                {
                    return pick_members(self, found, Confidence::Exact, reference.arity);
                }
                return self.pick_branches(&found);
            }
        }
        // PHP resolves an unqualified function in its current namespace first, then the
        // global namespace.
        if self.file_type(file) == Some(FileType::Php)
            && reference.kind == RefKind::Call
            && let Some(global) = self.modules.get("php:")
        {
            let found: Ids = self
                .module_symbol(global, name, None)
                .into_iter()
                .filter(|&s| kind_ok(s) && self.symbols[s as usize].kind == SymKind::Fn)
                .collect();
            if !found.is_empty() {
                return pick_members(self, found, Confidence::Exact, reference.arity);
            }
        }
        // JVM names come from the file, the enclosing class, the package and imports only;
        // nested types of other classes are not visible unqualified.
        if jvm::is_class_based(self.file_type(file)) {
            return Outcome::Unresolved;
        }
        // 7. Unique name among imported modules, then in the root. Go and Rust only see
        // unqualified names of their own module and imports, so the root is never searched.
        let reach = if has_module_rules(self.file_type(file)) {
            Reach::Imported(module)
        } else {
            Reach::Root
        };
        self.unique_fallback(imports, name, reach, file, reference.scope, |s| {
            kind_ok(s) && self.symbols[s as usize].kind != SymKind::Method
        })
    }

    /// The variable or constant that a call names instead of a function, a type name in Ruby
    /// instead of a class.
    fn held_function(&self, file: u32, imports: &Imports, reference: &Ref) -> Option<Outcome> {
        let name = reference.name.as_str();
        if !(self.value_names.contains(name) || imports.names.contains_key(name))
            || !self
                .file_type(file)
                .is_some_and(crate::extract::lang::records_local_bindings)
        {
            return None;
        }
        let read = Ref {
            kind: RefKind::Value,
            arity: facts::NO_ARITY,
            ..reference.clone()
        };
        let held = self.resolve_value(file, imports, &read);
        matches!(&held, Outcome::Targets(targets, Confidence::Exact)
        if targets.iter().all(|&(target, _)| {
            self.symbols
                .get(target as usize)
                .is_some_and(|symbol| matches!(symbol.kind, SymKind::Var | SymKind::Const))
        }))
        .then_some(held)
    }

    /// A value reference: a local definition, an imported or same-module symbol, or a qualified
    /// name; never a local variable (those shadow nothing in the symbol table).
    fn resolve_value(&self, file: u32, imports: &Imports, reference: &Ref) -> Outcome {
        if self.file_type(file) == Some(FileType::Robot) {
            return self.robot_variable(file, &reference.name);
        }
        // Terraform addresses (`var.x`, `module.m`, `aws_s3_bucket.logs`) name blocks of the
        // module directory.
        if self.file_type(file) == Some(FileType::Terraform) {
            return self.terraform_value(file, reference);
        }
        if reference.qualifier.is_none()
            && self
                .binding(
                    file,
                    reference.scope,
                    &reference.name,
                    reference.line,
                    reference.byte,
                )
                .is_some()
        {
            return Outcome::External;
        }
        if self.file_type(file) == Some(FileType::Ruby)
            && let Some(outcome) = self.ruby_bare_call(file, reference)
        {
            return outcome;
        }
        let select = |mut found: Ids, confidence| {
            let python = self.file_type(file) == Some(FileType::Python);
            if python || confidence == Confidence::Inferred {
                found.sort_unstable();
                found.dedup();
            }
            if python
                && let Some(outcome) =
                    self.python_property_access(&found, reference.kind, confidence)
            {
                return outcome;
            }
            if confidence == Confidence::Inferred && found.len() != 1 {
                return pick(&found, confidence);
            }
            pick_members(self, found, confidence, reference.arity)
        };
        let outcome = match reference.qualifier.as_deref() {
            Some(qualifier) => {
                let shadowed = qualifier.split('.').next().is_some_and(|head| {
                    self.binding(file, reference.scope, head, reference.line, reference.byte)
                        .is_some()
                });
                let qualified = if shadowed {
                    None
                } else {
                    self.qualified_symbols(
                        file,
                        Some(imports),
                        reference.scope,
                        qualifier,
                        &reference.name,
                    )
                };
                match qualified {
                    Some(mut found) => {
                        self.retain_named(file, reference.kind, &mut found);
                        select(found, Confidence::Exact)
                    }
                    // A declared receiver or an inferred result of a call or property chain.
                    None if qualifier.split('.').all(is_identifier) => {
                        let chain: Vec<&str> = qualifier.split('.').collect();
                        match self.receiver_type(file, imports, reference, &chain) {
                            Receiver::Known(types, confidence) => {
                                let mut found: Ids = types
                                    .iter()
                                    .flat_map(|&t| self.members(t, &reference.name))
                                    .collect();
                                if found.is_empty() && self.is_ecmascript(file) {
                                    found.extend(
                                        types
                                            .iter()
                                            .find_map(|&t| self.typeof_field(t, &reference.name)),
                                    );
                                }
                                if confidence == Confidence::Inferred {
                                    return select(found, confidence);
                                }
                                select(found, confidence)
                            }
                            _ if shadowed => Outcome::Unresolved,
                            // `const { open } = Deno`
                            _ => self
                                .typescript_global_member(
                                    file,
                                    Some(imports),
                                    qualifier,
                                    &reference.name,
                                )
                                .map_or(Outcome::Unresolved, |found| {
                                    select(found, Confidence::Inferred)
                                }),
                        }
                    }
                    // `Type.MEMBER` whose member is no symbol (a field, an enum entry outside
                    // the root): the type itself is used.
                    None if is_identifier(qualifier)
                        && qualifier.starts_with(|ch: char| ch.is_uppercase()) =>
                    {
                        match self.resolve_type(file, Some(imports), reference.scope, qualifier) {
                            Some((types, Confidence::Exact)) => pick(&types, Confidence::Exact),
                            _ => Outcome::Unresolved,
                        }
                    }
                    None => Outcome::Unresolved,
                }
            }
            None => self.resolve_plain(file, imports, reference, false, false),
        };
        #[cfg(feature = "lang-typescript")]
        let outcome = match (outcome, reference.qualifier.as_deref()) {
            (Outcome::Unresolved, Some(qualifier)) => self
                .contained_member(file, imports, reference, qualifier)
                .unwrap_or(Outcome::Unresolved),
            (outcome, _) => outcome,
        };
        match outcome {
            // `row.size` of Java and PHP is a field, never the method `size()` beside it.
            Outcome::Targets(targets, _)
                if matches!(self.file_type(file), Some(FileType::Java | FileType::Php))
                    && targets.iter().any(|&(target, _)| {
                        let symbol = self.symbols.get(target as usize);
                        symbol.is_some_and(|symbol| symbol.kind.is_callable())
                    }) =>
            {
                Outcome::Unresolved
            }
            Outcome::Targets(targets, Confidence::Exact) => {
                Outcome::Targets(targets, Confidence::Exact)
            }
            // `serve({ fetch: app.fetch })` with an inferred receiver names one member.
            Outcome::Targets(targets, confidence)
                if (targets.len() == 1 || self.are_overloads(&targets))
                    && reference.qualifier.is_some()
                    && matches!(
                        self.file_type(file),
                        Some(FileType::JavaScript | FileType::TypeScript)
                    ) =>
            {
                Outcome::Targets(targets, confidence)
            }
            _ => Outcome::Unresolved,
        }
    }

    /// Whether the targets are the overloads of one method; a getter and its setter are two.
    fn are_overloads(&self, targets: &[(u32, Confidence)]) -> bool {
        let owner = |id: u32| {
            let symbol = &self.symbols[id as usize];
            (symbol.file, symbol.parent)
        };
        let setter = |id: u32| {
            let symbol = &self.symbols[id as usize];
            let head = symbol.signature.split('(').next().unwrap_or_default();
            head.split_whitespace().rev().nth(1) == Some("set")
        };
        targets.split_first().is_some_and(|(first, rest)| {
            rest.iter().all(|other| owner(other.0) == owner(first.0))
                && !targets.iter().any(|target| setter(target.0))
        })
    }

    /// Steps 3, 5 and 6 for a qualified reference or member call.
    fn resolve_qualified(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        qualifier: &str,
    ) -> Outcome {
        let name = reference.name.as_str();
        let qualifier = qualifier.strip_prefix("global::").unwrap_or(qualifier);
        if reference.kind == RefKind::Value
            && cfamily::is_cfamily(self.file_type(file))
            && qualifier.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_')
            && let Some(found) = self.enumerator(file, reference)
        {
            return found;
        }
        if qualifier == "self.class"
            && self.file_type(file) == Some(FileType::Ruby)
            && let Some(found) = self.ruby_on_own_class(file, reference)
        {
            return found;
        }
        let rust = self.file_type(file) == Some(FileType::Rust);
        let go = self.file_type(file) == Some(FileType::Go);
        let is_static_method = |member: u32| {
            let symbol = &self.symbols[member as usize];
            symbol.kind == SymKind::Method
                && (static_modifier(&symbol.signature, &symbol.name)
                    || self.js_assigned_static(member))
        };
        if reference.kind == RefKind::Type && jvm::is_class_based(self.file_type(file)) {
            // `Outer.Inner`, `pkg.Type`, `Map.Entry`: a type or nothing, never a member.
            return match self.resolve_type(
                file,
                Some(imports),
                reference.scope,
                &format!("{qualifier}.{name}"),
            ) {
                Some((types, confidence)) => pick_members(self, types, confidence, facts::NO_ARITY),
                None => Outcome::Unresolved,
            };
        }
        #[cfg(feature = "lang-csharp")]
        if self.file_type(file) == Some(FileType::CSharp)
            && qualifier.starts_with(char::is_uppercase)
            && qualifier.ends_with('>')
            && let Some(class) = self.generic_class(file, imports, qualifier)
            && let members = self.members(class, name)
            && !members.is_empty()
        {
            return pick_members(self, members, Confidence::Exact, reference.arity);
        }
        // `Token.Same(1)` beside `Token<T>` of another namespace.
        if self.file_type(file) == Some(FileType::CSharp)
            && qualifier.starts_with(char::is_uppercase)
            && is_identifier(qualifier)
            && self
                .binding(
                    file,
                    reference.scope,
                    qualifier,
                    reference.line,
                    reference.byte,
                )
                .is_none()
            && self
                .types_by_name
                .get(qualifier)
                .is_some_and(|named| named.len() > 1)
            && let found = self
                .resolve_type(file, Some(imports), reference.scope, qualifier)
                .map_or(
                    NONE,
                    |(types, _)| if types.len() == 1 { types[0] } else { NONE },
                )
            && let Some(class) = self.plain_class(file, imports, found, qualifier)
            && let members = self.members(class, name)
            && !members.is_empty()
        {
            return pick_members(self, members, Confidence::Exact, reference.arity);
        }
        if rust
            && reference.kind == RefKind::Type
            && let Some(found) =
                self.rust_associated(file, imports, reference.scope, qualifier, name)
        {
            return Outcome::Targets(
                smallvec::smallvec![(found, Confidence::Exact)],
                Confidence::Exact,
            );
        }
        if rust
            && matches!(qualifier, "(**self)" | "self.as_ref()")
            && let Some(found) = self.rust_wrapped_self(file, imports, reference.scope, name)
        {
            return pick(&found, Confidence::Exact);
        }
        // `(*self).f()` calls the method of `self`.
        let indexed_qualifier;
        let qualifier = if rust {
            rust::borrowed_place(qualifier)
        } else if self.file_type(file) == Some(FileType::Cpp) && qualifier.contains('[') {
            indexed_qualifier = chains::without_index_segments(qualifier);
            indexed_qualifier.as_ref()
        } else if self.file_type(file).is_some_and(asserts_presence)
            && let Some(plain) = chains::without_presence_marks(qualifier)
        {
            indexed_qualifier = Cow::Owned(plain);
            indexed_qualifier.as_ref()
        } else {
            qualifier
        };
        if let Some(outcome) = self.beam_qualified(file, imports, reference, qualifier) {
            return outcome;
        }
        // `Commander.command(run)` of Swift: a function of a module.
        if self.file_type(file) == Some(FileType::Swift)
            && reference.kind == RefKind::Call
            && let Some(module) = self.modules.get(&format!("swift:{qualifier}"))
            && self
                .resolve_type(file, Some(imports), reference.scope, qualifier)
                .is_none()
        {
            let named = self.by_name.get(name).into_iter().flatten().copied();
            let functions: Ids = named
                .filter(|&symbol| {
                    let record = &self.symbols[symbol as usize];
                    record.parent == NONE
                        && record.kind.is_callable()
                        && self.owner_name(symbol).is_empty()
                        && self.module_of(record.file) == module
                })
                .collect();
            if !functions.is_empty() {
                let confidence = if functions.len() == 1 {
                    Confidence::Exact
                } else {
                    Confidence::Inferred
                };
                let targets = functions.iter().map(|&symbol| (symbol, confidence));
                return Outcome::Targets(targets.collect(), confidence);
            }
        }
        if let Some(outcome) = self.module_qualified(file, imports, reference, qualifier) {
            return outcome;
        }
        if let Some(outcome) = self.lua_table_member(file, reference, qualifier) {
            return outcome;
        }
        // Python `super().__init__(...)`: the member in the enclosing class's supertypes.
        if self.file_type(file) == Some(FileType::Python)
            && let Some(written) = qualifier
                .strip_prefix("super(")
                .and_then(|rest| rest.strip_suffix(')'))
                .filter(|written| !written.contains(['(', ')']))
        {
            let Some(types) = self.owner_type(file, reference.scope) else {
                return Outcome::Unresolved;
            };
            // `super(Disk, self)` names the class whose bases follow.
            let named = written.split(',').next().unwrap_or_default().trim();
            if !named.is_empty()
                && !types
                    .iter()
                    .any(|&owner| *self.symbols[owner as usize].name == *named)
            {
                return Outcome::Unresolved;
            }
            let found: Ids = types
                .iter()
                .flat_map(|&owner| self.python_inherited(owner, &reference.name))
                .collect();
            return if found.is_empty() {
                Outcome::External
            } else {
                pick_members(self, found, Confidence::Exact, reference.arity)
            };
        }
        // `a->b` (PHP, C++) and `a?->b` chain like `a.b`.
        let dotted = if qualifier.contains("->") {
            Cow::Owned(qualifier.replace("?->", ".").replace("->", "."))
        } else {
            Cow::Borrowed(qualifier)
        };
        let chain: smallvec::SmallVec<[&str; 4]> = dotted.split('.').map(str::trim).collect();
        let head = chain[0];
        // 3. Qualified name through imports and the module map; a local binding of the head
        // shadows an import of the same name.
        // Rust qualifiers here are paths (`store::load`), which locals cannot shadow.
        let cpp_qualified = self.file_type(file) == Some(FileType::Cpp)
            && chain.len() == 1
            && head.split("::").all(is_identifier)
            && self.cpp_qualified(head, name).is_some();
        let shadowed = !rust
            && !cpp_qualified
            && self
                .binding(file, reference.scope, head, reference.line, reference.byte)
                .is_some();
        // `db::Env::Default()`: the head is a path through namespaces.
        let plain_head = chain.len() == 1
            && (is_identifier(head) || cpp_qualified)
            && !shadowed
            && !self.swift_open_type(file, reference.scope, head);
        if plain_head
            && reference.kind == RefKind::Call
            && let Some(Target::Module(module)) = imports.names.get(head)
            && let Some((found, confidence)) = self.js_default_member(file, *module, head, name)
        {
            if found.len() != 1 {
                return Outcome::External;
            }
            return pick_members(self, found, confidence, reference.arity);
        }
        // `this` resolves to its owner type for member lookup, but is an instance value.
        if plain_head
            && head != "this"
            && reference.kind == RefKind::Call
            && !imports
                .js_namespaces
                .as_ref()
                .is_some_and(|spaces| spaces.contains_key(head))
            && matches!(
                self.file_type(file),
                Some(FileType::JavaScript | FileType::TypeScript)
            )
            && let Some((types, confidence)) =
                self.resolve_type(file, Some(imports), reference.scope, head)
            && types
                .iter()
                .all(|&id| self.symbols[id as usize].kind != SymKind::Fn)
        {
            // `JSON.stringify()`: a class `JSON` of another module is not in sight.
            let foreign = |&id: &u32| {
                let home = self.symbols[id as usize].file;
                home != file && self.is_js_module(home)
            };
            if confidence == Confidence::Inferred
                && !imports.names.contains_key(head)
                && self.is_js_module(file)
                && types.iter().all(foreign)
                && !self.is_untyped_parameter(file, reference.scope, head)
            {
                return Outcome::External;
            }
            let mut static_methods: Ids = types
                .iter()
                .flat_map(|&type_symbol| self.members(type_symbol, name))
                .filter(|&member| is_static_method(member))
                .collect();
            if static_methods.is_empty() {
                static_methods = self.commonjs_member(file, head, name);
            }
            return pick_members(self, static_methods, confidence, reference.arity);
        }
        if let Some(user) = self.laravel_user(file, qualifier) {
            let methods = user
                .iter()
                .flat_map(|&class| self.members(class, name))
                .collect();
            return pick_members(self, methods, Confidence::Inferred, reference.arity);
        }
        // `com.shop.Store.open(1)`: the class by its whole name.
        if chain.len() > 1
            && !shadowed
            && jvm::is_jvm(self.file_type(file))
            && let Some(classes) = if head.starts_with(char::is_uppercase) {
                // `Outer.Inner.open(1)`
                let classes = chain
                    .iter()
                    .all(|part| part.starts_with(char::is_uppercase) && is_identifier(part));
                let found = classes
                    .then(|| self.resolve_type(file, Some(imports), reference.scope, &dotted));
                found.flatten().map(|(types, _)| types)
            } else if imports.names.contains_key(head) {
                None
            } else {
                self.jvm_class_path(file, &dotted)
                    .map(|(_, classes)| classes)
            }
        {
            let mut members: Ids = classes
                .iter()
                .flat_map(|&class| self.members(class, name))
                .collect();
            if members.is_empty() {
                // `new com.shop.Store.Row()`
                let named = self.types_by_name.get(name).into_iter().flatten();
                members = named
                    .copied()
                    .filter(|&id| classes.contains(&self.symbols[id as usize].parent))
                    .collect();
            }
            if !members.is_empty() {
                return pick_members(self, members, Confidence::Exact, reference.arity);
            }
        }
        // `((Row) value).name()`: the receiver states its class.
        let stated = self
            .stated_receiver(file, imports, reference, qualifier)
            .map(|(types, confidence)| Receiver::Known(types, confidence));
        if stated.is_none()
            && self.file_type(file) == Some(FileType::Java)
            && cast_head(qualifier).is_some_and(|(head, _)| cast_type(head).is_some())
        {
            return Outcome::External;
        }
        // `x.f()` and `x::f()` share their qualifier in Rust: a visible local `x` whose type
        // declares `f` is the receiver, whatever module or import has its name.
        let rust_local = rust
            && plain_head
            && self
                .binding(file, reference.scope, head, reference.line, reference.byte)
                .is_some();
        let rust_receiver = rust_local
            && reference.kind == RefKind::Call
            && matches!(
                self.receiver_type(file, imports, reference, &chain),
                Receiver::Known(types, _)
                    if types.iter().any(|&owner| !self.members(owner, name).is_empty())
            );
        let path = if rust {
            rust::without_type_arguments(qualifier)
        } else {
            Cow::Borrowed(qualifier)
        };
        // `import pkg.store` and `pkg.store.load()`: the qualifier is a path of modules.
        let python_path = chain.len() > 1
            && !shadowed
            && self.file_type(file) == Some(FileType::Python)
            && matches!(
                imports.names.get(head),
                Some(Target::Module(_) | Target::External(_))
            );
        let js_path = chain.len() > 1
            && !shadowed
            && self.is_ecmascript(file)
            && self.js_module_path(imports, qualifier).is_some();
        if stated.is_none()
            && ((plain_head && !rust_receiver)
                || python_path
                || js_path
                || (rust && qualifier.contains("::")))
            && let Some(mut found) =
                self.qualified_symbols(file, Some(imports), reference.scope, &path, name)
        {
            self.retain_named(file, reference.kind, &mut found);
            self.retain_own_class(file, &path, &mut found);
            if rust && self.rust_build_variants(&found) {
                let each = found.iter().map(|&id| (id, Confidence::Inferred)).collect();
                return Outcome::Targets(each, Confidence::Inferred);
            }
            let found = match found.len() {
                2.. if rust => self
                    .rust_impl_by_argument(qualifier, &found)
                    .map_or(found, |method| smallvec::smallvec![method]),
                _ => found,
            };
            return pick_members(self, found, Confidence::Exact, reference.arity);
        }
        if plain_head
            && !shadowed
            && let Some(found) = self.typescript_global_member(file, Some(imports), head, name)
        {
            return pick_members(self, found, Confidence::Inferred, reference.arity);
        }
        if plain_head
            && !rust_local
            && stated.is_none()
            && let Some(Target::External(_) | Target::Module(_)) = imports.names.get(head)
        {
            return Outcome::External;
        }
        // `api.store.open()` with `api` a namespace or required module and `store` its object.
        if let [_, object] = chain.as_slice()
            && !shadowed
            && is_identifier(head)
            && is_identifier(object)
            && matches!(
                self.file_type(file),
                Some(FileType::JavaScript | FileType::TypeScript)
            )
            && imports.names.contains_key(head)
            && let Some(objects) =
                self.qualified_symbols(file, Some(imports), reference.scope, head, object)
        {
            let found = self.js_object_members(&objects, name);
            if !found.is_empty() {
                return pick_members(self, found, Confidence::Exact, reference.arity);
            }
        }
        // `(left, right).cmp(&other)`: a tuple has only standard members.
        if rust && rust_values::is_tuple(qualifier) {
            return Outcome::External;
        }
        // `termcolor::BufferWriter::stdout()`: a path that leaves the root names no member here.
        if rust
            && qualifier.contains("::")
            && qualifier.split("::").all(is_identifier)
            && self.rust_external_path(file, imports, qualifier)
        {
            return Outcome::External;
        }
        // `std.heap.ArenaAllocator.init`: a chain through an external import stays external.
        if !shadowed
            && !rust_local
            && is_identifier(head)
            && let Some(Target::External(_)) = imports.names.get(head)
        {
            return Outcome::External;
        }
        // Objective-C `[[Type alloc] init...]` and `[Type new]`: the receiver is an instance of
        // `Type`; a type outside the root ends resolution.
        if self.file_type(file) == Some(FileType::ObjC)
            && let Some(class) = qualifier
                .strip_prefix('[')
                .and_then(|inner| {
                    inner
                        .strip_suffix(" alloc]")
                        .or_else(|| inner.strip_suffix(" new]"))
                })
                .filter(|class| is_identifier(class))
        {
            return match self.resolve_type(file, Some(imports), reference.scope, class) {
                Some((types, _)) => {
                    let members: Ids = types.iter().flat_map(|&t| self.members(t, name)).collect();
                    if members.is_empty() {
                        Outcome::External
                    } else {
                        pick_members(self, members, Confidence::Exact, reference.arity)
                    }
                }
                None => Outcome::External,
            };
        }
        // 5a. Receiver that is itself a call (`Service().run()`, `open(x).read()`): the result
        // type of the call, inferred unless `new` names it.
        if !rust
            && !go
            && stated.is_none()
            && let Some(callee) = call_receiver(qualifier)
        {
            if self.call_result_is_external(
                file,
                imports,
                reference.scope,
                reference.line,
                reference.byte,
                callee,
            ) {
                return self
                    .extension(file, imports, reference.scope, name, None)
                    .unwrap_or(Outcome::External);
            }
            // `new Store().open()`: the expression names the type itself.
            let constructed = qualifier
                .trim_start()
                .trim_start_matches('(')
                .starts_with("new ");
            if constructed
                && self.file_type(file) == Some(FileType::JavaScript)
                && let Some((types, confidence)) =
                    self.resolve_type(file, Some(imports), reference.scope, callee)
                && let [function] = types.as_slice()
                && self.symbols[*function as usize].kind == SymKind::Fn
            {
                let members = self.js_function_members(*function, name, true);
                return pick_members(self, members, confidence, reference.arity);
            }
            // `new Row.Builder().size(1)`
            if constructed
                && callee.contains('.')
                && jvm::is_class_based(self.file_type(file))
                && let Some((types, confidence)) =
                    self.resolve_type(file, Some(imports), reference.scope, callee)
            {
                let members: Ids = types
                    .iter()
                    .flat_map(|&type_symbol| self.members(type_symbol, name))
                    .collect();
                if !members.is_empty() {
                    return pick_members(self, members, confidence, reference.arity);
                }
            }
            let binding = Binding {
                scope: reference.scope,
                name: String::new().into(),
                type_name: format!("{callee}()").into(),
                line: reference.line,
                visibility: None,
                value_byte: reference.byte,
                declared: false,
            };
            if let Some((types, _)) = self.binding_type(file, imports, reference.scope, &binding) {
                if constructed
                    && types
                        .iter()
                        .all(|&id| self.symbols[id as usize].kind.is_type())
                {
                    let members: Ids = types
                        .iter()
                        .flat_map(|&type_symbol| self.members(type_symbol, name))
                        .collect();
                    if !members.is_empty() {
                        return pick_members(self, members, Confidence::Exact, reference.arity);
                    }
                }
                let mut members: Ids = types
                    .iter()
                    .flat_map(|&type_symbol| self.members(type_symbol, name))
                    .collect();
                if members.len() > 1 && self.file_type(file) == Some(FileType::Ruby) {
                    self.ruby_own_kind(file, reference, &mut members);
                }
                let targets: Vec<(u32, Confidence)> = members
                    .into_iter()
                    .map(|member| (member, Confidence::Inferred))
                    .collect();
                if !targets.is_empty() {
                    return Outcome::Targets(
                        smallvec::SmallVec::from_vec(targets),
                        Confidence::Inferred,
                    );
                }
            }
        }
        // 5b. Receiver chain through calls and getters (`Builder::new().depth(1).build()`).
        // `(new Row())->load()->name()` of PHP starts in brackets.
        let bracketed = (self.file_type(file) == Some(FileType::Php) && qualifier.starts_with('('))
            .then(|| dotted.replace(" .", "."));
        if !go
            && stated.is_none()
            && let Some(steps) = if rust {
                chains::indexed_steps(qualifier)
            } else {
                chains::receiver_steps(bracketed.as_deref().unwrap_or(qualifier))
            }
            && (rust || steps.len() > 1)
            && (steps
                .iter()
                .any(|step| step.call || rust && step.name == facts::STEP_INDEX)
                || rust && steps[0].name.contains("::"))
        {
            let state = self.chain_state(file, imports, reference, &steps);
            if let Some(outcome) = state
                .as_ref()
                .ok()
                .and_then(|state| self.applied_outcome(state, name))
            {
                return outcome;
            }
            match self.chain_types(state) {
                Ok(types) => {
                    if let Some(outcome) = self.chain_targets(&types, name) {
                        return outcome;
                    }
                }
                Err(chains::ChainFailure::External) => {
                    return rust
                        .then(|| {
                            self.rust_foreign_member(file, imports, reference, &steps)
                                .or_else(|| {
                                    self.extension(file, imports, reference.scope, name, None)
                                })
                        })
                        .flatten()
                        .unwrap_or(Outcome::External);
                }
                Err(chains::ChainFailure::Unknown) => {}
            }
        }
        if rust
            && let Some((method, confidence)) =
                self.rust_pointer_method(file, imports, reference, &chain, name)
        {
            return pick(&[method], confidence);
        }
        // 5. Member call: receiver type from self, bindings or fields.
        // `self.0` reads a field of a Rust tuple struct.
        let tuple_field = |segment: &str| {
            rust && !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit())
        };
        if go
            || stated.is_some()
            || (is_identifier(head)
                || head.strip_prefix('@').is_some_and(is_identifier)
                    && self.file_type(file) == Some(FileType::Ruby))
                && chain[1..]
                    .iter()
                    .all(|segment| is_identifier(segment) || tuple_field(segment))
        {
            let receiver = if let Some(stated) = stated {
                stated
            } else if go {
                self.go_receiver(file, imports, reference, qualifier)
            } else {
                self.receiver_type(file, imports, reference, &chain)
            };
            #[cfg(feature = "lang-typescript")]
            let receiver = {
                let arms = match &receiver {
                    Receiver::Composite(branches, confidence) => {
                        Some((branches.clone(), *confidence))
                    }
                    // Code tells the arms of a named union apart before it calls them.
                    Receiver::Known(types, _) => self
                        .alias_arms(types)
                        .map(|arms| (arms, Confidence::Inferred)),
                    _ => None,
                };
                match arms {
                    Some((arms, confidence)) => match self.receiving_arms(&arms, name) {
                        Some((types, true)) => Receiver::Known(types, Confidence::Inferred),
                        Some((types, false)) => Receiver::Known(types, confidence),
                        None => return Outcome::Unresolved,
                    },
                    None => receiver,
                }
            };
            // Declared type of a single receiver variable: selects among extension overloads.
            let receiver_name = self.written_receiver(file, reference, &chain);
            if let Receiver::External = receiver {
                if rust
                    && let Some(steps) = chains::indexed_steps(qualifier)
                    && let Some(member) = self.rust_foreign_member(file, imports, reference, &steps)
                {
                    return member;
                }
                return self
                    .extension(
                        file,
                        imports,
                        reference.scope,
                        name,
                        receiver_name.as_deref(),
                    )
                    .unwrap_or(Outcome::External);
            }
            if let Receiver::Known(types, confidence) = receiver {
                let types = self.ruby_nearest(&types, name).unwrap_or(types);
                let confidence =
                    self.php_confidence(file, imports, reference, &chain, &types, confidence);
                let mut targets = Vec::new();
                for &type_symbol in &types {
                    let mut members = self.members(type_symbol, name);
                    if members.len() > 1 && self.file_type(file) == Some(FileType::Ruby) {
                        self.ruby_own_kind(file, reference, &mut members);
                    }
                    if self.file_type(file) == Some(FileType::Cpp) && name.starts_with("operator") {
                        members.retain(|member| {
                            !self.symbols[*member as usize].signature.contains("delete")
                        });
                        if members
                            .iter()
                            .any(|&member| self.symbols[member as usize].kind == SymKind::Fn)
                        {
                            members.retain(|member| {
                                self.symbols[*member as usize].kind == SymKind::Fn
                            });
                        }
                    }
                    if self.file_type(file) == Some(FileType::Cpp)
                        && name == "operator="
                        && matches!(
                            reference.arity,
                            facts::CXX_OPERATOR_LVALUE | facts::CXX_OPERATOR_RVALUE
                        )
                    {
                        let rvalue = reference.arity == facts::CXX_OPERATOR_RVALUE;
                        let has_move = members
                            .iter()
                            .any(|&member| self.symbols[member as usize].signature.contains("&&"));
                        if has_move {
                            members.retain(|member| {
                                self.symbols[*member as usize].signature.contains("&&") == rvalue
                            });
                        }
                    }
                    if self.file_type(file) == Some(FileType::Cpp) && name.starts_with("operator") {
                        let mut definitions: Vec<u32> = members
                            .iter()
                            .map(|&member| self.definition_of(member).unwrap_or(member))
                            .collect();
                        definitions.sort_unstable();
                        definitions.dedup();
                        if definitions.len() > 1 {
                            continue;
                        }
                    }
                    let members = if matches!(
                        self.file_type(file),
                        Some(FileType::JavaScript | FileType::TypeScript)
                    ) {
                        // `this` of a static method is the class.
                        let class = matches!(qualifier, "this" | "super")
                            && self.is_static_place(file, reference.scope);
                        members
                            .into_iter()
                            .filter(|&member| is_static_method(member) == class)
                            .collect()
                    } else {
                        members
                    };
                    let arity = if self.file_type(file) == Some(FileType::Cpp)
                        && name == "operator="
                        && matches!(
                            reference.arity,
                            facts::CXX_OPERATOR_LVALUE | facts::CXX_OPERATOR_RVALUE
                        ) {
                        facts::NO_ARITY
                    } else {
                        reference.arity
                    };
                    let (direct, overload) = self.overloads(&members, arity);
                    let python_contract_stub = self.file_type(file) == Some(FileType::Python)
                        && !direct.is_empty()
                        && direct.iter().all(|&member| {
                            self.symbols[member as usize].flags & facts::FLAG_PYTHON_ABSTRACT_STUB
                                != 0
                        });
                    // The declared contract is what the call names; its overrides are what runs.
                    targets.extend(direct.iter().map(|&member| (member, overload)));
                    if python_contract_stub {
                        let caller_is_test = self.input.files[file as usize].role == Role::Test
                            || reference.scope.is_some_and(|scope| {
                                self.is_test(self.base[file as usize] + scope)
                            });
                        targets.extend(
                            self.python_stub_implementations(
                                type_symbol,
                                name,
                                reference.arity,
                                caller_is_test,
                            )
                            .into_iter()
                            .flatten()
                            .map(|method| (method, Confidence::Inferred)),
                        );
                    }
                    // 6. Abstract receiver or C++ virtual member: every implementation, inferred.
                    let virtual_member = self.file_type(self.symbols[type_symbol as usize].file)
                        == Some(FileType::Cpp)
                        && self.members(type_symbol, name).iter().any(|&member| {
                            self.symbols[member as usize].signature.contains("virtual")
                        });
                    // A Ruby object with a module mixed in is none of the other classes with it.
                    let mixed = self.file_type(self.symbols[type_symbol as usize].file)
                        == Some(FileType::Ruby);
                    if self.symbols[type_symbol as usize].kind.is_abstract() && !mixed
                        || virtual_member
                    {
                        let implementations = self
                            .implementations
                            .get(&type_symbol)
                            .cloned()
                            .unwrap_or_default();
                        let mut fan_out = Vec::new();
                        let mut dispatched = 0usize;
                        let caller_is_test = self.input.files[file as usize].role == Role::Test
                            || reference.scope.is_some_and(|scope| {
                                self.is_test(self.base[file as usize] + scope)
                            });
                        for implementation in implementations {
                            // Test fakes are implementations only for test callers.
                            if self.is_test(implementation) && !caller_is_test {
                                continue;
                            }
                            let mut members = self.members_direct(implementation, name);
                            if virtual_member {
                                self.cpp_retain_overrides(&direct, &mut members);
                            }
                            // A method of the type itself is none of its trait.
                            if self.file_type(file) == Some(FileType::Rust) {
                                members.retain(|member| self.rust_trait_of(*member).is_some());
                            }
                            // `run(row)` of an interface is no `run(row, 1)` of a class.
                            if matches!(
                                self.file_type(file),
                                Some(FileType::Java | FileType::CSharp)
                            ) {
                                members.retain(|&mut member| {
                                    self.takes_count(member, reference.arity)
                                });
                            }
                            if !members.is_empty() {
                                dispatched += 1;
                            }
                            fan_out.extend(members);
                        }
                        // `impl Shape for u8`: no class of the project stands for that one.
                        if self.file_type(file) == Some(FileType::Rust) {
                            let more = self
                                .rust_implementing(type_symbol, name)
                                .filter(|&method| caller_is_test || !self.is_test(method));
                            for method in more {
                                if !fan_out.contains(&method) {
                                    fan_out.push(method);
                                }
                            }
                        }
                        // Methods of interface-annotated object literals (`const h: Handler`).
                        if let Some(methods) = self.literal_implementations.get(&type_symbol) {
                            for &method in methods {
                                if self.symbols[method as usize].name.as_str() != name {
                                    continue;
                                }
                                if self.is_test(method) && !caller_is_test {
                                    continue;
                                }
                                dispatched += 1;
                                fan_out.push(method);
                            }
                        }
                        let dispatch_count = if cfamily::is_cfamily(self.file_type(file)) {
                            dispatched
                        } else {
                            fan_out.len()
                        };
                        if dispatch_count <= MAX_DISPATCH {
                            targets.extend(
                                fan_out
                                    .into_iter()
                                    .map(|member| (member, Confidence::Inferred)),
                            );
                        }
                    }
                }
                if targets.is_empty() && self.is_ecmascript(file) {
                    let held = types
                        .iter()
                        .find_map(|&owner| self.typeof_field(owner, name));
                    targets.extend(held.map(|symbol| (symbol, Confidence::Exact)));
                }
                targets.sort_unstable();
                targets.dedup_by_key(|(member, _)| *member);
                if !targets.is_empty() {
                    return Outcome::Targets(smallvec::SmallVec::from_vec(targets), confidence);
                }
                if self.file_type(file) == Some(FileType::Swift)
                    && name == "init"
                    && qualifier == "self"
                {
                    return Outcome::Targets(
                        types.iter().map(|&owner| (owner, confidence)).collect(),
                        confidence,
                    );
                }
                if self.file_type(file) == Some(FileType::Cpp)
                    && matches!(name, "operator==" | "operator!=")
                {
                    let free: Ids = self
                        .by_name
                        .get(name)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|&member| {
                            let symbol = &self.symbols[member as usize];
                            symbol.kind == SymKind::Fn
                                && types.iter().any(|&type_symbol| {
                                    symbol
                                        .signature
                                        .contains(self.symbols[type_symbol as usize].name.as_str())
                                })
                        })
                        .collect();
                    if let [only] = free.as_slice() {
                        return exact(*only);
                    }
                }
                if self.file_type(file) == Some(FileType::Ruby) {
                    let (mut behind, _) = self.ruby_handed(&types, name);
                    behind.retain(|&mut method| self.ruby_takes(method, reference.arity));
                    if !behind.is_empty() {
                        return pick_members(self, behind, Confidence::Inferred, reference.arity);
                    }
                }
                // A Ruby class with `method_missing` hands on what it does not have: the call goes
                // to an object nobody names.
                let hands_on = self.file_type(file) == Some(FileType::Ruby)
                    && types
                        .iter()
                        .any(|&owner| !self.members(owner, "method_missing").is_empty());
                if !hands_on {
                    let owner = types
                        .first()
                        .map(|&owner| self.symbols[owner as usize].name.as_str());
                    // The box of `Box<Cell> box`, not the cell.
                    let written = (self.file_type(file) == Some(FileType::CSharp))
                        .then(|| self.written_receiver(file, reference, &chain))
                        .flatten();
                    let owner = written.as_deref().or(owner);
                    return self
                        .extension(file, imports, reference.scope, name, owner)
                        .unwrap_or(Outcome::Unresolved);
                }
            }
        }
        // C++ operators are matched only on a known receiver type; an unresolved receiver must
        // not fall through to a unique same-named operator elsewhere in the project.
        if self.file_type(file) == Some(FileType::Cpp) && name.starts_with("operator") {
            return Outcome::Unresolved;
        }
        // `Type.f()` on a type outside the root (`Character.isUpperCase`) is a static call, not
        // an extension call.
        let static_call = chain.len() == 1
            && !self.is_page_value(file, head)
            && is_identifier(head)
            && head.starts_with(|ch: char| ch.is_uppercase())
            && self
                .binding(file, reference.scope, head, reference.line, reference.byte)
                .is_none();
        let written_receiver = match self.file_type(file) {
            Some(FileType::Kotlin) => kotlin_receiver_type(qualifier).map(str::to_owned),
            Some(FileType::CSharp) => self.written_receiver(file, reference, &chain),
            _ => None,
        };
        if !static_call
            && let Some(extension) = self.extension(
                file,
                imports,
                reference.scope,
                name,
                written_receiver.as_deref(),
            )
        {
            return extension;
        }
        // `Object.create()`, `JSON.stringify()`: the standard library has them, and a module does
        // not see the names of another one.
        if static_call
            && self.is_ecmascript(file)
            && !imports.names.contains_key(head)
            && self.by_name.get(head).is_none_or(|named| {
                self.is_js_module(file)
                    && named
                        .iter()
                        .all(|&symbol| self.symbols[symbol as usize].file != file)
            })
        {
            return Outcome::External;
        }
        #[cfg(feature = "lang-typescript")]
        if let Some(found) = self.contained_member(file, imports, reference, qualifier) {
            return found;
        }
        // 7. Unique method name among the modules the file can see, inferred, unless the name is
        // common on builtin types. One rule for every language; receiver evidence above wins.
        if is_common_member(name)
            || self.is_laravel_member(file, name)
            || ruby::is_sign(name) && self.file_type(file) == Some(FileType::Ruby)
        {
            return Outcome::Unresolved;
        }
        // Go method sets come from the types of imported packages; languages with module rules
        // search the visible modules and languages without them may reach the root.
        // A template imports nothing: its variables can be of any class, `Str::limit()` is none.
        let variable = self.is_blade(file) && !head.starts_with(|ch: char| ch.is_uppercase());
        let reach = if has_module_rules(self.file_type(file)) && !variable {
            Reach::Imported(self.module_of(file))
        } else {
            Reach::Root
        };
        let ruby = self.file_type(file) == Some(FileType::Ruby);
        if ruby
            && self
                .by_name
                .get(name)
                .is_some_and(|named| named.len() > ruby::MOST_NAMED)
        {
            return Outcome::Unresolved;
        }
        let found = self.unique_fallback(imports, name, reach, file, reference.scope, |s| {
            let symbol = &self.symbols[s as usize];
            symbol.kind == SymKind::Method
                && !(cfamily::is_cfamily(self.file_type(file))
                    && self.is_local_class(symbol.parent))
                && (!ruby
                    || (symbol.file == file
                        || symbol.parent != NONE && self.ruby_loads(file, symbol.file))
                        && self.ruby_takes(s, reference.arity))
        });
        #[cfg(feature = "lang-rust")]
        GUESSED.set(true);
        // A parameter of a script has no type: `res.download()` is the one method of that name
        // which the imports of the file lead to, over as many modules as it takes.
        if matches!(found, Outcome::Unresolved)
            && self.file_type(file) == Some(FileType::JavaScript)
            && is_identifier(head)
            && head.starts_with(|ch: char| ch.is_lowercase())
            && let Some(method) = self.js_reached_method(file, name)
        {
            return Outcome::Targets(
                smallvec::smallvec![(method, Confidence::Inferred)],
                Confidence::Inferred,
            );
        }
        found
    }

    /// The only method of a name outside of tests, if the imports of a file lead to its module.
    fn js_reached_method(&self, file: u32, name: &str) -> Option<u32> {
        let mut methods = self.by_name.get(name)?.iter().copied().filter(|&symbol| {
            let own = &self.symbols[symbol as usize];
            own.kind == SymKind::Method
                && !self.is_test(symbol)
                && matches!(
                    self.file_type(own.file),
                    Some(FileType::JavaScript | FileType::TypeScript)
                )
        });
        let method = methods.next()?;
        if methods.next().is_some() {
            return None;
        }
        let wanted = self.module_of(self.symbols[method as usize].file);
        let reached = self.js_reached[file as usize].get_or_init(|| {
            let mut seen: HashSet<u32> = HashSet::default();
            let mut open = vec![self.module_of(file)];
            while let Some(module) = open.pop() {
                if seen.len() < MOST_MODULES && seen.insert(module) {
                    for &file in self.modules.files_of(module) {
                        open.extend(self.file_imports[file as usize].modules.iter().copied());
                    }
                }
            }
            seen
        });
        reached.contains(&wanted).then_some(method)
    }

    /// The type of a field with its arguments.
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-dart",
        feature = "lang-kotlin",
        feature = "lang-swift",
        feature = "lang-rust"
    ))]
    fn written_field(&self, class: u32, name: &str) -> Option<&str> {
        let fields = self.written_fields.get_or_init(|| {
            let mut fields = HashMap::default();
            for (file, surface) in self.input.surfaces.iter().enumerate() {
                let lines = surface.as_ref().and_then(|surface| {
                    surface.source_identity(facts::SourceIdentityKind::WrittenFields, 0)
                });
                for line in lines.unwrap_or_default().lines() {
                    let mut parts = line.split('\t');
                    if let (Some(class), Some(name), Some(written)) =
                        (parts.next(), parts.next(), parts.next())
                        && let Ok(class) = class.parse::<u32>()
                    {
                        fields.insert((self.base[file] + class, name), written);
                    }
                }
            }
            fields
        });
        fields.get(&(class, name)).copied()
    }

    /// The signature of a symbol with its whole parameter list, also where it had to be shortened.
    fn header(&self, symbol: u32) -> &str {
        let declared = &self.symbols[symbol as usize];
        let index = symbol - self.base[declared.file as usize];
        let header = self
            .surface(declared.file)
            .and_then(|surface| surface.source_identity(SourceIdentityKind::Parameters, index))
            .unwrap_or(&declared.signature);
        #[cfg(feature = "lang-csharp")]
        if self.file_type(declared.file) == Some(FileType::CSharp) {
            return crate::extract::call_arguments::behind_attributes(header);
        }
        header
    }

    /// [`parameter_count`] of a method.
    fn parameters_of(&self, method: u32) -> ParameterCount {
        known::declared(&PARAMETER_COUNTS, self.generation, method, || {
            parameter_count(self.header(method), &self.symbols[method as usize].name)
        })
    }

    /// Whether the parameters of a method take this many arguments, as far as it shows them.
    fn takes_count(&self, method: u32, arity: u8) -> bool {
        let count = usize::from(arity);
        arity == facts::NO_ARITY
            || self
                .parameters_of(method)
                .is_none_or(|(required, total, variadic)| {
                    (required..=total).contains(&count) || variadic && count + 1 >= required
                })
    }

    /// Overload selection by argument count: the single candidate accepting `arity` is exact;
    /// otherwise the accepting candidates (all when none accepts) are inferred, since argument
    /// types decide, which names alone cannot.
    fn overloads(&self, candidates: &[u32], arity: u8) -> (Ids, Confidence) {
        if candidates
            .first()
            .is_some_and(|&first| self.is_beam(self.symbols[first as usize].file))
        {
            return self.beam_overloads(candidates, arity);
        }
        let language = candidates
            .first()
            .and_then(|&first| self.file_type(self.symbols[first as usize].file));
        if language == Some(FileType::R)
            && candidates.len() > 1
            && let Some(generic) = self.r_generic(candidates)
        {
            return (smallvec::smallvec![generic], Confidence::Exact);
        }
        let ruby = language == Some(FileType::Ruby);
        let taking = ruby.then(|| self.ruby_taking(candidates, arity));
        let (candidates, arity) = match &taking {
            Some(taking) => (taking.as_slice(), facts::NO_ARITY),
            None => (candidates, arity),
        };
        // C-family declarations and verified TypeScript declaration pairs defer to definitions;
        // unpaired TypeScript declaration files stay distinct.
        let preferred = prefer_definitions(self, candidates);
        let candidates = preferred.as_deref().unwrap_or(candidates);
        if candidates.len() <= 1 {
            return (Ids::from_slice(candidates), Confidence::Exact);
        }
        let accepting: Ids = candidates
            .iter()
            .copied()
            .filter(|&candidate| {
                arity != facts::NO_ARITY
                    && match language {
                        Some(FileType::Rust) => self.rust_takes(candidate, arity),
                        _ => self.takes_count(candidate, arity),
                    }
            })
            .collect();
        // `with()` means the method without parameters, whatever `with(Row...)` would take.
        if arity == 0 && accepting.len() > 1 && jvm::is_class_based(language) {
            let bare = |&&candidate: &&u32| {
                let symbol = &self.symbols[candidate as usize];
                parameter_count(&symbol.signature, &symbol.name) == Some((0, 0, false))
            };
            let mut bare = accepting.iter().filter(bare);
            if let (Some(&only), None) = (bare.next(), bare.next()) {
                return (smallvec::smallvec![only], Confidence::Exact);
            }
        }
        match accepting.as_slice() {
            [only] => (smallvec::smallvec![*only], Confidence::Exact),
            [] => (Ids::from_slice(candidates), Confidence::Inferred),
            _ => (accepting, Confidence::Inferred),
        }
    }

    /// Whether `callee(...)` returns an external value: the callee itself is external, or it
    /// resolves to a function whose declared result type is not in the root.
    fn call_result_is_external(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        line: u32,
        byte: u32,
        callee: &str,
    ) -> bool {
        let callee_ref = receiver_call(callee, scope, line, byte);
        if self.file_type(file) == Some(FileType::Rust)
            && callee_ref
                .qualifier
                .as_deref()
                .is_some_and(|path| self.rust_external_path(file, imports, path))
        {
            return true;
        }
        if self.file_type(file) == Some(FileType::Ruby)
            && callee
                .strip_suffix(".new")
                .is_some_and(|class| self.ruby_constant(file, scope, class).is_some())
        {
            return false;
        }
        let Some(_guard) = DepthGuard::enter() else {
            return false;
        };
        match self.resolve_ref(file, imports, &callee_ref) {
            Outcome::External => true,
            Outcome::Targets(callees, _) => callees.iter().all(|&(callee, _)| {
                if self.symbols[callee as usize].kind.is_type() {
                    return false;
                }
                let Some(&result) = self.returns.get(&callee) else {
                    return false;
                };
                if result.starts_with(facts::VALUE_PREFIX) {
                    return false;
                }
                let callee_file = self.symbols[callee as usize].file;
                let callee_scope = Some(callee - self.base[callee_file as usize]);
                if self.file_type(callee_file) == Some(FileType::Python)
                    && matches!(
                        self.symbols[callee as usize].name.as_str(),
                        "__enter__" | "__aenter__"
                    )
                    && (!result.split('.').all(is_identifier)
                        || self.facts(callee_file).is_some_and(|facts| {
                            facts.bindings.iter().any(|binding| {
                                !binding.name.is_empty()
                                    && binding.scope == callee_scope
                                    && binding.declared
                                    && *binding.type_name == *result
                            })
                        }))
                {
                    // Unsupported protocol annotations do not prove an external value.
                    return false;
                }
                !self.returns_receiver(callee_file, result)
                    && self
                        .resolve_result_type(callee_file, callee_scope, result)
                        .is_none()
            }),
            _ => false,
        }
    }

    /// Type of the receiver chain `x`, `self`, `x.field`, `self.field.other`. A receiver whose
    /// binding or field exists but whose type is not in the root is external: no fallback.
    fn receiver_type(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        chain: &[&str],
    ) -> Receiver {
        if self.file_type(file) == Some(FileType::Go) {
            return self.go_receiver(file, imports, reference, &chain.join("."));
        }
        // Ruby `app.call` where `app` is a method and no local.
        if self.file_type(file) == Some(FileType::Ruby)
            && chain[0].starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
            && !matches!(chain[0], "self" | "super")
            && self
                .binding(
                    file,
                    reference.scope,
                    chain[0],
                    reference.line,
                    reference.byte,
                )
                .is_none()
            && self
                .handed_name(file, reference.scope, chain[0], None)
                .is_none()
        {
            // `setting.open` in `class State < Data.define(:setting)`
            if let Some(owner) = self.owner_type(file, reference.scope)
                && owner
                    .iter()
                    .flat_map(|&class| self.declaring_types(class))
                    .any(|class| self.field_types.contains_key(&(class, chain[0])))
                && let Ok(types) = chain.iter().try_fold(owner, |types, name| {
                    let step = chains::Step {
                        name,
                        call: false,
                        tries: 0,
                        callback: "",
                        arguments: "",
                        made: false,
                    };
                    self.advance_chain(&types, step)
                })
            {
                return Receiver::Known(types, Confidence::Inferred);
            }
            let steps: smallvec::SmallVec<[chains::Step<'_>; 4]> = chain
                .iter()
                .enumerate()
                .map(|(at, name)| chains::Step {
                    name,
                    call: at == 0,
                    tries: 0,
                    callback: "",
                    arguments: "",
                    made: false,
                })
                .collect();
            return match self.chain_type(file, imports, reference, &steps) {
                Ok(types) => Receiver::Known(types, Confidence::Inferred),
                Err(_) => Receiver::Unknown,
            };
        }
        let scope = reference.scope;
        let head = chain[0];
        let objc = self.file_type(file) == Some(FileType::ObjC);
        if head == "self"
            && chain.len() == 2
            && self.file_type(file) == Some(FileType::Python)
            && reference.kind == RefKind::Call
            && reference.byte != facts::NO_BYTE
            && let Some(qualifier) = reference.qualifier.as_deref()
            && let Some(guard) =
                self.binding(file, scope, qualifier, reference.line, reference.byte)
            && guard.scope == scope
            && guard.visibility.is_some()
            && let Some((types, _)) =
                self.resolve_type(file, Some(imports), scope, &guard.type_name)
        {
            return Receiver::Known(types, Confidence::Inferred);
        }
        // `if (this.disk instanceof Remote) this.disk.fetch()`: the longest tested part of the
        // chain has the type of the test.
        let mut fields = &chain[1..];
        let tests_fields = self.is_ecmascript(file) || self.file_type(file) == Some(FileType::Php);
        let tested = (tests_fields && chain.len() > 1)
            .then(|| {
                (2..=chain.len()).rev().find_map(|length| {
                    self.binding(
                        file,
                        scope,
                        &chain[..length].join("."),
                        reference.line,
                        reference.byte,
                    )
                    .map(|guard| (guard, length))
                })
            })
            .flatten();
        let start = if let Some((guard, length)) = tested {
            fields = &chain[length..];
            match self.bound_type(file, imports, scope, guard) {
                Some(Some(found)) => Some(found),
                _ => return Receiver::External,
            }
        } else if head == "this"
            && let Some(binding) =
                self.kotlin_receiver_binding(file, scope, reference.line, reference.byte)
        {
            match self.kotlin_receiver_type(file, imports, reference, binding) {
                Receiver::Known(types, confidence) => Some((types, confidence)),
                Receiver::External => return Receiver::External,
                _ => return Receiver::Unknown,
            }
        } else if head == "static" && self.file_type(file) == Some(FileType::Php) {
            // The class of the call at run time, so a subclass may answer instead.
            match self.owner_type(file, scope) {
                Some(types) => Some((types, Confidence::Inferred)),
                None => return Receiver::Unknown,
            }
        } else if head == "this"
            && let Some(types) = self.extended_type(file, scope)
        {
            Some((types, Confidence::Exact))
        } else if matches!(head, "self" | "Self" | "$this")
            || head == "this" && self.file_type(file) != Some(FileType::Rust)
        {
            match self.owner_type(file, scope) {
                Some(types) if objc => Some((self.objc_class_parts(&types), Confidence::Exact)),
                Some(types) if self.file_type(file) == Some(FileType::TypeScript) => Some((
                    self.merged_class(&types, chain.get(1).copied()),
                    Confidence::Exact,
                )),
                Some(types) => Some((types, Confidence::Exact)),
                // `function (this: Row) { this.open() }`
                None => match self
                    .is_ecmascript(file)
                    .then(|| self.binding(file, scope, "this", reference.line, reference.byte))
                    .flatten()
                    .and_then(|binding| self.bound_type(file, imports, scope, binding).flatten())
                {
                    Some(found) => Some(found),
                    None => return Receiver::Unknown,
                },
            }
        } else if (objc || self.file_type(file) == Some(FileType::R)) && head == "super" {
            // `[super m]`: the superclass named by any part of the enclosing class.
            let Some(types) = self.owner_type(file, scope) else {
                return Receiver::Unknown;
            };
            let mut supers: Ids = self
                .objc_class_parts(&types)
                .iter()
                .flat_map(|part| self.supertypes.get(part).into_iter().flatten().copied())
                .collect();
            supers.sort_unstable();
            supers.dedup();
            if supers.is_empty() {
                return Receiver::External;
            }
            Some((self.objc_class_parts(&supers), Confidence::Exact))
        } else if self
            .file_type(file)
            .is_some_and(|language| names_superclass(language, head))
        {
            let Some(types) = self.owner_type(file, scope) else {
                return Receiver::Unknown;
            };
            // Where a class names its interfaces apart, `super` never means one of them.
            let class_only = matches!(
                self.file_type(file),
                Some(
                    FileType::JavaScript
                        | FileType::TypeScript
                        | FileType::Java
                        | FileType::CSharp
                        | FileType::Php
                )
            );
            let supers: Ids = types
                .iter()
                .flat_map(|owner| self.supertypes.get(owner).into_iter().flatten().copied())
                .filter(|&parent| {
                    !class_only || self.symbols[parent as usize].kind != SymKind::Iface
                })
                .collect();
            if supers.is_empty() {
                return Receiver::External;
            }
            Some((supers, Confidence::Exact))
        } else if self.handed_heads.contains(head)
            && chain.len() > 1
            && self.is_ecmascript(file)
            && let bound = self.binding(file, scope, head, reference.line, reference.byte)
            && let member = format!("{head}.{}", chain[1])
            && let Some(types) = self.handed_name(file, scope, &member, bound)
        {
            fields = &chain[2..];
            Some((types, Confidence::Inferred))
        } else if self.handed_heads.contains(head)
            && let bound = self.binding(file, scope, head, reference.line, reference.byte)
            && let Some(types) = self.handed_name(file, scope, head, bound)
        {
            Some((types, Confidence::Inferred))
        } else if let Some(binding) = self
            .binding(file, scope, head, reference.line, reference.byte)
            .or_else(|| self.member_binding(file, scope, head))
        {
            #[cfg(feature = "lang-typescript")]
            if binding
                .type_name
                .starts_with(facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX)
                || binding
                    .type_name
                    .starts_with(facts::TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX)
            {
                return (chain.len() == 1)
                    .then(|| {
                        self.typescript_composite_field_type(
                            file,
                            Some(imports),
                            scope,
                            &binding.type_name,
                        )
                    })
                    .flatten()
                    .map_or(Receiver::Unknown, |(branches, confidence)| {
                        Receiver::Composite(branches, confidence)
                    });
            }
            let Some(bound) = self.bound_type(file, imports, scope, binding) else {
                return Receiver::External;
            };
            match bound {
                Some(found) => Some(found),
                None if chain.len() > 1
                    && self.file_type(file) == Some(FileType::Rust)
                    && let Some(types) = self.rust_projected_fields(file, binding) =>
                {
                    Some((types, Confidence::Inferred))
                }
                None if self.file_type(file) == Some(FileType::Php)
                    && php::is_followed_item(&binding.type_name) =>
                {
                    None
                }
                None if binding.type_name == facts::HIDING_BINDING
                    || binding.name == facts::HIDING_BINDING =>
                {
                    None
                }
                // No call tells what the parameter is.
                None if binding.type_name.starts_with(facts::HANDED_PREFIX) => {
                    // `@param [String] text` states a class of another library.
                    return if binding.type_name.contains(facts::HANDED_MARK) {
                        Receiver::External
                    } else {
                        Receiver::Unknown
                    };
                }
                None if chain.len() > 1
                    && let Some((callee, _)) = chains::call_binding(&binding.type_name)
                    && let Some(Ok(types)) =
                        self.called_member(file, imports, scope, binding, callee, &chain[1..]) =>
                {
                    return Receiver::Known(types, Confidence::Inferred);
                }
                None if chains::call_binding(&binding.type_name).is_some()
                    || binding.type_name.starts_with(facts::PATTERN_BINDING)
                    || !objc && binding.type_name.starts_with(facts::TYPEOF_PREFIX) =>
                {
                    return Receiver::Unknown;
                }
                None if let Some(owner) = chain.get(1).and_then(|field| {
                    self.callback_owner(file, imports, scope, binding, field)
                }) =>
                {
                    Some((smallvec::smallvec![owner], Confidence::Inferred))
                }
                None if binding.type_name.starts_with(facts::CHAIN_QUALIFIER_PREFIX) => {
                    // Only a chain whose resolution fails inside the project keeps the
                    // unique-name fallback: `ChainFailure::Unknown` means a step the index
                    // cannot see (closure parameter, pattern binding) blocked resolution.
                    // A chain walking into an external type fails `External` and stays
                    // external: its receiver is not a project type, whatever the names say.
                    return if self.file_type(file) == Some(FileType::Rust) {
                        match self.rust_binding(file, imports, scope, binding) {
                            Err(chains::ChainFailure::Unknown) => Receiver::Unknown,
                            _ => Receiver::External,
                        }
                    } else if binding.type_name.contains(",#arg") {
                        // An untyped callback parameter whose callee or signature does not
                        // resolve: its type is honestly unknown, never external (TASK 263).
                        Receiver::Unknown
                    } else {
                        Receiver::External
                    };
                }
                None => return Receiver::External,
            }
        } else if self.is_blade_given(file, head) {
            return Receiver::External;
        } else if let Some(types) = self
            .is_blade(file)
            .then(|| self.blade_variable(file, head))
            .flatten()
        {
            Some((types, Confidence::Inferred))
        } else if let Some(field) = (objc || jvm::has_implicit_this(self.file_type(file)))
            .then(|| self.enclosing_field_type(file, scope, head))
            .flatten()
        {
            match field {
                Some(found) => Some(found),
                None => return Receiver::External,
            }
        } else {
            let named = self.resolve_type(file, Some(imports), scope, head);
            if named.is_none()
                && self.is_ecmascript(file)
                && let Some((types, confidence)) =
                    self.constant_types(file, imports, head, &chain[1..])
                // Code may add a member at run time: without one the value proves nothing.
                && (reference.kind != RefKind::Call
                    || reference
                        .qualifier
                        .as_deref()
                        .is_some_and(|whole| !whole.split('.').eq(chain.iter().copied()))
                    || types.iter().any(|&owner| {
                        !self.members(owner, &reference.name).is_empty()
                            || self.typeof_field(owner, &reference.name).is_some()
                    }))
            {
                return Receiver::Known(types, confidence);
            }
            named
        };
        let start = start.or_else(|| {
            if is_common_member(&reference.name) {
                return None;
            }
            let owner = self.field_owner(file, imports, scope, chain.get(1)?)?;
            Some((smallvec::smallvec![owner], Confidence::Inferred))
        });
        let Some((mut types, mut confidence)) = start else {
            // `static LIMITS: LazyLock<Limits>` has the members of its declared type.
            let constant = self.file_type(file) == Some(FileType::Rust)
                && self.rust_constant(file, imports, head).is_some();
            return if constant {
                self.rust_plain_receiver(file, imports, reference, chain)
            } else {
                Receiver::Unknown
            };
        };
        for (field_index, field) in fields.iter().enumerate() {
            #[cfg(not(feature = "lang-typescript"))]
            let _ = field_index;
            if types.is_empty() {
                return Receiver::Unknown;
            }
            // Objective-C declares properties in the interface or a class extension, not in
            // the implementation the method belongs to: any part of the class carries them.
            let parts = if objc {
                self.objc_class_parts(&types)
            } else if types.len() == 1 && self.interface_canonical.contains_key(&types[0]) {
                self.interface_ancestors(types[0])
            } else if self.field_types.contains_key(&(types[0], *field)) {
                Ids::from_slice(&types[..1])
            } else if self.file_type(file) == Some(FileType::Ruby) {
                // `Class.new do include Dsl; include Rows end` has both.
                types
                    .iter()
                    .flat_map(|&each| self.declaring_types(each))
                    .collect()
            } else {
                self.declaring_types(types[0])
            };
            let Some((type_symbol, field_type)) = parts.iter().find_map(|&part| {
                self.field_types
                    .get(&(part, *field))
                    .map(|&field_type| (part, field_type))
            }) else {
                // A getter or property reads like a field.
                let Some(result) = self.member_result(&parts, field) else {
                    return Receiver::Unknown;
                };
                types = result;
                confidence = Confidence::Inferred;
                continue;
            };
            let mut owner_file = self.symbols[type_symbol as usize].file;
            let concrete = if types.len() == 1 {
                let group = types[0];
                let group_file = self.symbols[group as usize].file;
                let local = group.checked_sub(self.base[group_file as usize]);
                local
                    .and_then(|local| {
                        self.facts(group_file)?
                            .source_identity(SourceIdentityKind::InterfaceGenericFields, local)
                    })
                    .and_then(facts::interface_generic_fields)
                    .and_then(|fields| {
                        fields.into_iter().find(|(base, name, _)| {
                            self.base[group_file as usize].checked_add(*base) == Some(type_symbol)
                                && name == field
                        })
                    })
                    .map(|(_, _, concrete)| concrete)
            } else {
                None
            };
            if concrete.is_some_and(|name| {
                matches!(
                    name,
                    "string"
                        | "number"
                        | "boolean"
                        | "bigint"
                        | "symbol"
                        | "object"
                        | "void"
                        | "undefined"
                        | "null"
                        | "never"
                        | "unknown"
                        | "any"
                )
            }) {
                return Receiver::External;
            }
            if concrete.is_none()
                && let Some(&augmentation_file) =
                    self.augmentation_field_files.get(&(type_symbol, *field))
            {
                if field_type.contains('.') || field_type.contains("::") {
                    return Receiver::Unknown;
                }
                let module = self.module_of(owner_file);
                let exported = self
                    .module_symbol(module, field_type, Some(SymKind::is_type))
                    .into_iter()
                    .any(|candidate| self.symbols[candidate as usize].exported);
                if !exported {
                    if self
                        .input
                        .surfaces
                        .iter()
                        .enumerate()
                        .any(|(file, surface)| {
                            self.module_of(file as u32) == module
                                && surface.as_ref().is_some_and(|surface| {
                                    surface
                                        .source_identity(
                                            SourceIdentityKind::TypeScriptComplexExports,
                                            0,
                                        )
                                        .is_some()
                                        || surface.imports.iter().any(|import| {
                                            import.reexport
                                                && import.alias.as_deref() != Some("default")
                                        })
                                })
                        })
                    {
                        return Receiver::Unknown;
                    }
                    owner_file = augmentation_file;
                }
            }
            // `host.stores: { open: Store }`: the written type leads on.
            #[cfg(feature = "lang-typescript")]
            if concrete.is_none()
                && field_index + 1 < fields.len()
                && let Some(types) = self.held_fields(type_symbol, &fields[field_index..])
            {
                return Receiver::Known(types, Confidence::Inferred);
            }
            // Types nested in the owner are in sight.
            let nests = jvm::nests_types(self.file_type(owner_file));
            let same_file_nests = nests && self.symbols[type_symbol as usize].file == owner_file;
            let field_scope = ((self.file_type(owner_file) == Some(FileType::TypeScript)
                && concrete.is_none())
                || same_file_nests)
                .then(|| type_symbol - self.base[owner_file as usize]);
            #[cfg(feature = "lang-typescript")]
            if self.file_type(owner_file) == Some(FileType::TypeScript)
                && concrete.is_none()
                && (field_type.starts_with(facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX)
                    || field_type.starts_with(facts::TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX))
            {
                if field_index + 1 != fields.len() {
                    return Receiver::External;
                }
                return self
                    .typescript_composite_field_type(owner_file, None, field_scope, field_type)
                    .map_or(Receiver::External, |(branches, next_confidence)| {
                        Receiver::Composite(branches, confidence.max(next_confidence))
                    });
            }
            match self.resolve_type(
                owner_file,
                None,
                field_scope,
                concrete.unwrap_or(field_type),
            ) {
                Some((next, next_confidence))
                    if concrete.is_some()
                        && (next.len() != 1
                            || next_confidence != Confidence::Exact
                            || self.symbols[next[0] as usize].file != owner_file
                            || self.symbols[next[0] as usize].parent != NONE) =>
                {
                    return Receiver::Unknown;
                }
                Some((next, next_confidence)) => {
                    types = next;
                    confidence = confidence.max(next_confidence);
                }
                None if self.file_type(file) == Some(FileType::Rust) => {
                    return self.rust_plain_receiver(file, imports, reference, chain);
                }
                None => return Receiver::External,
            }
        }
        Receiver::Known(types, confidence)
    }

    /// Receiver `head.field.field` of Rust read through containers and constants.
    fn rust_plain_receiver(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        chain: &[&str],
    ) -> Receiver {
        let steps: Vec<chains::Step> = chain
            .iter()
            .map(|&name| chains::Step {
                name,
                call: false,
                tries: 0,
                callback: "",
                arguments: "",
                made: false,
            })
            .collect();
        let value = self.rust_chain(file, imports, reference, &steps);
        match self.rust_project_types(value) {
            Ok(types) => Receiver::Known(types, Confidence::Inferred),
            Err(_) => Receiver::External,
        }
    }

    /// The written type of the parameter `position` of a function.
    fn typescript_parameter(&self, callee: u32, position: usize) -> Option<String> {
        let callee_file = self.symbols[callee as usize].file;
        let facts = self.facts(callee_file)?;
        let local = callee - self.base[callee_file as usize];
        let mut params: Vec<&Binding> = facts
            .bindings
            .iter()
            .filter(|candidate| {
                candidate.scope == Some(local)
                    && !candidate.name.is_empty()
                    && candidate.value_byte != facts::NO_BYTE
            })
            .collect();
        params.sort_by_key(|candidate| candidate.value_byte);
        // A name inside a function-type annotation starts before the end of that
        // annotation (the owner's visibility start): skip it in the parameter count.
        let mut outer: Vec<&&Binding> = Vec::new();
        let mut covered = 0u32;
        for candidate in &params {
            if candidate.value_byte < covered {
                continue;
            }
            if let Some(visibility) = &candidate.visibility {
                covered = visibility.start;
            }
            outer.push(candidate);
        }
        if let Some(selected) = outer.get(position) {
            return Some(selected.type_name.to_string());
        }
        // A declaration without a body has its parameters in its signature alone.
        let symbol = &self.symbols[callee as usize];
        let (_, list) = self.header(callee).split_once(symbol.name.as_str())?;
        let open = list.find('(')?;
        if list[open..].contains('…') {
            return None;
        }
        typescript_function_parameter(&list[open..], position)
    }

    /// Type of an untyped callback parameter from the callee's declared signature:
    /// extraction links the parameter to the call as `{chain},#arg{N}x{P}` (TASK 263).
    /// The Nth parameter of the callee is selected in byte order, skipping the names
    /// inside function-type annotations, and the Pth inner type resolves in its file.
    fn typescript_callback_parameter(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<(Ids, Confidence)> {
        let payload = binding
            .type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?;
        let (callee, marker) = payload.rsplit_once(',')?;
        let positions = marker.strip_prefix("#arg")?;
        let (arg, param) = positions.split_once('x')?;
        #[cfg(feature = "lang-typescript")]
        let first = param.split_once('=').map(|(_, first)| first);
        let param = param.split('=').next()?;
        let (arg, param) = (arg.parse::<usize>().ok()?, param.parse::<usize>().ok()?);
        if let Some(annotation) = callee.strip_prefix("#typed,") {
            let declared = typescript_function_parameter(annotation, param)?;
            return self
                .resolve_type(file, Some(imports), scope, &declared)
                .map(|(types, _)| (types, Confidence::Inferred));
        }
        let steps: Vec<&str> = callee.split(',').collect();
        if let ["#return", alias] = steps.as_slice() {
            let (types, _) = self.resolve_type(file, Some(imports), scope, alias)?;
            let &[id] = types.as_slice() else { return None };
            // `E = Env>=(c: Context<E>, next: () => void)`: the list starts at the first `=(`.
            let recorded = self
                .source_identity_of_symbol(id)?
                .strip_prefix("ts-params:")?;
            let (generics, params) = recorded.split_at(recorded.find("=(")?);
            let ty = typescript_function_parameter(&params[1..], param)?;
            let nominal = ty
                .split_once('<')
                .map_or(ty.as_str(), |(name, _)| name)
                .trim();
            if !is_identifier(nominal)
                || split_type_parts(generics.trim_end_matches('>'))
                    .iter()
                    .any(|generic| {
                        let name = generic.trim_start_matches("const ");
                        name.split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')))
                            .next()
                            == Some(nominal)
                    })
            {
                return None;
            }
            let owner = self.symbols[id as usize].file;
            return self
                .resolve_type(owner, None, None, nominal)
                .map(|(types, _)| (types, Confidence::Inferred));
        }
        let reference = receiver_call(&steps.join("."), scope, binding.line, binding.value_byte);
        #[cfg(feature = "lang-typescript")]
        if arg == 0
            && let Some(types) = self.contained_parameter(file, imports, &reference, callee, param)
        {
            return Some((types, Confidence::Inferred));
        }
        let callee = if let ["new", class @ ..] = steps.as_slice() {
            // `new Observable((subscriber) => ..)`
            let class = class.join(".");
            let (types, _) = self.resolve_type(file, Some(imports), scope, &class)?;
            *self.members(*types.first()?, "constructor").first()?
        } else {
            let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &reference) else {
                return None;
            };
            callees.first()?.0
        };
        let callee_file = self.symbols[callee as usize].file;
        let local = callee - self.base[callee_file as usize];
        let selected = self.typescript_parameter(callee, arg)?;
        let inner = typescript_function_parameter(&selected, param)?;
        #[cfg(feature = "lang-typescript")]
        if let Some(first) = first
            && let Some(types) =
                self.inferred_argument(file, imports, &reference, callee, &inner, first)
        {
            return Some((types, Confidence::Inferred));
        }
        #[cfg(feature = "lang-typescript")]
        if let Some((chain, _)) = payload.rsplit_once(',')
            && let Some(types) =
                self.given_parameter(file, imports, &reference, chain, callee, &inner)
        {
            return Some((types, Confidence::Inferred));
        }
        let callee_imports = self.imports(callee_file);
        self.resolve_type(callee_file, Some(&callee_imports), Some(local), &inner)
            .map(|(types, _)| (types, Confidence::Inferred))
    }

    /// Type of a variable, or `None` when the call behind it leads out of the root.
    fn bound_type(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> BoundType {
        let follow = || {
            let found = self.binding_type(file, imports, scope, binding);
            #[cfg(feature = "lang-typescript")]
            let found = found.or_else(|| self.contained_binding(file, imports, scope, binding));
            let outside = found.is_none()
                && chains::call_binding(&binding.type_name).is_some_and(|(callee, _)| {
                    let (line, byte) = (binding.line, binding.value_byte);
                    self.call_result_is_external(file, imports, scope, line, byte, callee)
                });
            (!outside).then_some(found)
        };
        let index = self
            .facts(file)
            .and_then(|facts| facts.bindings.element_offset(binding));
        match index {
            Some(index) if RESOLVING.get() => {
                known::remembered(&BOUND_TYPES, (file, index, scope), || Some(None), follow)
            }
            _ => follow(),
        }
    }

    fn binding_type(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<(Ids, Confidence)> {
        // `x = x.next()` and mutually dependent call results recurse through receiver typing;
        // a depth guard ends the chain (the type stays unknown).
        let _guard = DepthGuard::enter()?;
        let confidence = if binding.declared {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        #[cfg(feature = "lang-typescript")]
        if binding.type_name.starts_with(facts::NARROWED_PREFIX) {
            return self.narrowed(file, binding);
        }
        #[cfg(feature = "lang-cpp")]
        if let Some(path) = self.cpp_written(file, binding.line, &binding.type_name)
            && let Some((types, _)) = self.resolve_type(file, Some(imports), scope, path)
        {
            return Some((types, confidence));
        }
        if binding.type_name.starts_with(facts::HANDED_PREFIX) {
            return self
                .handed_value(file, scope, &binding.type_name)
                .map(|types| (types, Confidence::Inferred));
        }
        if self.file_type(file) == Some(FileType::Php) {
            // A new value that nobody states.
            if binding.type_name == facts::HIDING_BINDING || binding.name == facts::HIDING_BINDING {
                return None;
            }
            if php::is_check(binding) {
                return self.php_checked(file, imports, scope, binding);
            }
            // `Row|Page $item`
            if !binding.declared && binding.type_name.contains('|') {
                let mut types = Ids::new();
                for class in binding.type_name.split('|') {
                    let found = self.resolve_type(file, Some(imports), scope, class);
                    types.extend(found.map(|(types, _)| types).unwrap_or_default());
                }
                return (!types.is_empty()).then_some((types, Confidence::Inferred));
            }
            if let Some(path) = binding
                .type_name
                .strip_prefix(facts::TYPEOF_PREFIX)
                .and_then(|path| path.strip_suffix(facts::STEP_ITEM))
            {
                return self.php_item(file, imports, scope, binding, path.trim_end_matches('.'));
            }
        }
        // Without the value flow `await` changes nothing.
        #[cfg(feature = "lang-csharp")]
        if let Some(path) = binding.type_name.strip_prefix(facts::TYPEOF_PREFIX)
            && let Some(path) = path
                .strip_suffix(facts::STEP_AWAIT)
                .and_then(|path| path.strip_suffix('.'))
        {
            let plain = Binding {
                type_name: if path.ends_with("()") {
                    path.into()
                } else {
                    format!("{}{path}", facts::TYPEOF_PREFIX).into()
                },
                ..binding.clone()
            };
            return self.binding_type(file, imports, scope, &plain);
        }
        if let Some(expression) = binding.type_name.strip_prefix(facts::TYPEOF_PREFIX) {
            if let Some(path) = expression
                .strip_suffix(facts::STEP_ITEM)
                .filter(|_| jvm::is_dotnet(self.file_type(file)))
            {
                let path = path.trim_end_matches('.');
                return self.dotnet_element(file, imports, scope, binding, path);
            }
            // `for (final row in rows)` of Dart is followed by `flow.rs`.
            if expression.ends_with(facts::STEP_ITEM)
                && self.file_type(file) == Some(FileType::Dart)
            {
                return None;
            }
            // `const log = options.log || new Log()`: what is known of either side.
            if expression.contains(" || ") && self.file_type(file) == Some(FileType::JavaScript) {
                let mut found = Ids::new();
                for value in expression.split(" || ") {
                    let made = value
                        .strip_prefix("(_ as ")
                        .and_then(|class| class.strip_suffix(')'));
                    let type_name = match made {
                        Some(class) => class.into(),
                        None if value.ends_with("()") => value.into(),
                        None => format!("{}{value}", facts::TYPEOF_PREFIX).into(),
                    };
                    let side = Binding {
                        type_name,
                        ..binding.clone()
                    };
                    let types = self.binding_type(file, imports, scope, &side);
                    found.extend(types.into_iter().flat_map(|(types, _)| types));
                }
                found.sort_unstable();
                found.dedup();
                return (!found.is_empty()).then_some((found, Confidence::Inferred));
            }
            // Objective-C `__typeof__(self) weakSelf`: the binding takes the type of the
            // expression, resolved through the same receiver chain as a member access.
            let chain: smallvec::SmallVec<[&str; 4]> =
                expression.split('.').map(str::trim).collect();
            let reference = Ref {
                kind: RefKind::Value,
                name: Name::new(chain[0]),
                qualifier: None,
                scope,
                line: binding.line,
                byte: binding.value_byte,
                arity: facts::NO_ARITY,
            };
            if chain.iter().any(|step| !is_identifier(step)) {
                // `const { disk } = open()`: a member of a call result.
                let steps = chains::receiver_steps(expression)?;
                return self
                    .chain_type(file, imports, &reference, &steps)
                    .ok()
                    .map(|types| (types, Confidence::Inferred));
            }
            return match self.receiver_type(file, imports, &reference, &chain) {
                Receiver::Known(types, type_confidence) => {
                    Some((types, confidence.max(type_confidence)))
                }
                _ => None,
            };
        }
        if let Some(types) = self.rust_generic_bound_types(file, imports, scope, &binding.type_name)
        {
            return (!types.is_empty()).then_some((types, Confidence::Exact));
        }
        if let Some(collection) = binding.type_name.strip_prefix("range:") {
            // A const or static collection of this module or an import: its declared element type.
            if self.file_type(file) == Some(FileType::Rust)
                && self
                    .binding(file, scope, collection, binding.line, binding.value_byte)
                    .is_none()
            {
                return self.rust_collection_element(file, imports, collection);
            }
            // The element of a ranged collection: the collection binding's (element) type.
            let source = self.binding(file, scope, collection, binding.line, binding.value_byte)?;
            if std::ptr::eq(source, binding) {
                return None;
            }
            // An ECMAScript iterable needs a declared element type (`contained_binding`): a plain
            // value is not its element.
            if self.is_ecmascript(file) {
                return None;
            }
            if let Some(element) = source.type_name.strip_prefix("elements:") {
                return self.resolve_type(file, Some(imports), scope, element);
            }
            if self.file_type(file) == Some(FileType::Rust) {
                return self
                    .rust_project_types(self.rust_binding(file, imports, scope, binding))
                    .ok()
                    .map(|types| (types, Confidence::Inferred));
            }
            let (types, _) = self.binding_type(file, imports, scope, source)?;
            return Some((types, Confidence::Inferred));
        }
        // A declared array is a container, not a value of its element type.
        if binding.type_name.starts_with("elements:") {
            return None;
        }
        if self.file_type(file) == Some(FileType::Python)
            && let Some(types) = self.python_context_manager_result(file, imports, scope, binding)
        {
            return Some((types, Confidence::Inferred));
        }
        if binding.type_name.starts_with(facts::CHAIN_QUALIFIER_PREFIX) {
            if matches!(
                self.file_type(file),
                Some(
                    FileType::JavaScript
                        | FileType::TypeScript
                        | FileType::Vue
                        | FileType::Svelte
                        | FileType::Astro
                )
            ) && let Some(types) =
                self.typescript_callback_parameter(file, imports, scope, binding)
            {
                return Some(types);
            }
            if self.file_type(file) == Some(FileType::Swift) {
                return self.swift_closure_parameter(file, imports, scope, binding);
            }
            if jvm::is_dotnet(self.file_type(file)) {
                return self.csharp_lambda_parameter(file, imports, scope, binding);
            }
            return self
                .rust_project_types(self.rust_binding(file, imports, scope, binding))
                .ok()
                .map(|types| (types, Confidence::Inferred));
        }
        // Ruby `Rack::MockRequest.new()` is one.
        if self.file_type(file) == Some(FileType::Ruby)
            && let Some(class) = binding.type_name.strip_suffix(".new()")
            && let Some(types) = self.ruby_constant(file, scope, class)
        {
            return Some((types, confidence));
        }
        // `Clock.instance` of `include Singleton`.
        if self.file_type(file) == Some(FileType::Ruby)
            && let Some(class) = binding.type_name.strip_suffix(".instance()")
            && let Some(types) = self.ruby_constant(file, scope, class)
            && types
                .iter()
                .all(|&class| self.members(class, "instance").is_empty())
        {
            return Some((types, Confidence::Inferred));
        }
        // `shop_class.new()` is one of the class that `shop_class` holds.
        if self.file_type(file) == Some(FileType::Ruby)
            && binding.type_name.ends_with(".new()")
            && let Some(steps) = chains::receiver_steps(&binding.type_name)
            && steps.len() > 1
        {
            let reference =
                receiver_call(&binding.type_name, scope, binding.line, binding.value_byte);
            if let Ok(types) = self.chain_type(file, imports, &reference, &steps) {
                return Some((types, Confidence::Inferred));
            }
        }
        if let Some(call) = binding.type_name.strip_prefix(facts::YIELD_PREFIX) {
            return self
                .ruby_yielded(file, imports, scope, binding, call.strip_suffix("()")?)
                .map(|types| (types, Confidence::Inferred));
        }
        let awaited = binding.type_name.strip_prefix("await:");
        if let Some((call, _)) = chains::call_binding(awaited.unwrap_or(&binding.type_name)) {
            // Result of a call: resolve the callee, then its declared result type.
            let reference = receiver_call(call, scope, binding.line, binding.value_byte);
            // Rust constructors by convention (`Type::new()`, `Type::default()`, `Type::with_x()`,
            // `Type::from_x()`): derived or external constructors have no source, yet return
            // `Self`.
            let constructor = |name: &str| {
                matches!(name, "new" | "default" | "from")
                    || name.starts_with("new_")
                    || name.starts_with("with_")
                    || name.starts_with("from_")
            };
            let rust_self = || {
                let qualifier = reference.qualifier.as_deref()?;
                (self.file_type(file) == Some(FileType::Rust) && constructor(&reference.name))
                    .then(|| self.resolve_type(file, Some(imports), scope, qualifier))
                    .flatten()
                    .map(|(types, _)| (types, Confidence::Inferred))
            };
            let mut outcome = self.resolve_ref(file, imports, &reference);
            // Ruby `settings.save` in a module: a method of the class that includes it.
            let ruby =
                self.file_type(file) == Some(FileType::Ruby) && reference.qualifier.is_none();
            if ruby && matches!(outcome, Outcome::Ambiguous | Outcome::Unresolved) {
                outcome = self.ruby_mixed(file, &reference).unwrap_or(outcome);
            }
            if ruby
                && let Outcome::Targets(callees, _) = &mut outcome
                && let Some(at) = callees
                    .iter()
                    .position(|(callee, _)| self.returns.contains_key(callee))
            {
                callees.swap(0, at);
            }
            let Outcome::Targets(callees, _) = outcome else {
                if self.is_ecmascript(file)
                    && let Some(steps) = reference
                        .qualifier
                        .as_deref()
                        .and_then(chains::receiver_steps)
                    && let Ok(owner) = self.chain_type(file, imports, &reference, &steps)
                {
                    return self
                        .called_field(&owner, &reference.name)
                        .map(|types| (types, Confidence::Inferred));
                }
                return rust_self();
            };
            let Some(&(callee, _)) = callees.first() else {
                return rust_self();
            };
            if awaited.is_none()
                && self.file_type(self.symbols[callee as usize].file) == Some(FileType::Python)
                && self.symbols[callee as usize]
                    .signature
                    .starts_with("async def ")
            {
                return None;
            }
            if awaited.is_some()
                && (self.file_type(file) != Some(FileType::Python)
                    || callees.len() != 1
                    || self.file_type(self.symbols[callee as usize].file) != Some(FileType::Python)
                    || self.symbols[callee as usize].flags & facts::FLAG_PYTHON_DECORATED != 0
                    || !self.symbols[callee as usize]
                        .signature
                        .starts_with("async def "))
            {
                return None;
            }
            // A call of a type is a constructor: the result is the type itself.
            if self.symbols[callee as usize].kind.is_type() {
                return Some((smallvec::smallvec![callee], Confidence::Inferred));
            }
            let callee_file = self.symbols[callee as usize].file;
            let Some(&result) = self.returns.get(&callee) else {
                // Dart `Row.named(1)` creates a row.
                let made = &self.symbols[callee as usize];
                if self.file_type(callee_file) == Some(FileType::Dart)
                    && made.parent != NONE
                    && made.signature.contains(&format!(
                        "{}.{}(",
                        self.symbols[made.parent as usize].name, made.name
                    ))
                {
                    return Some((smallvec::smallvec![made.parent], Confidence::Inferred));
                }
                // `const App = (() => class {..})() as { new (): AppType }; type App = AppType`:
                // the type that shares the name of a constant is what a call of it gives.
                if self.file_type(callee_file) == Some(FileType::TypeScript)
                    && self.symbols[callee as usize].kind == SymKind::Const
                    && reference.qualifier.is_none()
                {
                    return self
                        .resolve_type(file, Some(imports), scope, &reference.name)
                        .map(|(types, _)| (types, Confidence::Inferred));
                }
                return rust_self();
            };
            if self.file_type(callee_file) == Some(FileType::Python)
                && result == "Self"
                && self.symbols[callee as usize].kind == SymKind::Method
                && matches!(
                    self.symbols[callee as usize].name.as_str(),
                    "__enter__" | "__aenter__"
                )
                && let Some(qualifier) = reference.qualifier.as_deref()
            {
                let types = if chains::call_binding(qualifier).is_some() {
                    // Keep a module-qualified constructor as one call; a module alias is not
                    // itself a receiver type for the step-by-step chain walker.
                    let receiver = Binding {
                        scope,
                        name: String::new().into(),
                        type_name: qualifier.into(),
                        line: binding.line,
                        visibility: None,
                        value_byte: binding.value_byte,
                        declared: false,
                    };
                    self.binding_type(file, imports, scope, &receiver)
                        .map(|(types, _)| types)
                } else {
                    chains::receiver_steps(qualifier)
                        .and_then(|steps| self.chain_type(file, imports, &reference, &steps).ok())
                };
                if let Some(types) = types {
                    return Some((types, Confidence::Inferred));
                }
            }
            // `mount(): this` returns the receiver, whichever type declares it.
            if self.method_returns_receiver(callee, result)
                && let Some(steps) = reference
                    .qualifier
                    .as_deref()
                    .and_then(chains::receiver_steps)
            {
                return self
                    .chain_type(file, imports, &reference, &steps)
                    .ok()
                    .map(|types| (types, Confidence::Inferred));
            }
            let callee_scope = Some(callee - self.base[callee_file as usize]);
            let (types, _) = self.resolve_result_type(callee_file, callee_scope, result)?;
            return Some((types, Confidence::Inferred));
        }
        if self.file_type(file) == Some(FileType::Rust)
            && let Some(coded) = binding.type_name.strip_prefix(facts::PATTERN_BINDING)
            && !coded.is_empty()
            && let Some(found) = self.rust_variant_field_type(file, imports, scope, binding, coded)
        {
            return Some(found);
        }
        let (types, type_confidence) =
            self.resolve_type(file, Some(imports), scope, &binding.type_name)?;
        Some((types, confidence.max(type_confidence)))
    }

    /// Symbols of a file that may be named `name`, in declaration order.
    fn named_symbols<'f>(
        &'f self,
        file: u32,
        facts: &'f Facts,
        name: &'f str,
    ) -> impl Iterator<Item = (usize, &'f facts::Symbol)> {
        named_indices(
            &self.named[file as usize].symbols,
            facts.symbols.len(),
            name,
        )
        .map(|index| (index, &facts.symbols[index]))
    }

    /// Whether anything in the file binds `name`.
    fn binds(&self, file: u32, facts: &Facts, name: &str) -> bool {
        named_indices(
            &self.named[file as usize].bindings,
            facts.bindings.len(),
            name,
        )
        .any(|index| *facts.bindings[index].name == *name)
    }

    /// Closest binding of `name` visible from `scope` at `line`.
    fn binding(
        &self,
        file: u32,
        scope: Option<u32>,
        name: &str,
        line: u32,
        byte: u32,
    ) -> Option<&'a Binding> {
        let facts = self.facts(file)?;
        let ordered_writes = matches!(
            self.file_type(file),
            Some(FileType::JavaScript | FileType::TypeScript | FileType::Python)
        );
        // A Go local is visible behind its declaration: `x := x.Next()` reads the outer `x`.
        let go = self.file_type(file) == Some(FileType::Go);
        // So is one of Swift: `let row = row.next`.
        let swift = self.file_type(file) == Some(FileType::Swift);
        // Ruby `a = Row.new; a.sell; a = Other.new`: on one line the place decides.
        let ruby = self.file_type(file) == Some(FileType::Ruby);
        let active = |binding: &Binding| {
            binding.line <= line
                && *binding.name == *name
                && (!ruby
                    || binding.line < line
                    || binding.visibility.is_some()
                    || byte == facts::NO_BYTE
                    || binding.value_byte == facts::NO_BYTE
                    || binding.value_byte <= byte)
                && (!go || byte == facts::NO_BYTE || binding.value_byte < byte)
                && (!swift
                    || byte == facts::NO_BYTE
                    || binding.value_byte == facts::NO_BYTE
                    || binding.value_byte < byte
                    || binding.value_byte == byte && binding.declared)
                && (!ordered_writes
                    || byte == facts::NO_BYTE
                    || binding.value_byte == facts::NO_BYTE
                    || binding.value_byte <= byte)
                && (byte == facts::NO_BYTE
                    || binding
                        .visibility
                        .as_ref()
                        .is_none_or(|range| range.contains(&byte)))
        };
        // The chain starts at the nearest scope; file bindings follow all lexical bindings.
        // Declaration order decides within the selected scope: the last of equal keys wins.
        let mut best: Option<(&'a Binding, BindingRank)> = None;
        // Tests around the reference, which may prove nothing.
        #[cfg(feature = "lang-typescript")]
        let mut tests: smallvec::SmallVec<[(&'a Binding, BindingRank); 4]> =
            smallvec::SmallVec::new();
        let mut consider = |binding: &'a Binding, rank: usize| {
            let key = (std::cmp::Reverse(rank), binding.line, binding.value_byte);
            #[cfg(feature = "lang-typescript")]
            if binding.type_name.starts_with(facts::NARROWED_PREFIX) {
                tests.push((binding, key));
                return;
            }
            // `const next = rows.map((row) => row.next())` is recorded as the call and with what it
            // gives; the latter says more, whatever the names are.
            let less = |best: &Binding| {
                ordered_writes
                    && best.type_name.starts_with(facts::TYPEOF_PREFIX)
                    && !binding.type_name.starts_with(facts::TYPEOF_PREFIX)
            };
            if best
                .as_ref()
                .is_none_or(|(best, current)| key > *current || key == *current && !less(best))
            {
                best = Some((binding, key));
            }
        };
        let rank_of = |binding: &Binding| match binding.scope {
            None => Some(usize::MAX),
            Some(binding_scope) => {
                scope_chain(facts, scope).position(|local| local == binding_scope)
            }
        };
        let order = &self.named[file as usize].bindings;
        if order.is_empty() {
            // A small file is scanned in position order.
            for binding in &facts.bindings {
                if active(binding)
                    && let Some(rank) = rank_of(binding)
                {
                    consider(binding, rank);
                }
            }
        } else {
            let named = same_key(order, name);
            if named.len() <= SCANNED_RECORDS {
                for &(_, index) in named {
                    let binding = &facts.bindings[index as usize];
                    if active(binding)
                        && let Some(rank) = rank_of(binding)
                    {
                        consider(binding, rank);
                    }
                }
            } else {
                // A name declared in many functions reads only the scopes on the chain.
                let scopes = scope_chain(facts, scope)
                    .enumerate()
                    .map(|(rank, local)| (rank, Some(local)))
                    .chain(std::iter::once((usize::MAX, None)));
                for (rank, wanted) in scopes {
                    let from = named.partition_point(|&(_, index)| {
                        facts.bindings[index as usize].scope < wanted
                    });
                    let to = from
                        + named[from..].partition_point(|&(_, index)| {
                            facts.bindings[index as usize].scope == wanted
                        });
                    for &(_, index) in &named[from..to] {
                        let binding = &facts.bindings[index as usize];
                        if active(binding) {
                            consider(binding, rank);
                        }
                    }
                }
            }
        }
        // The innermost test that proves something counts, any other leaves the name what it was.
        #[cfg(feature = "lang-typescript")]
        if tests.len() <= MAX_NESTED_TESTS {
            tests.retain(|(_, key)| best.as_ref().is_none_or(|(_, plain)| *key > *plain));
            tests.sort_unstable_by_key(|(_, key)| std::cmp::Reverse(*key));
            let proven =
                |(test, _): &&(&'a Binding, BindingRank)| self.narrowed(file, test).is_some();
            if let Some((test, _)) = tests.iter().find(proven) {
                return Some(test);
            }
        }
        let best = best.map(|(binding, _)| binding)?;
        if self.file_type(file) == Some(FileType::Php)
            && byte != facts::NO_BYTE
            && let Some(hiding) = self.php_hiding(file, facts, scope, name, byte)
            && !hiding
                .visibility
                .as_ref()
                .is_some_and(|range| range.contains(&best.value_byte))
        {
            return Some(hiding);
        }
        Some(best)
    }

    /// Type of the constant or variable `name` around `scope`: `val store = Store()` in an object
    /// binds the name inside its own symbol. No local, so it never hides a declaration.
    fn member_binding(&self, file: u32, scope: Option<u32>, name: &str) -> Option<&'a Binding> {
        let facts = self.facts(file)?;
        let (_, own) = self
            .named_symbols(file, facts, name)
            .filter(|(_, symbol)| {
                matches!(symbol.kind(), SymKind::Var | SymKind::Const) && *symbol.name == *name
            })
            .filter_map(|(local, symbol)| {
                let parent = symbol.parent;
                let rank = match parent {
                    None => usize::MAX,
                    Some(parent) => scope_chain(facts, scope).position(|local| local == parent)?,
                };
                Some((rank, local))
            })
            .min()?;
        let symbol = &facts.symbols[own];
        let first = facts
            .bindings
            .partition_point(|binding| binding.line < symbol.line);
        facts.bindings[first..]
            .iter()
            .take_while(|binding| binding.line <= symbol.end_line)
            .find(|binding| binding.scope == Some(own as u32) && *binding.name == *name)
    }

    fn kotlin_receiver_binding(
        &self,
        file: u32,
        scope: Option<u32>,
        line: u32,
        byte: u32,
    ) -> Option<&'a Binding> {
        if self.file_type(file) != Some(FileType::Kotlin) {
            return None;
        }
        self.binding(file, scope, "this", line, byte)
            .filter(|binding| binding.type_name.starts_with(facts::KOTLIN_RECEIVER_PREFIX))
    }

    fn kotlin_receiver_type(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        binding: &Binding,
    ) -> Receiver {
        let Some(expression) = binding
            .type_name
            .strip_prefix(facts::KOTLIN_RECEIVER_PREFIX)
        else {
            return Receiver::Unknown;
        };
        // `buildList { add(1) }`, `buildString { append("a") }`, `sequence { yield(1) }`
        if expression == "?" {
            let own = matches!(
                reference.name.as_str(),
                "add"
                    | "addAll"
                    | "append"
                    | "appendLine"
                    | "put"
                    | "putAll"
                    | "yield"
                    | "yieldAll"
            );
            return if own {
                Receiver::External
            } else {
                Receiver::Unknown
            };
        }
        #[cfg(feature = "lang-kotlin")]
        if let Some(callee) = expression.strip_prefix(facts::KOTLIN_RECEIVER_OF) {
            return self.kotlin_lambda_receiver(file, imports, reference, binding, callee);
        }
        let fallback_byte = binding
            .visibility
            .as_ref()
            .map_or(binding.value_byte, |range| range.start)
            .saturating_sub(1);
        let synthetic = Ref {
            kind: RefKind::Call,
            name: Name::from(""),
            qualifier: None,
            scope: reference.scope,
            line: binding.line,
            byte: fallback_byte,
            arity: facts::NO_ARITY,
        };
        if expression.split('.').all(is_identifier) {
            let chain: smallvec::SmallVec<[&str; 4]> = expression.split('.').collect();
            return self.receiver_type(file, imports, &synthetic, &chain);
        }
        let Some(steps) = chains::receiver_steps(expression) else {
            return Receiver::Unknown;
        };
        match self.chain_type(file, imports, &synthetic, &steps) {
            Ok(types) => Receiver::Known(types, Confidence::Inferred),
            Err(chains::ChainFailure::External) => Receiver::External,
            Err(chains::ChainFailure::Unknown) => Receiver::Unknown,
        }
    }

    /// The type of `c` in `app.get("/", (c) => c.req.json())`: whoever declares `get` hands `c`
    /// over, so its type is visible there, and one type there has the field `req`.
    fn callback_owner(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        field: &str,
    ) -> Option<u32> {
        let (callee, _) = binding
            .type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?
            .rsplit_once(",#arg")?;
        let _guard = DepthGuard::enter()?;
        let (receiver, name) = callee.rsplit_once(',').unwrap_or(("", callee));
        let reference = receiver_call(name, scope, binding.line, binding.value_byte);
        let declaring = if receiver.is_empty() {
            let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &reference) else {
                return None;
            };
            callees.first()?.0
        } else {
            // `app.get(..).post(..)`: a fluent call whose result is unknown stays on its receiver.
            let steps = chains::tagged_steps(receiver)?;
            (1..=steps.len()).rev().find_map(|length| {
                let types = self
                    .chain_type(file, imports, &reference, &steps[..length])
                    .ok()?;
                let &[receiver] = types.as_slice() else {
                    return None;
                };
                self.declaring_types(receiver).into_iter().find(|&part| {
                    self.field_types.contains_key(&(part, name))
                        || !self.members_direct(part, name).is_empty()
                })
            })?
        };
        let home = self.symbols[declaring as usize].file;
        self.field_owner(home, self.file_imports.get(home as usize)?, scope, field)
    }

    /// The one type among the visible modules with a field or getter `name`: `c.req.json()` on an
    /// untyped `c` reads `Context.req`, whatever else is called `json`.
    fn field_owner(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        name: &str,
    ) -> Option<u32> {
        let modules: Ids = imports
            .modules
            .iter()
            .copied()
            .chain([self.module_of(file)])
            .collect();
        let fields = self.field_owners.get(name).map_or(&[][..], |ids| ids);
        let mut owners = self.in_modules(fields, &modules);
        let named = self.by_name.get(name).map_or(&[][..], |ids| ids);
        owners.extend(
            self.in_modules(named, &modules)
                .into_iter()
                .filter(|&member| {
                    let symbol = &self.symbols[member as usize];
                    symbol.kind == SymKind::Method && self.returns.contains_key(&member)
                })
                .map(|member| self.symbols[member as usize].parent)
                .filter(|&parent| parent != NONE && self.symbols[parent as usize].kind.is_type()),
        );
        if !self.caller_is_test(file, scope) {
            owners.retain(|owner| !self.is_test(*owner));
        }
        owners.sort_unstable();
        owners.dedup();
        match owners[..] {
            [owner]
                if self
                    .file_type(self.symbols[owner as usize].file)
                    .map(FileType::family)
                    == self.file_type(file).map(FileType::family) =>
            {
                Some(owner)
            }
            _ => None,
        }
    }

    fn unique_fallback(
        &self,
        imports: &Imports,
        name: &str,
        reach: Reach,
        file: u32,
        scope: Option<u32>,
        accept: impl Fn(u32) -> bool,
    ) -> Outcome {
        let caller_is_test = self.caller_is_test(file, scope);
        // A name alone never crosses into another language; markup calls its code-behind and
        // a page's inline scripts are JavaScript.
        let family = self.file_type(file).map(FileType::family);
        let speaks = |symbol: u32| {
            let target = self
                .file_type(self.symbols[symbol as usize].file)
                .map(FileType::family);
            family.is_none()
                || family == target
                || matches!(
                    (family, target),
                    (Some(FileType::Swift), Some(FileType::C))
                        | (Some(FileType::C), Some(FileType::Swift))
                        | (Some(FileType::Html), Some(FileType::TypeScript))
                )
        };
        // Test symbols are targets only for test code; definitions nested in a function are
        // invisible outside it.
        let eligible = |&symbol: &u32| {
            accept(symbol) && speaks(symbol) && (caller_is_test || !self.is_test(symbol)) && {
                let parent = self.symbols[symbol as usize].parent;
                parent == NONE || self.symbols[parent as usize].kind.is_type()
            }
        };
        let named = self.by_name.get(name).map_or(&[][..], |ids| ids.as_slice());
        let own = match reach {
            Reach::Imported(module) => Some(module),
            Reach::Root => None,
        };
        let mut visible: Ids = imports.modules.iter().copied().chain(own).collect();
        // A runtime module's declarations constrain uncertain API lookup; they are context, not
        // another structural import in the module graph.
        let context: Ids = visible
            .iter()
            .filter_map(|&module| self.js_declaration_module(module))
            .filter(|module| !visible.contains(module))
            .collect();
        visible.extend(context.iter().copied());
        let imported: Ids = self
            .in_modules(named, &visible)
            .into_iter()
            .filter(eligible)
            .filter(|&symbol| {
                let file = self.symbols[symbol as usize].file;
                self.file_type(file) == Some(FileType::TypeScript)
                    || !context.contains(&self.module_of(file))
            })
            .collect();
        let found = |symbol: u32| {
            Outcome::Targets(
                smallvec::smallvec![(symbol, Confidence::Inferred)],
                Confidence::Inferred,
            )
        };
        // Ruby reopens classes and modules in several files: the parts are one constant.
        if matches!(family, None | Some(FileType::Ruby)) {
            // The first that is no part ends the search.
            let mut parts = named.iter().copied().filter(eligible);
            if let (Some(first), Some(second)) = (parts.next(), parts.next())
                && self.file_type(self.symbols[first as usize].file) == Some(FileType::Ruby)
                && [first, second].into_iter().chain(parts).all(|symbol| {
                    let symbol = &self.symbols[symbol as usize];
                    symbol.kind.is_type()
                        && symbol.qualified == self.symbols[first as usize].qualified
                })
            {
                return if own.is_none() || imported.contains(&first) {
                    found(first)
                } else {
                    Outcome::Unresolved
                };
            }
        }
        if let Some(symbol) = unique(&imported, |symbol| self.is_test(symbol)) {
            return found(symbol);
        }
        if own.is_some() {
            return if imported.is_empty() {
                Outcome::Unresolved
            } else {
                Outcome::Ambiguous
            };
        }
        let mut candidates = Ids::new();
        let mut proven = 0;
        for symbol in named.iter().copied().filter(eligible) {
            candidates.push(symbol);
            proven += usize::from(!self.is_test(symbol));
            if proven > 1 {
                return Outcome::Ambiguous;
            }
        }
        match unique(&candidates, |symbol| self.is_test(symbol)) {
            Some(symbol) => found(symbol),
            None if candidates.is_empty() => Outcome::Unresolved,
            None => Outcome::Ambiguous,
        }
    }

    /// The symbols among `named`, one name's symbols in ascending order, that belong to
    /// `modules`. A common name has thousands of declarations and a file few modules.
    fn in_modules(&self, named: &[u32], modules: &[u32]) -> Ids {
        let files: usize = modules
            .iter()
            .map(|&module| self.modules.files_of(module).len())
            .sum();
        if named.len() <= SCANNED_RECORDS || files * SCANNED_RECORDS / 4 > named.len() {
            return named
                .iter()
                .copied()
                .filter(|&symbol| {
                    modules.contains(&self.module_of(self.symbols[symbol as usize].file))
                })
                .collect();
        }
        let mut found = Ids::new();
        for &module in modules {
            for &file in self.modules.files_of(module) {
                let start = self.base[file as usize];
                let first = named.partition_point(|&symbol| symbol < start);
                found.extend(
                    named[first..]
                        .iter()
                        .copied()
                        .take_while(|&symbol| self.symbols[symbol as usize].file == file),
                );
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    // ---------------------------------------------------------------- implementations

    /// Explicit `implements` (Rust `impl Trait for Type`), declared supertypes, and Go method
    /// sets satisfying interfaces (inferred).
    fn link_implementations(&mut self) {
        rust::start_file();
        let (pairs, inherited, extending) = self.implementation_candidates();
        self.rust_extension_traits = extending;
        self.store_implementations(pairs, inherited);
        // Structural pairs run after the declared supertypes are stored: Go interface
        // satisfaction follows promoted members through the embedding (`go.rs`).
        let mut structural = self.go_structural_implementations();
        structural.extend(self.python_structural_implementations());
        for &(type_symbol, trait_symbol, _, _) in &structural {
            self.implementations
                .entry(trait_symbol)
                .or_default()
                .push(type_symbol);
        }
        self.implementation_pairs.extend(structural);
        let (literal_pairs, literal_index) = self.literal_implementation_pairs();
        self.literal_pairs = literal_pairs;
        self.literal_implementations = literal_index;
    }

    /// Implementation pairs (emitted as `implements` edges) and declared supertypes (`inherits`
    /// edges come from the references themselves); both feed member lookup and dispatch.
    fn implementation_candidates(&self) -> (Vec<Pair>, Vec<Pair>, HashSet<u32>) {
        let imports = &self.file_imports;
        let mut inherited: Vec<(u32, u32, Confidence, u32)> = Vec::new();
        let mut pairs: Vec<(u32, u32, Confidence, u32)> = Vec::new();
        let mut extending = HashSet::default();
        for (file, surface) in self.input.surfaces.iter().enumerate() {
            if surface.is_none() {
                continue;
            }
            let file = file as u32;
            for reference in lock(&self.input.refs[file as usize]).iter() {
                if reference.kind != RefKind::Implement {
                    continue;
                }
                // Scoped Rust implementation refs encode generic parameter bounds, not a
                // concrete `impl Trait for Type` declaration.
                if self.file_type(file) == Some(FileType::Rust) && reference.scope.is_some() {
                    continue;
                }
                // `extend Shop::Dsl` in a Ruby block has the module as qualifier, no type.
                if self.file_type(file) == Some(FileType::Ruby) && reference.scope.is_none() {
                    // `Shop::Row.include(Rows)`
                    let owner = reference
                        .qualifier
                        .as_deref()
                        .and_then(|owner| owner.strip_prefix(facts::RUBY_MIXED_INTO))
                        .and_then(|owner| self.ruby_constant(file, None, owner));
                    let module = self.ruby_constant(file, None, &reference.name);
                    if let (Some(owner), Some(module)) = (owner, module) {
                        pairs.push((owner[0], module[0], Confidence::Exact, reference.line));
                    }
                    continue;
                }
                // `class C implements Outer.I` names the implementing type by scope; Rust
                // `impl I for T` has no scope and names it by qualifier.
                let target = reference.qualifier.as_ref();
                let Some(qualifier) = target.filter(|_| reference.scope.is_none()) else {
                    if let Some(scope) = reference.scope
                        && let Outcome::Targets(targets, confidence) =
                            self.resolve_supertype(file, &imports[file as usize], reference)
                    {
                        for (target, _) in targets {
                            pairs.push((
                                self.base[file as usize] + scope,
                                target,
                                confidence,
                                reference.line,
                            ));
                        }
                    }
                    continue;
                };
                let rust = self.file_type(file) == Some(FileType::Rust);
                let resolve = |name: &str| {
                    let imports = &imports[file as usize];
                    if rust {
                        self.rust_impl_type(file, imports, reference, name)
                    } else {
                        self.resolve_type(file, Some(imports), None, name)
                    }
                };
                let Some((traits, confidence)) = resolve(&reference.name) else {
                    continue;
                };
                let qualifier = if rust {
                    qualifier.trim_start_matches('&')
                } else {
                    qualifier.as_str()
                };
                let types = resolve(qualifier)
                    .filter(|_| !rust || !self.rust_blanket_impl(file, reference));
                // A name that only some type of the project shares says nothing about `R`.
                if self.file_type(file) == Some(FileType::Rust)
                    && confidence == Confidence::Exact
                    && !matches!(types, Some((_, Confidence::Exact)))
                    && !self.rust_bounded_by_project(file, &imports[file as usize], qualifier)
                {
                    extending.extend(traits.iter().copied());
                }
                let Some((types, _)) = types else {
                    continue;
                };
                for &type_symbol in &types {
                    for &trait_symbol in &traits {
                        pairs.push((type_symbol, trait_symbol, confidence, reference.line));
                    }
                }
            }
            let refs = lock(&self.input.refs[file as usize]);
            let mut bases: Vec<&Ref> = refs
                .iter()
                .filter(|reference| reference.kind == RefKind::Inherit)
                .collect();
            if self.file_type(file) == Some(FileType::Python) {
                // The first base that has a member gives it.
                bases.sort_by_key(|reference| reference.byte);
            }
            for reference in bases {
                let Some(scope) = reference.scope else {
                    continue;
                };
                if let Outcome::Targets(targets, confidence) =
                    self.resolve_supertype(file, &imports[file as usize], reference)
                {
                    for (target, _) in targets {
                        inherited.push((
                            self.base[file as usize] + scope,
                            target,
                            confidence,
                            reference.line,
                        ));
                    }
                }
            }
        }
        // `@inject` in `_ViewImports.cshtml` gives every view below a member.
        let razor = self.razor_bases().into_iter();
        inherited.extend(razor.map(|(class, shared)| (class, shared, Confidence::Exact, 1)));
        (pairs, inherited, extending)
    }

    fn store_implementations(
        &mut self,
        pairs: Vec<(u32, u32, Confidence, u32)>,
        inherited: Vec<(u32, u32, Confidence, u32)>,
    ) {
        for &(type_symbol, trait_symbol, _, _) in pairs.iter().chain(&inherited) {
            self.implementations
                .entry(trait_symbol)
                .or_default()
                .push(type_symbol);
            self.supertypes
                .entry(type_symbol)
                .or_default()
                .push(trait_symbol);
            let canonical = self.canonical_interface(type_symbol);
            if canonical != type_symbol {
                self.supertypes
                    .entry(canonical)
                    .or_default()
                    .push(trait_symbol);
            }
        }
        // Each part of a `partial` class has what the other ones name above it.
        for (&part, parts) in &self.dotnet_parts {
            if part != parts[0] {
                continue;
            }
            let mut above = Ids::new();
            for base in parts.iter().filter_map(|part| self.supertypes.get(part)) {
                for &base in base {
                    if !above.contains(&base) {
                        above.push(base);
                    }
                }
            }
            if !above.is_empty() {
                for &part in parts.iter() {
                    self.supertypes.insert(part, above.clone());
                }
            }
        }
        self.implementation_pairs = pairs;
    }

    /// Methods of object literals written for a type (`const h: Handler = { close() {} }`):
    /// each method implements the same-named member (exact edge) and serves as a
    /// dispatch target for calls through the interface.
    fn literal_implementation_pairs(&self) -> (Vec<Pair>, HashMap<u32, Ids>) {
        let mut pairs: Vec<Pair> = Vec::new();
        let mut index: HashMap<u32, Ids> = HashMap::default();
        for (file, surface) in self.input.surfaces.iter().enumerate() {
            if surface.is_none() {
                continue;
            }
            let file = file as u32;
            for reference in lock(&self.input.refs[file as usize]).iter() {
                if reference.kind != RefKind::ImplementLiteral {
                    continue;
                }
                let Some(scope) = reference.scope else {
                    continue;
                };
                let method = self.base[file as usize] + scope;
                let symbol = &self.symbols[method as usize];
                let declaration = symbol.parent.checked_sub(self.base[file as usize]);
                let Some((traits, confidence)) =
                    self.resolve_type(file, None, declaration, &reference.name)
                else {
                    continue;
                };
                for &trait_symbol in &traits {
                    let members = self.members(trait_symbol, &symbol.name);
                    if members.is_empty() {
                        continue;
                    }
                    for &member in &members {
                        pairs.push((method, member, confidence, reference.line));
                    }
                    index.entry(trait_symbol).or_default().push(method);
                }
            }
        }
        for methods in index.values_mut() {
            methods.sort_unstable();
            methods.dedup();
        }
        (pairs, index)
    }

    fn into_graph(mut self, resolved: Vec<Resolved>) -> Graph {
        // Before the symbols move into the graph.
        let contract_edges = self.contract_edges();
        let members = self.member_pairs();
        // A variable that a sourced script sets is no environment of the shell that reads it.
        let sourced: HashSet<(usize, String)> = self
            .file_imports
            .iter()
            .enumerate()
            .filter(|(_, imports)| imports.bash.is_some())
            .flat_map(|(file, imports)| {
                let envs = self
                    .facts(file as u32)
                    .into_iter()
                    .flat_map(|facts| &facts.envs);
                envs.map(move |env| (file, imports, env.name.as_str()))
            })
            .filter(|&(file, imports, name)| {
                let variable = self.bash_variable(file as u32, imports, name);
                matches!(variable, Outcome::Targets(..))
            })
            .map(|(file, _, name)| (file, name.to_owned()))
            .collect();
        crate::infra::alloc_stats::stage("graph-pairs");
        // The peak of a large tree comes next: the lookup tables have served their purpose.
        self.by_name = HashMap::default();
        self.types_by_name = HashMap::default();
        self.by_module = HashMap::default();
        self.ruby = std::sync::OnceLock::new();
        self.ruby_below = std::sync::OnceLock::new();
        self.types = HashMap::default();
        self.file_imports = Vec::new();
        crate::infra::alloc_stats::stage("graph-free");
        let symbol_count = self.symbols.len() as u32;
        let symbols = std::mem::take(&mut self.symbols);
        let mut graph = Graph {
            symbols,
            members,
            ..Graph::default()
        };
        // Entrypoints that manifests declare (`[[bin]] path`, package.json `bin`,
        // `[project.scripts]`, executable targets), relative to the manifest's directory.
        let mut manifest_entries: HashSet<String> = HashSet::default();
        for (record, facts) in self.input.files.iter().zip(self.input.facts) {
            let Some(manifest) = facts.as_ref().and_then(|facts| facts.manifest.as_ref()) else {
                continue;
            };
            let dir = modules::parent_dir(&record.path);
            for entry in &manifest.entrypoints {
                let joined = if dir.is_empty() {
                    entry.trim_start_matches("./").to_owned()
                } else {
                    format!("{dir}/{}", entry.trim_start_matches("./"))
                };
                manifest_entries.insert(normalize_path(&joined));
            }
        }
        for (file, record) in self.input.files.iter().enumerate() {
            let facts = self.input.facts[file].as_ref();
            graph.files.push(GraphFile {
                path: record.path.clone(),
                kib: u32::try_from(record.size.div_ceil(1024)).unwrap_or(u32::MAX),
                role: record.role,
                file_type: record.file_type,
                module: self.modules.file_module[file],
                lines: facts.map_or(0, |facts| facts.lines),
                first_symbol: self.base[file],
                symbol_count: facts.map_or(0, |facts| facts.symbols.len() as u32),
                ambiguous: 0,
                entry: facts.is_some_and(|facts| facts.entry)
                    || manifest_entries.contains(record.path.as_str()),
                coverage: facts.map_or(Coverage::Complete, |facts| facts.coverage),
                doc: String::new(),
                terms: String::new(),
                keys: facts
                    .map(|facts| {
                        let keys = facts.config_keys.iter().map(|key| key.path.as_str());
                        let envs = facts.env_defs.iter().map(|def| def.name.as_str());
                        let texts = facts.texts.iter().map(|segment| segment.text.as_str());
                        keys.chain(envs).chain(texts).collect::<Vec<_>>().join(" ")
                    })
                    .unwrap_or_default(),
            });
        }
        crate::infra::alloc_stats::stage("graph-files");
        let mut edges: Vec<Edge> = Vec::new();
        let mut externals: BTreeMap<(u32, String), u32> = BTreeMap::new();
        let mut module_imports: BTreeMap<(u32, u32), u32> = BTreeMap::new();
        for (file, outcome) in resolved.into_iter().enumerate() {
            graph.files[file].ambiguous = outcome.ambiguous;
            graph.stale.extend(outcome.stale);
            graph.ambiguous_by_file.extend(
                outcome
                    .ambiguous_names
                    .iter()
                    .copied()
                    .map(|name| (file as u32, name)),
            );
            graph.ambiguous_names.extend(outcome.ambiguous_names);
            let source = self.modules.file_module[file];
            let file_is_test = self.input.files[file].role == Role::Test;
            for &target in &outcome.imported_modules {
                if target != source && !file_is_test {
                    *module_imports.entry((source, target)).or_default() += 1;
                }
            }
            edges.extend(outcome.edges);
            graph.sites.extend(outcome.evidence);
            let module = self.modules.file_module[file];
            let mut seen = HashSet::default();
            for external in outcome.externals {
                if seen.insert(external.clone()) && !is_std_external(&external) {
                    *externals.entry((module, external)).or_default() += 1;
                }
            }
        }
        for &(type_symbol, trait_symbol, confidence, line) in
            self.implementation_pairs.iter().chain(&self.literal_pairs)
        {
            edges.push(Edge {
                source: type_symbol,
                target: trait_symbol,
                kind: EdgeKind::Implements,
                confidence,
                line,
                byte: facts::NO_BYTE,
                owner: 0,
            });
        }
        edges.extend(contract_edges);
        #[cfg(test)]
        tests::record_resolved(&graph, &edges);
        crate::infra::alloc_stats::stage("graph-collect");
        graph.edges = dedupe_edges(edges, &mut graph.occurrences);
        crate::infra::alloc_stats::stage("graph-dedupe");
        graph.module_edges = module_imports
            .into_iter()
            .map(
                |((source, target), count)| crate::domain::graph::ModuleEdge {
                    source,
                    target,
                    count,
                },
            )
            .collect();
        graph.externals = externals
            .into_iter()
            .map(|((module, name), uses)| External { module, name, uses })
            .collect();
        for (file, facts) in self.input.facts.iter().enumerate() {
            let Some(facts) = facts else { continue };
            let base = self.base[file];
            for env in &facts.envs {
                if !sourced.is_empty() && sourced.contains(&(file, env.name.clone())) {
                    continue;
                }
                graph.envs.push(EnvSite {
                    name: env.name.clone(),
                    node: env
                        .scope
                        .map_or(symbol_count + file as u32, |scope| base + scope),
                    line: env.line,
                    source: graph::env_access_source(env.access),
                });
            }
            for def in &facts.env_defs {
                graph.envs.push(EnvSite {
                    name: def.name.clone(),
                    node: symbol_count + file as u32,
                    line: def.line,
                    source: u32::from(def.source as u8),
                });
            }
            for import in &facts.imports {
                if import.reexport
                    && import.spec.is_empty()
                    && let Some(alias) = &import.alias
                    && let Some(local) = import.names.first()
                {
                    let alias = Name::new(alias);
                    graph.export_aliases.push((file as u32, alias, *local));
                }
            }
            for fields in &facts.fields {
                graph.fields.push(FieldList {
                    symbol: base + fields.owner,
                    names: fields.names.clone(),
                });
            }
        }
        graph.interface_groups.extend(
            self.interface_canonical
                .iter()
                .map(|(&part, &canonical)| (part, canonical)),
        );
        graph.interface_groups.extend(
            self.dotnet_parts
                .iter()
                .map(|(&part, parts)| (part, parts[0])),
        );
        #[cfg(feature = "lang-objc")]
        graph.interface_groups.append(&mut self.objc_parts);
        graph.interface_groups.sort_unstable();
        graph.envs.sort();
        graph.ambiguous_names.sort_unstable();
        graph.ambiguous_names.dedup();
        crate::infra::alloc_stats::stage("graph-sites");
        derive::finish(&mut graph, &self.modules);
        graph
    }
}

fn swift_source_identity_matches(candidate: &str, reference: &str) -> bool {
    fn identity_parts(identity: &str) -> Option<(&str, &str)> {
        let (name, encoded) = identity.split_once('(')?;
        let encoded = encoded.strip_suffix(')')?.strip_suffix(':')?;
        if name.is_empty() || encoded.is_empty() {
            return None;
        }
        Some((name, encoded))
    }

    fn parameter(encoded: &str) -> Option<(&str, bool)> {
        let defaulted = encoded.ends_with('?');
        let label = encoded.strip_suffix('?').unwrap_or(encoded);
        (!label.is_empty()).then_some((label, defaulted))
    }

    let (
        Some((candidate_name, candidate_parameters)),
        Some((reference_name, reference_parameters)),
    ) = (identity_parts(candidate), identity_parts(reference))
    else {
        return false;
    };
    if candidate_name != reference_name {
        return false;
    }
    if candidate == reference {
        return true;
    }
    if !candidate_parameters.contains('?') {
        return false;
    }

    let reference_labels = reference_parameters.split(':');
    let reference_count = reference_labels.clone().count();
    if reference_count >= usize::from(facts::NO_ARITY)
        || reference_labels.clone().any(|label| label.ends_with('?'))
    {
        return false;
    }

    // NO_ARITY is reserved, so at most 254 call labels need DP states.
    let mut possible = [false; u8::MAX as usize];
    let mut next = [false; u8::MAX as usize];
    possible[0] = true;
    for encoded in candidate_parameters.split(':') {
        let Some((candidate_label, defaulted)) = parameter(encoded) else {
            return false;
        };
        next[..=reference_count].fill(false);
        if defaulted {
            next[..=reference_count].copy_from_slice(&possible[..=reference_count]);
        }
        for (index, reference_label) in reference_labels.clone().enumerate() {
            if possible[index] && candidate_label == reference_label {
                next[index + 1] = true;
            }
        }
        std::mem::swap(&mut possible, &mut next);
    }
    possible[reference_count]
}

impl Index<'_> {
    /// Methods of each type: nested definitions plus methods declared with an owner (Go
    /// receivers, Rust `impl` blocks) in the type's method scope.
    fn member_pairs(&self) -> Vec<(u32, u32)> {
        let mut types_by_scope: HashMap<(u32, &str), Vec<u32>> = HashMap::default();
        for (id, symbol) in self.symbols.iter().enumerate() {
            if symbol.kind.is_type() {
                let scope = self.scope_ids[self.module_of(symbol.file) as usize];
                types_by_scope
                    .entry((scope, symbol.name.as_str()))
                    .or_default()
                    .push(id as u32);
            }
        }
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for (&(scope, owner, _), methods) in &self.methods {
            for &type_symbol in types_by_scope.get(&(scope, owner)).into_iter().flatten() {
                let language = self.file_type(self.symbols[type_symbol as usize].file);
                let rust = language == Some(FileType::Rust);
                let scala = language == Some(FileType::Scala);
                pairs.extend(methods.iter().filter_map(|&method| {
                    if rust && self.rust_impl_owner(type_symbol, method).is_none() {
                        return None;
                    }
                    let parent = self.symbols[method as usize].parent;
                    // `build` of `Row.Builder` is none of `Cell.Builder`. The parts of one type
                    // share their members, a class of Scala and its object do not.
                    if parent != NONE
                        && parent != type_symbol
                        && self.symbols[parent as usize].kind.is_type()
                        && (scala
                            || self.type_chain_name(parent) != self.type_chain_name(type_symbol))
                    {
                        return None;
                    }
                    if parent != NONE
                        && self.symbols[parent as usize].flags & facts::FLAG_TYPESCRIPT_AUGMENTATION
                            != 0
                        && self.canonical_interface(parent) != parent
                    {
                        return None;
                    }
                    Some((type_symbol, method))
                }));
            }
        }
        for (id, symbol) in self.symbols.iter().enumerate() {
            if symbol.parent != NONE && self.symbols[symbol.parent as usize].kind.is_type() {
                pairs.push((symbol.parent, id as u32));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }
}

/// Edges unique per (source, target, kind); exact wins over inferred, first line kept.
fn dedupe_edges(mut edges: Vec<Edge>, occurrences: &mut Vec<Edge>) -> Vec<Edge> {
    edges.par_sort_unstable();
    edges.dedup();
    for group in
        edges.chunk_by(|a, b| a.source == b.source && a.target == b.target && a.kind == b.kind)
    {
        if group.len() > 1 {
            occurrences.extend_from_slice(group);
        }
    }
    edges.dedup_by(|next, kept| {
        next.source == kept.source && next.target == kept.target && next.kind == kept.kind
    });
    edges
}

/// Languages whose unqualified names come only from their module and its imports.
fn has_module_rules(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(
            FileType::Go
                | FileType::Rust
                | FileType::Python
                | FileType::TypeScript
                | FileType::JavaScript
                | FileType::Vue
                | FileType::Svelte
                | FileType::Astro
                | FileType::Bash
                | FileType::Java
                | FileType::Kotlin
                | FileType::Scala
                | FileType::Groovy
                | FileType::CSharp
                | FileType::VbNet
                | FileType::Swift
                | FileType::Terraform
                | FileType::Php
                | FileType::Dart
        )
    )
}

/// Limits the nesting of binding and receiver typing per thread.
struct DepthGuard;

const MAX_TYPING_DEPTH: u32 = 8;

thread_local! {
    static TYPING_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// How often the limit ended a chain: a result without a new hit holds at any depth.
    static TYPING_LIMIT_HITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

impl DepthGuard {
    fn enter() -> Option<Self> {
        TYPING_DEPTH.with(|depth| {
            if depth.get() >= MAX_TYPING_DEPTH {
                TYPING_LIMIT_HITS.set(TYPING_LIMIT_HITS.get().wrapping_add(1));
                None
            } else {
                depth.set(depth.get() + 1);
                Some(Self)
            }
        })
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        TYPING_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

thread_local! {
    /// See `Index::resolve_type`.
    /// `parameter_count` of the headers of methods.
    static PARAMETER_COUNTS: std::cell::RefCell<known::Declared<ParameterCount>> =
        std::cell::RefCell::default();
    static TYPE_PARAMETER_COUNTS: std::cell::RefCell<known::Declared<usize>> =
        std::cell::RefCell::default();
    /// The methods of the classes above, by one below (`overloads.rs`).
    static METHODS_ABOVE: std::cell::RefCell<HashMap<u32, std::rc::Rc<[u32]>>> =
        std::cell::RefCell::default();
    /// Namespaces of .NET by how a file writes them.
    static NAMESPACES: std::cell::RefCell<known::Texts<Option<u32>>> =
        std::cell::RefCell::default();
    static NAMED_TYPES: std::cell::RefCell<known::Texts<Option<(Ids, Confidence)>>> =
        std::cell::RefCell::default();
}

/// How many indexes this process has built; the first is 1, as 0 is nothing remembered.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Required and all parameters of a method and whether the last takes any number.
type ParameterCount = Option<(usize, usize, bool)>;
/// See `Index::bound_type`.
type BoundType = Option<Option<(Ids, Confidence)>>;
/// File, binding and scope.
type AskedBinding = (u32, usize, Option<u32>);

thread_local! {
    /// Types of the variables that the file in work asked for.
    static BOUND_TYPES: std::cell::RefCell<known::Known<AskedBinding, BoundType>> =
        std::cell::RefCell::default();
}

#[cfg(feature = "lang-typescript")]
thread_local! {
    /// What the tests of the file in work prove, by file and binding.
    static BOUND_NARROWINGS: std::cell::RefCell<
        known::Known<(u32, usize), typescript_narrowing::Narrowed>,
    > = std::cell::RefCell::default();
}

thread_local! {
    static RESOLVING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether a method was taken for its name alone since the last reset (`refutes`).
    #[cfg(feature = "lang-rust")]
    static GUESSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Answers are kept only while the finished index resolves one file.
struct FileMemory;

impl FileMemory {
    fn start() -> Self {
        RESOLVING.set(true);
        Self
    }
}

impl Drop for FileMemory {
    fn drop(&mut self) {
        RESOLVING.set(false);
        known::clear(&BOUND_TYPES);
        #[cfg(feature = "lang-typescript")]
        typescript_values::forget_values();
        NAMED_TYPES.with_borrow_mut(HashMap::clear);
        NAMESPACES.with_borrow_mut(HashMap::clear);
        METHODS_ABOVE.with_borrow_mut(HashMap::clear);
        #[cfg(feature = "lang-typescript")]
        known::clear(&BOUND_NARROWINGS);
        python_types::forget();
    }
}

/// (type, supertype, confidence, line).
type Pair = (u32, u32, Confidence, u32);

/// How far the unique-name fallback (step 7) may look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Imported modules and the given own module only.
    Imported(u32),
    Root,
}

enum Receiver {
    Known(Ids, Confidence),
    #[cfg(feature = "lang-typescript")]
    Composite(Vec<Ids>, Confidence),
    External,
    Unknown,
}

/// A file's bindings and symbols sorted by [`name_key`]: a search compares numbers, never texts.
/// Only large files need it: a linear comparison per reference made a resolver with long bundles
/// quadratic.
#[derive(Default)]
struct FileNames {
    /// Within one key by scope (file scope first), then position.
    bindings: Box<[(u32, u32)]>,
    /// Within one key by position.
    symbols: Box<[(u32, u32)]>,
}

/// Modules that a search over imports looks at.
const MOST_MODULES: usize = 512;
/// Records up to which a file is scanned without an order.
const UNORDERED_RECORDS: usize = 4;
/// Bindings of one name up to which each is looked at.
const SCANNED_RECORDS: usize = 32;

/// Number that stands for a name. Different names may share one, so a reader compares the text.
fn name_key(name: &str) -> u32 {
    let mut hasher = crate::domain::hash::FxHasher::default();
    std::hash::Hasher::write(&mut hasher, name.as_bytes());
    (std::hash::Hasher::finish(&hasher) >> 32) as u32
}

/// The part of `order` whose names have the key of `name`.
fn same_key<'n>(order: &'n [(u32, u32)], name: &str) -> &'n [(u32, u32)] {
    let key = name_key(name);
    let named = &order[order.partition_point(|&(other, _)| other < key)..];
    // Mostly none or a few: only a name of many places needs a second search.
    let few = named.len().min(SCANNED_RECORDS);
    let end = named[..few].iter().position(|&(other, _)| other != key);
    &named[..end.unwrap_or_else(|| named.partition_point(|&(other, _)| other == key))]
}

/// A name inside more tests than this keeps its declared type.
#[cfg(feature = "lang-typescript")]
const MAX_NESTED_TESTS: usize = 32;

/// Preference of a visible binding: nearest scope, then latest line, then latest value byte.
type BindingRank = (std::cmp::Reverse<usize>, u32, u32);

impl FileNames {
    fn from_surface(surface: &Surface<'_>) -> Self {
        let mut names = Self::default();
        if surface.bindings.len() > UNORDERED_RECORDS {
            let keyed = surface.bindings.iter().zip(0..);
            let mut order: Vec<(u32, u32)> = keyed
                .map(|((name, _), index)| (name_key(name), index))
                .collect();
            order.sort_unstable_by_key(|&(key, index)| {
                (key, surface.bindings[index as usize].1, index)
            });
            names.bindings = order.into_boxed_slice();
        }
        if surface.symbols.len() > UNORDERED_RECORDS {
            let keyed = surface.symbols.iter().zip(0..);
            let mut order: Vec<(u32, u32)> = keyed
                .map(|(symbol, index)| (name_key(&symbol.name), index))
                .collect();
            order.sort_unstable();
            names.symbols = order.into_boxed_slice();
        }
        names
    }
}

/// Indices of the records that may be named `name`, in position order; a small file yields all
/// of its `count` records.
fn named_indices<'n>(order: &'n [(u32, u32)], count: usize, name: &str) -> NamedIndices<'n> {
    if order.is_empty() {
        return NamedIndices::All(0..count as u32);
    }
    NamedIndices::Sorted(same_key(order, name).iter())
}

enum NamedIndices<'n> {
    All(std::ops::Range<u32>),
    Sorted(std::slice::Iter<'n, (u32, u32)>),
}

impl Iterator for NamedIndices<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        match self {
            Self::All(range) => range.next().map(|index| index as usize),
            Self::Sorted(indices) => indices.next().map(|&(_, index)| index as usize),
        }
    }
}

/// A Rust generic parameter and one of its trait bounds.
type RustGenericBound = (Box<str>, Box<str>);

/// The references of one file; a poisoned lock only means a resolver thread panicked.
fn lock(refs: &Mutex<Vec<Ref>>) -> std::sync::MutexGuard<'_, Vec<Ref>> {
    refs.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A call reference built while typing a receiver.
/// Top-level pieces of a type-level list, bracket- and arrow-aware: `a: A, b: (x: X) => Y`
/// splits after the first comma only.
fn split_type_parts(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'=' if bytes.get(index + 1) == Some(&b'>') => index += 2,
            b'(' | b'[' | b'{' | b'<' => {
                depth += 1;
                index += 1;
            }
            b')' | b']' | b'}' | b'>' => {
                depth -= 1;
                index += 1;
            }
            b',' if depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
                index += 1;
            }
            _ => index += 1,
        }
    }
    parts.push(text[start..].trim());
    parts
}

/// Type text of parameter `index` in a TypeScript function type `(a: A, b: B) => R`;
/// nested function types keep their brackets. `None` when the text is no function type,
/// the position is missing or the parameter carries no annotation.
fn typescript_function_parameter(text: &str, index: usize) -> Option<String> {
    let inner = text.trim().strip_prefix('(')?;
    let mut depth = 0i32;
    let mut end = None;
    let bytes = inner.as_bytes();
    let mut position = 0usize;
    while position < bytes.len() {
        match bytes[position] {
            b'=' if bytes.get(position + 1) == Some(&b'>') => position += 2,
            b'(' | b'[' | b'{' | b'<' => {
                depth += 1;
                position += 1;
            }
            b')' if depth == 0 => {
                end = Some(position);
                break;
            }
            b')' | b']' | b'}' | b'>' => {
                depth -= 1;
                position += 1;
            }
            _ => position += 1,
        }
    }
    let list = &inner[..end?];
    // `(this: Host, row: Row) => void` takes one argument.
    let taken = |part: &&str| !part.trim_start().starts_with("this:");
    let part = split_type_parts(list)
        .into_iter()
        .filter(taken)
        .nth(index)?;
    // `name: Type` or `name?: Type` at the top level; bare rest elements carry no type here.
    let mut depth = 0i32;
    let bytes = part.as_bytes();
    let mut position = 0usize;
    while position < bytes.len() {
        match bytes[position] {
            b'=' if bytes.get(position + 1) == Some(&b'>') => position += 2,
            b'(' | b'[' | b'{' | b'<' => {
                depth += 1;
                position += 1;
            }
            b')' | b']' | b'}' | b'>' => {
                depth -= 1;
                position += 1;
            }
            b':' if depth == 0 => {
                let typed = part[position + 1..].trim();
                return (!typed.is_empty()).then(|| typed.to_owned());
            }
            _ => position += 1,
        }
    }
    None
}

/// The block a top-level TypeScript declaration stands in: `global` or `module:` and its name.
fn typescript_ambient(facts: &Facts, local: u32) -> Option<&str> {
    facts
        .source_identity(SourceIdentityKind::TypeScriptAmbient, local)
        .or_else(|| facts.source_identity(SourceIdentityKind::TypeScriptAugmentation, local))
}

/// Whether the file around an ambient block means something else by `name`. A global gives way to
/// an import. What `module "x"` declares is only reached by importing the package `x`.
fn typescript_hidden(facts: &Facts, local: u32, name: &str, imports: Option<&Imports>) -> bool {
    let Some(block) = typescript_ambient(facts, local) else {
        return false;
    };
    let imported = imports.and_then(|imports| imports.names.get(name));
    match (block.strip_prefix("module:"), imported) {
        (Some(module), Some(Target::External(package))) => js::package_name(module) != *package,
        (None, None) => block != "global",
        _ => true,
    }
}

/// Whether a check leaves the one target that was proved without it.
fn confirms(checked: &Outcome, proved: &Outcome) -> bool {
    match (checked, proved) {
        (Outcome::Targets(checked, _), Outcome::Targets(proved, Confidence::Exact)) => checked
            .iter()
            .map(|(id, _)| id)
            .eq(proved.iter().map(|(id, _)| id)),
        _ => false,
    }
}

fn receiver_call(callee: &str, scope: Option<u32>, line: u32, byte: u32) -> Ref {
    let (qualifier, name) = split_qualified(callee).map_or((None, callee), |(q, n)| (Some(q), n));
    Ref {
        kind: RefKind::Call,
        name: name.into(),
        qualifier: qualifier.map(Name::from),
        scope,
        line,
        byte,
        arity: facts::NO_ARITY,
    }
}

/// Candidate symbols of one lookup: nearly always few, no heap allocation for them.
pub(crate) type Ids = smallvec::SmallVec<[u32; 4]>;

/// Most references have one target: no heap allocation per resolved reference.
type Targets = smallvec::SmallVec<[(u32, Confidence); 2]>;

enum Outcome {
    Targets(Targets, Confidence),
    External,
    Ambiguous,
    Unresolved,
}

/// The type that a Kotlin receiver states itself: `C::class`, `C::class.java`, `(x as Row<*>)`.
fn kotlin_receiver_type(receiver: &str) -> Option<&str> {
    let plain = |text: &str| text.split('.').all(is_identifier);
    if let Some((class, rest)) = receiver.split_once("::class") {
        return match rest {
            "" if plain(class) => Some("KClass"),
            ".java" | ".javaObjectType" if plain(class) => Some("Class"),
            _ => None,
        };
    }
    let (value, written) = receiver
        .strip_prefix('(')?
        .strip_suffix(')')?
        .split_once(" as ")?;
    let name = written.trim_start_matches('?').trim().split('<').next()?;
    (!value.contains(['(', '{']) && !written.contains(" as ") && plain(name)).then_some(name)
}

/// The parts of a written list; most have a few.
type Parts<'t> = smallvec::SmallVec<[&'t str; 6]>;

/// Splits at commas outside brackets and strings.
fn split_list(text: &str) -> Parts<'_> {
    let mut parts = Parts::new();
    let (mut depth, mut start) = (0_i32, 0);
    let mut quote = None;
    for (at, ch) in text.char_indices() {
        if quote.is_some() {
            if quote == Some(ch) && !text[..at].ends_with('\\') {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '<' | '(' | '[' | '{' => depth += 1,
            '>' | ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

/// `((Row) value)` of the receiver `((Row) value).cells().size()`, and the steps behind it.
fn cast_head(receiver: &str) -> Option<(&str, &str)> {
    let close = receiver
        .starts_with("((")
        .then(|| chains::closing(receiver.as_bytes(), 0, b'(', b')'))
        .flatten()?;
    Some(receiver.split_at(close + 1))
}

/// `Row` of the receiver `((Row<A>) value)`; the steps behind a cast are no part of it.
fn cast_type(receiver: &str) -> Option<&str> {
    if !cast_head(receiver)?.1.is_empty() {
        return None;
    }
    let (written, value) = receiver
        .strip_prefix("((")?
        .strip_suffix(')')?
        .split_once(')')?;
    let name = written.split('<').next()?.trim();
    let name = name.rsplit('.').next()?;
    (is_identifier(name) && !value.trim().is_empty() && !value.contains(['+', '?', '=', '&', '|']))
        .then_some(name)
}

fn is_stylesheet(path: &str) -> bool {
    [".css", ".scss", ".less"]
        .iter()
        .any(|extension| path.ends_with(extension))
}

/// Innermost symbol around `line`; `None` at file level.
/// Symbols are in source order, so a `use` line at the top ends the walk at once.
fn enclosing_item(facts: &Facts, line: u32) -> Option<u32> {
    let mut innermost = None;
    for (index, symbol) in facts.symbols.iter().enumerate() {
        if symbol.line > line {
            break;
        }
        if symbol.end_line >= line {
            innermost = Some(index as u32);
        }
    }
    innermost
}

/// The folder of a path with its last slash, `""` for the root.
fn folder(path: &str) -> &str {
    path.rfind('/').map_or("", |end| &path[..=end])
}

/// The folders around a path from the inside out, the root last.
fn folders(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(folder(path)), |inner| {
        (!inner.is_empty()).then(|| folder(&inner[..inner.len() - 1]))
    })
}

fn exact(symbol: u32) -> Outcome {
    Outcome::Targets(
        smallvec::smallvec![(symbol, Confidence::Exact)],
        Confidence::Exact,
    )
}

fn pick(candidates: &[u32], confidence: Confidence) -> Outcome {
    match candidates {
        [] => Outcome::Unresolved,
        [only] => Outcome::Targets(smallvec::smallvec![(*only, confidence)], confidence),
        _ => Outcome::Ambiguous,
    }
}

/// Languages whose modules hold declarations next to definitions (OCaml `.mli` and `.ml`, Lisp
/// `defgeneric` and `defmethod`, Pascal forward class declarations and interface sections).
fn has_declarations(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(FileType::OCaml | FileType::Lisp | FileType::Pascal)
    )
}

fn prefer_definitions(index: &Index<'_>, candidates: &[u32]) -> Option<Ids> {
    if candidates.len() < 2 {
        return None;
    }
    // A call of a generic function runs one of its methods; `defgeneric` stands for all of them.
    let generic: Ids = candidates
        .iter()
        .copied()
        .filter(|&candidate| {
            let symbol = &index.symbols[candidate as usize];
            symbol.flags & FLAG_DECLARATION != 0
                && index.file_type(symbol.file) == Some(FileType::Lisp)
        })
        .collect();
    if !generic.is_empty() {
        return Some(generic);
    }
    let mut retained: Ids = candidates
        .iter()
        .copied()
        .filter(|candidate| {
            #[cfg(feature = "lang-typescript")]
            if index
                .typescript_declaration_pairs
                .get(candidate)
                .is_some_and(|definition| candidates.contains(definition))
            {
                return false;
            }
            #[cfg(not(feature = "lang-typescript"))]
            let _ = candidate;
            true
        })
        .collect();
    let has_declaration = retained
        .iter()
        .any(|symbol| index.symbols[*symbol as usize].flags & FLAG_DECLARATION != 0);
    let has_definition = retained
        .iter()
        .any(|symbol| index.symbols[*symbol as usize].flags & FLAG_DECLARATION == 0);
    if has_declaration && has_definition {
        retained.retain(|symbol| {
            let graph_symbol = &index.symbols[*symbol as usize];
            if graph_symbol.flags & FLAG_DECLARATION == 0 {
                return true;
            }
            #[cfg(feature = "lang-typescript")]
            if index.is_typescript_declaration_file(graph_symbol.file) {
                return true;
            }
            if graph_symbol.kind == SymKind::Method
                && index.file_type(graph_symbol.file) == Some(FileType::TypeScript)
            {
                let mut bodies = candidates.iter().filter(|&&other| {
                    let body = &index.symbols[other as usize];
                    body.flags & FLAG_DECLARATION == 0
                        && body.kind == SymKind::Method
                        && graph_symbol.parent != NONE
                        && body.parent == graph_symbol.parent
                        && body.name == graph_symbol.name
                        && static_modifier(&body.signature, &body.name)
                            == static_modifier(&graph_symbol.signature, &graph_symbol.name)
                });
                return bodies.next().is_none() || bodies.next().is_some();
            }
            false
        });
    }
    (retained.len() != candidates.len()).then_some(retained)
}

/// The classes of `types`, each once, however many `partial` declarations it has.
fn whole_classes(index: &Index, types: &[u32]) -> Ids {
    let mut found: Ids = types
        .iter()
        .map(|&part| class_part(index, &[part]))
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The part that stands for a `partial` class.
fn class_part(index: &Index, parts: &[u32]) -> u32 {
    let known = index.dotnet_parts.get(&parts[0]);
    known.map_or(parts[0], |known| known[0])
}

fn pick_members(index: &Index, found: Ids, confidence: Confidence, arity: u8) -> Outcome {
    let mut found = found;
    found.sort_unstable();
    found.dedup();
    if let Some(preferred) = prefer_definitions(index, &found) {
        found = preferred;
    }
    // Rust leaves no argument out: `fmt(&mut self)` of a type is not `fmt(&self, f)` of `Display`.
    if found.len() > 1
        && index.file_type(index.symbols[found[0] as usize].file) == Some(FileType::Rust)
    {
        let taking = |&target: &u32| index.rust_takes(target, arity);
        if found.iter().any(taking) {
            found.retain(|target| taking(target));
        }
    }
    // .NET partial types: the parts of one type collapse to its first part.
    if found.len() > 1 {
        let first = &index.symbols[found[0] as usize];
        let partial = first.kind.is_type()
            && jvm::is_dotnet(index.file_type(first.file))
            && found.iter().all(|&s| {
                let symbol = &index.symbols[s as usize];
                symbol.name == first.name
                    && symbol.kind.is_type()
                    && index.module_of(symbol.file) == index.module_of(first.file)
            });
        if partial {
            found = smallvec::smallvec![class_part(index, &found)];
        }
    }
    if found.len() > 1 {
        let non_test: Ids = found
            .iter()
            .copied()
            .filter(|&s| !index.is_test(s))
            .collect();
        if non_test.len() == 1 {
            return Outcome::Targets(smallvec::smallvec![(non_test[0], confidence)], confidence);
        }
        // Overloads of one owner (parent type, or the `Type::`/extension owner of top-level
        // members): the one taking the argument count, else every candidate inferred.
        // Top-level overloads of one module (Kotlin, C++ and Swift free functions) count as
        // one owner too.
        let first = &index.symbols[found[0] as usize];
        let owner = |s: u32| {
            let symbol = &index.symbols[s as usize];
            let module = (symbol.parent == NONE && index.owner_name(s).is_empty())
                .then(|| index.module_of(symbol.file));
            // `Env* Env::Default()` of two platforms: each file opens the namespace anew.
            let outside = index.file_type(symbol.file) == Some(FileType::Cpp)
                && !index.owner_name(s).is_empty();
            let parent = if outside { NONE } else { symbol.parent };
            // Each part of a `partial` class can have overloads.
            let parts = index.dotnet_parts.get(&parent);
            let parent = parts.map_or(parent, |parts| parts[0]);
            (parent, index.owner_name(s), module)
        };
        let first_owner = owner(found[0]);
        if found
            .iter()
            .all(|&s| index.symbols[s as usize].name == first.name && owner(s) == first_owner)
        {
            let (targets, overload) = index.overloads(&found, arity);
            return Outcome::Targets(
                targets
                    .iter()
                    .map(|&s| (s, overload.max(confidence)))
                    .collect(),
                overload.max(confidence),
            );
        }
    }
    if index.branches(&found) {
        return index.pick_branches(&found);
    }
    pick(&found, confidence)
}

/// Table and separator of a Lua function defined as a table member: `function M.f(...)` gives
/// `("M", '.')`, `function SR:read(...)` gives `("SR", ':')`.
fn lua_owner<'s>(signature: &'s str, name: &str) -> Option<(&'s str, char)> {
    let rest = signature
        .trim_start()
        .strip_prefix("local ")
        .unwrap_or(signature.trim_start());
    // `M.open = function(a)`
    let path = match rest.strip_prefix("function ") {
        Some(rest) => rest.split('(').next()?.trim(),
        None => rest.split_once(" = function")?.0.trim(),
    };
    let (table, separator) = path.strip_suffix(name).and_then(|head| {
        head.strip_suffix('.')
            .map(|table| (table, '.'))
            .or_else(|| head.strip_suffix(':').map(|table| (table, ':')))
    })?;
    // `a.b.c` nested tables: the last table names the owner.
    let table = table.rsplit('.').next().unwrap_or(table);
    is_identifier(table).then_some((table, separator))
}

/// `function Row:open(a)`, `function Row.open(self, a)` and `open = function(self, a)`, but no
/// `local function open(self)`, which no object has.
fn lua_takes_object(signature: &str) -> bool {
    let Some((head, parameters)) = signature.split_once('(') else {
        return false;
    };
    let first = parameters.split([',', ')']).next().unwrap_or_default();
    !head.starts_with("local ")
        && (first.trim() == "self" || head.starts_with("function ") && head.contains(':'))
}

/// The methods of texts and files, which any value can have.
fn lua_standard_method(name: &str) -> bool {
    matches!(
        name,
        "byte"
            | "char"
            | "close"
            | "dump"
            | "find"
            | "flush"
            | "format"
            | "gmatch"
            | "gsub"
            | "len"
            | "lines"
            | "lower"
            | "match"
            | "pack"
            | "packsize"
            | "read"
            | "rep"
            | "reverse"
            | "seek"
            | "setvbuf"
            | "sub"
            | "unpack"
            | "upper"
            | "write"
    )
}

/// Steps from table to table when a member is looked for.
const LUA_DEPTH: usize = 6;
/// So many methods of one name say nothing about a receiver.
const LUA_ALTERNATIVES: usize = 32;

/// Every one of a few functions can run, none for sure.
fn lua_any_of(functions: &[u32]) -> Outcome {
    if functions.is_empty() || functions.len() > 2 * LUA_ALTERNATIVES {
        return Outcome::Unresolved;
    }
    let targets = functions.iter().map(|&id| (id, Confidence::Inferred));
    Outcome::Targets(targets.collect(), Confidence::Inferred)
}

/// See [`SourceIdentityKind::LuaTables`].
#[derive(Default)]
struct LuaTables<'a> {
    known: HashMap<(u32, &'a str), LuaTable<'a>>,
    /// The table that a file returns.
    returned: HashMap<u32, &'a str>,
    /// The table or function that a call of the module gives, if the module is a function.
    inner: HashMap<u32, &'a str>,
    /// What a module that is a function gets, per place: the file that asks for it and the value.
    arguments: HashMap<(u32, &'a str), Vec<(u32, &'a str)>>,
    /// The object that a function gives back, per file and name of the function.
    gives: HashMap<(u32, &'a str), &'a str>,
    /// The functions that a file states for a table.
    functions: HashMap<(u32, &'a str), Ids>,
}

#[derive(Default)]
struct LuaTable<'a> {
    makers: Vec<&'a str>,
    parents: Vec<&'a str>,
    calls: Vec<&'a str>,
}

/// `Map.keys = tablex.keys`; see [`SourceIdentityKind::LuaMembers`].
struct LuaMember<'a> {
    returned: bool,
    table: &'a str,
    value: &'a str,
}

/// Object of a JavaScript member function: `app.enabled = function enabled(x)` gives
/// `("app", '.')`; `Type.prototype.m = function` gives `("Type", '.')`.
fn js_owner<'s>(signature: &'s str, name: &str) -> Option<(&'s str, char)> {
    let left = signature.split(" = ").next()?.trim();
    let left = left.strip_prefix("const ").unwrap_or(left);
    let table = left.strip_suffix(name)?.strip_suffix('.')?;
    let table = table.strip_suffix(".prototype").unwrap_or(table);
    let table = table.rsplit('.').next().unwrap_or(table);
    (is_identifier(table) && table != left).then_some((table, '.'))
}

/// GitHub heading anchor: lowercase, spaces to `-`, letters, digits, `-` and `_` kept. Of a link
/// `[text](target)` only the text counts.
fn heading_slug(title: &str) -> String {
    let mut text = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(at) = rest.find("](") {
        let (label, target) = rest.split_at(at);
        text.push_str(label);
        rest = target.split_once(')').map_or("", |(_, rest)| rest);
    }
    text.push_str(rest);
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|ch| match ch {
            ' ' => Some('-'),
            ch if ch.is_alphanumeric() || ch == '-' || ch == '_' => Some(ch),
            _ => None,
        })
        .collect()
}

/// Type parameters declared right after `name` in a signature: `interface IRequest<out T>` has
/// one, `class Store` none.
fn type_parameter_count(signature: &str, name: &str) -> usize {
    let bytes = signature.as_bytes();
    let Some(start) = crate::domain::places::places(signature, name)
        .map(|(position, _)| position)
        .find(|&position| {
            let before = position == 0
                || !(bytes[position - 1].is_ascii_alphanumeric() || bytes[position - 1] == b'_');
            let after = bytes.get(position + name.len()).copied();
            before && !after.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    else {
        return 0;
    };
    let Some(rest) = signature[start + name.len()..].strip_prefix('<') else {
        return 0;
    };
    let mut depth = 0i32;
    let mut count = 1;
    for ch in rest.chars() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' if depth == 0 => return count,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => count += 1,
            _ => {}
        }
    }
    count
}

/// Parameter counts of the declaration `name(...)` in a signature: required (without default
/// values), total, and whether it is variadic; `None` when the list cannot be found (clipped or
/// no parentheses).
fn parameter_count(signature: &str, name: &str) -> Option<(usize, usize, bool)> {
    parameter_count_with_keyword_boundary(signature, name, false)
}

fn parameter_count_with_keyword_boundary(
    signature: &str,
    name: &str,
    semicolon_ends_positional: bool,
) -> Option<(usize, usize, bool)> {
    // Objective-C `- (T)name:(A)a with:(B)b`: one parameter per selector colon.
    if let Some(rest) = signature
        .strip_prefix('-')
        .or_else(|| signature.strip_prefix('+'))
        && rest.trim_start().starts_with('(')
    {
        let mut depth = 0i32;
        let colons = rest
            .chars()
            .filter(|&ch| {
                match ch {
                    '(' | '[' | '{' | '<' => depth += 1,
                    ')' | ']' | '}' | '>' => depth -= 1,
                    _ => {}
                }
                ch == ':' && depth == 0
            })
            .count();
        return Some((colons, colons, false));
    }
    let bytes = signature.as_bytes();
    let word = |index: usize| {
        bytes
            .get(index)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_')
    };
    // `Row` of `public RowSet Row(int size)` is the second one.
    let whole =
        |position: usize| (position == 0 || !word(position - 1)) && !word(position + name.len());
    // `Row Row(int size)` and `Rows<Cell> Rows(int size)` name the result first.
    let opens = |position: usize| {
        let rest = signature[position + name.len()..].trim_start();
        let close = rest
            .starts_with('<')
            .then(|| chains::closing(rest.as_bytes(), 0, b'<', b'>'))
            .flatten();
        let behind = close.map_or(rest, |close| rest[close + 1..].trim_start());
        behind.starts_with('(')
    };
    let mut places = crate::domain::places::places(signature, name)
        .map(|(position, _)| position)
        .filter(|&position| whole(position));
    let first = places.next()?;
    let start = if opens(first) {
        first
    } else {
        places.find(|&position| opens(position)).unwrap_or(first)
    };
    let mut rest = signature[start + name.len()..].trim_start();
    if rest.starts_with('<') {
        let mut depth = 0;
        let close = rest.char_indices().find_map(|(index, ch)| {
            match ch {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(index)
        })?;
        rest = rest[close + 1..].trim_start();
    }
    let inner = rest.strip_prefix('(')?;
    let (mut depth, mut commas, mut end) = (0i32, 0, None);
    let mut defaults = 0;
    let mut in_default = false;
    let mut previous = ' ';
    let mut quote: Option<char> = None;
    for (index, ch) in inner.char_indices() {
        // String defaults may hold commas or brackets (`sep: String = ", "`).
        if let Some(open) = quote {
            if ch == open && previous != '\\' {
                quote = None;
            }
            previous = ch;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            previous = ch;
            continue;
        }
        // `->` and `=>` in function types are no closing brackets.
        let arrow = ch == '>' && matches!(previous, '-' | '=');
        previous = ch;
        if arrow {
            continue;
        }
        match ch {
            '(' | '<' | '[' | '{' => depth += 1,
            ')' if depth == 0 => {
                end = Some(index);
                break;
            }
            ')' | '>' | ']' | '}' => depth -= 1,
            // Pascal separates parameter groups with `;` (`A, B: Integer; C: string`).
            ';' if depth == 0 && semicolon_ends_positional => {
                end = Some(index);
                break;
            }
            ',' | ';' if depth == 0 => {
                commas += 1;
                in_default = false;
            }
            '=' if depth == 0 && !in_default => {
                defaults += 1;
                in_default = true;
            }
            _ => {}
        }
    }
    let list = &inner[..end?];
    let count: usize = if list.trim().is_empty() {
        0
    } else {
        commas + 1
    };
    let variadic = list.contains("...") || list.contains("vararg ") || list.contains("params ");
    Some((count.saturating_sub(defaults), count, variadic))
}

/// The single candidate, preferring non-test symbols when several exist.
fn unique(candidates: &[u32], is_test: impl Fn(u32) -> bool) -> Option<u32> {
    match candidates {
        [] => None,
        [only] => Some(*only),
        _ => {
            let non_test: Ids = candidates
                .iter()
                .copied()
                .filter(|&s| !is_test(s))
                .collect();
            (non_test.len() == 1).then(|| non_test[0])
        }
    }
}

/// A clipped or complex generic header cannot prove that a type name is not shadowed.
fn typescript_generic_parameter_may_shadow(symbol: &facts::Symbol, name: &str) -> bool {
    let signature = symbol.signature.as_ref();
    let Some((position, _)) =
        crate::domain::places::places(signature, &symbol.name).find(|(position, _)| {
            let before = signature[..*position].chars().next_back();
            let after = signature[*position + symbol.name.len()..].chars().next();
            let identifier = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$';
            !before.is_some_and(identifier) && !after.is_some_and(identifier)
        })
    else {
        return true;
    };
    let mut rest = signature[position + symbol.name.len()..].trim_start();
    if let Some(after) = rest.strip_prefix('=') {
        // The parameters of an alias stand before the sign.
        if symbol.kind() == SymKind::Alias {
            return false;
        }
        let after = after.trim_start();
        rest = after
            .strip_prefix("async")
            .filter(|tail| tail.starts_with('<') || tail.starts_with(' '))
            .unwrap_or(after)
            .trim_start();
    }
    let Some(parameters) = rest.strip_prefix('<') else {
        return rest.contains('…')
            && !rest.starts_with('(')
            && !rest.starts_with(':')
            && !rest.starts_with("extends ")
            && !rest.starts_with("implements ");
    };
    // A top-level parameter starts at the list or after a comma; constraints and defaults name
    // other types. String literals in defaults may hold any bracket.
    let mut depth = 1usize;
    let mut quote = None;
    let mut escaped = false;
    let mut parameter_start = Some(0);
    for (index, ch) in parameters.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '<' | '(' | '[' | '{' => depth += 1,
            '>' if index > 0 && parameters.as_bytes()[index - 1] == b'=' => {}
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return parameter_start.is_some_and(|start| {
                        generic_parameter_is(&parameters[start..index], name)
                    });
                }
            }
            ',' if depth == 1 => {
                if parameter_start
                    .is_some_and(|start| generic_parameter_is(&parameters[start..index], name))
                {
                    return true;
                }
                parameter_start = Some(index + 1);
            }
            _ => {}
        }
    }
    true
}

/// The declared name of one generic parameter, past the `const`, `in` and `out` modifiers.
fn generic_parameter_is(parameter: &str, name: &str) -> bool {
    parameter
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$'))
        .find(|word| !word.is_empty() && !matches!(*word, "const" | "in" | "out"))
        == Some(name)
}

/// Local indices of `scope` and its enclosing symbols, innermost first.
fn scope_chain(facts: &Facts, scope: Option<u32>) -> impl Iterator<Item = u32> {
    std::iter::successors(scope, |&local| {
        facts
            .symbols
            .get(local as usize)
            .and_then(|symbol| symbol.parent)
    })
}

/// Splits `pkg.Name` or `a::b::Name` at the last separator.
fn split_qualified(name: &str) -> Option<(&str, &str)> {
    // `Rack::MockRequest.new().get` ends at the dot.
    if let Some((qualifier, last)) = rust::split_path(name)
        && !last.contains('.')
    {
        return Some((qualifier, last));
    }
    name.rsplit_once('.')
}

fn is_identifier(text: &str) -> bool {
    // `\App\Row` of PHP is one name.
    if let Some(path) = text.strip_prefix('\\') {
        return path
            .split('\\')
            .all(|part| !part.is_empty() && is_identifier(part));
    }
    // ECMAScript private names read `#name`.
    let text = text.strip_prefix('#').unwrap_or(text);
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
        && !text.starts_with(|ch: char| ch.is_ascii_digit())
}

fn is_julia_nominal_type(name: &str) -> bool {
    let path = name.trim().replace("::", ".");
    !path.is_empty() && path.split('.').all(is_identifier)
}

fn julia_method_accepts(signature: &str, name: &str, arity: usize) -> Option<bool> {
    let (required, total, variadic) = parameter_count_with_keyword_boundary(signature, name, true)?;
    Some((required..=total).contains(&arity) || (variadic && arity + 1 >= required))
}

fn julia_parameter_type<'a>(signature: &'a str, name: &str, position: usize) -> Option<&'a str> {
    let (parameter, current) = julia_parameter(signature, name, position)?;
    julia_parameter_annotation(parameter, position, current)
}

fn julia_parameter_name<'a>(signature: &'a str, name: &str, position: usize) -> Option<&'a str> {
    let (parameter, current) = julia_parameter(signature, name, position)?;
    if current != position && !parameter.trim().ends_with("...") {
        return None;
    }
    let parameter = parameter
        .split_once('=')
        .map_or(parameter, |(head, _)| head)
        .trim();
    let parameter = parameter.strip_suffix("...").unwrap_or(parameter).trim();
    let parameter = parameter
        .split_once("::")
        .map_or(parameter, |(parameter, _)| parameter)
        .trim();
    is_identifier(parameter).then_some(parameter)
}

fn julia_parameter<'a>(
    signature: &'a str,
    name: &str,
    position: usize,
) -> Option<(&'a str, usize)> {
    if signature.contains(" where ") || signature.trim_end().ends_with('…') {
        return None;
    }
    let marker = format!("{JULIA_BASE_MODULE}.{name}(");
    let start = signature.find(&marker)?.checked_add(marker.len())?;
    let tail = &signature[start..];
    let (mut depth, mut quote, mut previous) = (0i32, None, ' ');
    let (mut parameter_start, mut current) = (0, 0usize);
    let mut selected = None;
    for (offset, ch) in tail.char_indices() {
        if let Some(open) = quote {
            if ch == open && previous != '\\' {
                quote = None;
            }
            previous = ch;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            previous = ch;
            continue;
        }
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' if depth == 0 => {
                let parameter = &tail[parameter_start..offset];
                if current == position || (position > current && parameter.trim().ends_with("..."))
                {
                    return Some((parameter, current));
                }
                let (start, end) = selected?;
                return Some((&tail[start..end], position));
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                if current == position {
                    selected = Some((parameter_start, offset));
                }
                current += 1;
                parameter_start = offset + ch.len_utf8();
            }
            ';' if depth == 0 => return None,
            _ => {}
        }
        if depth < 0 {
            return None;
        }
        previous = ch;
    }
    None
}

fn julia_parameter_annotation(parameter: &str, position: usize, current: usize) -> Option<&str> {
    let parameter = parameter.trim();
    if current != position && !parameter.ends_with("...") {
        return None;
    }
    let parameter = parameter
        .split_once('=')
        .map_or(parameter, |(head, _)| head)
        .trim();
    let parameter = parameter.strip_suffix("...").unwrap_or(parameter).trim();
    let (_, type_name) = parameter.rsplit_once("::")?;
    let type_name = type_name.trim();
    is_julia_nominal_type(type_name).then_some(type_name)
}

/// Parameter count of a signature's first parenthesized list.
fn param_count(signature: &str) -> usize {
    let Some(open) = signature.find('(') else {
        return 0;
    };
    count_list(&signature[open + 1..])
}

/// Parameter count of a Go method signature: the list after the receiver.
fn param_count_method(signature: &str) -> usize {
    let Some(open) = signature.find('(') else {
        return 0;
    };
    let rest = &signature[open + 1..];
    let Some(close) = rest.find(')') else {
        return 0;
    };
    let after = &rest[close + 1..];
    let Some(next) = after.find('(') else {
        return 0;
    };
    count_list(&after[next + 1..])
}

fn count_list(text: &str) -> usize {
    let mut depth = 0usize;
    let mut count = 0;
    let mut any = false;
    for ch in text.chars() {
        match ch {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' if depth == 0 => break,
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => count += 1,
            ch if !ch.is_whitespace() => any = true,
            _ => {}
        }
    }
    if any { count + 1 } else { 0 }
}

fn role_file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `path:12` and `path:12-30` cite lines of a file; the file is the reference.
fn strip_line_suffix(text: &str) -> &str {
    match text.rsplit_once(':') {
        Some((path, lines))
            if !path.is_empty()
                && !lines.is_empty()
                && lines.chars().all(|ch| ch.is_ascii_digit() || ch == '-') =>
        {
            path
        }
        _ => text,
    }
}

/// Resolves `.` and `..` segments of a root-relative path.
fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// The callee of a receiver expression that is a single call: `Service()`, `pkg.open(x)`.
fn call_receiver(qualifier: &str) -> Option<&str> {
    let qualifier = qualifier.trim();
    // `(new Store())->open()`, PHP 8.4 `new Store()->open()`: the constructed type.
    let qualifier = qualifier
        .strip_prefix("(new ")
        .and_then(|inner| inner.strip_suffix(')'))
        .or_else(|| qualifier.strip_prefix("new "))
        .or_else(|| qualifier.strip_prefix("const "))
        .map_or(qualifier, str::trim);
    let open = qualifier.find('(')?;
    let callee = &qualifier[..open];
    let rest = &qualifier[open..];
    let balanced_once = chains::closing(rest.as_bytes(), 0, b'(', b')') == Some(rest.len() - 1);
    (balanced_once
        && !callee.is_empty()
        && callee
            .split(['.', ':'])
            .filter(|part| !part.is_empty())
            .all(is_identifier))
    .then_some(callee)
}

/// Standard libraries: external, but not worth listing as dependencies.
fn is_std_external(name: &str) -> bool {
    name.starts_with("std:")
        || matches!(
            name,
            "std"
                | "core"
                | "alloc"
                | "os"
                | "sys"
                | "re"
                | "json"
                | "time"
                | "datetime"
                | "typing"
                | "pathlib"
                | "collections"
                | "itertools"
                | "functools"
                | "subprocess"
                | "logging"
                | "argparse"
                | "dataclasses"
                | "enum"
                | "abc"
                | "io"
                | "math"
                | "random"
                | "shutil"
                | "tempfile"
                | "unittest"
                | "uuid"
                | "hashlib"
                | "base64"
                | "copy"
                | "contextlib"
                | "asyncio"
                | "threading"
                | "socket"
                | "struct"
                | "string"
                | "textwrap"
                | "glob"
                | "inspect"
                | "traceback"
                | "warnings"
                | "pickle"
                | "csv"
                | "urllib"
                | "http"
                | "__future__"
                | "types"
                | "operator"
                | "platform"
                | "signal"
                | "queue"
        )
}

/// Strips generic arguments and pointer marks from an owner name.
fn owner_base(owner: &str) -> &str {
    let owner = owner.trim_start_matches(['*', '&']);
    owner.split(['<', '[']).next().unwrap_or(owner)
}

/// Member names too common across standard libraries to resolve by uniqueness alone.
/// Whether a JavaScript/TypeScript method signature declares `static` among the modifiers before
/// the method name. The name is the occurrence followed by `(` or `<`, so a decorator mentioning
/// the name earlier (`@render() static render()`) does not hide the modifier.
fn static_modifier(signature: &str, name: &str) -> bool {
    let mut search = 0;
    while let Some(offset) = signature[search..].find(name) {
        let start = search + offset;
        let end = start + name.len();
        let before = signature[..start].chars().next_back();
        let after = signature[end..].trim_start().chars().next();
        if before.is_none_or(|ch| ch.is_whitespace() || ch == '*')
            && matches!(after, Some('(' | '<'))
        {
            return signature[..start]
                .split_whitespace()
                .any(|part| part == "static");
        }
        search = end;
    }
    false
}

/// Whether `x!` and `x?` name the same value as `x`.
fn asserts_presence(language: FileType) -> bool {
    use FileType::*;
    matches!(
        language,
        JavaScript | TypeScript | Vue | Svelte | Astro | Kotlin | Swift | Dart | CSharp
    )
}

/// Whether `word` in front of a member selects the superclass of the enclosing class.
fn names_superclass(language: FileType, word: &str) -> bool {
    use FileType::*;
    match language {
        JavaScript | TypeScript | Vue | Svelte | Astro | Java | Kotlin | Scala | Groovy | Swift
        | Dart | Ruby => word == "super",
        CSharp => word == "base",
        VbNet => word.eq_ignore_ascii_case("MyBase"),
        Php => word == "parent",
        _ => false,
    }
}

fn is_common_member(name: &str) -> bool {
    matches!(
        name,
        "get"
            | "set"
            | "len"
            | "size"
            | "push"
            | "pop"
            | "insert"
            | "remove"
            | "append"
            | "add"
            | "map"
            | "filter"
            | "iter"
            | "into_iter"
            | "iter_mut"
            | "collect"
            | "unwrap"
            | "expect"
            | "clone"
            | "to_string"
            | "to_owned"
            | "format"
            | "join"
            | "split"
            | "trim"
            | "contains"
            | "keys"
            | "values"
            | "items"
            | "update"
            | "send"
            | "write"
            | "read"
            | "close"
            | "open"
            | "next"
            | "find"
            | "match"
            | "lock"
            | "run"
            | "start"
            | "stop"
            | "call"
            | "apply"
            | "new"
            | "default"
            | "from"
            | "into"
            | "as_ref"
            | "borrow"
            | "parse"
            | "print"
            | "log"
            | "info"
            | "debug"
            | "error"
            | "warn"
            | "emit"
            | "on"
            | "then"
            | "catch"
            | "resolve"
            | "reject"
            | "toString"
            | "equals"
            | "hashCode"
            | "length"
            | "forEach"
            | "some"
            | "every"
            | "reduce"
            | "slice"
            | "indexOf"
            | "includes"
            | "has"
            | "delete"
            | "clear"
            | "copy"
            | "sort"
            | "reverse"
            | "extend"
            | "lower"
            | "upper"
            | "strip"
            | "encode"
            | "decode"
            | "is_empty"
            | "is_some"
            | "is_none"
            | "ok"
            | "err"
            | "and_then"
            | "or_else"
            | "unwrap_or"
            | "unwrap_or_default"
            | "unwrap_or_else"
            | "map_err"
            | "ok_or"
            | "ok_or_else"
            | "as_str"
            | "to_vec"
            | "entry"
            | "or_insert"
            | "flush"
            | "exec"
            | "query"
            | "fetch"
            | "save"
            | "load"
            | "close_all"
            | "String"
            | "Error"
            | "Errorf"
            | "Printf"
            | "Sprintf"
            | "Println"
            | "Fatal"
            | "Fatalf"
            | "Close"
            | "Write"
            | "Read"
            | "Get"
            | "Set"
            | "Len"
            | "Add"
            | "Do"
            | "Run"
            | "Lock"
            | "Unlock"
            | "Wait"
            | "Done"
            | "Err"
            | "Value"
            | "Next"
            | "Scan"
            // Iterator, slice, map and string adaptors of standard libraries.
            | "skip" | "take" | "rev" | "chain" | "zip" | "enumerate" | "flat_map" | "filter_map"
            | "flatten" | "peekable" | "step_by" | "last" | "first" | "count" | "sum" | "min"
            | "max" | "any" | "all" | "position" | "fold" | "cloned" | "copied" | "nth"
            | "windows" | "chunks" | "sort_by" | "sort_by_key" | "sort_unstable" | "dedup"
            | "retain" | "truncate" | "drain" | "starts_with" | "ends_with" | "replace" | "lines"
            | "chars" | "bytes" | "trim_start" | "trim_end" | "to_lowercase" | "to_uppercase"
            | "split_once" | "rsplit" | "find_map" | "take_while" | "skip_while" | "inspect"
            | "for_each" | "max_by_key" | "min_by_key" | "partition" | "unzip" | "as_slice"
            | "as_bytes" | "as_mut" | "get_mut" | "push_str" | "extend_from_slice" | "is_ok"
            | "is_err" | "unwrap_err" | "map_or" | "map_or_else" | "into_inner" | "with_capacity"
            | "capacity" | "reserve" | "binary_search" | "contains_key" | "values_mut"
            | "or_default" | "or_insert_with" | "and_modify" | "elapsed" | "duration_since"
            | "as_secs" | "Sum" | "Equal" | "Contains" | "HasPrefix" | "HasSuffix" | "TrimSpace"
            | "Split" | "Join" | "Fields" | "Index" | "Replace" | "ToLower" | "ToUpper" | "Bytes"
            | "Unmarshal" | "Marshal" | "Encode" | "Decode" | "Seek" | "Stat" | "Name" | "Size"
            | "Mode" | "IsDir" | "Before" | "After" | "Unix" | "Format" | "Parse" | "Sub"
            | "Since" | "Until" | "Truncate" | "Reset" | "Cancel" | "Kind" | "Type" | "Elem"
            | "Field" | "Method" | "Call" | "Match" | "FindString" | "FindStringSubmatch"
            | "MatchString" | "ReplaceAllString" | "Header" | "Body" | "Status" | "Context"
            // Flag sets.
            | "Bool" | "Int" | "Int64" | "Uint" | "Float64" | "Duration" | "StringVar"
            | "BoolVar" | "IntVar" | "DurationVar" | "Var" | "Args" | "Arg" | "NArg"
    )
}

#[cfg(test)]
pub(crate) mod tests;

/// `word` occurs in `text` between characters that cannot extend an identifier.
fn has_word(text: &str, word: &str) -> bool {
    let extends = |ch: Option<char>| ch.is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
    !word.is_empty()
        && crate::domain::places::places(text, word).any(|(start, _)| {
            !extends(text[..start].chars().next_back())
                && !extends(text[start + word.len()..].chars().next())
        })
}
