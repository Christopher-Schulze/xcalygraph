//! Resolution golden tests: every directory under `tests/fixtures/resolve/` is a small root;
//! its edges are compared with `<case>.edges`. `SILPHSCOPE_BLESS=1` rewrites them; every
//! blessed edge must be checked against the fixture source before commit.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as IoWrite};
use std::path::{Path, PathBuf};

use super::{build, static_modifier, swift_source_identity_matches};
use crate::domain::corpus::FileRecord;
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, Edge, EdgeKind, Graph};
use crate::domain::role::{self, FileFacts};
use crate::extract::extract;
use sha2::{Digest, Sha256};

#[test]
fn qualified_paths_keep_single_colons_and_choose_the_last_separator() -> io::Result<()> {
    for (name, path, qualified) in [
        ("Row", None, None),
        ("a:b", None, None),
        ("a::β::γ", Some(("a::β", "γ")), Some(("a::β", "γ"))),
        ("::", Some(("", "")), Some(("", ""))),
        ("a:::b", Some(("a:", "b")), Some(("a:", "b"))),
        ("a::b.c", Some(("a", "b.c")), Some(("a::b", "c"))),
        ("a.b::c", Some(("a.b", "c")), Some(("a.b", "c"))),
    ] {
        assert_eq!(super::rust::split_path(name), path, "{name}");
        assert_eq!(super::split_qualified(name), qualified, "{name}");
    }
    Ok(())
}

mod binding_scope;
mod occurrences;
mod precision_tools;
mod source_sites;

thread_local! {
    /// The resolved edges of the next build on this thread, before they are grouped.
    static RESOLVED: std::cell::RefCell<Option<Vec<Edge>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn record_resolved(graph: &Graph, edges: &[Edge]) {
    RESOLVED.with_borrow_mut(|kept| {
        if let Some(kept) = kept {
            kept.extend_from_slice(edges);
        }
    });
    if let Some(path) = std::env::var_os("SILPHSCOPE_DUMP_RESOLVED") {
        let result = precision_tools::write_edges(graph, edges, Path::new(&path));
        assert!(result.is_ok(), "resolved edge dump failed: {result:?}");
    }
}

fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(&path, root, out)?;
        } else {
            let relative = path.strip_prefix(root).map_err(std::io::Error::other)?;
            out.push((
                relative.to_string_lossy().replace('\\', "/"),
                fs::read(&path)?,
            ));
        }
    }
    Ok(())
}

pub fn graph_of(root: &Path) -> std::io::Result<Graph> {
    Ok(graph_from_sources(&read_sources(root)?))
}

fn read_sources(root: &Path) -> io::Result<Vec<(String, Vec<u8>)>> {
    let mut sources = Vec::new();
    walk(root, root, &mut sources)?;
    sources.sort();
    Ok(sources)
}

fn graph_from_sources(sources: &[(String, Vec<u8>)]) -> Graph {
    let mut files = Vec::with_capacity(sources.len());
    let mut facts = Vec::with_capacity(sources.len());
    for (path, content) in sources {
        let classification = role::classify(&FileFacts {
            path,
            size: content.len() as u64,
            content: Some(content),
            cpp_sibling: false,
        });
        let record = FileRecord {
            path: path.clone(),
            size: content.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: classification.role,
            file_type: classification.file_type,
        };
        facts.push(
            record
                .role
                .is_extracted()
                .then(|| Box::new(extract(&record, content))),
        );
        files.push(record);
    }
    build(&files, facts)
}

pub fn render(graph: &Graph) -> String {
    let name = |node: u32| -> String {
        let symbols = graph.symbols.len() as u32;
        if node < symbols {
            graph.symbols[node as usize].qualified.to_string()
        } else {
            format!("file:{}", graph.files[(node - symbols) as usize].path)
        }
    };
    let mut lines: Vec<String> = graph
        .edges
        .iter()
        .map(|edge| {
            let mark = if edge.confidence == Confidence::Inferred {
                "?"
            } else {
                ""
            };
            format!(
                "{} -{}{}-> {} @{}",
                name(edge.source),
                edge.kind.id(),
                mark,
                name(edge.target),
                edge.line
            )
        })
        .collect();
    lines.sort();
    let mut out = lines.join("\n");
    out.push('\n');
    for file in &graph.files {
        if file.ambiguous > 0 {
            let _ = writeln!(out, "ambiguous {} {}", file.path, file.ambiguous);
        }
        if file.entry {
            let _ = writeln!(out, "entry {}", file.path);
        }
    }
    for external in &graph.externals {
        let _ = writeln!(
            out,
            "ext {} {} {}",
            graph.modules[external.module as usize].name, external.name, external.uses
        );
    }
    out
}

fn cases() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve");
    let mut cases: Vec<PathBuf> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    cases.sort();
    cases
}

#[test]
fn golden_edges_match() -> Result<(), Box<dyn std::error::Error>> {
    let bless = std::env::var_os("SILPHSCOPE_BLESS").is_some();
    let mut failures = Vec::new();
    let all = cases();
    assert!(!all.is_empty(), "no resolution fixtures");
    let mut checked = 0;
    for case in all {
        let graph = graph_of(&case)?;
        let fixture = case
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("invalid fixture name"))?;
        checked += source_sites::check(fixture, &graph)?;
        let actual = render(&graph);
        let golden = PathBuf::from(format!("{}.edges", case.display()));
        if bless {
            fs::write(&golden, &actual)?;
            continue;
        }
        let expected = fs::read_to_string(&golden).unwrap_or_default();
        if expected != actual {
            failures.push(format!(
                "{}\n--- expected\n{expected}--- actual\n{actual}",
                case.display()
            ));
        }
    }
    assert_eq!(checked, 15, "missing source obligations");
    assert!(
        failures.is_empty(),
        "golden mismatches:\n{}",
        failures.join("\n")
    );
    Ok(())
}

/// `//= first second` behind a line names the lines that its calls go to, each of which ends with
/// `//@first`: the golden files do not tell overloads apart.
#[cfg(all(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-julia",
    feature = "lang-swift"
))]
#[test]
fn marked_calls_go_to_their_overloads() -> Result<(), Box<dyn std::error::Error>> {
    for (name, least) in [
        ("csharp-made-and-received", 130),
        ("swift-app-folders", 85),
        ("dart-exports-and-extensions", 100),
        ("cpp-chosen-overloads", 80),
        ("c-platform-forms", 8),
        ("java-nested-and-generic", 60),
        ("rust-operators-and-paths", 20),
        ("rust-macros-and-bounds", 55),
        ("shell-loaded-scripts", 12),
        ("ts-expected-objects", 34),
    ] {
        check_marks(name, least)?;
    }
    Ok(())
}

/// A package shows hundreds of libraries through one export; each name of them is visible, however
/// far behind it stands.
#[cfg(feature = "lang-dart")]
#[test]
fn names_behind_many_exports_stay_visible() {
    const LIBRARIES: usize = 200;
    let mut sources = vec![("pubspec.yaml".to_owned(), b"name: shop\n".to_vec())];
    let exports = (0..LIBRARIES).map(|at| format!("export 'src/l{at}.dart';\n"));
    sources.push((
        "lib/shop.dart".to_owned(),
        exports.collect::<String>().into_bytes(),
    ));
    for at in 0..LIBRARIES {
        let text = format!("void sell{at}() {{}}\nclass Row{at} {{}}\n");
        sources.push((format!("lib/src/l{at}.dart"), text.into_bytes()));
        // Another package has every name again.
        sources.push((
            format!("other/l{at}.dart"),
            format!("void sell{at}() {{}}\n").into_bytes(),
        ));
    }
    let last = LIBRARIES - 1;
    let caller = format!(
        "import 'package:shop/shop.dart';\nvoid run() {{ sell0(); sell{last}(); Row{last}(); }}\n"
    );
    sources.push(("test/run.dart".to_owned(), caller.into_bytes()));
    sources.sort();
    let graph = graph_from_sources(&sources);
    let path = |symbol: u32| {
        let symbol = &graph.symbols[symbol as usize];
        graph.files[symbol.file as usize].path.as_str()
    };
    let calls = graph.edges.iter().filter(|edge| {
        matches!(edge.kind, EdgeKind::Calls | EdgeKind::Tests)
            && (edge.source as usize) < graph.symbols.len()
    });
    let mut called: Vec<&str> = calls
        .filter(|edge| path(edge.source) == "test/run.dart")
        .map(|edge| path(edge.target))
        .collect();
    called.sort_unstable();
    let last = format!("lib/src/l{last}.dart");
    assert_eq!(called, ["lib/src/l0.dart", last.as_str(), last.as_str()]);
}

/// Every line with `//= labels` calls what the lines with `//@label` declare and nothing else.
#[cfg(all(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-julia",
    feature = "lang-swift"
))]
fn check_marks(name: &str, least: usize) -> Result<(), Box<dyn std::error::Error>> {
    let case = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/resolve")
        .join(name);
    let graph = graph_of(&case)?;
    let (mut labels, mut marks) = (BTreeMap::new(), Vec::new());
    for (path, content) in read_sources(&case)? {
        for (at, text) in String::from_utf8(content)?.lines().enumerate() {
            let line = at as u32 + 1;
            if let Some((_, label)) = text.split_once("//@").or(text.split_once("#@")) {
                labels.insert(label.trim().to_owned(), (path.clone(), line));
            }
            if let Some((_, wanted)) = text.split_once("//= ").or(text.split_once("# = ")) {
                let wanted: Vec<String> = wanted.split_whitespace().map(str::to_owned).collect();
                marks.push((path.clone(), line, wanted));
            }
        }
    }
    assert!(marks.len() >= least, "{} marks", marks.len());
    let place = |symbol: u32| {
        let symbol = &graph.symbols[symbol as usize];
        (graph.files[symbol.file as usize].path.clone(), symbol.line)
    };
    let mut wrong = Vec::new();
    for (path, line, wanted) in marks {
        let wanted: Vec<_> = wanted
            .iter()
            .map(|label| labels.get(label).ok_or(format!("no line has {label}")))
            .collect::<Result<_, _>>()?;
        let calls = graph.edges.iter().filter(|edge| {
            let source = graph.symbols.get(edge.source as usize);
            matches!(edge.kind, EdgeKind::Calls | EdgeKind::Tests)
                && source.is_some_and(|source| {
                    graph.files[source.file as usize].path == path
                        && (source.line..=source.end_line).contains(&line)
                })
        });
        let calls: Vec<_> = calls.map(|edge| (edge.line, place(edge.target))).collect();
        for wanted in &wanted {
            // The graph keeps one line of a caller for each target.
            if !calls.iter().any(|(_, target)| target == *wanted) {
                wrong.push(format!("{path}:{line} misses {wanted:?}"));
            }
        }
        for (_, target) in calls.iter().filter(|(at, _)| *at == line) {
            if !wanted.contains(&target) {
                wrong.push(format!("{path}:{line} has {target:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn derived_bytes_are_identical_across_thread_counts() -> Result<(), Box<dyn std::error::Error>> {
    let single = rayon::ThreadPoolBuilder::new().num_threads(1).build()?;
    let parallel = rayon::ThreadPoolBuilder::new().num_threads(8).build()?;
    let all = cases();
    assert!(!all.is_empty(), "no resolution fixtures");
    for case in all {
        let sources = read_sources(&case)?;
        let image = || {
            crate::infra::store::derived::build_image(
                graph_from_sources(&sources),
                &[],
                &[],
                &[],
                None,
                |sections| {
                    crate::infra::store::container::build(
                        crate::infra::store::container::Kind::Image,
                        sections,
                    )
                },
            )
        };
        assert!(
            single.install(image) == parallel.install(image),
            "derived image differs between 1 and 8 threads for {}",
            case.display()
        );
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct NodeLocation<'a> {
    node: u32,
    file: u32,
    path: &'a str,
    line: u32,
    name: &'a str,
    signature: &'a str,
    language: &'a str,
    node_kind: &'static str,
}

fn node_location(graph: &Graph, node: u32) -> Option<NodeLocation<'_>> {
    let symbol_count = graph.symbols.len() as u32;
    if node < symbol_count {
        let symbol = graph.symbols.get(node as usize)?;
        let file = graph.files.get(symbol.file as usize)?;
        Some(NodeLocation {
            node,
            file: symbol.file,
            path: &file.path,
            line: symbol.line,
            name: &symbol.qualified,
            signature: &symbol.signature,
            language: file.file_type.map_or("unknown", FileType::id),
            node_kind: "symbol",
        })
    } else {
        let file_index = node.checked_sub(symbol_count)?;
        let file = graph.files.get(file_index as usize)?;
        Some(NodeLocation {
            node,
            file: file_index,
            path: &file.path,
            line: 1,
            name: &file.path,
            signature: "",
            language: file.file_type.map_or("unknown", FileType::id),
            node_kind: "file",
        })
    }
}

#[test]
fn javascript_default_object_calls_follow_exposed_bindings() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("js-default-alias")?;
    root.write(
        "service.mjs",
        "function send() {}\nfunction deliver() {}\nfunction localOnly() {}\nexport default { deliver: send, send };\n",
    )?;
    root.write(
        "spread.js",
        "function send() {}\nfunction deliver() {}\nexport default { deliver: send, ...external };\n",
    )?;
    root.write(
        "use.js",
        r#"import client from './service.mjs'
import other from './spread.js'
function invoke() {
  client.deliver()
}
function direct() { client.send()
  client.localOnly()
  other.deliver()
}
function shadow(client) { client.deliver() }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls).then_some((
                edge.line,
                target.name.as_str(),
                edge.confidence,
            ))
        })
        .collect();
    calls.sort_unstable_by_key(|row| row.0);
    assert_eq!(
        calls,
        [
            (4, "send", Confidence::Inferred),
            (6, "send", Confidence::Exact)
        ]
    );
    Ok(())
}

#[test]
fn javascript_default_object_respects_property_order_and_namespace() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("js-default-order")?;
    root.write(
        "service.js",
        "function old() {}\nfunction send() {}\nfunction deliver() {}\nexport function reset() {}\nexport default { deliver: old, ...other, deliver: send, enabled: true };\n",
    )?;
    root.write(
        "use.js",
        r#"import client, * as service from './service.js'
function invoke() { client.deliver() }
function absent() { service.deliver() }
function named() { service.reset() }
function nested() { return [1].map(client => client.deliver()) }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls).then_some((
                edge.line,
                target.name.as_str(),
                edge.confidence,
            ))
        })
        .collect();
    calls.sort_unstable_by_key(|row| row.0);
    assert_eq!(
        calls,
        [
            (2, "send", Confidence::Inferred),
            (4, "reset", Confidence::Exact)
        ]
    );
    Ok(())
}

#[test]
fn javascript_unknown_receiver_reaches_imported_methods_only_as_inferred() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("javascript-unknown-render")?;
    fs::write(
        root.path().join("index.js"),
        "var GithubView = require('./github-view');\n\
         var app = {};\n\
         app.get('/', function (req, res) {\n\
           res.render('page.md');\n\
         });\n",
    )?;
    fs::write(
        root.path().join("github-view.js"),
        "function GithubView(name) {}\n\
         GithubView.prototype.render = function render(options, callback) {};\n\
         module.exports = GithubView;\n",
    )?;
    let graph = graph_of(root.path())?;
    // `res` has no receiver evidence: the unique method among imported modules is a candidate
    // (inferred, `?`), never exact, so `--exact` drops it.
    let render_edges: Vec<Confidence> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.kind == EdgeKind::Calls
                && node_location(&graph, edge.source)
                    .is_some_and(|source| source.path == "index.js")
                && node_location(&graph, edge.target).is_some_and(|target| {
                    target.path == "github-view.js" && target.name.ends_with(".GithubView.render")
                })
        })
        .map(|edge| edge.confidence)
        .collect();
    assert_eq!(
        render_edges,
        [Confidence::Inferred],
        "expected one inferred candidate edge in fixture:\n{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn javascript_and_typescript_class_calls_select_static_methods() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("javascript-static-instance-methods")?;
    fs::write(
        root.path().join("index.js"),
        "import { HeaderBag } from './headers.js';\n\
         HeaderBag.concat({}, {});\n",
    )?;
    fs::write(
        root.path().join("headers.js"),
        "export class HeaderBag {\n\
           static concat(first, ...targets) { return first; }\n\
           concat(...targets) { return this.constructor.concat(this, ...targets); }\n\
           callInstance() { this.concat({}); }\n\
         }\n",
    )?;
    fs::write(
        root.path().join("index.ts"),
        "import { TypedHeaderBag } from './typed-headers';\n\
         TypedHeaderBag.concat({}, {});\n\
         function useInstance(headerBag: TypedHeaderBag) {\n\
           headerBag.concat({});\n\
         }\n",
    )?;
    fs::write(
        root.path().join("typed-headers.ts"),
        "export class TypedHeaderBag {\n\
           static concat(first: object, ...targets: object[]) { return first; }\n\
           concat(...targets: object[]) { return this.constructor.concat(this, ...targets); }\n\
           callInstance() { this.concat({}); }\n\
         }\n",
    )?;
    let graph = graph_of(root.path())?;
    let target_lines = |source_path: &str, target_path: &str, source_line: u32| {
        let mut targets: Vec<u32> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == source_line)
            .filter_map(|edge| {
                let source = node_location(&graph, edge.source)?;
                let target = node_location(&graph, edge.target)?;
                (source.path == source_path && target.path == target_path).then_some(target.line)
            })
            .collect();
        targets.sort_unstable();
        targets
    };
    assert_eq!(
        target_lines("index.js", "headers.js", 2),
        vec![2],
        "JavaScript class call must select only the static method:\n{}",
        render(&graph)
    );
    assert_eq!(
        target_lines("index.ts", "typed-headers.ts", 2),
        vec![2],
        "TypeScript class call must select only the static method:\n{}",
        render(&graph)
    );
    assert_eq!(
        target_lines("headers.js", "headers.js", 4),
        vec![3],
        "JavaScript instance call must keep its instance method target:\n{}",
        render(&graph)
    );
    assert_eq!(
        target_lines("typed-headers.ts", "typed-headers.ts", 4),
        vec![3],
        "TypeScript instance call must keep its instance method target:\n{}",
        render(&graph)
    );
    assert_eq!(
        target_lines("index.ts", "typed-headers.ts", 4),
        vec![3],
        "TypeScript typed receiver must select only its instance method:\n{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn typescript_string_match_does_not_fall_back_to_router_match() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("typescript-string-match")?;
    fs::write(
        root.path().join("index.ts"),
        "import type { Router } from './router';\n\
         import { METHOD_NAME_ALL } from './router';\n\
         declare const router: Router;\n\
         router.match(METHOD_NAME_ALL, '/');\n\
         class Node {\n\
           search(restPathString: string): void {\n\
             const matcher = /x/;\n\
             const m = matcher.exec(restPathString);\n\
             if (m) m[0].match(/\\//g);\n\
           }\n\
         }\n",
    )?;
    fs::write(
        root.path().join("router.ts"),
        "export const METHOD_NAME_ALL = 'ALL' as const;\n\
         export interface Router {\n\
           match(method: string, path: string): boolean;\n\
         }\n",
    )?;
    let graph = graph_of(root.path())?;
    let targets_at = |line| {
        let mut targets: Vec<u32> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == line)
            .filter_map(|edge| {
                let source = node_location(&graph, edge.source)?;
                let target = node_location(&graph, edge.target)?;
                (source.path == "index.ts" && target.path == "router.ts").then_some(target.line)
            })
            .collect();
        targets.sort_unstable();
        targets
    };
    assert_eq!(
        targets_at(4),
        vec![3],
        "typed router call must keep its imported interface target:\n{}",
        render(&graph)
    );
    assert_eq!(
        targets_at(9),
        Vec::<u32>::new(),
        "String.match must not target the unrelated Router method:\n{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn python_receivers_flow_through_packages_context_managers_and_properties() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-receivers")?;
    fs::create_dir_all(root.path().join("pkg"))?;
    fs::write(root.path().join("pkg/__init__.py"), "from ._m import *\n")?;
    fs::write(
        root.path().join("pkg/_m.py"),
        "from typing import Self\n\nclass Url:\n    def path(self):\n        return 1\n\n\
         class Foo:\n    def __enter__(self) -> Self:\n        return self\n\n\
         \x20   def __exit__(self, kind, value, trace):\n        return False\n\n\
         \x20   def run(self) -> Url:\n        return Url()\n\n\
         \x20   @property\n    def url(self) -> Url:\n        return Url()\n",
    )?;
    fs::write(
        root.path().join("use.py"),
        "import pkg\n\n\
         def with_block():\n    with pkg.Foo() as f:\n        f.run()\n\n\
         def assigned():\n    g = pkg.Foo()\n    g.run()\n\n\
         def chained():\n    g = pkg.Foo()\n    g.run().path()\n\n\
         def through_property():\n    g = pkg.Foo()\n    g.url.path()\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    for expected in [
        "use.with_block -> pkg._m.Foo.run",
        "use.assigned -> pkg._m.Foo.run",
        "use.chained -> pkg._m.Url.path",
        "use.through_property -> pkg._m.Url.path",
    ] {
        assert!(
            text.lines().any(|line| {
                let (source, target) = expected.split_once(" -> ").unwrap_or((expected, ""));
                line.contains(source) && line.contains(target)
            }),
            "{expected}\n{text}"
        );
    }
    Ok(())
}

#[test]
fn python_field_guards_expire_on_writes_and_scope_exit() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-field-guard")?;
    fs::write(
        root.path().join("guard.py"),
        r#"class Reader:
    def read(self): pass
class Decoy:
    def read(self): pass
class Client:
    def consume(self):
        self.stream.read()
        if not isinstance(self.stream, Reader):
            raise TypeError()
        self.stream.read()
    def unrelated(self):
        self.stream.read()
    def writes(self):
        if not isinstance(self.stream, Reader):
            return
        self.stream = unknown()
        self.stream.read()
    def continues(self):
        if not isinstance(self.stream, Reader):
            pass
        self.stream.read()
    def branch(self, active):
        if active:
            if not isinstance(self.stream, Reader):
                raise TypeError()
        self.stream.read()
    def shadow(self, isinstance):
        if not isinstance(self.stream, Reader):
            raise TypeError()
        self.stream.read()
"#,
    )?;
    let text = render(&graph_of(root.path())?);
    let edges: Vec<_> = text
        .lines()
        .filter(|line| line.contains(".read @"))
        .collect();
    assert_eq!(
        edges,
        ["guard.Client.consume -calls?-> guard.Reader.read @10"],
        "{text}"
    );
    Ok(())
}

#[test]
fn python_field_dispatch_requires_consistent_writes() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-field-dispatch")?;
    fs::write(
        root.path().join("stream.py"),
        r#"class Base:
    def read(self): pass
class Detached(Base):
    def read(self): pass
class Other(Base):
    def read(self): pass
class Request:
    def __init__(self, stream):
        self.stream = stream
    def restore(self):
        self.stream = Detached()
class Mixed:
    def __init__(self):
        self.stream = Detached()
    def change(self):
        self.stream = Other()
    def restore(self):
        self.stream = Detached()
class Stable:
    def __init__(self):
        self.stream = Detached()
    def restore(self):
        self.stream = Detached()
def maybe(req: Request):
    assert isinstance(req.stream, Base)
    req.stream.read()
def mixed(req: Mixed):
    req.stream.read()
def stable(req: Stable):
    req.stream.read()
def direct():
    detached = Detached()
    detached.read()
"#,
    )?;
    let text = render(&graph_of(root.path())?);
    for caller in ["maybe", "mixed", "stable", "direct"] {
        let prefix = format!("stream.{caller} ");
        let edges: Vec<_> = text
            .lines()
            .filter_map(|line| line.split_once(" @").map(|(edge, _)| edge))
            .filter(|edge| edge.starts_with(&prefix) && edge.ends_with(".read"))
            .collect();
        // The check names the base class; two different writes leave two possible targets.
        let expected: &[&str] = match caller {
            "maybe" => &["-calls?-> stream.Base.read"],
            "mixed" => &[
                "-calls?-> stream.Detached.read",
                "-calls?-> stream.Other.read",
            ],
            _ => &["-calls-> stream.Detached.read"],
        };
        let expected: Vec<_> = expected
            .iter()
            .map(|edge| format!("{prefix}{edge}"))
            .collect();
        assert_eq!(edges, expected, "{text}");
    }
    Ok(())
}

#[test]
fn python_value_reads_flow_through_call_results() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-value-flow")?;
    fs::write(
        root.path().join("use.py"),
        "class Resp:\n    def text(self):\n        return 1\n\n\
         class Decoy:\n    def text(self):\n        return 2\n\n\
         def make() -> Resp:\n    return Resp()\n\n\
         class Client:\n    def get(self) -> Resp:\n        return Resp()\n\n\
         def plain():\n    r = make()\n    return r.text\n\n\
         def method():\n    c = Client()\n    r = c.get()\n    return r.text\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    for expected in [
        "use.plain -uses?-> use.Resp.text",
        "use.method -uses?-> use.Resp.text",
    ] {
        assert!(
            text.lines().any(|line| line.contains(expected)),
            "{expected}\n{text}"
        );
    }
    assert!(
        !text.lines().any(|line| line.contains("use.Decoy.text")),
        "decoy must not match\n{text}"
    );
    Ok(())
}

#[test]
fn python_properties_follow_the_access_operation() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-property-roles")?;
    fs::write(
        root.path().join("roles.py"),
        "class Box:
    @property
    def value(self):
        return self._value
    @value.setter
    def value(self, item):
        self._value = item
    @value.deleter
    def value(self):
        del self._value

class Child(Box):
    pass

class ReadOnly:
    @property
    def value(self):
        return 1

class NoSetter:
    @property
    def value(self):
        return 1
    @value.deleter
    def value(self):
        del self._value

class NoDelete:
    @property
    def value(self):
        return 1
    @value.setter
    def value(self, item):
        self._value = item

def read(box: Box):
    return box.value

def write(box: Box):
    box.value = 2

def remove(box: Box):
    del box.value

def modify(box: Box):
    box.value += 3

def unpack(box: Child):
    key, (box.value, _) = (1, (box.value, 2))

def missing_setter(box: NoSetter):
    box.value = 0

def missing_delete(box: NoDelete):
    del box.value

def no_write(box: ReadOnly):
    box.value = 0

def no_delete(box: ReadOnly):
    del box.value

class WriteOnly:
    value = property()
    @value.setter
    def value(self, item):
        self._value = item

class DeleteOnly:
    value = property()
    @value.deleter
    def value(self):
        del self._value

def set_only(box: WriteOnly):
    box.value = 2

def del_only(box: DeleteOnly):
    del box.value

def invalid_read(box: WriteOnly):
    return box.value

def invalid_set(box: DeleteOnly):
    box.value = 1
",
    )?;
    let graph = graph_of(root.path())?;
    let mut actual = Vec::new();
    for edge in &graph.edges {
        let (Some(source), Some(target)) = (
            graph.symbols.get(edge.source as usize),
            graph.symbols.get(edge.target as usize),
        ) else {
            continue;
        };
        if target.name == "value" && source.name != "value" {
            assert_eq!(edge.kind, EdgeKind::Uses);
            assert_eq!(edge.confidence, Confidence::Exact);
            actual.push((source.name.as_str(), target.line));
        }
    }
    actual.sort_unstable();
    assert_eq!(
        actual,
        [
            ("del_only", 72),
            ("modify", 3),
            ("modify", 6),
            ("read", 3),
            ("remove", 9),
            ("set_only", 66),
            ("unpack", 3),
            ("unpack", 6),
            ("write", 6),
        ],
        "{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn python_self_nested_class_calls_resolve_to_the_nested_class() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-nested-class")?;
    fs::write(
        root.path().join("use.py"),
        concat!(
            "class Outer:\n",
            "    class Inner:\n",
            "        def ping(self):\n",
            "            return 1\n",
            "    def make(self):\n",
            "        return self.Inner().ping()\n",
            "    def make_missing(self):\n",
            "        return self.Missing().ping()\n",
            "class Decoy:\n",
            "    class Inner:\n",
            "        def ping(self):\n",
            "            return 2\n",
            "def make_outer():\n",
            "    return Outer.Inner().ping()\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    for expected in [
        "use.Outer.make -calls-> use.Outer.Inner",
        "use.make_outer -calls-> use.Outer.Inner",
        "use.Outer.make -calls?-> use.Outer.Inner.ping",
        "use.make_outer -calls?-> use.Outer.Inner.ping",
    ] {
        assert!(
            text.lines().any(|line| line.contains(expected)),
            "{expected}\n{text}"
        );
    }
    assert!(
        !text.contains("-> use.Decoy.Inner"),
        "a different owner must not supply the constructor or its methods\n{text}"
    );
    assert!(
        !text.lines().any(|line| line.contains("make_missing")),
        "missing nested class must not resolve\n{text}"
    );
    Ok(())
}

#[test]
fn c_nested_pointer_declarators_resolve_calls() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("c-nested-pointers")?;
    fs::write(
        root.path().join("a.c"),
        concat!(
            "typedef int **IntPtr;\n",
            "struct Holder { int **values; };\n",
            "static int **getgclist(int *o) { return 0; }\n",
            "int main(void) {\n",
            "  int **p = getgclist(0);\n",
            "  return p != 0;\n",
            "}\n",
            "int café;\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|line| line.contains("a.main -calls-> a.getgclist")),
        "double-pointer function must resolve:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_fixture_test_body_calls_fixture_methods() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-fixture-test")?;
    fs::write(
        root.path().join("fixture.hpp"),
        concat!(
            "class Fixture {\n",
            " public:\n",
            "  void Method();\n",
            "  int **Rows();\n",
            "};\n",
            "class Decoy {\n",
            " public:\n",
            "  void Method();\n",
            "};\n",
        ),
    )?;
    fs::write(
        root.path().join("fixture.cpp"),
        concat!(
            "#include \"fixture.hpp\"\n",
            "void Fixture::Method() {}\n",
            "int **Fixture::Rows() { return 0; }\n",
            "void Decoy::Method() {}\n",
        ),
    )?;
    fs::write(
        root.path().join("fixture_test.cc"),
        concat!(
            "#include <gtest/gtest.h>\n",
            "#include \"fixture.hpp\"\n",
            "TEST_F(Fixture, DoesThing) {\n",
            "    Method();\n",
            "    Rows();\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let method = targets_at(&graph, "TEST_F", 4, crate::domain::graph::EdgeKind::Tests);
    assert_eq!(
        method.len(),
        1,
        "TEST_F body call must select the fixture method: {method:?}"
    );
    assert!(method[0].1.contains("Method()"), "{method:?}");
    assert_eq!(method[0].0, Confidence::Exact);
    assert!(
        !method[0].1.contains("Decoy"),
        "decoy fixture must not be selected: {method:?}"
    );
    let rows = targets_at(&graph, "TEST_F", 5, crate::domain::graph::EdgeKind::Tests);
    assert_eq!(
        rows.len(),
        1,
        "TEST_F body call to a nested-pointer method must resolve: {rows:?}"
    );
    assert!(rows[0].1.contains("Rows()"), "{rows:?}");
    Ok(())
}

#[test]
fn cpp_nested_types_do_not_shadow_top_level_types() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-nested-type-shadow")?;
    fs::write(
        root.path().join("iter.hpp"),
        concat!(
            "class Iterator {\n",
            " public:\n",
            "  virtual bool Valid() = 0;\n",
            "};\n",
            "class SkipList {\n",
            " public:\n",
            "  class Iterator {\n",
            "   public:\n",
            "    bool Valid();\n",
            "  };\n",
            "  void Use();\n",
            "};\n",
        ),
    )?;
    fs::write(
        root.path().join("use.cc"),
        concat!(
            "#include \"iter.hpp\"\n",
            "void check(Iterator* it) { it->Valid(); }\n",
            "void SkipList::Use() { Iterator nested; nested.Valid(); }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let targets = targets_at(&graph, "check", 2, EdgeKind::Calls);
    assert_eq!(
        targets.len(),
        1,
        "unqualified Iterator must select the top-level class: {targets:?}"
    );
    assert!(
        targets[0].1.contains("virtual bool Valid"),
        "nested class method must not shadow the top-level type: {targets:?}"
    );
    let nested = targets_at(&graph, "Use", 3, EdgeKind::Calls);
    assert!(
        nested
            .iter()
            .any(|(_, signature)| signature == "bool Valid()"),
        "a method of the nested class still sees its nested type: {nested:?}"
    );
    Ok(())
}

#[test]
fn cpp_constructor_calls_target_class_symbols() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-constructor-target")?;
    fs::write(
        root.path().join("engine.hpp"),
        concat!(
            "class Engine {\n",
            " public:\n",
            "  explicit Engine(int x);\n",
            "};\n",
        ),
    )?;
    fs::write(
        root.path().join("engine.cc"),
        concat!(
            "#include \"engine.hpp\"\n",
            "Engine::Engine(int x) {}\n",
            "void make() { Engine* e = new Engine(1); }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == 3)
        .filter_map(|edge| graph.symbols.get(edge.target as usize))
        .filter(|target| target.name == "Engine")
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "new Engine must call the Engine class symbol: {calls:?}"
    );
    assert_eq!(calls[0].kind, crate::domain::facts::SymKind::Class);
    Ok(())
}

#[test]
fn cpp_nested_type_alias_member_chains_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-nested-alias")?;
    root.write(
        "alias.hpp",
        concat!(
            "class SkipList {\n",
            " public:\n",
            "  SkipList& operator=(const SkipList&) = delete;\n",
            "  class Iterator {\n",
            "   public:\n",
            "    void Valid() const;\n",
            "  };\n",
            "};\n",
            "void SkipList::Iterator::Valid() const {}\n",
            "class MemTable {\n",
            " public:\n",
            "  typedef SkipList Table;\n",
            "};\n",
        ),
    )?;
    root.write(
        "main.cc",
        concat!(
            "#include \"alias.hpp\"\n",
            "void use(MemTable::Table::Iterator& it) { it.Valid(); }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|line| line.contains("use -calls") && line.contains("Iterator::Valid")),
        "nested alias chain must resolve:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_template_alias_method_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-template-alias")?;
    root.write(
        "alias.hpp",
        concat!(
            "template <typename T>\n",
            "class SkipList {\n",
            " public:\n",
            "  SkipList& operator=(const SkipList&) = delete;\n",
            "  void Insert(T value);\n",
            "};\n",
            "template <typename T>\n",
            "void SkipList<T>::Insert(T value) {}\n",
            "class MemTable {\n",
            " public:\n",
            "  typedef SkipList<int> Table;\n",
            "  Table table_;\n",
            "  void add(int x) { table_.Insert(x); }\n",
            "};\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|line| line.contains("MemTable::add -calls")
                && line.contains("SkipList<T>::Insert")),
        "template alias method must resolve:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_transitive_header_field_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-transitive-header")?;
    root.write(
        "port_stdcxx.hpp",
        concat!(
            "namespace port {\n",
            "class LOCKABLE Mutex {\n",
            " public:\n",
            "  void Lock() EXCLUSIVE_LOCK_FUNCTION() {}\n",
            "};\n",
            "}\n",
        ),
    )?;
    root.write(
        "port.hpp",
        concat!(
            "#if defined(LEVELDB_PLATFORM_POSIX)\n",
            "#include \"port_stdcxx.hpp\"\n",
            "#endif\n",
        ),
    )?;
    root.write(
        "db.hpp",
        concat!(
            "#include \"port.hpp\"\n",
            "struct Db {\n",
            "  port::Mutex mutex_;\n",
            "  void f() { mutex_.Lock(); }\n",
            "};\n",
        ),
    )?;
    root.write("main.cc", "#include \"db.hpp\"\n")?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|line| line.contains("Db::f -calls") && line.contains("Mutex::Lock")),
        "transitive header field type must resolve:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_call_result_member_chains_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-call-result-chain")?;
    root.write(
        "chain.hpp",
        concat!(
            "struct Version;\n",
            "class VersionSet;\n",
            "class Version {\n",
            " public:\n",
            "  Version& operator=(const Version&) = delete;\n",
            "  int read() const { return 1; }\n",
            "};\n",
            "class VersionSet {\n",
            " public:\n",
            "  // Return the current version.\n",
            "  Version* current() const { return nullptr; }\n",
            "};\n",
            "struct Edit {\n",
            "  void RemoveFile() {}\n",
            "};\n",
            "struct Compaction {\n",
            "  Edit* edit() { return nullptr; }\n",
            "};\n",
            "struct Db {\n",
            "  VersionSet* const versions_ GUARDED_BY(mutex_);\n",
            "  int read() const;\n",
            "};\n",
            "inline int operator+(int a, int b) { return a + b; }\n",
        ),
    )?;
    root.write(
        "main.cc",
        concat!(
            "#include \"chain.hpp\"\n",
            "int Db::read() const {\n",
            "  if (versions_->current()->read()) return 1;\n",
            "  return 0;\n",
            "}\n",
            "int use(Compaction* c) {\n",
            "  c->edit()->RemoveFile();\n",
            "  return c->edit()->RemoveFile(), 0;\n",
            "}\n",
            "int read(const Db& db) {\n",
            "  return db.read();\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    for expected in [
        // Every step has a declared result, so the target is certain.
        "use -calls-> chain::Edit::RemoveFile",
        "main::Db::read -calls-> chain::Version::read",
    ] {
        assert!(
            text.lines().any(|line| line.contains(expected)),
            "{expected}\n{text}"
        );
    }
    Ok(())
}

#[test]
fn cpp_comparison_operator_calls_resolve_to_the_member() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-operator-compare")?;
    root.write(
        "box.hpp",
        concat!(
            "struct Box {\n",
            "};\n",
            "inline bool operator==(const Box& x, const Box& y) { return true; }\n",
            "inline bool operator!=(const Box& x, const Box& y) { return false; }\n",
        ),
    )?;
    root.write(
        "main.cc",
        concat!(
            "#include \"box.hpp\"\n",
            "bool same(const Box& a, const Box& b) { return a == b; }\n",
            "bool diff(const Box& a, const Box& b) { return a != b; }\n",
            "bool ints(int a, int b) { return a == b; }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    let calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .filter_map(|edge| {
            let source = graph.symbols.get(edge.source as usize)?;
            let target = graph.symbols.get(edge.target as usize)?;
            Some((source.name.to_string(), target.name.to_string(), edge.line))
        })
        .collect();
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "same" && target == "operator==" && *line == 2),
        "equality on Box must call operator==:\n{calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "diff" && target == "operator!=" && *line == 3),
        "inequality on Box must call operator!=:\n{calls:?}\n{text}"
    );
    assert!(
        !calls
            .iter()
            .any(|(source, target, _)| source == "ints" && target.starts_with("operator")),
        "integer equality must not call Box operators:\n{calls:?}\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_assignment_operator_calls_resolve_to_the_member() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-operator-assign")?;
    root.write(
        "value.hpp",
        concat!(
            "struct Value {\n",
            "  Value& operator=(const Value& other);\n",
            "};\n",
            "inline Value& Value::operator=(const Value& other) { return *this; }\n",
            "struct Deleted {\n",
            "  Deleted& operator=(const Deleted&) = delete;\n",
            "};\n",
            "struct Overloaded {\n",
            "  Overloaded& operator=(const Overloaded& other);\n",
            "  Overloaded& operator=(Overloaded&& other);\n",
            "};\n",
            "inline Overloaded& Overloaded::operator=(const Overloaded& other) { return *this; }\n",
            "inline Overloaded& Overloaded::operator=(Overloaded&& other) { return *this; }\n",
            "struct Holder {\n",
            "  Value value;\n",
            "};\n",
        ),
    )?;
    root.write(
        "main.cc",
        concat!(
            "#include \"value.hpp\"\n",
            "void assign(Value& a, const Value& b, int x) {\n",
            "  a = b;\n",
            "  x = 2;\n",
            "  Value copy = b;\n",
            "}\n",
            "void assign_deleted(Deleted& a, const Deleted& b) { a = b; }\n",
            "void assign_overloaded(Overloaded& a, const Overloaded& b) { a = b; }\n",
            "void assign_moved(Overloaded& a) { a = Overloaded(); }\n",
            "void assign_field(Holder& h, const Value& b) { h.value = b; }\n",
            "void assign_deref(Value* p, const Value& b) { *p = b; }\n",
            "void assign_pointer(Value* p, Value* q) { p = q; }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    let calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .filter_map(|edge| {
            let source = graph.symbols.get(edge.source as usize)?;
            let target = graph.symbols.get(edge.target as usize)?;
            Some((source.name.to_string(), target.name.to_string(), edge.line))
        })
        .collect();
    assert!(
        calls.iter().any(|(source, target, line)| source == "assign"
            && target == "operator="
            && *line == 3),
        "assignment must call the member operator:\n{calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .filter(|(source, target, _)| source == "assign" && target == "operator=")
            .count()
            == 1,
        "primitive assignment and copy-initialisation must not call an operator:\n{calls:?}\n{text}"
    );
    assert!(
        !calls
            .iter()
            .any(|(source, target, _)| source == "assign_deleted" && target == "operator="),
        "deleted operator must not become a call:\n{calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "assign_overloaded"
                && target == "operator="
                && *line == 8),
        "copy overload must resolve:\n{calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "assign_moved"
                && target == "operator="
                && *line == 9),
        "move overload must resolve:\n{calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "assign_field"
                && target == "operator="
                && *line == 10),
        "field receiver must resolve:\n{calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "assign_deref"
                && target == "operator="
                && *line == 11),
        "dereferenced receiver must resolve:\n{calls:?}\n{text}"
    );
    assert!(
        !calls
            .iter()
            .any(|(source, target, _)| source == "assign_pointer" && target == "operator="),
        "pointer assignment must not call operator=:\n{calls:?}\n{text}"
    );
    Ok(())
}

#[test]
fn c_macro_body_calls_resolve_at_the_expansion_site() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("c-macro-expansion")?;
    root.write("defs.h", "int target(int x);\nint hidden_target(int x);\n")?;
    root.write(
        "defs.c",
        "#include \"defs.h\"\nint target(int x) { return x; }\nint hidden_target(int x) { return x; }\n",
    )?;
    root.write(
        "macro.h",
        concat!(
            "#define CALL_TARGET(x) target(x)\n",
            "#define CALL_THROUGH(f, x) f(x)\n",
            "#define ENABLED 1\n",
            "#if defined(ENABLED)\n",
            "#define ENABLED_CALL(x) target(x)\n",
            "#else\n",
            "#define ENABLED_CALL(x) hidden_target(x)\n",
            "#endif\n",
        ),
    )?;
    root.write(
        "main.c",
        concat!(
            "#include \"defs.h\"\n",
            "#include \"macro.h\"\n",
            "int caller(void) { return CALL_TARGET(1); }\n",
            "int via_param(int (*f)(int)) { return CALL_THROUGH(f, 1); }\n",
            "int via_condition(void) { return ENABLED_CALL(1); }\n",
        ),
    )?;
    root.write(
        "other.c",
        "#include \"macro.h\"\nint other(void) { return CALL_TARGET(2); }\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    let calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .filter_map(|edge| {
            let source = graph.symbols.get(edge.source as usize)?;
            let target = graph.symbols.get(edge.target as usize)?;
            Some((source.name.to_string(), target.name.to_string(), edge.line))
        })
        .collect();
    assert!(
        calls
            .iter()
            .any(|(source, target, line)| source == "caller" && target == "target" && *line == 3),
        "macro body call must resolve at its expansion site: {calls:?}\n{text}"
    );
    assert!(
        !calls
            .iter()
            .any(|(source, target, _)| source == "other" && target == "target"),
        "a macro body call must not resolve through a header the expansion site lacks: {calls:?}\n{text}"
    );
    assert!(
        !calls
            .iter()
            .any(|(source, target, _)| source == "via_param" && target == "target"),
        "a macro parameter call must not become a project call: {calls:?}\n{text}"
    );
    assert!(
        calls
            .iter()
            .any(|(source, target, _)| source == "via_condition" && target == "target"),
        "the active conditional macro body must call target: {calls:?}\n{text}"
    );
    assert!(
        !calls
            .iter()
            .any(|(source, target, _)| source == "via_condition" && target == "hidden_target"),
        "an inactive conditional macro branch must not call its target: {calls:?}\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_constructor_member_initializers_call_field_types() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-member-init")?;
    root.write(
        "init.hpp",
        concat!(
            "class Inner { public: explicit Inner(int); };\n",
            "class Other { public: Other(); };\n",
            "class PointerTarget { public: explicit PointerTarget(int); };\n",
            "class RefTarget { public: RefTarget(); };\n",
            "class Deep { public: explicit Deep(int); };\n",
            "class Holder {\n",
            " public:\n",
            "  explicit Holder(int n)\n",
            "      : inner_(n), other_(), ptr_(nullptr), ref_(other_), count_(0), deep_(nullptr) {}\n",
            " private:\n",
            "  Inner inner_;\n",
            "  Other other_;\n",
            "  PointerTarget* ptr_;\n",
            "  RefTarget& ref_;\n",
            "  int count_;\n",
            "  Deep** deep_;\n",
            "};\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("Holder::Holder -calls-> init::Inner @9")),
        "class field initializer must call Inner:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("Holder::Holder -calls-> init::Other @9")),
        "class field initializer must call Other:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("Holder::Holder -calls-> init::PointerTarget")),
        "pointer field initializer must not call the pointee constructor:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("Holder::Holder -calls-> init::RefTarget")),
        "reference field initializer must not call the referent constructor:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("Holder::Holder -calls-> init::Deep")),
        "double pointer field initializer must not call the pointee constructor:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_vexing_parse_locals_call_constructors() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-vexing-parse")?;
    root.write(
        "types.hpp",
        "namespace log { class Writer { public: Writer(int file); }; }\n",
    )?;
    root.write(
        "vex.hpp",
        concat!(
            "#include \"types.hpp\"\n",
            "class LookupKey { public: LookupKey(int key, int snapshot); };\n",
            "void f(int key, int snapshot, int file) {\n",
            "  LookupKey lkey(key, snapshot);\n",
            "  log::Writer log(file);\n",
            "  void local(int key);\n",
            "  (void)lkey;\n",
            "  (void)log;\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("vex::f -calls-> vex::LookupKey @4")),
        "vexing local must call LookupKey:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("vex::f -calls-> types::log::Writer @5")),
        "qualified vexing local must call Writer:\n{text}"
    );
    assert!(
        !text.lines().any(|row| row.contains("vex::local")),
        "local function prototype must not become a constructor call:\n{text}"
    );
    Ok(())
}

#[test]
fn c_macro_parameter_argument_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("c-macro-parameter")?;
    root.write(
        "param.h",
        concat!(
            "#define apply_macro(f, x) f(x)\n",
            "#define apply_two(x, f) f(x)\n",
            "#define pick_macro(f, x) (x)\n",
            "int callback(int x) { return x; }\n",
            "int use(int v) { return apply_macro(callback, v); }\n",
            "int use2(int v) { return apply_two(v, callback); }\n",
            "int pick_use(int v) { return pick_macro(callback, v); }\n",
            "int value_use(int v) { return apply_macro(v, v); }\n",
            "#define call_through(f, x) inner_macro(x, f)\n",
            "#define inner_macro(x, f) f(x)\n",
            "int nested_use(int v) { return call_through(callback, v); }\n",
            "#define push_macro(L, argp, fmt, msg) \\\n",
            "  { msg = push_impl(L, fmt, argp); }\n",
            "int push_impl(int a, int b, int c) { return a; }\n",
            "int multiline_use(int v) {\n",
            "  int msg = 0;\n",
            "  push_macro(v, v, v, msg);\n",
            "  return msg;\n",
            "}\n",
            "#if !defined(LUA_NUMTIME)\n",
            "#define get_time_macro(L, arg) checkint(L, arg)\n",
            "#else\n",
            "#define get_time_macro(L, arg) checknum(L, arg)\n",
            "#endif\n",
            "int checkint(int a, int b) { return a; }\n",
            "int checknum(int a, int b) { return a; }\n",
            "int cond_use(int L, int v) { return get_time_macro(L, v); }\n",
        ),
    )?;
    root.write(
        "vf.h",
        concat!(
            "#ifndef vf_h\n",
            "#define vf_h\n",
            "#define pushvfstring(L, argp, fmt, msg) \\\n",
            "  { msg = luaO_pushvfstring(L, fmt, argp); \\\n",
            "    if (msg == 0) luaD_throw(L, 1);  /* only after 'va_end' */ }\n",
            "int luaO_pushvfstring(int L, int fmt, int argp);\n",
            "int luaD_throw(int L, int status);\n",
            "#endif\n",
        ),
    )?;
    root.write(
        "vf.c",
        concat!(
            "#include \"vf.h\"\n",
            "void use_vf(int L, int argp, int fmt, int msg) {\n",
            "  pushvfstring(L, argp, fmt, msg);\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("vf.use_vf -calls-> vf.luaO_pushvfstring @3")),
        "brace macro body call must resolve from header:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("vf.use_vf -calls-> vf.luaD_throw @3")),
        "second brace macro body call must resolve from header:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("param.use -calls-> param.callback @5")),
        "macro parameter at position 0 must call callback:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("param.use2 -calls-> param.callback @6")),
        "macro parameter at position 1 must call callback:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("param.nested_use -calls-> param.callback @11")),
        "nested macro parameter must reach callback:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("param.multiline_use -calls-> param.push_impl @17")),
        "multiline brace macro body call must resolve:\n{text}"
    );
    assert!(
        text.lines().any(|row| {
            row.contains("param.cond_use")
                && row.contains("-calls")
                && row.contains("param.checkint @27")
        }),
        "negated-undefined conditional macro body call must resolve:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("param.pick_use -calls-> param.callback")),
        "parameter not invoked in macro body must not call callback:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("param.value_use -calls-> param.callback")),
        "value argument must not become a callback call:\n{text}"
    );
    Ok(())
}

#[test]
fn c_unimported_macro_header_does_not_shadow_function() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("c-unimported-macro")?;
    root.write("unused.h", "#define target_fn() 0\n")?;
    root.write("api.h", "int target_fn(void);\n")?;
    root.write(
        "impl.c",
        "#include \"api.h\"\nint target_fn(void) { return 1; }\n",
    )?;
    root.write(
        "use.c",
        "#include \"api.h\"\nvoid use_fn(void) { (void)target_fn(); }\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("use.use_fn -calls-> impl.target_fn @2")),
        "function call must not be shadowed by an unincluded macro:\n{text}"
    );
    Ok(())
}

#[test]
fn nested_class_calls_reach_enclosing_class_members() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("nested-enclosing-calls")?;
    root.write(
        "Outer.java",
        concat!(
            "package p;\n",
            "public class Outer {\n",
            "  static void helper() {}\n",
            "  static class Inner {\n",
            "    void call() { helper(); }\n",
            "  }\n",
            "}\n",
        ),
    )?;
    root.write(
        "Outer.cs",
        concat!(
            "namespace App {\n",
            "  public class Outer {\n",
            "    static void Helper() {}\n",
            "    public class Inner {\n",
            "      void Call() { Helper(); }\n",
            "    }\n",
            "  }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines().any(|row| {
            row.contains("Inner")
                && row.contains("call")
                && row.contains("-calls->")
                && row.contains("helper @5")
        }),
        "Java nested class call must reach the enclosing class helper:\n{text}"
    );
    assert!(
        text.lines().any(|row| {
            row.contains("Inner")
                && row.contains("Call")
                && row.contains("-calls->")
                && row.contains("Helper @5")
        }),
        "C# nested class call must reach the enclosing class Helper:\n{text}"
    );
    Ok(())
}

#[test]
fn jvm_external_supertype_yields_no_exact_inherits() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("jvm-external-supertype")?;
    root.write(
        "Ext.java",
        "import java.io.InputStream;\npublic class Ext extends InputStream {}\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        !text
            .lines()
            .any(|row| row.contains("Ext -inherits") && !row.contains("-inherits?->")),
        "external supertype must never be exact:\n{text}"
    );
    Ok(())
}

#[test]
fn jvm_external_type_import_shadows_nested_project_type() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("jvm-external-type-shadow")?;
    root.write(
        "Shadow.scala",
        concat!(
            "package p\n",
            "import java.io.{InputStream, OutputStream}\n",
            "object SubProcess {\n",
            "  class InputStream(val wrapped: java.io.OutputStream) {\n",
            "    def close(): Unit = ()\n",
            "  }\n",
            "}\n",
            "object Internals {\n",
            "  def transfer0(src: InputStream, close: Boolean = true): Unit = {\n",
            "    if (close) src.close()\n",
            "  }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        !text
            .lines()
            .any(|row| row.contains("Internals.transfer0 -calls->") && row.contains("close")),
        "external java.io.InputStream must not resolve to SubProcess.InputStream.close:\n{text}"
    );
    Ok(())
}

#[test]
fn scala_imported_object_instance_member_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("scala-imported-object")?;
    root.write(
        "Api.scala",
        concat!(
            "package p\n",
            "trait CoreServicesApi {\n",
            "  def release(cf: Int): Unit\n",
            "}\n",
            "object CoreServicesApi {\n",
            "  val INSTANCE: CoreServicesApi = load()\n",
            "}\n",
            "class Watcher {\n",
            "  import CoreServicesApi.INSTANCE._\n",
            "  def cleanup(cf: Int): Unit = {\n",
            "    release(cf)\n",
            "  }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("p.Watcher.cleanup -calls-> p.CoreServicesApi.release @11")),
        "Scala imported instance member call must resolve:\n{text}"
    );
    Ok(())
}

#[test]
fn kotlin_class_literal_extension_call_resolves() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("kotlin-class-literal")?;
    root.write(
        "Ext.kt",
        concat!(
            "package p\n",
            "public fun KClass<*>.asClassName(): String = \"\"\n",
            "public fun Class<*>.asClassName(): String = \"\"\n",
        ),
    )?;
    root.write(
        "Use.kt",
        concat!(
            "package p\n",
            "class C\n",
            "fun use() = C::class.asClassName()\n",
            "fun nested() = AnnotationSpec.builder(C::class.asClassName()).build()\n",
            "fun platform() = java.lang.Deprecated::class.asClassName()\n",
            "fun mirror() = C::class.java.asClassName()\n",
            "fun cast(type: Any) = (type as Class<*>).asClassName()\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("p.use -calls-> p.asClassName @3")),
        "class literal receiver must call the KClass overload:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("p.nested -calls-> p.asClassName @4")),
        "nested class literal call must resolve:\n{text}"
    );
    for (caller, right, wrong) in [("platform", 2, 3), ("mirror", 3, 2), ("cast", 3, 2)] {
        let to = |line: u32| {
            graph.edges.iter().any(|edge| {
                graph
                    .symbols
                    .get(edge.source as usize)
                    .is_some_and(|s| s.name.as_str() == caller)
                    && graph
                        .symbols
                        .get(edge.target as usize)
                        .is_some_and(|s| s.line == line)
            })
        };
        assert!(to(right) && !to(wrong), "{caller}:\n{text}");
    }
    Ok(())
}

#[test]
fn vb_as_new_binding_member_call_resolves() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("vb-as-new")?;
    root.write(
        "Steam.vb",
        concat!(
            "Public Class SteamFolder\n",
            "  Public Async Function InitializeAsync() As Task\n",
            "  End Function\n",
            "End Class\n",
        ),
    )?;
    root.write(
        "Other.vb",
        concat!(
            "Public Class OtherFolder\n",
            "  Public Async Function InitializeAsync() As Task\n",
            "  End Function\n",
            "End Class\n",
        ),
    )?;
    root.write(
        "Factory.vb",
        concat!(
            "Public Class Factory\n",
            "  Public Async Function Run() As Task\n",
            "    Dim steamFolder As New SteamFolder()\n",
            "    Dim otherFolder As New OtherFolder()\n",
            "    Await steamFolder.InitializeAsync()\n",
            "    Await otherFolder.InitializeAsync()\n",
            "  End Function\n",
            "End Class\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("Factory.Run -calls-> SteamFolder.InitializeAsync @5")),
        "As New binding must type steamFolder:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("Factory.Run -calls-> OtherFolder.InitializeAsync @6")),
        "As New binding must type otherFolder:\n{text}"
    );
    Ok(())
}

#[test]
fn kotlin_receiver_lambda_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("kotlin-receiver-lambda")?;
    root.write(
        "Builder.kt",
        concat!(
            "package p\n",
            "class Builder {\n",
            "  fun addModifiers(): Builder = this\n",
            "}\n",
            "fun useApply(builder: Builder) {\n",
            "  builder.apply {\n",
            "    addModifiers()\n",
            "  }\n",
            "}\n",
            "fun useRun(builder: Builder) {\n",
            "  builder.run {\n",
            "    addModifiers()\n",
            "  }\n",
            "}\n",
            "fun useAlso(builder: Builder) {\n",
            "  builder.also {\n",
            "    addModifiers()\n",
            "  }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("p.useApply -calls-> p.Builder.addModifiers @7")),
        "apply lambda call must resolve through receiver type:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("p.useRun -calls-> p.Builder.addModifiers @12")),
        "run lambda call must resolve through receiver type:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("useAlso -calls-> p.Builder.addModifiers")),
        "also lambda has no receiver this:\n{text}"
    );
    Ok(())
}

#[test]
fn groovy_def_binding_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("groovy-def-binding")?;
    root.write(
        "A.groovy",
        concat!(
            "package p\n",
            "class Builder {\n",
            "  Builder add(String x) { return this }\n",
            "  void build() { }\n",
            "}\n",
            "class A {\n",
            "  void run() {\n",
            "    def b = new Builder()\n",
            "    b.add(\"x\")\n",
            "    b.add(\"y\").build()\n",
            "  }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("p.A.run -calls-> p.Builder.add @9")),
        "def new binding must type the receiver:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("p.A.run -calls-> p.Builder.build @10")),
        "builder result call must resolve build:\n{text}"
    );
    Ok(())
}

#[test]
fn groovy_spock_mock_receiver_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("groovy-spock-mock")?;
    root.write(
        "src/test/groovy/OrderedInteractionsSpec.groovy",
        concat!(
            "package p\n",
            "import spock.lang.*\n",
            "class OrderedInteractionsSpec extends Specification {\n",
            "  def \"collaborators must be invoked in order\"() {\n",
            "    def coll1 = Mock(Collaborator)\n",
            "    when:\n",
            "    coll1.collaborate()\n",
            "  }\n",
            "}\n",
            "class Other {\n",
            "  void collaborate() { }\n",
            "}\n",
            "interface Collaborator {\n",
            "  def collaborate()\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines().any(|row| {
            row.contains("-tests->")
                && row.contains("p.Collaborator.collaborate")
                && row.ends_with("@7")
        }),
        "Spock Mock argument type must select the interface method:\n{text}"
    );
    assert!(
        !text.lines().any(|row| row.contains("p.Other.collaborate")),
        "unrelated same-named method must not be called:\n{text}"
    );
    Ok(())
}

#[test]
fn swift_custom_path_module_import_reaches_module() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("swift-custom-module")?;
    root.write(
        "Package.swift",
        concat!(
            "// swift-tools-version:5.9\n",
            "import PackageDescription\n",
            "let package = Package(name: \"Demo\", targets: [\n",
            "  .target(name: \"Utils\", path: \"Libraries/Utils\"),\n",
            "  .target(name: \"Other\", path: \"Libraries/Other\"),\n",
            "  .executableTarget(name: \"App\", dependencies: [\"Utils\"]),\n",
            "])\n",
        ),
    )?;
    root.write("Libraries/Utils/Utils.swift", "public func helper() {}\n")?;
    root.write("Libraries/Other/Other.swift", "public func helper() {}\n")?;
    root.write(
        "Sources/App/main.swift",
        "import Utils\nfunc use() {\n  helper()\n}\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines().any(|row| row.contains(
            "file:Sources/App/main.swift -imports-> file:Libraries/Utils/Utils.swift @1"
        )),
        "module import must edge to the module file:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("App.use -calls-> Utils.helper @3")),
        "imported module function must resolve, not the same-named Other.helper:\n{text}"
    );
    assert!(
        !text.lines().any(|row| row.contains("Other.helper")),
        "unimported module must not be chosen:\n{text}"
    );
    Ok(())
}

#[test]
fn swift_self_init_synthesized_constructor_resolves() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("swift-self-init")?;
    root.write(
        "Sources/App/Value.swift",
        concat!(
            "public struct S {\n",
            "  var base: Int\n",
            "  public static func make(value: Int) -> S { self.init(base: value) }\n",
            "}\n",
            "public struct T {\n",
            "  public init(base: Int) {}\n",
            "  public init(from other: Int) { self.init(base: other) }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("App.S.make -calls-> App.S @3")),
        "memberwise self.init must target the struct:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("App.T.init -calls-> App.T.init @7")),
        "explicit self.init must target the initializer:\n{text}"
    );
    Ok(())
}

#[test]
fn php_namespace_function_falls_back_to_global() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("php-global-fn")?;
    root.write(
        "helpers.php",
        concat!(
            "<?php\n",
            "function route_to_reply_able($value) { return $value; }\n",
            "function helper_shadow($value) { return $value; }\n",
        ),
    )?;
    root.write(
        "Controller.php",
        concat!(
            "<?php\n",
            "namespace App\\Http\\Controllers;\n",
            "function helper_shadow($value) { return 2; }\n",
            "class ReplyAbleController {\n",
            "  public function redirect($reply) {\n",
            "    $a = route_to_reply_able($reply);\n",
            "    $b = helper_shadow($reply);\n",
            "    return $a + $b;\n",
            "  }\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("ReplyAbleController.redirect")
                && row.contains("route_to_reply_able")
                && row.contains("@6")),
        "unqualified PHP call must fall back to the global function:\n{text}"
    );
    assert!(
        text.lines().any(|row| row.contains(
            "ReplyAbleController.redirect -calls-> App.Http.Controllers.helper_shadow @7"
        )),
        "current-namespace function must win over the global one:\n{text}"
    );
    Ok(())
}

#[test]
fn dart_generic_function_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("dart-generic-calls")?;
    root.write(
        "lib/app.dart",
        concat!(
            "void updateMap<T>() {}\n",
            "class Repo {\n",
            "  void put<T>() {}\n",
            "}\n",
            "void use() {\n",
            "  updateMap<String>();\n",
            "}\n",
            "void run(Repo repo) {\n",
            "  repo.put<int>();\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("lib/app.use -calls-> lib/app.updateMap @6")),
        "generic free function call must resolve:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("lib/app.run -calls-> lib/app.Repo.put @9")),
        "generic member call must resolve:\n{text}"
    );
    Ok(())
}

#[test]
fn zig_struct_sibling_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("zig-struct-sibling")?;
    root.write(
        "main.zig",
        concat!(
            "const Env = struct {\n",
            "    fn readEnv(key: []const u8) ?[]const u8 { return key; }\n",
            "    fn readEnvBool(key: []const u8) bool {\n",
            "        const value = readEnv(key) orelse return false;\n",
            "        return true;\n",
            "    }\n",
            "};\n",
            "const Other = struct {\n",
            "    fn readEnv() void {}\n",
            "};\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines().any(|row| row.contains("Env.readEnvBool")
            && row.contains("-calls->")
            && row.contains("Env.readEnv")),
        "sibling struct function call must resolve to Env.readEnv:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("Env.readEnvBool") && row.contains("Other.readEnv")),
        "sibling call must not fall back to another struct's method:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_indexed_field_member_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-indexed-field")?;
    root.write(
        "indexed.hpp",
        concat!(
            "class Item {\n",
            " public:\n",
            "  explicit Item(int);\n",
            "  void Set(int value);\n",
            "};\n",
            "class Holder {\n",
            " public:\n",
            "  explicit Holder(int);\n",
            "  Item items_[2];\n",
            "  void run() {\n",
            "    items_[0].Set(1);\n",
            "  }\n",
            "};\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("Holder::run -calls-> indexed::Item::Set @11")),
        "array field indexing must resolve Set:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_subscript_operator_calls_resolve() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-subscript")?;
    root.write(
        "sub.hpp",
        concat!(
            "class Slice {\n",
            " public:\n",
            "  Slice();\n",
            "  char operator[](int i) const { return 0; }\n",
            "};\n",
            "char read(const Slice& s) { return s[0]; }\n",
            "int plain(int* p, int i) {\n",
            "  int arr[2];\n",
            "  return arr[i] + p[i];\n",
            "}\n",
            "char pointer_index(const Slice* keys) { return keys[0]; }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("read -calls-> sub::Slice::operator[] @6")),
        "subscript on Slice must call operator[]:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("plain -calls-> sub::Slice")),
        "pointer/array indexing must not call Slice operator[]:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("pointer_index -calls->")),
        "pointer parameter indexing must not call Slice operator[]:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_return_lvalue_copies_resolve_to_return_type() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-return-copy")?;
    root.write(
        "main.cc",
        concat!(
            "class Value {\n",
            " public:\n",
            "  explicit Value(int);\n",
            "  Value();\n",
            "  Value(const Value&);\n",
            "};\n",
            "Value get(const Value& v) {\n",
            "  return v;\n",
            "}\n",
            "Value* get_ptr(Value* v) {\n",
            "  return v;\n",
            "}\n",
            "Value direct() {\n",
            "  return Value();\n",
            "}\n",
            "class Self { public: explicit Self(int); static Self make(int x) { return Self(x); } };\n",
            "class Out { public: Out(); static Out make() { return Out(); } };\n",
            "Out::Out() {}\n",
        ),
    )?;
    root.write(
        "fast.cc",
        concat!(
            "class Box {\n",
            " public:\n",
            "  Box();\n",
            "  Box(const Box&);\n",
            "};\n",
            "Box use(const Box& b) {\n",
            "  return b;\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|row| row.contains("main::get -calls-> main::Value @8")),
        "engine return copy must call the return type:\n{text}"
    );
    assert!(
        !text
            .lines()
            .any(|row| row.contains("main::get_ptr -calls->")),
        "pointer return must not copy-construct:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("fast::use -calls-> fast::Box @7")),
        "fast-path return copy must call the return type:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("main::direct -calls-> main::Value @14")),
        "direct temporary return must call the constructor:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("main::Self::make -calls-> main::Self @16")),
        "constructor call inside a class must target the class:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("main::Out::make -calls-> main::Out @17")),
        "constructor with an out-of-line definition must target the class:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_qualified_type_declarations_call_constructors() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-qualified-ctor")?;
    root.write(
        "types.hpp",
        concat!(
            "namespace log {\n",
            "class Reader {\n",
            " public:\n",
            "  explicit Reader(int x) {}\n",
            "};\n",
            "}\n",
            "class VersionSet {\n",
            " public:\n",
            "  struct Storage {};\n",
            "};\n",
            "struct Local {\n",
            "  Local();\n",
            "};\n",
            "struct Holder {\n",
            "  void make();\n",
            "};\n",
        ),
    )?;
    root.write(
        "main.cc",
        concat!(
            "#include \"types.hpp\"\n",
            "void Holder::make() {\n",
            "  log::Reader reader(1);\n",
            "  VersionSet::Storage storage;\n",
            "  Local copy = Local();\n",
            "  (void)reader; (void)storage; (void)copy;\n",
            "}\n",
            "void use_shadowed(int log) { log::Reader reader(2); (void)reader; }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    for (line, target) in [(3, "types::log::Reader"), (4, "types::VersionSet::Storage")] {
        assert!(
            text.lines().any(|row| {
                row.contains("-calls->") && row.contains(format!("{target} @{line}").as_str())
            }),
            "qualified declaration at line {line} must call {target}:\n{text}"
        );
    }
    assert!(
        text.lines()
            .any(|row| row.contains("-calls-> types::Local @5")),
        "copy-initialized local declaration must call Local:\n{text}"
    );
    assert!(
        text.lines()
            .any(|row| row.contains("use_shadowed -calls-> types::log::Reader @8")),
        "qualified type is not shadowed by a variable of the same name:\n{text}"
    );
    Ok(())
}

#[test]
fn cpp_declaration_constructor_calls_target_class_symbols() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-declaration-constructor")?;
    root.write(
        "main.cc",
        "class Engine {\n public:\n  explicit Engine(int x);\n  Engine();\n};\nclass Decoy {\n public:\n  Engine(int x);\n};\ntypedef int Seq;\nenum Color { Red };\nvoid make() {\n  Engine e(1);\n  Engine* p = nullptr;\n  const Engine& r = e;\n  Seq s = 1;\n  Color c = Red;\n  (void)p; (void)r; (void)s; (void)c;\n}\nvoid make_copy(Engine e) {\n  Engine copy = e;\n  (void)copy;\n}\nvoid make_empty() {\n  Engine empty;\n  (void)empty;\n}\n",
    )?;
    root.write(
        "fast.cc",
        "class Box {\n public:\n  Box();\n};\nvoid make_box() {\n  Box b;\n  (void)b;\n}\nvoid use_extern() {\n  extern Box ext;\n  (void)ext;\n}\n",
    )?;
    let graph = graph_of(root.path())?;
    let calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            Some((edge.line, target.name.to_string(), target.kind))
        })
        .collect();
    assert!(
        calls.iter().any(|(line, name, kind)| {
            *line == 13 && name == "Engine" && *kind == crate::domain::facts::SymKind::Class
        }),
        "{calls:?}\n{}",
        render(&graph)
    );
    assert!(
        calls.iter().any(|(line, name, kind)| {
            *line == 25 && name == "Engine" && *kind == crate::domain::facts::SymKind::Class
        }),
        "default-initialized declaration must call the constructor: {calls:?}\n{}",
        render(&graph)
    );
    assert!(
        calls.iter().any(|(line, name, kind)| {
            *line == 6 && name == "Box" && *kind == crate::domain::facts::SymKind::Class
        }),
        "fast-path default-initialized declaration must call the constructor: {calls:?}\n{}",
        render(&graph)
    );
    assert!(
        calls.iter().any(|(line, name, kind)| {
            *line == 21 && name == "Engine" && *kind == crate::domain::facts::SymKind::Class
        }),
        "copy-initialized declaration calls the copy constructor: {calls:?}\n{}",
        render(&graph)
    );
    assert!(
        !calls
            .iter()
            .any(|(line, name, _)| *line == 10 && name == "Box"),
        "extern declaration must not call the constructor: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|(line, name, _)| (14..=15).contains(line) && name == "Engine"),
        "pointer and reference declarations must not call the constructor: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|(_, name, _)| name == "Seq" || name == "Color"),
        "typedef and enum declarations must not be constructor calls: {calls:?}"
    );
    Ok(())
}

#[test]
fn cpp_typedef_functional_cast_is_a_type_use() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("cpp-typedef-cast")?;
    fs::write(
        root.path().join("cast.cc"),
        concat!(
            "typedef unsigned long Seq;\n",
            "Seq decode(unsigned long v) { return v; }\n",
            "Seq use() { return Seq(decode(1)); }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    assert!(
        !graph.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && graph
                    .symbols
                    .get(edge.target as usize)
                    .is_some_and(|target| target.name == "Seq")
        }),
        "a functional cast to a typedef is not a call"
    );
    assert!(
        graph.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Uses
                && edge.line == 3
                && graph
                    .symbols
                    .get(edge.target as usize)
                    .is_some_and(|target| target.name == "Seq")
        }),
        "the typedef cast must be recorded as a type use"
    );
    Ok(())
}

#[test]
fn objective_c_typeof_receivers_keep_their_type() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("objc-typeof")?;
    fs::write(
        root.path().join("Foo.m"),
        concat!(
            "#import <Foundation/Foundation.h>\n",
            "@interface Foo : NSObject\n",
            "- (void)work;\n",
            "@end\n",
            "@implementation Foo\n",
            "- (void)run {\n",
            "    __weak __typeof__(self) weakSelf = self;\n",
            "    __strong __typeof__(weakSelf) strongSelf = weakSelf;\n",
            "    [strongSelf work];\n",
            "}\n",
            "- (void)work {}\n",
            "@end\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let calls = targets_at(&graph, "Foo.run", 9, crate::domain::graph::EdgeKind::Calls);
    assert_eq!(
        calls.len(),
        1,
        "__typeof__ receiver call must resolve: {calls:?}"
    );
    assert!(calls[0].1.contains("work"), "{calls:?}");
    assert_eq!(calls[0].0, Confidence::Exact);
    Ok(())
}

#[test]
fn python_conditional_call_results_type_when_branches_agree() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-cond-call")?;
    fs::write(
        root.path().join("use.py"),
        "class URL:\n    @property\n    def host(self):\n        return 1\n\n\
         class Other:\n    pass\n\n\
         class Req:\n    def __init__(self, flag):\n        self.u = URL() if flag else URL()\n        self.v = URL() if flag else Other()\n\n\
         def agree():\n    r = Req(True)\n    return r.u.host\n\n\
         def disagree():\n    r = Req(True)\n    return r.v.host\n\n\
         def local():\n    u = URL() if True else URL()\n    return u.host\n\
         def shadowed():\n    def URL(): return Other()\n    u = URL() if True else URL()\n    return u.host\n\
         class Shadowed:\n    def __init__(self):\n        def URL(): return Other()\n        self.u = URL() if True else URL()\n\
         def shadowed_field():\n    return Shadowed().u.host\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    for expected in [
        "use.agree -uses-> use.URL.host",
        "use.local -uses?-> use.URL.host",
    ] {
        assert!(
            text.lines().any(|line| line.contains(expected)),
            "{expected}\n{text}"
        );
    }
    assert!(
        !text
            .lines()
            .any(|line| line.contains("use.disagree -uses-> use.URL.host")),
        "one of two alternatives is never exact\n{text}"
    );
    assert!(
        !text.lines().any(|line| {
            (line.contains("use.shadowed ") || line.contains("use.shadowed_field "))
                && line.contains("use.URL.host")
        }),
        "{text}"
    );
    Ok(())
}

#[test]
fn typescript_overload_owners_survive_an_implicit_member_separator() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-overloads")?;
    root.write(
        "model.ts",
        "export type Input = string\nexport type Output = string\n",
    )?;
    root.write(
        "use.ts",
        r#"import type { Input, Output } from './model'
export interface Builder {
  <T>(a: T): Promise<T>
  // a generic overload, with no explicit separator
  <T extends Input>(a: T): Promise<T>
}
export type Result = { value: Output }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let sites: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Uses)
        .filter_map(|edge| {
            let name = graph.symbols.get(edge.target as usize)?.name.as_str();
            matches!(name, "Input" | "Output").then(|| {
                (
                    edge.line,
                    graph
                        .symbols
                        .get(edge.source as usize)
                        .map(|s| s.name.as_str()),
                    name,
                )
            })
        })
        .collect();
    assert_eq!(sites.len(), 2, "{sites:?}");
    assert!(sites.contains(&(5, Some("Builder"), "Input")), "{sites:?}");
    assert!(sites.contains(&(7, Some("Result"), "Output")), "{sites:?}");
    Ok(())
}

#[test]
fn typescript_overload_getter_owner_keeps_its_generic_parameters() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-generic-owner")?;
    root.write(
        "owner.ts",
        r#"interface Operation { schedule(): void }
class Context<
  // The generic header has comments which are irrelevant to type lookup.
  Env extends object = {},
  // A second comment puts the closing bracket beyond the signature budget.
  Path extends string = string
> {
    get op(): Operation { throw new Error() }
}
function use(c: Context) { c.op.schedule() }
interface Other { schedule(): void }
"#,
    )?;
    let graph = graph_of(root.path())?;
    assert!(graph.edges.iter().any(|e| {
        e.line == 10
            && e.kind == EdgeKind::Calls
            && graph
                .symbols
                .get(e.target as usize)
                .is_some_and(|s| s.line == 1 && s.name == "schedule")
    }));
    Ok(())
}

#[test]
fn typescript_overload_returned_functions_use_the_alias_declaration_scope() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-context")?;
    root.write(
        "model.ts",
        r#"export class Request { send() {} }
export class Port { wait() {} }
export class Context { get port(): Port { return new Port() } }
export type Handler<
    T = string
> = (ctx: Context, req: Request) => void
export type Choice = ((req: Request) => void) | ((ctx: Context) => void)
"#,
    )?;
    root.write(
        "use.ts",
        r#"import type { Handler as Alias, Choice } from './model'
class Request { send() {} }
class Context { wait() {} }
export const make = (): Alias => {
    return async function work(c, r) {
        c.port.wait()
        r.send()
    }
}
export function other(): Alias {
    return (c,r) => r.send()
}
export function either(): Choice {
    return (r) => r.send()
}
export const explicit = (): Alias => {
    return (c, r: Request) => r.send()
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut sites: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls && matches!(target.name.as_str(), "wait" | "send")).then(
                || {
                    (
                        edge.line,
                        graph.files[target.file as usize].path.as_str(),
                        target.line,
                        edge.confidence == Confidence::Exact,
                    )
                },
            )
        })
        .collect();
    sites.sort_unstable();
    assert_eq!(
        sites,
        [
            (6, "model.ts", 2, false),
            (7, "model.ts", 1, false),
            (11, "model.ts", 1, false),
            (17, "use.ts", 2, true)
        ]
    );
    Ok(())
}

#[test]
fn typescript_overload_bodies_keep_declarations_and_option_callbacks_distinct() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-callback-owner")?;
    root.write(
        "source.ts",
        r#"export class API {
    load(key: string): string
    load(): string
    load(key?: string) { return key ?? '' }
}
export function lookup(api: API) { return api.load('item') }
function notify() {}
const options = { providers: [plugin({
    deliver: async () => { notify() }
})] }
const other = plugin({ deliver: () => 1, ...overrides })
const named = plugin({ deliver: notify })
function unrelated() { deliver(); options.deliver() }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut callbacks: Vec<_> = graph
        .symbols
        .iter()
        .filter(|s| s.name == "deliver")
        .map(|s| s.line)
        .collect();
    callbacks.sort_unstable();
    assert_eq!(callbacks, [9, 11]);
    assert!(graph.symbols.iter().filter(|s|s.name=="deliver").all(|s|s.kind==crate::domain::facts::SymKind::Option && s.signature.ends_with("=>")));
    assert_eq!(graph.symbols.iter().filter(|s| s.name == "load").count(), 3);
    let mut loads = Vec::new();
    let mut owners = Vec::new();
    for edge in &graph.edges {
        let Some(target) = graph.symbols.get(edge.target as usize) else {
            continue;
        };
        assert_ne!(target.name.as_str(), "deliver");
        if edge.line == 6 && target.name == "load" {
            loads.push((target.line, edge.confidence == Confidence::Exact));
        }
        if edge.line == 9 && target.name == "notify" {
            owners.push(
                graph
                    .symbols
                    .get(edge.source as usize)
                    .map(|s| s.name.as_str()),
            );
        }
    }
    assert_eq!(loads, [(4, true)]);
    assert_eq!(owners, [Some("deliver")]);
    Ok(())
}

#[test]
fn typescript_overload_alias_parameters_shadow_only_their_own_type_body() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-parameter-scope")?;
    root.write("model.ts", "export type Env = { remote: true }\n")?;
    root.write(
        "use.ts",
        r#"import type { Env } from './model'
type Params = string
export type Context<Env = {}> = { env: Env, params: Params }
declare type Handler<
    Env = unknown,
    Params extends string = string,
> = (ctx: Context<Env>, p: Params) => void
export type Default = Context<Env>
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut uses: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Uses && matches!(target.name.as_str(), "Env" | "Params"))
                .then_some((edge.line, target.name.as_str(), target.line))
        })
        .collect();
    uses.sort_unstable();
    assert_eq!(uses, [(3, "Params", 2), (8, "Env", 1)]);
    Ok(())
}

#[test]
fn typescript_overload_sibling_blocks_do_not_capture_imported_aliases() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-block-alias")?;
    root.write("model.ts", "export type Env = { remote: true }\n")?;
    root.write(
        "use.ts",
        r#"import type { Env } from './model'
declare function scope(f: () => void): void
declare function consume<T>(): void
scope(() => {
  type Env = { first: true }
  consume<Env>()
})
scope(() => {
  type Env = { second: true }
  consume<Env>()
})
consume<Env>()
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut uses: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Uses && target.name == "Env")
                .then_some((edge.line, target.line))
        })
        .collect();
    uses.sort_unstable();
    assert_eq!(uses, [(6, 5), (10, 9), (12, 1)]);
    Ok(())
}

#[test]
fn typescript_literal_implementations_use_the_declaration_node() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("ts-literal-owner")?;
    fs::write(
        root.path().join("use.ts"),
        "interface Handler { run(): string }\n\
         const outer = { run() { return 123; } }; function caller() { const outer: Handler = { run() { return 'inner'; } }; return outer.run(); }\n\
         declare const patch: Partial<Handler>;\n\
         const spread: Handler = { run() { return 'overridden'; }, ...patch };\n\
         const direct: Handler = { run: () => 'direct' };\n",
    )?;
    let text = render(&graph_of(root.path())?);
    assert!(
        text.contains("use.direct.run -implements-> use.Handler.run"),
        "{text}"
    );
    assert!(!text.contains("use.outer.run -implements"), "{text}");
    assert!(!text.contains("use.spread.run -implements"), "{text}");
    Ok(())
}

#[test]
fn receivers_flow_through_return_types_getters_and_private_fields() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("receiver-chains")?;
    fs::write(
        root.path().join("lib.rs"),
        "pub struct Builder;\npub struct Walk;\n\
         impl Builder {\n    pub fn new() -> Builder { Builder }\n\
         \x20   pub fn depth(&mut self) -> &mut Builder { self }\n\
         \x20   pub fn build(&self) -> Result<Walk, String> { Ok(Walk) }\n}\n\
         impl Walk {\n    pub fn run(&self) {}\n}\n\
         pub fn chained() {\n    Builder::new().depth().depth().build().unwrap().run();\n}\n",
    )?;
    fs::write(
        root.path().join("a.ts"),
        "export class Item { insert(): void {} }\n\
         export async function make(): Promise<Item> { return new Item() }\n\
         export class Router {\n  #node: Item = new Item()\n  get y(): Item { return this.#node }\n\
         \x20 viaPrivate() { this.#node.insert() }\n  viaGetter() { this.y.insert() }\n}\n\
         export async function awaited() { const res = await make(); res.insert() }\n",
    )?;
    let text = render(&graph_of(root.path())?);
    for (source, target) in [
        ("chained", "Walk::run"),
        ("Router.viaPrivate", "Item.insert"),
        ("Router.viaGetter", "Item.insert"),
        ("awaited", "Item.insert"),
    ] {
        assert!(
            text.lines().any(|line| line.contains(source)
                && line.contains(target)
                && line.contains("calls")),
            "{source} -> {target}\n{text}"
        );
    }
    Ok(())
}

#[test]
fn rust_unwrap_methods_follow_declared_results_and_consume_only_result_layers() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-unwrap-results")?;
    fs::write(
        root.path().join("lib.rs"),
        concat!(
            "pub struct Wrapper;\npub struct Value;\n",
            "impl Wrapper {\n",
            "    pub fn new() -> Self { Self }\n",
            "    pub fn unwrap(self) -> Value { Value }\n",
            "    pub fn expect(self, _: &str) -> Value { Value }\n",
            "    pub fn finish(self) {}\n}\n",
            "impl Value { pub fn finish(self) {} }\n",
            "pub fn optional() -> Option<Wrapper> { Some(Wrapper) }\n",
            "pub fn nested() -> Result<Option<Wrapper>, ()> { Ok(Some(Wrapper)) }\n",
            "pub fn custom_unwrap() { Wrapper::new().unwrap().finish(); }\n",
            "pub fn custom_expect() { Wrapper::new().expect(\"ok\").finish(); }\n",
            "pub fn standard_unwrap() { optional().unwrap().finish(); }\n",
            "pub fn standard_expect() { optional().expect(\"ok\").finish(); }\n",
            "pub fn mixed() { optional().unwrap().unwrap().finish(); }\n",
            "pub fn nested_layers() { nested().unwrap().expect(\"ok\").finish(); }\n",
            "pub fn through_try() -> Option<()> { optional()?.unwrap().finish(); Some(()) }\n",
            "pub fn standard_try() -> Option<()> { optional()?.finish(); Some(()) }\n",
            "pub fn assigned() { let x = optional(); x.unwrap().finish(); }\n",
            "pub struct Factory;\n",
            "impl Factory {\n",
            "    pub fn new() -> Option<Wrapper> { Some(Wrapper) }\n",
            "    pub fn unwrap(self) -> Value { Value }\n}\n",
            "pub fn assigned_constructor() { let x = Factory::new(); x.unwrap().finish(); }\n",
            "pub fn assigned_try() -> Option<()> { let x = optional()?; x.unwrap().finish(); Some(()) }\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    for (caller, target) in [
        ("custom_unwrap", "Value::finish"),
        ("custom_expect", "Value::finish"),
        ("standard_unwrap", "Wrapper::finish"),
        ("standard_expect", "Wrapper::finish"),
        ("mixed", "Value::finish"),
        ("nested_layers", "Wrapper::finish"),
        ("through_try", "Value::finish"),
        ("standard_try", "Wrapper::finish"),
        ("assigned", "Wrapper::finish"),
        ("assigned_constructor", "Wrapper::finish"),
        ("assigned_try", "Value::finish"),
    ] {
        let targets: Vec<&str> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .filter_map(|edge| {
                let source = node_location(&graph, edge.source)?;
                let target = node_location(&graph, edge.target)?;
                (source.name.ends_with(&format!("::{caller}")) && target.name.ends_with("::finish"))
                    .then_some(target.name)
            })
            .collect();
        assert_eq!(
            targets.len(),
            1,
            "{caller}: {targets:?}\n{}",
            render(&graph)
        );
        assert!(targets[0].ends_with(target), "{caller}: {targets:?}");
    }
    let custom = crate::infra::testdir::TestDir::new("rust-local-option-result")?;
    fs::write(
        custom.path().join("lib.rs"),
        concat!(
            "pub struct Option<T>(T);\npub struct Wrapper;\npub struct Value;\n",
            "impl Option<Wrapper> { pub fn unwrap(self) -> Value { Value } }\n",
            "impl Wrapper { pub fn finish(self) {} }\n",
            "impl Value { pub fn finish(self) {} }\n",
            "pub fn factory() -> Option<Wrapper> { Option(Wrapper) }\n",
            "pub fn entry() { factory().unwrap().finish(); }\n",
        ),
    )?;
    let graph = graph_of(custom.path())?;
    let text = render(&graph);
    assert!(
        text.contains("entry -calls?-> crate::Value::finish"),
        "{text}"
    );
    assert!(
        !text.contains("entry -calls?-> crate::Wrapper::finish"),
        "{text}"
    );
    Ok(())
}

#[test]
fn rust_external_receiver_chains_do_not_fall_back_to_local_methods() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-external-chains")?;
    fs::write(
        root.path().join("foreign.py"),
        "class Command:\n    def __init__(self):\n        self.ready = True\n",
    )?;
    fs::write(
        root.path().join("lib.rs"),
        concat!(
            "use std::process::{self, Command};\n",
            "pub struct Local;\n",
            "impl Local {\n",
            "    pub fn arg(&mut self, _: &str) -> &mut Self { self }\n",
            "    pub fn output(&mut self) {}\n",
            "    pub fn finish(&mut self) {}\n}\n",
            "pub fn external_command() { let mut cmd = std::process::Command::new(\"git\"); cmd.arg(\"--version\").output(); }\n",
            "pub fn external_import() { Command::new(\"git\").arg(\"--version\").output(); }\n",
            "pub fn external_formatter(f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct(\"Example\").field(\"x\", &1).finish() }\n",
            "pub fn local_command(cmd: &mut Local) { cmd.arg(\"x\").output(); }\n",
        ),
    )?;
    let text = render(&graph_of(root.path())?);
    assert!(
        text.contains("local_command -calls?-> crate::Local::output"),
        "{text}"
    );
    for caller in ["external_command", "external_import", "external_formatter"] {
        assert!(
            !text.lines().any(|line| line.contains(caller)
                && line.contains("-calls")
                && line.contains("crate::Local::")),
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn python_calls_resolve_to_last_same_module_definition() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-module-redefinition")?;
    // Local scope IDs must not read unrelated global symbols: invert both scope kinds.
    fs::write(
        root.path().join("a_unrelated.py"),
        "class First:\n    pass\nclass Second:\n    pass\ndef unrelated():\n    pass\n",
    )?;
    fs::write(
        root.path().join("index.py"),
        concat!(
            "def normalize(value):\n",
            "    return value\n",
            "normalize('before')\n",
            "def caller(value):\n",
            "    return normalize(value)\n",
            "class ImportTime:\n",
            "    value = normalize('class')\n",
            "def normalize(value):\n",
            "    return value\n",
            "def local_owner():\n",
            "    def normalize(value):\n",
            "        return value\n",
            "    return normalize('nested')\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let mut caller_targets: Vec<(u32, Confidence)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == 5)
        .filter_map(|edge| {
            let source = node_location(&graph, edge.source)?;
            let target = node_location(&graph, edge.target)?;
            (source.path == "index.py"
                && source.name.ends_with(".caller")
                && target.path == "index.py"
                && target.name.ends_with(".normalize"))
            .then_some((target.line, edge.confidence))
        })
        .collect();
    caller_targets.sort_unstable();
    assert_eq!(
        caller_targets,
        vec![(8, Confidence::Inferred)],
        "function-body calls must select the final runtime binding as inferred:\n{}",
        render(&graph)
    );
    let mut module_targets: Vec<(u32, Confidence)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == 3)
        .filter_map(|edge| {
            let source = node_location(&graph, edge.source)?;
            let target = node_location(&graph, edge.target)?;
            (source.path == "index.py"
                && target.path == "index.py"
                && target.name.ends_with(".normalize"))
            .then_some((target.line, edge.confidence))
        })
        .collect();
    module_targets.sort_unstable();
    assert_eq!(
        module_targets,
        vec![(1, Confidence::Exact)],
        "top-level calls must use the latest definition already executed:\n{}",
        render(&graph)
    );
    let line = 7;
    let mut targets: Vec<(u32, Confidence)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == line)
        .filter_map(|edge| {
            let source = node_location(&graph, edge.source)?;
            let target = node_location(&graph, edge.target)?;
            (source.path == "index.py"
                && target.path == "index.py"
                && target.name.ends_with(".normalize"))
            .then_some((target.line, edge.confidence))
        })
        .collect();
    targets.sort_unstable();
    assert_eq!(
        targets,
        vec![(1, Confidence::Exact)],
        "definition-time call at line {line} must use the latest prior binding:\n{}",
        render(&graph)
    );
    let local_targets: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == 13)
        .filter_map(|edge| {
            let source = node_location(&graph, edge.source)?;
            let target = node_location(&graph, edge.target)?;
            (source.path == "index.py" && source.name.ends_with(".local_owner"))
                .then_some((target.line, edge.confidence))
        })
        .collect();
    assert_eq!(
        local_targets,
        vec![(11, Confidence::Exact)],
        "a unique local definition must shadow repeated module definitions:\n{}",
        render(&graph)
    );
    Ok(())
}

/// Scans, extracts and resolves a whole root, as a full index build does.
fn corpus_graph(root: &Path) -> std::io::Result<Graph> {
    use crate::domain::facts::{Coverage, Facts};

    crate::infra::memory_limit::watch();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .map_err(io::Error::other)?;
    pool.install(|| {
        let read = |record: &FileRecord, content: Option<&[u8]>| match content {
            Some(bytes) => extract(record, bytes),
            None => Facts {
                coverage: Coverage::Unreadable,
                ..Facts::default()
            },
        };
        // With no previous records, the scan extracts every source from the
        // bytes it hashed, including the same text decoding as the index.
        let changes = crate::infra::scan::scan(root, &[], &[], i64::MAX, Some(&read))?;
        assert_eq!(changes.records.len(), changes.facts.len());
        for (record, facts) in changes.records.iter().zip(&changes.facts) {
            if record.role.is_extracted()
                && facts
                    .as_ref()
                    .is_none_or(|facts| facts.coverage == Coverage::Unreadable)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    record.path.clone(),
                ));
            }
        }
        Ok(build(&changes.records, changes.facts))
    })
}

#[test]
fn static_modifiers_are_read_before_the_method_name() {
    assert!(static_modifier("static concat(...targets)", "concat"));
    assert!(static_modifier(
        "public static async *items<T>(x: T)",
        "items"
    ));
    assert!(static_modifier(
        "@render() static render(options)",
        "render"
    ));
    assert!(!static_modifier(
        "render(options) { return static_render }",
        "render"
    ));
    assert!(!static_modifier(
        "@Inject(static) handle(request)",
        "handle"
    ));
    assert!(!static_modifier("concat(...targets)", "concat"));
}

#[test]
fn parameter_counts_come_from_the_declaration_list() {
    let count = super::parameter_count;
    assert_eq!(
        count("@GetMapping(PREFIX) public List<User> list()", "list"),
        Some((0, 0, false))
    );
    assert_eq!(
        count(
            "public JsonWriter value(Map<String, Long> v, int x)",
            "value"
        ),
        Some((2, 2, false))
    );
    assert_eq!(
        count(
            "public static <T> T fromJson(String json, Class<T> classOfT)",
            "fromJson"
        ),
        Some((2, 2, false))
    );
    assert_eq!(
        count("void log(String format, Object... args)", "log"),
        Some((2, 2, true))
    );
    assert_eq!(
        count("fun <T> run(block: () -> T): T", "run"),
        Some((1, 1, false))
    );
    assert_eq!(
        count(
            "internal inline fun build(action: Writer.() -> Unit): String",
            "build"
        ),
        Some((1, 1, false))
    );
    assert_eq!(
        count(
            "func join(_ parts: [String], separator: String = \", \", open: String = \"(\")",
            "join"
        ),
        Some((1, 3, false))
    );
    assert_eq!(
        count(
            "Task Send(object request, CancellationToken ct = default)",
            "Send"
        ),
        Some((1, 2, false))
    );
    assert_eq!(
        count(
            "fun all(limit: Int = Registry.LIMIT, x: Map<A, B> = mapOf())",
            "all"
        ),
        Some((0, 2, false))
    );
    assert_eq!(count("const value = 1", "value"), None);
}

#[test]
fn julia_dispatch_reads_only_supported_nominal_parameter_types() {
    let signature = "function Base.convert(value::Tuple{Queue, Other}, item::Queue = nothing)";
    assert_eq!(
        super::julia_parameter_type(signature, "convert", 1),
        Some("Queue")
    );
    assert_eq!(
        super::julia_method_accepts(signature, "convert", 1),
        Some(true)
    );
    assert_eq!(
        super::julia_parameter_type(signature, "convert", 0),
        None,
        "generic tuple annotations stay unknown"
    );
    assert_eq!(
        super::julia_parameter_name("Base.length(value = …)", "length", 0),
        Some("value"),
        "compacted signatures retain parameter names for facts-backed types"
    );
    assert_eq!(
        super::julia_parameter_name("Base.find(value::Queue; strict::Bool=false)", "find", 0),
        None,
        "keyword signatures stay unknown"
    );
    assert_eq!(
        super::julia_method_accepts("Base.find(value::Queue; strict::Bool=false)", "find", 2),
        Some(false),
        "Julia keyword parameters do not add positional arity"
    );
    assert_eq!(
        super::julia_parameter_name("Base.convert(value::T) where T", "convert", 0),
        None,
        "type variables stay unknown"
    );
    assert_eq!(
        super::julia_parameter_name("Base.length(value) …", "length", 0),
        None,
        "clipped signatures stay unknown"
    );

    assert_eq!(
        super::julia_parameter_type("Base.join(values::Queue...)", "join", 2),
        Some("Queue")
    );
    assert_eq!(
        super::julia_parameter_type("Base.find(value::Queue; strict::Bool=false)", "find", 0),
        None,
        "keyword signatures stay unknown"
    );
    assert_eq!(
        super::julia_parameter_type("Base.convert(value::T) where T", "convert", 0),
        None,
        "type variables stay unknown"
    );
}

fn targets_at(
    graph: &Graph,
    caller_suffix: &str,
    line: u32,
    kind: crate::domain::graph::EdgeKind,
) -> Vec<(Confidence, String)> {
    let mut targets: Vec<(Confidence, String)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == kind && edge.line == line)
        .filter(|edge| {
            graph
                .symbols
                .get(edge.source as usize)
                .is_some_and(|source| source.qualified.ends_with(caller_suffix))
        })
        .filter_map(|edge| {
            graph
                .symbols
                .get(edge.target as usize)
                .map(|target| (edge.confidence, target.signature.to_string()))
        })
        .collect();
    targets.sort();
    targets
}

#[test]
fn swift_calls_select_equal_arity_overloads_by_external_labels() -> std::io::Result<()> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve/swift-labels-app");
    let graph = graph_of(&root)?;

    let matching = targets_at(
        &graph,
        "Codec.run",
        5,
        crate::domain::graph::EdgeKind::Calls,
    );
    assert_eq!(matching.len(), 1, "matching label must select one overload");
    assert_eq!(matching[0].0, Confidence::Exact);
    assert!(
        matching[0].1.contains("base radix: Int"),
        "selected: {matching:?}"
    );

    let mismatched = targets_at(
        &graph,
        "Codec.run",
        6,
        crate::domain::graph::EdgeKind::Calls,
    );
    assert!(
        mismatched.is_empty(),
        "wrong labels must not resolve: {mismatched:?}"
    );
    Ok(())
}

#[test]
fn swift_calls_skip_only_defaulted_parameters() {
    assert!(swift_source_identity_matches(
        "render(_:columns?:root:header:separator?:)",
        "render(_:root:header:)"
    ));
    assert!(swift_source_identity_matches(
        "render(_:root:header:separator?:)",
        "render(_:root:header:)"
    ));
    assert!(swift_source_identity_matches("render(_?:_:)", "render(_:)"));
    assert!(!swift_source_identity_matches(
        "render(_:columns:root:header:)",
        "render(_:root:header:)"
    ));
    assert!(!swift_source_identity_matches(
        "render(_:root:header?:)",
        "render(_:header:root:)"
    ));
}

#[test]
fn swift_call_resolves_overload_with_omitted_default_parameters() -> std::io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve/swift-app");
    let graph = graph_of(&root)?;
    let targets = targets_at(&graph, "main", 9, crate::domain::graph::EdgeKind::Calls);

    assert_eq!(
        targets.len(),
        1,
        "defaulted labels select one overload: {targets:?}"
    );
    assert!(
        targets[0].1.contains("U: CustomStringConvertible"),
        "selected: {targets:?}"
    );
    Ok(())
}

#[test]
fn objective_c_message_sends_keep_full_selectors() -> std::io::Result<()> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve/objc-selectors-app");
    let graph = graph_of(&root)?;
    let calls = crate::domain::graph::EdgeKind::Calls;

    let to = targets_at(&graph, "Sink.run", 6, calls);
    assert_eq!(to.len(), 1, "to selector must select one method: {to:?}");
    assert!(to[0].1.contains("to:"), "selected: {to:?}");
    assert_eq!(to[0].0, Confidence::Exact);

    let on = targets_at(&graph, "Sink.run", 7, calls);
    assert_eq!(on.len(), 1, "on selector must select one method: {on:?}");
    assert!(on[0].1.contains("on:"), "selected: {on:?}");
    assert_eq!(on[0].0, Confidence::Exact);

    let mismatched = targets_at(&graph, "Sink.run", 8, calls);
    assert!(
        mismatched.is_empty(),
        "unknown selector pieces must not resolve: {mismatched:?}"
    );

    Ok(())
}

#[test]
fn objective_c_selector_expression_resolves_its_full_selector() -> std::io::Result<()> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve/objc-selectors-app");
    let graph = graph_of(&root)?;
    let selector = targets_at(&graph, "Sink.run", 9, crate::domain::graph::EdgeKind::Uses);
    assert_eq!(
        selector.len(),
        1,
        "@selector must resolve to its method: {selector:?}"
    );
    assert_eq!(selector[0].0, Confidence::Inferred);
    assert!(selector[0].1.contains("on:"), "selected: {selector:?}");

    let mismatched = targets_at(&graph, "Sink.run", 10, crate::domain::graph::EdgeKind::Uses);
    assert!(
        mismatched.is_empty(),
        "unknown selector pieces must not resolve: {mismatched:?}"
    );

    let reset_call = targets_at(
        &graph,
        "Sink.run",
        11,
        crate::domain::graph::EdgeKind::Calls,
    );
    assert_eq!(
        reset_call.len(),
        1,
        "zero-argument selector must resolve: {reset_call:?}"
    );
    assert_eq!(reset_call[0].0, Confidence::Exact);

    let reset_selector = targets_at(&graph, "Sink.run", 12, crate::domain::graph::EdgeKind::Uses);
    assert_eq!(
        reset_selector.len(),
        1,
        "zero-argument @selector must resolve: {reset_selector:?}"
    );
    assert_eq!(reset_selector[0].0, Confidence::Inferred);
    assert!(reset_selector[0].1.contains("reset"));
    Ok(())
}

#[test]
fn julia_base_extensions_dispatch_on_typed_arguments() -> std::io::Result<()> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resolve/julia-dispatch-app");
    let graph = graph_of(&root)?;
    let calls = crate::domain::graph::EdgeKind::Calls;

    let queue = targets_at(&graph, "App.queue_size", 6, calls);
    assert_eq!(
        queue.len(),
        1,
        "typed Queue call must select only its most-specific extension: {queue:?}"
    );
    assert_eq!(queue[0].0, Confidence::Inferred);
    assert!(queue[0].1.contains("Base.length"));
    assert!(!queue[0].1.contains("Other"));
    let queue_edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == calls && edge.line == 6)
        .filter(|edge| {
            graph
                .symbols
                .get(edge.source as usize)
                .is_some_and(|source| source.qualified.ends_with("App.queue_size"))
        })
        .collect();
    assert_eq!(
        queue_edges.len(),
        1,
        "Queue source targets must stay unique"
    );
    let queue_target = &graph.symbols[queue_edges[0].target as usize];
    assert_eq!(graph.files[queue_target.file as usize].path, "src/types.jl");
    assert_eq!(queue_target.line, 8);
    assert!(
        !queue_target.signature.contains("::"),
        "long method signature must exercise the facts-backed annotation fallback: {}",
        queue_target.signature
    );

    let other = targets_at(&graph, "App.other_size", 10, calls);
    assert_eq!(
        other.len(),
        1,
        "typed Other call must select one extension: {other:?}"
    );
    assert_eq!(other[0].0, Confidence::Inferred);
    assert!(other[0].1.contains("Base.length") && other[0].1.contains("Other"));
    assert!(!other[0].1.contains("Queue"));
    let other_edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == calls && edge.line == 10)
        .filter(|edge| {
            graph
                .symbols
                .get(edge.source as usize)
                .is_some_and(|source| source.qualified.ends_with("App.other_size"))
        })
        .collect();
    assert_eq!(
        other_edges.len(),
        1,
        "Other source targets must stay unique"
    );
    let other_target = &graph.symbols[other_edges[0].target as usize];
    assert_eq!(graph.files[other_target.file as usize].path, "src/types.jl");
    assert_eq!(other_target.line, 9);

    let unknown = targets_at(&graph, "App.unknown_size", 14, calls);
    assert!(
        unknown.is_empty(),
        "untyped call must remain unresolved: {unknown:?}"
    );
    Ok(())
}

#[test]
fn rust_closure_calls_follow_generic_trait_bounds_and_shadowing() -> std::io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/resolve/rust-closure-trait-bounds");
    let graph = graph_of(&root)?;
    let calls = crate::domain::graph::EdgeKind::Calls;
    let targets = |caller_suffix: &str, line: u32| {
        graph
            .edges
            .iter()
            .filter(|edge| edge.kind == calls && edge.line == line)
            .filter(|edge| {
                graph
                    .symbols
                    .get(edge.source as usize)
                    .is_some_and(|source| source.qualified.ends_with(caller_suffix))
            })
            .filter_map(|edge| {
                graph
                    .symbols
                    .get(edge.target as usize)
                    .map(|target| (edge.confidence, target))
            })
            .collect::<Vec<_>>()
    };

    let bounded = targets("bounded", 20);
    assert_eq!(bounded.len(), 2, "bounded closure targets: {bounded:?}");
    assert!(bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Exact
            && target.qualified.ends_with("Readable::value")
            && target.line == 2
    }));
    assert!(bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Inferred
            && target.qualified.ends_with("Concrete::value")
            && target.line == 58
    }));
    assert!(
        bounded
            .iter()
            .all(|(_, target)| !target.qualified.ends_with("Unrelated::value"))
    );

    let where_bounded = targets("where_bounded", 39);
    assert_eq!(
        where_bounded.len(),
        2,
        "where-bounded closure target: {where_bounded:?}"
    );
    assert!(where_bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Exact
            && target.qualified.ends_with("Readable::value")
            && target.line == 2
    }));
    assert!(where_bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Inferred
            && target.qualified.ends_with("Concrete::value")
            && target.line == 58
    }));

    let impl_bounded = targets("Wrapper::read", 67);
    assert_eq!(
        impl_bounded.len(),
        2,
        "impl-bounded closure targets: {impl_bounded:?}"
    );
    assert!(impl_bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Exact
            && target.qualified.ends_with("Readable::value")
            && target.line == 2
    }));
    assert!(impl_bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Inferred
            && target.qualified.ends_with("Concrete::value")
            && target.line == 58
    }));

    let impl_where_bounded = targets("WhereWrapper::read", 79);
    assert_eq!(
        impl_where_bounded.len(),
        2,
        "impl where-bounded closure targets: {impl_where_bounded:?}"
    );
    assert!(impl_where_bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Exact
            && target.qualified.ends_with("Readable::value")
            && target.line == 2
    }));
    assert!(impl_where_bounded.iter().any(|(confidence, target)| {
        *confidence == Confidence::Inferred
            && target.qualified.ends_with("Concrete::value")
            && target.line == 58
    }));

    let shadowed = targets("shadowed", 26);
    assert_eq!(shadowed.len(), 1, "shadowed closure target: {shadowed:?}");
    assert_eq!(shadowed[0].0, Confidence::Exact);
    assert!(shadowed[0].1.qualified.ends_with("Other::value"));
    assert_eq!(shadowed[0].1.line, 14);

    let unbounded = targets("unbounded", 31);
    assert!(
        unbounded.is_empty(),
        "unbounded closure target: {unbounded:?}"
    );
    Ok(())
}

#[test]
fn python_not_implemented_bases_dispatch_to_local_overrides() -> std::io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("python-not-implemented-dispatch")?;
    fs::write(
        root.path().join("contracts.py"),
        concat!(
            "class Decoder:\n",
            "    def decode(self, data):\n",
            "        raise NotImplementedError()\n",
            "    def flush(self):\n",
            "        raise NotImplementedError\n",
            "class TextDecoder(Decoder):\n",
            "    def decode(self, data):\n",
            "        return data.decode()\n",
            "class PassthroughDecoder(Decoder):\n",
            "    def decode(self, data):\n",
            "        return data\n",
            "    def flush(self):\n",
            "        return b''\n",
            "class InheritedDecoder(PassthroughDecoder):\n",
            "    pass\n",
        ),
    )?;
    fs::write(
        root.path().join("consumer.py"),
        concat!(
            "from contracts import Decoder\n",
            "def decode(decoder: Decoder, data: bytes):\n",
            "    return decoder.decode(data)\n",
            "def flush(decoder: Decoder):\n",
            "    return decoder.flush()\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let target_lines = |caller: &str, line: u32| {
        let mut targets: Vec<(u32, Confidence)> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == line)
            .filter_map(|edge| {
                let source = graph.symbols.get(edge.source as usize)?;
                let target = graph.symbols.get(edge.target as usize)?;
                (graph.files.get(source.file as usize)?.path == "consumer.py"
                    && source.qualified.ends_with(caller)
                    && graph.files.get(target.file as usize)?.path == "contracts.py")
                    .then_some((target.line, edge.confidence))
            })
            .collect();
        targets.sort_unstable();
        targets
    };
    assert_eq!(
        target_lines(".decode", 3),
        vec![
            (2, Confidence::Exact),
            (7, Confidence::Inferred),
            (10, Confidence::Inferred)
        ],
        "a call through a contract names the declared member and each local override:\n{}",
        render(&graph)
    );
    assert_eq!(
        target_lines(".flush", 5),
        vec![(4, Confidence::Exact), (12, Confidence::Inferred)],
        "Python contract stubs must dispatch through inherited overrides:\n{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn rust_private_trait_objects_reach_methods_in_descendants() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-private-trait")?;
    root.write("src/lib.rs", "mod actions;")?;
    root.write(
        "src/actions/mod.rs",
        r#"mod child;
trait Open { fn open(&self); }
pub(super) static ROWS: &[&(dyn Open + Sync)] = &[];
"#,
    )?;
    root.write(
        "src/actions/child.rs",
        r#"use super::ROWS;
fn read() {
    for row in ROWS.iter() {
        row.open();
    }
}
fn direct(row: &dyn super::Open) { row.open(); }
"#,
    )?;
    let graph = graph_of(root.path())?;
    for (caller, line, confidence) in [
        ("read", 4, Confidence::Inferred),
        ("direct", 7, Confidence::Exact),
    ] {
        let hits = targets_at(&graph, caller, line, EdgeKind::Calls);
        assert!(
            matches!(hits.as_slice(), [(found, signature)]
            if *found == confidence && signature.contains("fn open(&self)")),
            "{hits:?}"
        );
    }
    Ok(())
}

#[test]
fn rust_dispatch_distinguishes_variants_derives_and_implementations() -> io::Result<()> {
    let cases = [
        (
            "variants",
            r#"enum Packet {
    Data(Data),
}
enum Data { Byte(u8) }
struct Size(u8);
fn read(value: u8) -> (Packet, Size) {
    use Packet::*;
    (Data(self::Data::Byte(value)), Size(value))
}
fn typed(value: u8) -> Data { Data::Byte(value) }
"#,
            &[
                ("Data", 8, 2),
                ("Byte", 8, 4),
                ("Size", 8, 5),
                ("Byte", 10, 4),
            ][..],
        ),
        (
            "derive",
            r#"#[derive(Debug)]
#[repr(transparent)]
pub(crate) struct Inner(u8);
impl std::fmt::Display for Inner {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(out, "{}", self.0) }
}
struct Wrap { inner: Inner }
impl std::fmt::Display for Wrap {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(out)
    }
}
impl std::fmt::Debug for Wrap {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(out)
    }
}
"#,
            &[("fmt", 10, 5)],
        ),
        (
            "trait_and_derive",
            r#"trait Debug { fn read(&self) -> u8; }
trait Read { fn read(&self) -> u8; }
#[derive(Debug)] struct Row;
impl Read for Row { fn read(&self) -> u8 { 1 } }
struct Wrap { row: Row }
impl Debug for Wrap {
    fn read(&self) -> u8 { self.row.read() }
}
"#,
            &[("read", 7, 4)],
        ),
        (
            "quoted_derive",
            r#"use std::fmt::{Debug, Display, Formatter, Result};
struct Row([u8; stringify!(#[derive(Debug)] struct Row;).len()]);
impl Display for Row { fn fmt(&self, _: &mut Formatter) -> Result { Ok(()) } }
struct Wrap { row: Row }
impl Debug for Wrap {
    fn fmt(&self, f: &mut Formatter) -> Result { self.row.fmt(f) }
}
"#,
            &[("fmt", 6, 3)],
        ),
        (
            "implementations",
            r#"mod model;
mod actions;
use model::Row;
use actions::Open;
mod decoy {
    pub struct Row;
    impl Row { pub fn open(&self) {} }
}
pub fn run(row: &Row) { row.open(); }

use actions::Take;
pub fn take_row(row: Row) -> usize { row.take() }
pub fn copy(row: Row) -> Row { row.clone() }
"#,
            &[("open", 9, 4), ("take", 12, 7)],
        ),
        (
            "tuple",
            r#"trait Check<T> { fn test(&self, t: T) -> bool; }
impl Check<char> for &[u8] {
    fn test(&self, t: char) -> bool { t.is_ascii() }
}
impl Check<(char,)> for &[u8] {
    fn test(&self, t: (char,)) -> bool { t.0.is_ascii() }
}
impl Check<char> for &str {
    fn test(&self, t: char) -> bool { self.as_bytes().test(t) }
}
impl Check<(char,)> for &str {
    fn test(&self, t: (char,)) -> bool { self.as_bytes().test(t) }
}
"#,
            &[("test", 9, 3), ("test", 12, 6)],
        ),
        (
            "slice_argument",
            r#"trait Mark { type Point; }
struct Cursor;
impl<T> Mark for &[T] { type Point = Cursor; }
trait Gap<P = Self> { fn gap(&self, p: &P) -> usize; }
impl<T> Gap for &[T] {
    fn gap(&self, p: &Self) -> usize { self.len() - p.len() }
}
impl<'a, T> Gap<<&'a [T] as Mark>::Point> for &'a [T] {
    fn gap(&self, _: &<&'a [T] as Mark>::Point) -> usize { self.len() }
}
fn range(a: &str, b: &str) -> usize {
    a.as_bytes().gap(&b.as_bytes())
}
fn other(a: &str, c: Cursor) -> usize {
    a.as_bytes().gap(&c)
}
"#,
            &[("gap", 12, 6), ("gap", 15, 9)],
        ),
        (
            "erased_result",
            r#"trait P { type V; }
impl<T> P for T { type V = u8; }
type Out<T> = <T as P>::V;
trait Make: Sized {
    fn build(x: Self) -> Out<Self>;
    fn next() -> Out<Self>;
}
struct A;
struct B;
impl Make for A {
    fn build(_: Self) -> Out<Self> { 1 }
    fn next() -> Out<Self> { Make::build(B) }
}
impl Make for B {
    fn build(_: Self) -> Out<Self> { 2 }
    fn next() -> Out<Self> { 0 }
}
"#,
            &[("build", 12, 15)],
        ),
        (
            "tail",
            r#"trait Make: Sized {
    fn build(n: u8) -> Result<Self, ()>;
    fn next(n: u8) -> Result<Self, ()>;
}
struct Item;
impl Make for Item {
    fn build(n: u8) -> Result<Self, ()> { Ok(Item) }
    fn next(n: u8) -> Result<Self, ()> {
        Make::build(n)
    }
}
struct Other;
impl Make for Other {
    fn build(n: u8) -> Result<Self, ()> { Ok(Other) }
    fn next(n: u8) -> Result<Self, ()> {
        let _first: Result<Item, ()> = Make::build(n);
        Make::build(n)
    }
}
"#,
            &[("build", 9, 7), ("build", 16, 2), ("build", 17, 14)],
        ),
        (
            "type_arguments",
            r#"mod model {
    pub struct Table<T> { value: Option<T> }
    impl<T> Table<T> {
        pub fn new() -> Self { Self { value: None } }
    }
}
use crate::model::Table;
fn open() { _ = Table::<()>::new(); }
fn plain() { let _: Table<()> = Table::new(); }
"#,
            &[("new", 8, 4), ("new", 9, 4)],
        ),
        (
            "imported",
            r#"mod model {
    pub enum Data { Byte(u8) }
}
enum Packet {
    Data(model::Data),
}
use crate::model::Data;
use crate::Packet::*;
fn read() -> Packet { Data(Data::Byte(1)) }
fn inner() -> Packet {
    use crate::model::Data;
    use crate::Packet::*;
    Data(Data::Byte(2))
}
"#,
            &[
                ("Byte", 9, 2),
                ("Data", 9, 5),
                ("Byte", 13, 2),
                ("Data", 13, 5),
            ],
        ),
        (
            "generic",
            r#"trait Make<T>: Sized {
    fn build(n: T) -> Self;
    fn next(n: u8) -> Self;
}
struct Item;
impl Make<u8> for Item {
    fn build(_: u8) -> Self { Item }
    fn next(n: u8) -> Self { Make::build(n) }
}
impl Make<u16> for Item {
    fn build(_: u16) -> Self { Item }
    fn next(n: u8) -> Self { Make::build(n) }
}
"#,
            &[("build", 8, 2), ("build", 12, 2)],
        ),
        (
            "nested",
            r#"trait Make: Sized {
    fn build() -> Self;
    fn next() -> Self;
}
struct Item;
impl Make for Item {
    fn build() -> Self { Item }
    fn next() -> Self { Make::build() }
}
struct Other;
impl Make for Other {
    fn build() -> Self { Other }
    fn next() -> Self {
        let _f = |_: fn()| -> Item { Make::build() };
        Other
    }
}
"#,
            &[("build", 8, 7), ("build", 14, 2)],
        ),
        (
            "byvalue",
            r#"#[derive(Copy, Clone)]
struct Inner;
trait CopyOut { fn clone(self) -> Self; }
impl CopyOut for Inner {
    fn clone(self) -> Self { self }
}
struct Wrap { inner: Inner }
impl Clone for Wrap {
    fn clone(&self) -> Self {
        Wrap { inner: self.inner.clone() }
    }
}
"#,
            &[("clone", 10, 5)],
        ),
        (
            "conditional",
            r#"use std::fmt::Display;
struct Token;
#[derive(Debug)]
struct Inner<T>(T);
impl<T> Display for Inner<T> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { out.write_str("ok") }
}
struct Wrap { inner: Inner<Token> }
impl std::fmt::Debug for Wrap {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(out)
    }
}
"#,
            &[("fmt", 11, 6)],
        ),
    ];
    for (case, source, expected) in cases {
        let root = crate::infra::testdir::TestDir::new("rust-dispatch")?;
        root.write("src/lib.rs", source)?;
        if case == "slice_argument" {
            let array = crate::infra::testdir::TestDir::new("rust-array-argument")?;
            fs::write(
                array.path().join("lib.rs"),
                source
                    .replace("struct Cursor;", "type Cursor = [u8; 2];")
                    .replace("c: Cursor", "c: [u8; 2]"),
            )?;
            let graph = graph_of(array.path())?;
            assert!(!graph.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.line == 15
                    && graph
                        .symbols
                        .get(edge.target as usize)
                        .is_some_and(|target| target.line == 6)
            }));
        }
        if case == "implementations" {
            root.write(
                "src/model.rs",
                r#"#[cfg(feature = "native")]
#[derive(Clone)]
pub struct Row { text: String }
#[cfg(not(feature = "native"))]
#[derive(Clone)]
pub struct Row { text: Vec<u8> }
"#,
            )?;
            root.write(
                "src/actions.rs",
                r#"use crate::model::Row;
pub trait Open { fn open(&self); }
impl Open for Row {
    fn open(&self) {}
}

pub trait Take { fn take(self) -> usize; }
impl Take for Row {
    fn take(self) -> usize { 1 }
}
impl Take for &Row {
    fn take(self) -> usize { 2 }
}
trait Hidden { fn clone(&self) -> u8; }
impl Hidden for Row {
    fn clone(&self) -> u8 { 1 }
}
"#,
            )?;
        }
        let graph = graph_of(root.path())?;
        let mut calls: Vec<_> = graph
            .edges
            .iter()
            .filter_map(|edge| {
                let target = graph.symbols.get(edge.target as usize)?;
                if edge.kind != EdgeKind::Calls {
                    return None;
                }
                let file = if case == "implementations" {
                    "src/actions.rs"
                } else {
                    "src/lib.rs"
                };
                assert_eq!(graph.files[target.file as usize].path, file, "{case}");
                Some((target.name.as_str(), edge.line, target.line))
            })
            .collect();
        calls.sort_unstable_by_key(|&(name, line, target)| (line, target, name));
        assert_eq!(calls, expected, "{case}");
    }
    Ok(())
}

#[test]
fn rust_list_methods_distinguish_slices_and_fixed_arrays() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-array-receiver")?;
    root.write(
        "src/lib.rs",
        r#"pub trait Width { fn width(&self) -> usize; }
impl<T> Width for &[T] {
    fn width(&self) -> usize { self.len() }
}
impl<T, const N: usize> Width for [T; N] {
    fn width(&self) -> usize { N }
}
impl<T, const N: usize> Width for &[T; N] {
    fn width(&self) -> usize { N }
}
pub struct View<'a, T> { items: &'a [T] }
impl<T> View<'_, T> {
    pub fn count(&self) -> usize { self.items.width() }
}
pub fn count_arg(items: &[u8]) -> usize { items.width() }
pub fn count_array(items: &[u8; 3]) -> usize { items.width() }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls && target.name == "width")
                .then_some((edge.line, target.line))
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(calls, [(13, 3), (15, 3), (16, 6)]);
    Ok(())
}

#[test]
fn rust_borrowed_self_precedes_an_inherent_method_after_deref() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-borrowed-self")?;
    root.write(
        "src/lib.rs",
        r#"pub struct Frame(pub u8);
impl Frame {
    pub fn score(&self) -> u8 { self.0 }
}
pub trait Rate { fn score(&self) -> u8; }
impl Rate for &Frame {
    fn score(&self) -> u8 { (*self).score() + 1 }
}
pub trait Rank {
    fn rank(&self, other: &Self) -> (u8, u8, u8);
    fn compare(&self, other: &Self) -> bool;
}
impl Rank for &Frame {
    fn rank(&self, other: &Self) -> (u8, u8, u8) {
        let own = self.score();
        let next = other.score();
        let direct = (*self).score();
        (own, next, direct)
    }
    fn compare(&self, other: &Self) -> bool {
        other.score() == (*self).score()
    }
}
mod hidden {
    pub trait Decoy { fn score(&self) -> u8; }
    impl Decoy for &super::Frame {
        fn score(&self) -> u8 { self.0 + 2 }
    }
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls && target.name == "score")
                .then_some((edge.line, target.line))
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(calls, [(7, 3), (15, 7), (17, 3), (21, 3), (21, 7)]);
    Ok(())
}

#[test]
fn rust_literal_dispatch_keeps_byte_prefixes_and_borrows() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-literals")?;
    root.write(
        "src/lib.rs",
        r##"pub trait Class { fn probe(self) -> bool; }
impl Class for char {
    fn probe(self) -> bool { self.is_ascii() }
}
impl Class for u8 {
    fn probe(self) -> bool { self.is_ascii() }
}
impl<'a> Class for &'a u8 {
    fn probe(self) -> bool { *self == 0 }
}
impl Class for &char {
    fn probe(self) -> bool { *self == 'x' }
}
pub fn value() -> bool { Class::probe(b'\x60') }
pub fn borrowed() -> bool { Class::probe(&b'x') }
pub fn scalar() -> bool { Class::probe('x') }
pub fn reference() -> bool { Class::probe(&'x') }
pub trait Width { fn width(&self) -> usize; }
impl Width for [u8] {
    fn width(&self) -> usize { self.len() }
}
impl Width for str {
    fn width(&self) -> usize { self.len() }
}
pub fn bytes() -> usize { b"abc".width() }
pub fn raw() -> usize { br#"xyz"#.width() }
pub fn plain() -> usize { "abc".width() }
pub trait Distance { fn distance(&self, end: &Self) -> usize; }
impl Distance for [u8] {
    fn distance(&self, end: &Self) -> usize { self.len() - end.len() }
}
impl<'a> Distance for &'a [u8] {
    fn distance(&self, end: &Self) -> usize { end.len() - self.len() }
}
impl Distance for str {
    fn distance(&self, end: &Self) -> usize { self.len() - end.len() }
}
impl Distance for &str {
    fn distance(&self, end: &Self) -> usize { end.len() - self.len() }
}
pub fn span() -> usize {
    let a = &b"abc"[..];
    let b = &a[1..];
    a.distance(b)
}
pub fn length() -> usize {
    let a = "abc";
    a.distance(&a[1..])
}
"##,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls
                && matches!(target.name.as_str(), "probe" | "width" | "distance"))
            .then_some((edge.line, target.line))
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(
        calls,
        [
            (14, 6),
            (15, 9),
            (16, 3),
            (17, 12),
            (25, 20),
            (26, 20),
            (27, 23),
            (44, 30),
            (48, 36)
        ]
    );
    Ok(())
}

#[test]
fn rust_slice_overloads_keep_the_shared_trait_when_the_argument_is_unknown() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-slice-trait")?;
    root.write(
        "src/lib.rs",
        r#"pub trait Inspect<T = Self> { fn inspect_item(&self, item: &T) -> bool; }
impl<T> Inspect for &[T] {
    fn inspect_item(&self, item: &Self) -> bool { self.len() == item.len() }
}
impl<T> Inspect<usize> for &[T] {
    fn inspect_item(&self, item: &usize) -> bool { self.len() == *item }
}
pub mod client;
"#,
    )?;
    root.write(
        "src/client.rs",
        r#"use super::Inspect;
pub fn check() -> bool {
    let a = &b"abc"[..];
    let b = &a[1..];
    b.inspect_item(&a)
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let hits = targets_at(&graph, "check", 5, EdgeKind::Calls);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, Confidence::Inferred);
    assert!(hits[0].1.contains("item: &T"), "{hits:?}");
    Ok(())
}

#[test]
fn rust_delegation_distinguishes_borrowed_and_sliced_arguments() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-delegation")?;
    root.write(
        "src/lib.rs",
        r#"trait Accept<T> { fn accepts(&self, value: T) -> bool; }
impl Accept<u8> for [u8] {
    fn accepts(&self, value: u8) -> bool { self.contains(&value) }
}
impl Accept<&u8> for [u8] {
    fn accepts(&self, value: &u8) -> bool { self.accepts(*value) }
}
impl Accept<&[u8]> for [u8] {
    fn accepts(&self, value: &[u8]) -> bool { self == value }
}
impl<const N: usize> Accept<[u8; N]> for [u8] {
    fn accepts(&self, value: [u8; N]) -> bool { self.accepts(&value[..]) }
}
impl Accept<&str> for [u8] {
    fn accepts(&self, value: &str) -> bool { self.accepts(value.as_bytes()) }
}
impl Accept<u8> for [char] {
    fn accepts(&self, value: u8) -> bool { self.contains(&char::from(value)) }
}
impl Accept<&u8> for [char] {
    fn accepts(&self, value: &u8) -> bool { self.len() > 1 && self[1..].accepts(value) }
}
impl Accept<&char> for [u8] {
    fn accepts(&self, value: &char) -> bool { if *value == 'x' { return true; } let value = &&'x'; self.accepts(*value) }
}
impl Accept<char> for [u8] {
    fn accepts(&self, value: char) -> bool { value.is_ascii() }
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls && target.name == "accepts")
                .then_some((edge.line, target.line))
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(calls, [(6, 3), (12, 9), (15, 9)]);
    Ok(())
}

#[test]
fn rust_projected_fields_follow_the_pinned_struct_only() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-projected-fields")?;
    root.write(
        "src/lib.rs",
        r#"use std::pin::Pin;
use pin_project_lite::pin_project;
struct Channel;
impl Channel { fn tick(&self) -> u8 { 1 } }
struct Timer;
impl Timer { fn tick(&self) -> u8 { 2 } }
pin_project! {
    struct Task { #[pin] inner: Channel }
}
impl Task {
    fn run(self: Pin<&mut Self>) -> u8 {
        let state = self.project();
        state.inner.tick()
    }
}
struct Custom { inner: Channel }
struct View { inner: Timer }
impl Custom {
    fn project(self: Pin<&mut Self>) -> View { View { inner: Timer } }
    fn run(self: Pin<&mut Self>) -> u8 {
        let this = self.project();
        this.inner.tick()
    }
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (target.name == "tick").then_some((edge.line, target.line, edge.confidence))
        })
        .collect();
    calls.sort_unstable_by_key(|row| row.0);
    assert_eq!(
        calls,
        [(13, 4, Confidence::Inferred), (22, 6, Confidence::Inferred)]
    );
    Ok(())
}

#[test]
fn rust_local_items_are_visible_throughout_their_own_block() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-local-items")?;
    root.write(
        "src/lib.rs",
        r#"fn choose(left: bool) -> usize {
    const SIZE: usize = 1;
    let n = if left {
        let value = SIZE;
        const SIZE: usize = 2;
        value
    } else {
        static SIZE: usize = 3;
        SIZE
    };
    n + SIZE
}
fn conditional() -> usize {
    const SIZE: usize = 1;
    {
        #[cfg(unix)]
        const SIZE: usize = 2;
        SIZE
    }
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut uses: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (target.name == "SIZE").then_some((edge.line, target.line, edge.confidence))
        })
        .collect();
    uses.sort_unstable_by_key(|row| (row.0, row.1));
    assert_eq!(
        uses,
        [
            (4, 5, Confidence::Exact),
            (9, 8, Confidence::Exact),
            (11, 2, Confidence::Exact),
            (18, 14, Confidence::Inferred),
            (18, 17, Confidence::Inferred)
        ]
    );
    Ok(())
}

#[test]
fn rust_scoped_receiver_aliases_follow_each_import_site() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-local-alias")?;
    root.write(
        "src/lib.rs",
        r#"mod items;
fn first() {
    use crate::items::Left as Slot;
    let f = |item: Slot| item.run();
}
fn second() {
    use crate::items::Left as Slot;
    let f = |item: Slot| item.run();
}
fn last() {
    use crate::items::Right as Slot;
    let f = |item: Slot| item.run();
}
"#,
    )?;
    root.write("src/items.rs", "pub struct Left;\nimpl Left { pub fn run(self) {} }\npub struct Right;\nimpl Right { pub fn run(self) {} }\n")?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (target.name == "run").then_some((edge.line, target.line))
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(calls, [(4, 2), (8, 2), (12, 4)]);
    Ok(())
}

#[test]
fn rust_imports_never_reach_an_associated_type_of_the_same_name() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-import-associated")?;
    root.write("src/lib.rs", "mod items;\nmod user;\n")?;
    root.write(
        "src/items.rs",
        "pub trait Item {}\npub trait Named { type Item; }\nimpl<T: Copy> Named for &T {\n    type Item = u8;\n}\n",
    )?;
    root.write(
        "src/user.rs",
        "use crate::items::Item;\nstruct Own;\nimpl Item for Own {}\n",
    )?;
    let graph = graph_of(root.path())?;
    let targets: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| graph.symbols.get(edge.target as usize))
        .filter(|target| target.name == "Item")
        .map(|target| target.line)
        .collect();
    assert_eq!(targets, [1, 1]);
    Ok(())
}

#[test]
fn rust_file_macro_arguments_do_not_prove_a_test_entry() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-test-macro-entry")?;
    root.write(
        "tests/suite.rs",
        r#"struct Dir;
impl Dir { fn path(&self) {} }
macro_rules! suite { ($name:ident, $body:expr) => { #[test] fn $name() { ($body)(Dir); } }; }
suite!(case, |dir: Dir| { dir.path(); });
#[test]
fn explicit() { let dir: Dir = Dir; dir.path(); }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut paths: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let target = graph.symbols.get(edge.target as usize)?;
            (target.name == "path").then_some((edge.line, edge.kind, edge.confidence))
        })
        .collect();
    paths.sort_unstable_by_key(|row| row.0);
    assert_eq!(
        paths,
        [
            (4, EdgeKind::Tests, Confidence::Inferred),
            (6, EdgeKind::Tests, Confidence::Exact),
        ]
    );
    Ok(())
}

#[test]
fn rust_explicit_test_target_resolves_declared_siblings_before_library_modules() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-test-target-siblings")?;
    root.write(
        "Cargo.toml",
        "[package]\nname = \"sibling\"\nversion = \"1.0.0\"\nautotests = false\n[[test]]\nname = \"suite\"\npath = \"tests/all.rs\"\n",
    )?;
    root.write("src/lib.rs", "pub mod service;\n")?;
    root.write("tests/all.rs", "mod service;\nmod cases;\n")?;
    let implementation = "pub struct Client;\nimpl Client { pub fn send(&self) {} }\n";
    root.write("src/service.rs", implementation)?;
    root.write("tests/service.rs", implementation)?;
    root.write("tests/unused.rs", implementation)?;
    root.write(
        "tests/cases.rs",
        "use crate::service::Client;\nuse sibling::service::Client as Library;\nfn dispatch(c: Client) { c.send(); }\nfn library(c: Library) { c.send(); }\n",
    )?;
    let graph = graph_of(root.path())?;
    let calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let source = graph.symbols.get(edge.source as usize)?;
            let target = graph.symbols.get(edge.target as usize)?;
            (target.name == "send").then(|| {
                (
                    source.name.as_str(),
                    graph.files[target.file as usize].path.as_str(),
                )
            })
        })
        .collect();
    assert_eq!(
        calls,
        [
            ("dispatch", "tests/service.rs"),
            ("library", "src/service.rs")
        ]
    );
    Ok(())
}

#[test]
fn rust_methods_do_not_cross_cargo_target_roots() -> std::io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-cargo-target-method-scope")?;
    fs::create_dir_all(root.path().join("src"))?;
    fs::create_dir_all(root.path().join("examples"))?;
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"target-scope\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    fs::write(
        root.path().join("src/lib.rs"),
        concat!(
            "pub struct DirEntry;\n",
            "impl DirEntry {\n",
            "    pub fn path(&self) {}\n",
            "}\n",
            "pub struct ChildEntry;\n",
            "impl ChildEntry {\n",
            "    pub fn value(&self) {}\n",
            "}\n",
            "pub fn library_call(entry: &DirEntry) {\n",
            "    entry.path();\n",
            "}\n",
            "pub fn library_child_call(entry: &ChildEntry) {\n",
            "    entry.value();\n",
            "}\n",
        ),
    )?;
    fs::write(
        root.path().join("examples/walk.rs"),
        concat!(
            "mod inner;\n",
            "struct DirEntry;\n",
            "impl DirEntry {\n",
            "    fn path(&self) {}\n",
            "}\n",
            "fn example_call(entry: &DirEntry) {\n",
            "    entry.path();\n",
            "}\n",
            "fn child_call(entry: &inner::ChildEntry) {\n",
            "    entry.value();\n",
            "}\n",
        ),
    )?;
    fs::create_dir_all(root.path().join("examples/walk"))?;
    fs::write(
        root.path().join("examples/walk/inner.rs"),
        concat!(
            "pub struct ChildEntry;\n",
            "impl ChildEntry {\n",
            "    pub fn value(&self) {}\n",
            "}\n",
        ),
    )?;

    let graph = graph_of(root.path())?;
    let targets = |caller: &str, line: u32| {
        let mut found: Vec<(String, u32)> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == line)
            .filter_map(|edge| {
                let source = graph.symbols.get(edge.source as usize)?;
                let target = graph.symbols.get(edge.target as usize)?;
                source
                    .qualified
                    .ends_with(caller)
                    .then(|| (graph.files[target.file as usize].path.clone(), target.line))
            })
            .collect();
        found.sort_by(|left, right| (left.0.as_str(), left.1).cmp(&(right.0.as_str(), right.1)));
        found
    };

    assert_eq!(
        targets("library_call", 10),
        vec![("src/lib.rs".to_owned(), 3)],
        "library calls must not bind to example target methods:\n{}",
        render(&graph)
    );
    assert_eq!(
        targets("example_call", 7),
        vec![("examples/walk.rs".to_owned(), 4)],
        "example calls must stay within their own Cargo target:\n{}",
        render(&graph)
    );
    assert_eq!(
        targets("library_child_call", 13),
        vec![("src/lib.rs".to_owned(), 7)],
        "library submodule candidates must not leak into example modules:\n{}",
        render(&graph)
    );
    assert_eq!(
        targets("child_call", 10),
        vec![("examples/walk/inner.rs".to_owned(), 3)],
        "target module files must inherit their Cargo root method scope:\n{}",
        render(&graph)
    );
    Ok(())
}

#[cfg(all(
    feature = "lang-typescript",
    feature = "lang-python",
    feature = "lang-rust"
))]
#[test]
fn nested_typed_parameters_override_outer_parameters() -> std::io::Result<()> {
    let cases = [
        (
            "scope.ts",
            concat!(
                "class Outer { run(): string { return 'outer'; } }\n",
                "class Inner { run(): string { return 'inner'; } }\n",
                "function enclosing(value: Outer) {\n",
                "  function nested(value: Inner) { value.run(); }\n",
                "  function sibling(value: Outer) { value.run(); }\n",
                "  value.run();\n}\n",
            ),
        ),
        (
            "scope.py",
            concat!(
                "class Outer:\n    def run(self): return 'outer'\n",
                "class Inner:\n    def run(self): return 'inner'\n",
                "def enclosing(value: Outer):\n",
                "    def nested(value: Inner): value.run()\n",
                "    def sibling(value: Outer): value.run()\n",
                "    value.run()\n",
            ),
        ),
        (
            "scope.rs",
            concat!(
                "struct Outer;\nimpl Outer { fn run(&self) -> u8 { 1 } }\n",
                "struct Inner;\nimpl Inner { fn run(&self) -> u8 { 2 } }\n",
                "fn enclosing(value: Outer) {\n",
                "    fn nested(value: Inner) { value.run(); }\n",
                "    fn sibling(value: Outer) { value.run(); }\n",
                "    value.run();\n}\n",
            ),
        ),
    ];
    for (path, source) in cases {
        let root = crate::infra::testdir::TestDir::new("nested-typed-parameters")?;
        root.write(path, source)?;
        let graph = graph_of(root.path())?;
        for (caller, owner) in [
            ("nested", "Inner"),
            ("sibling", "Outer"),
            ("enclosing", "Outer"),
        ] {
            let found: Vec<_> = graph
                .edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .filter_map(|edge| {
                    let source = graph.symbols.get(edge.source as usize)?;
                    let target = graph.symbols.get(edge.target as usize)?;
                    (source.name == caller && target.name == "run")
                        .then(|| target.qualified.replace("::", "."))
                })
                .collect();
            assert_eq!(found.len(), 1, "{path} {caller}: {found:?}");
            assert!(
                found[0].ends_with(&format!(".{owner}.run")),
                "{path} {caller}: {found:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn rust_calls_respect_mutually_exclusive_unix_cfg_gates() -> std::io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-cfg-platform-calls")?;
    fs::create_dir_all(root.path().join("src"))?;
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"cfg-platform\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    fs::write(
        root.path().join("src/lib.rs"),
        concat!(
            "mod api {\n",
            "    #[cfg(unix)]\n",
            "    pub fn open_existing_regular() {}\n",
            "    #[cfg(not(unix))]\n",
            "    pub fn open_existing_regular() {}\n",
            "}\n",
            "#[cfg(unix)]\n",
            "fn touch_stamp() {\n",
            "    api::open_existing_regular();\n",
            "}\n",
            "fn acquire() {\n",
            "    api::open_existing_regular();\n",
            "}\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let targets = |caller: &str, line: u32| {
        let mut lines: Vec<(u32, Confidence)> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == line)
            .filter_map(|edge| {
                let source = graph.symbols.get(edge.source as usize)?;
                let target = graph.symbols.get(edge.target as usize)?;
                (source.qualified.ends_with(caller)
                    && target.qualified.ends_with("api::open_existing_regular"))
                .then_some((target.line, edge.confidence))
            })
            .collect();
        lines.sort_unstable();
        lines
    };
    assert_eq!(
        targets("touch_stamp", 9),
        vec![(3, Confidence::Inferred)],
        "a Unix-only caller must exclude the not(unix) implementation and keep the conflicting sibling ambiguous:\n{}",
        render(&graph)
    );
    assert_eq!(
        targets("acquire", 12),
        vec![(3, Confidence::Inferred), (5, Confidence::Inferred)],
        "an unguarded caller must retain both platform alternatives without exact dispatch:\n{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn member_values_respect_local_import_shadowing() -> std::io::Result<()> {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "python",
            &[
                ("api.py", "def callback(): return 1\n"),
                (
                    "consumer.py",
                    concat!(
                        "import api\n",
                        "class Local:\n    def callback(self): return 2\n",
                        "def imported(): return api.callback\n",
                        "def shadowed(api: Local): return api.callback\n",
                        "def unknown(api: object): return api.callback\n",
                    ),
                ),
            ],
        ),
        (
            "go",
            &[
                ("go.mod", "module example\n\ngo 1.25\n"),
                (
                    "api/api.go",
                    "package api\nfunc Callback() int { return 1 }\n",
                ),
                (
                    "consumer.go",
                    concat!(
                        "package example\nimport \"example/api\"\n",
                        "type Local struct{}\nfunc (value Local) Callback() int { return 2 }\n",
                        "func imported() func() int { callback := api.Callback; return callback }\n",
                        "func shadowed(api Local) func() int { callback := api.Callback; return callback }\n",
                        "func unknown(api interface{ Callback() int }) func() int { callback := api.Callback; return callback }\n",
                    ),
                ),
            ],
        ),
    ];
    for (language, files) in cases {
        let root = crate::infra::testdir::TestDir::new("member-value-shadowing")?;
        for (path, source) in *files {
            root.write(path, source)?;
        }
        let graph = graph_of(root.path())?;
        let mut values: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Uses)
            .filter_map(|edge| {
                let source = graph.symbols.get(edge.source as usize)?;
                let target = graph.symbols.get(edge.target as usize)?;
                if !target.name.eq_ignore_ascii_case("callback") {
                    return None;
                }
                let local = graph.members.iter().any(|&(owner, member)| {
                    member == edge.target && graph.symbols[owner as usize].name == "Local"
                });
                Some((source.name.as_str(), local, edge.confidence))
            })
            .collect();
        values.sort_unstable();
        assert_eq!(
            values,
            [
                ("imported", false, Confidence::Exact),
                ("shadowed", true, Confidence::Exact),
            ],
            "{language}: {}",
            render(&graph)
        );
    }
    Ok(())
}

fn mention_targets(files: &[(&str, &str)]) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let dir = crate::infra::testdir::TestDir::new("mention-evidence")?;
    for (path, content) in files {
        dir.write(path, content)?;
    }
    let graph = graph_of(dir.path())?;
    let mut targets = Vec::new();
    for edge in graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Mentions)
    {
        if let Some(location) = node_location(&graph, edge.target) {
            targets.push(
                location
                    .name
                    .rsplit('.')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
    }
    targets.sort();
    Ok(targets)
}

#[test]
fn a_document_mention_needs_whole_word_evidence() -> Result<(), Box<dyn std::error::Error>> {
    let api = "class Cat:\n    def eat(self):\n        return 1\n";
    assert_eq!(
        mention_targets(&[
            ("api.py", api),
            ("catalog.md", "# Nutrition\n\n`eat` your vegetables.\n")
        ])?,
        Vec::<String>::new()
    );
    assert_eq!(
        mention_targets(&[
            ("api.py", api),
            ("cat.md", "# Nutrition\n\n`eat` your vegetables.\n")
        ])?,
        ["eat"]
    );
    Ok(())
}

#[test]
fn a_standalone_owner_mention_is_evidence_for_its_member() -> Result<(), Box<dyn std::error::Error>>
{
    let api = "class Widget:\n    def run(self):\n        return 1\n";
    assert_eq!(
        mention_targets(&[
            ("api.py", api),
            ("guide.md", "# API\n\n`Widget` exposes `run`.\n")
        ])?,
        ["Widget", "run"]
    );
    Ok(())
}

#[test]
fn a_mention_of_a_class_is_not_its_constructor() -> Result<(), Box<dyn std::error::Error>> {
    let text = "# API\n\nUse `Pipeline` for all.\n";
    for (path, api) in [
        (
            "lib/a.dart",
            "class Pipeline {\n  const Pipeline();\n  void run() {}\n}\n",
        ),
        (
            "A.java",
            "public class Pipeline {\n  public Pipeline() {}\n  void run() {}\n}\n",
        ),
    ] {
        assert_eq!(
            mention_targets(&[(path, api), ("guide.md", text)])?,
            ["Pipeline"],
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn css_selectors_resolve_class_attributes_and_stylesheet_imports() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("css-selectors")?;
    root.write(
        "src/page.tsx",
        "import './styles.css';\nexport function Page() {\n  return <div className=\"card featured\">hi</div>;\n}\n",
    )?;
    root.write(
        "src/styles.css",
        "/* .ghost */\n.card { color: red; }\n.featured:hover { color: blue; }\n",
    )?;
    root.write("shop/page.html", "<main class=\"card\">Cart</main>\n")?;
    root.write(
        "shop/styles.css",
        "@import './base.css';\n.card { color: green; }\n",
    )?;
    root.write("shop/base.css", "body { margin: 0; }\n")?;
    root.write("src/base.css", "body { padding: 1rem; }\n")?;
    let graph = graph_of(root.path())?;
    assert_eq!(source_sites::check("css-selectors", &graph)?, 2);
    let mut mentions: Vec<(String, String, Confidence)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Uses)
        .filter_map(|edge| {
            let source = node_location(&graph, edge.source)?;
            let target = node_location(&graph, edge.target)?;
            (target.path == "src/styles.css").then(|| {
                (
                    source.name.to_owned(),
                    target.name.to_owned(),
                    edge.confidence,
                )
            })
        })
        .collect();
    mentions.sort();
    assert_eq!(
        mentions,
        [
            (
                "src/page.Page".to_owned(),
                "src/styles.css.card".to_owned(),
                Confidence::Inferred
            ),
            (
                "src/page.Page".to_owned(),
                "src/styles.css.featured".to_owned(),
                Confidence::Inferred
            ),
        ],
        "{}",
        render(&graph)
    );
    assert!(
        graph.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Imports
                && node_location(&graph, edge.source)
                    .is_some_and(|source| source.path == "src/page.tsx")
                && node_location(&graph, edge.target)
                    .is_some_and(|target| target.path == "src/styles.css")
        }),
        "{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn rust_custom_iterator_item_resolves_associated_type() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-assoc-item")?;
    root.write(
        "main.rs",
        "struct Inner;\nimpl Inner { fn ping(&self) -> u32 { 1 } }\nstruct Parents;\nimpl Iterator for Parents {\n    type Item = Inner;\n    fn next(&mut self) -> Option<Inner> { None }\n}\nfn make() -> Parents { Parents }\nfn run() -> u32 {\n    let it = make();\n    for item in it {\n        return item.ping();\n    }\n    0\n}\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    assert!(
        text.lines()
            .any(|line| line.contains("crate::run -calls?-> crate::Inner::ping @12")),
        "{text}"
    );
    Ok(())
}

#[test]
fn rust_generic_bound_receiver_resolves_trait_method_through_reference() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-bound-receiver")?;
    root.write(
        "main.rs",
        "trait Matcher { fn count(&self) -> usize { 0 } }\nstruct Decoy;\nimpl Decoy { fn count(&self) -> usize { 9 } }\nimpl<'a, M: Matcher> Matcher for &'a M {\n    fn count(&self) -> usize {\n        (*self).count()\n    }\n}\nfn use_it(m: impl Matcher) -> usize { m.count() }\n",
    )?;
    let graph = graph_of(root.path())?;
    let calls: Vec<(String, String, Confidence)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .filter_map(|edge| {
            let source = node_location(&graph, edge.source)?;
            let target = node_location(&graph, edge.target)?;
            Some((
                source.name.to_owned(),
                target.name.to_owned(),
                edge.confidence,
            ))
        })
        .collect();
    assert!(
        calls.iter().any(|(source, target, confidence)| {
            source == "crate::M::count"
                && target == "crate::Matcher::count"
                && *confidence == Confidence::Exact
        }),
        "{calls:?}\n{}",
        render(&graph)
    );
    assert!(
        !calls
            .iter()
            .any(|(_, target, _)| target == "crate::Decoy::count"),
        "{calls:?}"
    );
    Ok(())
}

#[test]
fn rust_receivers_follow_values_aliases_and_own_library_paths() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-receiver-values")?;
    fs::create_dir_all(root.path().join("src/imp"))?;
    fs::create_dir_all(root.path().join("benches"))?;
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[lib]\nname = \"demo\"\nbench = false\n",
    )?;
    fs::write(
        root.path().join("src/lib.rs"),
        concat!(
            "#[path = \"imp/shared.rs\"]\npub mod unix;\n",
            "#[path = \"imp/shared.rs\"]\npub mod windows;\n",
            "pub mod lowargs;\npub mod other;\n",
            "pub struct Item;\nimpl Item { pub fn hit(&self) {} }\n",
            "pub struct Builder { items: Vec<Item> }\n",
            "impl Builder {\n",
            "    pub fn new() -> Builder { Builder { items: Vec::new() } }\n",
            "    pub fn first(&self) -> Option<&Item> { self.items.first() }\n",
            "    pub fn deref_call(&self) { (*self).walk(); }\n",
            "    pub fn walk(&self) {}\n}\n",
            "pub type Alias = Builder;\npub use crate::lowargs::Separator;\n",
            "pub fn by_alias() { Alias::new().walk(); }\n",
            "pub fn by_let(b: &Builder) { let first = b.first(); first.unwrap().hit(); }\n",
            "pub fn by_loop(b: &Builder) { for item in b.items.iter() { item.hit(); } }\n",
            "pub fn by_closure(b: &Builder) { b.items.iter().for_each(|item| item.hit()); }\n",
            "pub fn by_local_use() { use crate::lowargs::Separator as Sep; Sep::new(); }\n",
            "pub fn by_other_use() { use crate::other::Separator as Sep; Sep::new(); }\n",
            "pub fn by_second_name() { crate::windows::shared(); }\n",
        ),
    )?;
    fs::write(
        root.path().join("src/imp/shared.rs"),
        "pub fn shared() {}\n",
    )?;
    let separator =
        "pub struct Separator;\nimpl Separator {\n    pub fn new() -> Separator { Separator }\n}\n";
    fs::write(root.path().join("src/lowargs.rs"), separator)?;
    fs::write(root.path().join("src/other.rs"), separator)?;
    fs::write(
        root.path().join("benches/bench.rs"),
        "use demo::{Builder, Separator};\nfn bench() { Builder::new(); Separator::new(); }\n",
    )?;
    let text = render(&graph_of(root.path())?);
    for edge in [
        "by_alias -calls-> demo::Builder::new",
        "by_let -calls?-> demo::Item::hit",
        "by_loop -calls?-> demo::Item::hit",
        "by_closure -calls?-> demo::Item::hit",
        "deref_call -calls-> demo::Builder::walk",
        "by_local_use -calls-> lowargs::Separator::new",
        "by_other_use -calls-> other::Separator::new",
        "by_second_name -calls-> unix::shared",
        "bench -calls-> demo::Builder::new",
        "bench -calls-> lowargs::Separator::new",
    ] {
        assert!(text.contains(edge), "{edge}\n{text}");
    }
    for wrong in [
        "by_local_use -calls-> other::Separator::new",
        "by_other_use -calls-> lowargs::Separator::new",
    ] {
        assert!(!text.contains(wrong), "{wrong}\n{text}");
    }
    Ok(())
}

#[test]
fn rust_closures_distinguish_same_named_key_value_and_error_methods() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-closure-owners")?;
    root.write(
        "lib.rs",
        r#"use std::collections::HashMap;

#[derive(Eq, Hash, PartialEq)]
pub struct Key(u32);
pub struct Entry(u32);
pub struct Failure(u32);

impl Key { fn rank(&self) -> u32 { self.0 } }
impl Entry { fn rank(&self) -> u32 { self.0 } }
impl Failure { fn rank(&self) -> u32 { self.0 } }

pub fn by_key(map: &HashMap<Key, Entry>) -> Option<u32> {
    map.keys().next().map(|key| key.rank())
}
pub fn by_value(map: &HashMap<Key, Entry>) -> Option<u32> {
    map.values().next().map(|item| item.rank())
}
pub fn by_get(map: &HashMap<Key, Entry>, key: &Key) -> Option<u32> {
    map.get(key).map(|item| item.rank())
}
pub fn keep(map: &mut HashMap<Key, Entry>) {
    map.retain(|key, item| key.rank() < item.rank())
}
pub fn stable(items: &mut [Entry]) {
    items.sort_by_key(|item| item.rank())
}
pub fn compare(items: &mut [Entry]) {
    items.sort_by(|a, b| a.rank().cmp(&b.rank()))
}
pub fn by_result(value: Result<Entry, Failure>) -> Result<Entry, u32> {
    value.map_err(|error| error.rank())
}
pub fn by_ok(value: Result<Entry, Failure>) -> Result<u32, Failure> {
    value.map(|item| item.rank())
}
pub fn fallback(value: Result<Entry, Failure>) -> u32 {
    value.map_or_else(|error| error.rank(), |_| 0)
}
pub fn both(value: Result<Entry, Failure>) -> u32 {
    value.map_or_else(|error| error.rank(), /* success */ move |item| item.rank())
}
pub fn reversed(value: Result<Failure, Entry>) -> u32 {
    value.map_or_else(
        |error| error.rank(),
        |_| 0,
    )
}
pub fn success(value: Result<Failure, Entry>) -> u32 {
    value.map_or_else(|_| 0, |item| item.rank())
}
pub fn optional(value: Option<Entry>) -> u32 {
    value.map_or_else(|| 0, |item| item.rank())
}
pub struct Custom;
impl Custom {
    fn map_or_else(&self, first: fn(Key) -> u32, second: fn(Entry) -> u32) -> u32 {
        first(Key(1)) + second(Entry(2))
    }
}
pub fn custom(value: Custom) -> u32 {
    value.map_or_else(|key| key.rank(), |_| 0)
}
pub fn by_filter(items: &[Entry]) -> u32 {
    items.iter().filter(|item| item.rank() > 0).fold(0, |sum, item| sum + item.rank())
}
pub fn by_max(items: &[Entry]) -> Option<&Entry> {
    items.iter().max_by(|a, b| a.rank().cmp(&b.rank()))
}
pub fn by_last(items: &[Entry]) -> Option<u32> {
    items.last().map(|item| item.rank())
}
pub fn by_error(value: Result<Entry, Failure>) -> Option<u32> {
    value.err().map(|error| error.rank())
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls = Vec::new();
    for edge in &graph.edges {
        if edge.kind != EdgeKind::Calls {
            continue;
        }
        let target = &graph.symbols[edge.target as usize];
        if target.name != "rank" {
            continue;
        }
        let source = &graph.symbols[edge.source as usize];
        assert_eq!(edge.confidence, Confidence::Inferred);
        calls.push((source.name.as_str(), target.qualified.as_str()));
    }
    calls.sort_unstable();
    assert_eq!(
        calls,
        [
            ("both", "crate::Entry::rank"),
            ("both", "crate::Failure::rank"),
            ("by_error", "crate::Failure::rank"),
            ("by_filter", "crate::Entry::rank"),
            ("by_get", "crate::Entry::rank"),
            ("by_key", "crate::Key::rank"),
            ("by_last", "crate::Entry::rank"),
            ("by_max", "crate::Entry::rank"),
            ("by_ok", "crate::Entry::rank"),
            ("by_result", "crate::Failure::rank"),
            ("by_value", "crate::Entry::rank"),
            ("compare", "crate::Entry::rank"),
            // The own `map_or_else` hands a `Key` over.
            ("custom", "crate::Key::rank"),
            ("fallback", "crate::Failure::rank"),
            ("keep", "crate::Entry::rank"),
            ("keep", "crate::Key::rank"),
            ("optional", "crate::Entry::rank"),
            ("reversed", "crate::Entry::rank"),
            ("stable", "crate::Entry::rank"),
            ("success", "crate::Failure::rank"),
        ]
    );
    Ok(())
}

#[test]
fn rust_borrowed_values_keep_their_declaration_and_ignore_local_names() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-borrowed-values")?;
    root.write(
        "lib.rs",
        r#"trait Flag {}
struct First;
struct Second;
impl Flag for First {}
impl Flag for Second {}
const FLAGS: &[&dyn Flag] = &[&First, &Second];
fn select() {}
fn register(select: u32) -> u32 { let n = &select; *n }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut used = Vec::new();
    for edge in &graph.edges {
        if edge.kind != EdgeKind::Uses {
            continue;
        }
        let target = &graph.symbols[edge.target as usize];
        if edge.line == 6 && matches!(target.name.as_str(), "First" | "Second") {
            let source = &graph.symbols[edge.source as usize];
            assert_eq!(source.name.as_str(), "FLAGS");
            assert_eq!(edge.confidence, Confidence::Exact);
            used.push(target.name.as_str());
        }
        assert!(edge.line != 8 || target.name != "select");
    }
    used.sort_unstable();
    assert_eq!(used, ["First", "Second"]);
    Ok(())
}

#[test]
fn rust_pattern_names_and_type_parameters_hide_unrelated_items() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-pattern-shadowing")?;
    root.write(
        "lib.rs",
        r#"fn local() -> u32 { 3 }
fn consume<T>(_: T) {}
enum Input { Item { local: u32 } }
fn tuple() {
    let (local, _) = (local(), 2);
    consume(&local);
}
fn field(input: Input) {
    match input { Input::Item { local } => consume(local) }
    consume(local);
}
struct Parameter;
struct Holder<Parameter> { item: Parameter }
fn generic<Parameter>(item: Parameter) { consume(item) }
fn concrete(item: Parameter) { consume(item) }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut witnesses = Vec::new();
    for edge in &graph.edges {
        let Some(target) = graph.symbols.get(edge.target as usize) else {
            continue;
        };
        if matches!(target.name.as_str(), "local" | "Parameter") {
            witnesses.push((edge.line, edge.kind.id(), target.name.as_str()));
        }
    }
    witnesses.sort_unstable();
    assert_eq!(
        witnesses,
        [
            (5, "calls", "local"),
            (10, "uses", "local"),
            (15, "uses", "Parameter"),
        ]
    );
    Ok(())
}

#[test]
fn rust_macro_closures_tuple_fields_and_method_bounds_type_receivers() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("rust-macro-receivers")?;
    fs::write(
        root.path().join("lib.rs"),
        concat!(
            "pub struct Dir;\nimpl Dir { pub fn path(&self) {} }\n",
            "pub struct Item;\nimpl Item { pub fn hit(&self) {} }\n",
            "pub trait Matcher { fn find(&self); }\n",
            "pub trait Printer { fn find(&self); }\n",
            "pub struct Pair(pub Item);\n",
            "impl Pair { pub fn first(&self) { self.0.hit(); } }\n",
            "pub struct Host<M> { m: M }\n",
            "impl<M: Matcher> Host<M> {\n",
            "    pub fn by_bound(&self) { self.m.find(); }\n",
            "    pub fn last(&self) {}\n}\n",
            "macro_rules! suite { ($name:ident, $body:expr) => {}; }\n",
            "suite!(case, |dir: Dir, item: Item| { dir.path(); item.hit(); });\n",
        ),
    )?;
    let text = render(&graph_of(root.path())?);
    for edge in [
        "Pair::first -calls-> crate::Item::hit",
        "Host::by_bound -calls?-> crate::Matcher::find",
        "-calls-> crate::Dir::path",
    ] {
        assert!(text.contains(edge), "{edge}\n{text}");
    }
    assert!(!text.contains("crate::Printer::find"), "{text}");
    Ok(())
}

#[test]
fn go_result_positions_keep_concrete_and_interface_dispatch_separate() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("go-position")?;
    root.write("go.mod", "module example.com/dispatch\n\ngo 1.22\n")?;
    root.write(
        "store.go",
        r#"package dispatch
type Reader interface { Read() }
type First struct{}
func (*First) Read() {}
type Second struct{}
func (*Second) Read() {}
func pair() (*First, *Second) { return nil, nil }
func swap() (*Second, *First) { return nil, nil }
func mixed() (*First, Reader) { return nil, nil }
func usePair() {
    a, b := pair()
    a.Read()
    b.Read()
}
func useSwap() {
    _, b := swap()
    b.Read()
}
func useMixed() {
    a, r := mixed()
    a.Read()
    r.Read()
}
func named() (a *Second, b *First) { return nil, nil }
func useNamed() {
    a, b := named()
    a.Read()
    b.Read()
}
func fault() (*First, error) { return nil, nil }
func (*First) Error() string { return "" }
func useFault() {
    _, err := fault()
    if err != nil { _ = err.Error() }
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut exact = Vec::new();
    let mut inferred = Vec::new();
    for edge in &graph.edges {
        let Some(method) = graph.symbols.get(edge.target as usize) else {
            continue;
        };
        assert!(edge.line != 34 || method.name != "Error");
        if edge.kind == EdgeKind::Calls && method.name == "Read" {
            if edge.confidence == Confidence::Exact {
                exact.push((edge.line, method.line));
            } else {
                inferred.push((edge.line, method.line));
            }
        }
    }
    exact.sort_unstable();
    inferred.sort_unstable();
    assert_eq!(
        exact,
        [(12, 4), (13, 6), (17, 4), (21, 4), (27, 6), (28, 4)]
    );
    assert!(inferred.contains(&(22, 6)), "{inferred:?}");
    Ok(())
}

#[test]
fn go_package_values_and_indexed_named_slices_resolve_in_their_declaring_package() -> io::Result<()>
{
    let root = crate::infra::testdir::TestDir::new("go-package-value")?;
    root.write("go.mod", "module example.com/dispatch\n\ngo 1.22\n")?;
    root.write(
        "model/item.go",
        r#"package model
type Item struct{}
func (*Item) Label() {}
func New() *Item { return nil }
"#,
    )?;
    root.write(
        "decl.go",
        r#"package dispatch
import m "example.com/dispatch/model"
type Items []*m.Item
func (Items) Label() {}
var current = m.New()
var literal = &m.Item{}
"#,
    )?;
    root.write(
        "read.go",
        r#"package dispatch
type Other struct{}
func (Other) Label() {}
func display(items Items) {
    items[0].Label()
    items.Label()
}
func fromCall() { current.Label() }
func fromLiteral() { literal.Label() }
func shadow(current Other) {
    current.Label()
}
func ranged(items Items) {
    for _, item := range items { item.Label() }
}
type Holder struct { item Other }
func fromField(h Holder) {
    current := h.item
    current.Label()
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            let method = graph.symbols.get(edge.target as usize)?;
            (edge.kind == EdgeKind::Calls && method.name == "Label")
                .then(|| (edge.line, graph.files[method.file as usize].path.as_str()))
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(
        calls,
        [
            (5, "model/item.go"),
            (6, "decl.go"),
            (8, "model/item.go"),
            (9, "model/item.go"),
            (11, "read.go"),
            (14, "model/item.go"),
            (19, "read.go")
        ]
    );
    Ok(())
}

#[test]
fn go_range_values_follow_fields_methods_variadics_and_package_tables() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("go-range-values")?;
    root.write("go.mod", "module example.com/range\n\ngo 1.22\n")?;
    root.write(
        "main.go",
        r#"package rangecheck

type Setting struct{}
func (s *Setting) IsSet() bool { return false }
var registry = map[string]*Setting{}

type Arg struct{}
func (a *Arg) Show() {}
func (a *Arg) GetType() *Arg { return nil }
type Expr struct{}
func (e *Expr) GetArgs() []*Arg { return nil }
type Args []*Arg
type Holder struct { args Args }
func (h *Holder) RangeNamedSlice() { for _, a := range h.args { a.Show() } }

type Command struct {
    commands []*Command
    parent *Command
    others []*Other
}
type Other struct{}
func (o *Other) Run() {}
func (c *Command) Ping() {}
func (c *Command) After() {}
func (c *Command) RangeShadow() { for _, c := range c.others { c.Run() }; c.After() }
func (c *Command) RangeField() { for _, x := range c.commands { x.Ping() } }
func (c *Command) RangeMethod(e *Expr) { for _, a := range e.GetArgs() { a.Show(); a.GetType() } }
func (c *Command) RangeVariadic(cmds ...*Command) { for _, x := range cmds { x.Ping() } }
func (c *Command) RangeParent() { for _, x := range c.parent.commands { x.Ping() } }
func RangeMap() { for _, s := range registry { s.IsSet() } }
type Stmt interface { Run() }
type StmtImpl struct{}
func (StmtImpl) Run() {}
func makeStmts() []Stmt { return []Stmt{StmtImpl{}} }
func UseStmts() { stmts := makeStmts(); stmts[0].Run() }
func (c *Command) Recursive() { c.Recursive() }
"#,
    )?;
    let graph = graph_of(root.path())?;
    let targets = |caller: &str| -> Vec<String> {
        let mut names: Vec<String> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls)
            .filter_map(|edge| {
                let source = graph.symbols.get(edge.source as usize)?;
                let target = graph.symbols.get(edge.target as usize)?;
                source
                    .qualified
                    .ends_with(caller)
                    .then(|| target.qualified.to_string())
            })
            .collect();
        names.sort();
        names
    };
    assert_eq!(targets("RangeField"), ["Command.Ping"]);
    assert_eq!(targets("RangeShadow"), ["Command.After", "Other.Run"]);
    assert_eq!(
        targets("RangeMethod"),
        ["Arg.GetType", "Arg.Show", "Expr.GetArgs"]
    );
    assert_eq!(targets("RangeVariadic"), ["Command.Ping"]);
    assert_eq!(targets("RangeParent"), ["Command.Ping"]);
    assert_eq!(targets("RangeNamedSlice"), ["Arg.Show"]);
    assert_eq!(targets("RangeMap"), ["Setting.IsSet"]);
    let stmts = targets("UseStmts");
    assert!(stmts.contains(&"Stmt.Run".to_string()), "{stmts:?}");
    assert!(stmts.contains(&"makeStmts".to_string()), "{stmts:?}");
    // A recursive call is no use of the method by someone else (`audit`, `show`).
    assert!(targets("Recursive").is_empty());
    Ok(())
}

#[test]
fn go_values_give_up_one_layer_per_use() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("go-value-layers")?;
    root.write("go.mod", "module example.com/layers\n\ngo 1.23\n")?;
    root.write(
        "types.go",
        r#"package layers

type Customer struct{ N int }
func (c Customer) Name() string { return "" }
type Group []Customer
func (g Group) Name() string { return "" }
type Item struct{}
func (i Item) Run() {}
type Registry map[string]Item
func (r Registry) Run() {}
type Seq func(yield func(int, Item) bool)
func (s Seq) Run() {}
type Base struct { Regs map[string]*Registry }
type Holder struct {
    Base
    Groups []Group
    Reg Registry
    Seq Seq
    Build func(n int) *Item
    Rows [][]Customer
}
type Loader interface { Load(key string) *Customer }
type Local = Group
var PkgGroups = []Group{}
var PkgReg = Registry{}
var first, second []*Item
var pkgTests = []struct {
    item *Item
    want string
}{
    {item: nil},
}
func AllGroups() []Group { return nil }
func Matrix() [][]Customer { return nil }
func MakeReg() (Registry, error) { return nil, nil }
"#,
    )?;
    // (body, receiver type of the only `Name` or `Run` call on line 3)
    let cases = [
        ("for _, g := range AllGroups() {\ng.Name() }", "Group"),
        ("for _, g := range h.Groups {\ng.Name() }", "Group"),
        ("for _, g := range PkgGroups {\ng.Name() }", "Group"),
        ("for _, g := range groups {\ng.Name() }", "Group"),
        ("for _, c := range customers {\nc.Name() }", "Customer"),
        (
            "for _, r := range Matrix() { for _, c := range r {\nc.Name() } }",
            "Customer",
        ),
        ("for _, r := range h.Rows {\nr[0].Name() }", "Customer"),
        ("for _, v := range h.Reg {\nv.Run() }", "Item"),
        ("for _, v := range PkgReg {\nv.Run() }", "Item"),
        ("for _, v := range h.Seq {\nv.Run() }", "Item"),
        (
            "r, _ := MakeReg(); for _, v := range r {\nv.Run() }",
            "Item",
        ),
        ("for _, v := range h.Regs {\nv.Run() }", "Registry"),
        ("for v := range items {\nv.Run() }", "Item"),
        ("for _, v := range second {\nv.Run() }", "Item"),
        ("p := h.Groups[0]\np.Name()", "Group"),
        ("p := h.Groups[1:][0][2]\np.Name()", "Customer"),
        ("p := h.Groups[0]; q := p\nq.Name()", "Group"),
        ("p, ok := h.Reg[\"a\"]; _ = ok\np.Run()", "Item"),
        ("p := <-items\np.Run()", "Item"),
        (
            "rows := make([]*Item, 2); rows = append(rows, nil)\nrows[0].Run()",
            "Item",
        ),
        ("rows := append(second, nil)\nrows[0].Run()", "Item"),
        ("p := new(Item)\np.Run()", "Item"),
        ("\nh.Build(1).Run()", "Item"),
        ("build := h.Build\nbuild(1).Run()", "Item"),
        (
            "build := func() *Item { return nil }\nbuild().Run()",
            "Item",
        ),
        ("p := l.Load(\"k\")\np.Name()", "Customer"),
        ("if v, ok := x.(*Item); ok {\nv.Run() }", "Item"),
        (
            "switch v := x.(type) { case Group:\nv.Name(); case *Customer: _ = v }",
            "Group",
        ),
        (
            "switch v := x.(type) { case Group: _ = v; case *Customer:\nv.Name() }",
            "Customer",
        ),
        ("select { case v := <-items:\nv.Run() }", "Item"),
        ("var a, b Group; _ = b\na.Name()", "Group"),
        (
            "g := groups; { g := customers[0]; _ = g }\ng[0].Name()",
            "Group",
        ),
        (
            "g := groups[0]; if true { g := g[0]\ng.Name() }",
            "Customer",
        ),
        (
            "func(g Customer) { _ = g }(h.Rows[0][0]); g := groups[0]\ng.Name()",
            "Group",
        ),
        ("var a Local\na.Name()", "Group"),
        (
            "tests := []struct{ name string; in *Item }{{}}; for _, tt := range tests {\ntt.in.Run() }",
            "Item",
        ),
        (
            "for _, tt := range []struct{ g Group }{} {\ntt.g.Name() }",
            "Group",
        ),
        (
            "tests := map[string]struct{ in struct{ g, h Customer } }{}; for _, tt := range tests {\ntt.in.h.Name() }",
            "Customer",
        ),
        (
            "for _, tt := range pkgTests { tt := tt\ntt.item.Run() }",
            "Item",
        ),
        ("one := struct{ Item }{}\none.Item.Run()", "Item"),
        ("for _, tt := range pkgTests {\ntt.want.Run() }", ""),
        ("for _, tt := range pkgTests {\ntt.Run() }", ""),
        // No type of the root has the called method on these values.
        ("\nh.Rows.Name()", ""),
        ("\nh.Rows[0].Name()", ""),
        ("for i := range h.Groups {\ni.Name() }", ""),
        ("for k := range h.Reg {\nk.Run() }", ""),
        ("PkgReg := x\nPkgReg.Run()", ""),
        ("second := len(groups) + 1\nsecond.Run()", ""),
    ];
    for (index, (body, _)) in cases.iter().enumerate() {
        root.write(
            &format!("case_{index}.go"),
            &format!(
                "package layers\nfunc Case{index}(h Holder, groups []Group, items chan Item, l Loader, x any, customers ...Customer) {{ {body}\n}}\n"
            ),
        )?;
    }
    let graph = graph_of(root.path())?;
    for (index, (body, expected)) in cases.iter().enumerate() {
        let file = format!("case_{index}.go");
        let owners: Vec<&str> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Calls && edge.line == 3)
            .filter(|edge| {
                graph
                    .symbols
                    .get(edge.source as usize)
                    .is_some_and(|source| graph.files[source.file as usize].path.as_str() == file)
            })
            .filter_map(|edge| graph.symbols.get(edge.target as usize))
            .filter(|target| matches!(target.name.as_str(), "Name" | "Run"))
            .filter_map(|target| target.qualified.split('.').next())
            .collect();
        let expected: &[&str] = if expected.is_empty() {
            &[]
        } else {
            &[expected]
        };
        assert_eq!(owners, expected, "{body}");
    }
    Ok(())
}

#[test]
fn go_names_are_hidden_only_where_a_local_declares_them() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("go-local-extent")?;
    root.write("go.mod", "module example.com/extent\n\ngo 1.23\n")?;
    root.write("other/error.go", "package other\n\ntype Error struct{}\n")?;
    root.write(
        "extent.go",
        r#"package extent

import "example.com/extent/other"

type Row struct{}
type Reader interface{ Read() }
type Error struct{}

const Limit = 4

func (r *Row) Read()  {}
func size() int       { return 1 }
func parse[T any](v any) {}

var _ Reader = (*Row)(nil)

func Own() int {
    size := size()
    return size
}

func Sibling(on bool) {
    if on {
        size := "any"
        _ = size
    }
    size()
}

func Hidden(size func() int) {
    size()
    const Limit = 2
    _ = parse(Limit)
}

func Types(rows []int, i int) {
    use(parse[Row])
    _ = rows[Limit]
    _ = rows[i]
    _ = (*Row)(nil)
}

func (e *Error) As(err any) {
    _ = err.(*other.Error)
    _ = err.(*Error)
}
"#,
    )?;
    let graph = graph_of(root.path())?;
    let edges = |target: &str| -> Vec<(String, u32)> {
        graph
            .edges
            .iter()
            .filter(|edge| {
                graph
                    .symbols
                    .get(edge.target as usize)
                    .is_some_and(|symbol| {
                        let path = &graph.files[symbol.file as usize].path;
                        format!("{path}:{}", symbol.name) == target
                    })
            })
            .map(|edge| {
                let source = graph.symbols.get(edge.source as usize);
                let name = source.map_or("file", |symbol| symbol.qualified.as_str());
                (name.to_owned(), edge.line)
            })
            .collect()
    };
    let expected = |rows: &[(&str, u32)]| -> Vec<(String, u32)> {
        rows.iter()
            .map(|&(name, line)| (name.to_owned(), line))
            .collect()
    };
    assert_eq!(
        edges("extent.go:size"),
        expected(&[("Own", 18), ("Sibling", 27)])
    );
    assert_eq!(edges("extent.go:Limit"), expected(&[("Types", 38)]));
    // The method of a same-named type in another package is a user; its own type is not.
    assert_eq!(edges("other/error.go:Error"), expected(&[("Error.As", 44)]));
    assert_eq!(edges("extent.go:Error"), expected(&[]));
    assert_eq!(
        edges("extent.go:Row"),
        expected(&[("_", 15), ("Types", 37)])
    );
    Ok(())
}

#[test]
fn go_embed_patterns_resolve_to_indexed_files() -> io::Result<()> {
    // Expectations mirror a verified `go run` oracle (TASK 262 notes): a glob-matched
    // directory embeds its whole tree (the exclusion never applies to the match
    // itself), a literally named directory skips dot/underscore elements inside,
    // and `all:` lifts that skip.
    let root = crate::infra::testdir::TestDir::new("go-embed-resolution")?;
    let pkg = root.path().join("pkg");
    fs::create_dir_all(pkg.join("static/nested"))?;
    fs::create_dir_all(pkg.join("static/_partial"))?;
    fs::create_dir_all(pkg.join("static/.hidden"))?;
    fs::write(
        pkg.join("main.go"),
        concat!(
            "package main\n",
            "import (\n",
            "    \"embed\"\n",
            ")\n",
            "//go:embed static/*\n",
            "var glob embed.FS\n",
            "//go:embed static\n",
            "var bare embed.FS\n",
            "//go:embed all:static\n",
            "var everything embed.FS\n",
            "//go:embed ../escape.txt\n",
            "var escape string\n",
            "//go:embed missing.txt\n",
            "var missing string\n",
            "func main() {\n",
            "    println(glob, bare, everything, escape, missing)\n",
            "}\n",
        ),
    )?;
    fs::write(pkg.join("static/app.js"), "app")?;
    fs::write(pkg.join("static/nested/deep.css"), "deep")?;
    fs::write(pkg.join("static/_partial/skip.txt"), "skip")?;
    fs::write(pkg.join("static/.hidden/skip.txt"), "skip")?;
    fs::write(root.path().join("escape.txt"), "escape")?;

    let graph = graph_of(root.path())?;
    let text = render(&graph);
    let embeds: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("-embeds->"))
        .collect();
    let of = |symbol: &str| -> Vec<String> {
        embeds
            .iter()
            .filter(|line| line.starts_with(&format!("pkg.{symbol} ")))
            .map(|line| {
                line.rsplit_once("file:")
                    .map(|(_, rest)| rest[..rest.len() - 3].trim_end().to_string())
                    .unwrap_or_default()
            })
            .collect()
    };
    assert_eq!(
        of("glob"),
        [
            "pkg/static/.hidden/skip.txt",
            "pkg/static/_partial/skip.txt",
            "pkg/static/app.js",
            "pkg/static/nested/deep.css",
        ],
        "glob embeds:\n{}",
        embeds.join("\n")
    );
    assert_eq!(
        of("bare"),
        ["pkg/static/app.js", "pkg/static/nested/deep.css"],
        "bare embeds:\n{}",
        embeds.join("\n")
    );
    assert_eq!(
        of("everything"),
        [
            "pkg/static/.hidden/skip.txt",
            "pkg/static/_partial/skip.txt",
            "pkg/static/app.js",
            "pkg/static/nested/deep.css",
        ],
        "all: embeds:\n{}",
        embeds.join("\n")
    );
    for absent in ["escape.txt", "missing.txt"] {
        assert!(
            !embeds.iter().any(|line| line.contains(absent)),
            "unexpected {absent} in:\n{}",
            embeds.join("\n")
        );
    }
    Ok(())
}

#[test]
fn lua_local_bindings_shadow_globals_and_resolve_aliases() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("lua-local-binding")?;
    fs::write(
        root.path().join("a.lua"),
        concat!(
            "local M = {}\n",
            "function M.call(x) return x end\n",
            "function M.other(x) return x end\n",
            "function M.shadowed()\n",
            "  do\n",
            "    local helper = string.sub\n",
            "    helper(\"abc\", 1, 1)\n",
            "  end\n",
            "end\n",
            "function M.unshadowed()\n",
            "  helper(\"abc\")\n",
            "end\n",
            "function M.alias()\n",
            "  local iter\n",
            "  iter = M.call\n",
            "  iter(1)\n",
            "end\n",
            "function M.branch(cond)\n",
            "  local f\n",
            "  if cond then f = M.call else f = M.other end\n",
            "  return f(1)\n",
            "end\n",
            "return M\n",
        ),
    )?;
    fs::write(
        root.path().join("b.lua"),
        concat!(
            "local B = {}\n",
            "function helper(x) return x end\n",
            "return B\n",
        ),
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    let calls: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("-calls"))
        .collect();
    assert_eq!(
        calls,
        [
            "a.alias -calls-> a.call @16",
            "a.branch -calls?-> a.call @21",
            "a.branch -calls?-> a.other @21",
            "a.unshadowed -calls?-> b.helper @11",
        ],
        "local helper must shadow the unrelated global and both conditional targets must be inferred"
    );
    Ok(())
}

#[test]
fn lua_lexical_uses_follow_the_value_at_the_call_site() -> io::Result<()> {
    use Confidence::{Exact, Inferred};
    let root = crate::infra::testdir::TestDir::new("lua-visibility")?;
    root.write(
        "scope.lua",
        r#"local M = {}
function M.one() end
function M.two() end
function M.three() end
local function run() end
function M.before() run() end
do
  local run = M.one
  function M.inside() run() end
end
function M.after() run() end
function M.swap()
  local f,g = M.one,M.two
  f,g = g,f
  f()
  g()
end
function M.param(run) run() end
function M.init()
  local run = run()
  run()
end
function M.loop()
  for run in run() do run() end
  function M.post() run() end
end
function M.rep()
  repeat local run = M.two until run()
  run()
end
function M.pick(cond)
  local f = M.three
  if cond then f = M.three f = M.one else f = M.two end
  local g=f
  g()
end
function M.closed()
  local f = M.one
  local f = function() f() end
  f()
end
local forward
function M.late() forward() end
function forward() end
function M.now() forward() end
local choice = M.one
function M.read() choice() end
choice = M.two
function M.changed() choice() end
function M.shadow(M) local alias = M.one alias() end
function M.literal()
  local s=[==[ local function run() end ]==]
  --[[ run = M.three ]]
  run()
end
function M.nested(a,b,c)
  local x,y = M.one,M.before
  if a then
    if b then x=M.two y=M.after else x=M.three end
  elseif c then x=M.two
  else x=M.three end
  x()
  y()
end
return M
"#,
    )?;
    let graph = graph_of(root.path())?;
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .map(|edge| {
            (
                edge.line,
                graph.symbols[edge.target as usize].line,
                edge.confidence,
            )
        })
        .collect();
    calls.sort_unstable();
    assert_eq!(
        calls,
        [
            (6, 5, Exact),
            (9, 2, Exact),
            (11, 5, Exact),
            (15, 3, Exact),
            (16, 2, Exact),
            (20, 5, Exact),
            (24, 5, Exact),
            (25, 5, Exact),
            (28, 3, Exact),
            (29, 5, Exact),
            (35, 2, Inferred),
            (35, 3, Inferred),
            (39, 2, Exact),
            // `local f = function() f() end` calls the outer `f`, the next line the new one.
            (40, 39, Exact),
            (43, 44, Inferred),
            (45, 44, Exact),
            (47, 2, Inferred),
            (47, 3, Inferred),
            (49, 3, Exact),
            (54, 5, Exact),
            (62, 3, Inferred),
            (62, 4, Inferred),
            (63, 6, Inferred),
            (63, 11, Inferred),
        ],
        "{}",
        render(&graph)
    );
    Ok(())
}

#[test]
fn lua_module_aliases_follow_scopes_and_expose_only_returned_members() -> io::Result<()> {
    let root = crate::infra::testdir::TestDir::new("lua-imports")?;
    root.write(
        "left.lua",
        "local L={}\nfunction L.first() end\nlocal function hidden() end\nlocal Other={}\nfunction Other:first() end\nreturn L\n",
    )?;
    root.write(
        "right.lua",
        "local R={}\nlocal function second() end\nR.second = second\nreturn R\n",
    )?;
    root.write(
        "main.luau",
        r#"local x,y = require("left"),require("right")
local first,second = x.first,y.second
function before() first() end
do
    local x = require("right")
    function inside() x.second() end
end
function after() x.first() second() end
function missing() x.hidden() end
function shadow(x) local f = x.first f() end
"#,
    )?;
    root.write(
        "Addon.toc",
        "## Interface: 110000\n# comment\nleft.lua\nright.lua\n",
    )?;
    let graph = graph_of(root.path())?;
    let text = render(&graph);
    let calls: Vec<_> = text
        .lines()
        .filter(|line| line.contains("-calls"))
        .collect();
    assert_eq!(
        calls,
        [
            "main.after -calls-> left.first @8",
            "main.after -calls-> right.second @8",
            "main.before -calls-> left.first @3",
            "main.inside -calls-> right.second @6",
        ],
        "{text}"
    );
    assert!(
        text.contains("file:Addon.toc -imports-> file:left.lua @3"),
        "{text}"
    );
    assert!(
        text.contains("file:Addon.toc -imports-> file:right.lua @4"),
        "{text}"
    );
    Ok(())
}
