//! `audit`: dead code, unused exports, cycles, stale doc references, env drift, hidden coupling
//! and hotspots (`docs/documentation.md`, Resolution and Command line).

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use super::output::{OutputFact, Value, Writer, json_object};
use super::{Filter, Index, Node, mentions};
use crate::domain::facts::{Coverage, host_root};
use crate::domain::facts::{
    EnvSource, FLAG_DECLARATION, FLAG_ENTRY, FLAG_GENERATED, FLAG_TEST, SymKind,
};
use crate::domain::filetype::FileType;
use crate::domain::graph::{EdgeKind, is_env_definition, is_env_read};
use crate::domain::history::History;
use crate::domain::role::Role;
use crate::infra::scan::read_source;
use crate::infra::store::derived::SymbolRecord;

const SECTION_LINES: usize = 15;
const HOTSPOTS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DriftKind {
    Read,
    Defined,
}

/// Prefer a consumer over a file-level reference such as an export list.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LocalSite {
    Consumer(u32),
    File(u32),
}

enum AuditFact {
    Section(&'static str, &'static str),
    Symbol {
        section: &'static str,
        name: String,
        path: String,
        line: u32,
        site: Option<LocalSite>,
    },
    Cycle(Vec<String>),
    Stale {
        reference: String,
        path: String,
        line: u32,
    },
    Drift {
        name: String,
        path: String,
        line: u32,
        kind: DriftKind,
    },
    Asset(String),
    Coupling {
        left: String,
        right: String,
        shared: u32,
    },
    Hotspot {
        path: String,
        commits: u32,
    },
    More {
        section: String,
        count: usize,
    },
    Notice(&'static str),
}

impl OutputFact for AuditFact {
    fn text(&self) -> String {
        match self {
            Self::Section(name, "") => (*name).to_owned(),
            Self::Section(name, reason) => format!("{name}: {reason}"),
            Self::Symbol {
                name,
                path,
                line,
                site,
                ..
            } => match site {
                Some(LocalSite::Consumer(at)) => format!("{name} {path}:{line} used:{at}"),
                Some(LocalSite::File(at)) => format!("{name} {path}:{line} ref:{at}"),
                None => format!("{name} {path}:{line}"),
            },
            Self::Cycle(members) => members.join(" <-> "),
            Self::Stale {
                reference,
                path,
                line,
            } => format!("{reference} {path}:{line}"),
            Self::Drift {
                name,
                path,
                line,
                kind,
            } => match kind {
                DriftKind::Read => format!("read {name} {path}:{line} undefined"),
                DriftKind::Defined => format!("defined {name} {path}:{line} unread"),
            },
            Self::Asset(path) => path.clone(),
            Self::Coupling {
                left,
                right,
                shared,
            } => format!("{left} {right} {shared}"),
            Self::Hotspot { path, commits } => format!("{path} {commits} commits"),
            Self::More { count, .. } => format!("+{count} more"),
            Self::Notice(name) => format!("! {name}"),
        }
    }

    fn json_line(&self) -> String {
        let cycle_name = match self {
            Self::Cycle(members) => Some(members.join(" <-> ")),
            _ => None,
        };
        let mut fields = Vec::new();
        match self {
            Self::Section(name, reason) => fields.extend([
                ("t", Value::Str("sec")),
                ("name", Value::Str(name)),
                ("reason", Value::Str(reason)),
            ]),
            Self::Symbol {
                section,
                name,
                path,
                line,
                site,
            } => {
                fields.extend([
                    ("t", Value::Str("note")),
                    ("rel", Value::Str(section)),
                    ("name", Value::Str(name)),
                    ("path", Value::Str(path)),
                    ("line", Value::Int(u64::from(*line))),
                ]);
                if let Some(site) = site {
                    let (key, at) = match site {
                        LocalSite::Consumer(at) => ("use_line", at),
                        LocalSite::File(at) => ("ref_line", at),
                    };
                    fields.push((key, Value::Int(u64::from(*at))));
                }
            }
            Self::Cycle(members) => {
                fields.extend([
                    ("t", Value::Str("note")),
                    ("rel", Value::Str("cycles")),
                    (
                        "name",
                        Value::Str(cycle_name.as_deref().unwrap_or_default()),
                    ),
                    ("n", Value::Int(members.len() as u64)),
                    ("members", Value::Strings(members)),
                ]);
            }
            Self::Stale {
                reference,
                path,
                line,
            } => fields.extend([
                ("t", Value::Str("note")),
                ("rel", Value::Str("stale")),
                ("name", Value::Str(reference)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(*line))),
            ]),
            Self::Drift {
                name,
                path,
                line,
                kind,
            } => fields.extend([
                ("t", Value::Str("note")),
                ("rel", Value::Str("drift")),
                ("name", Value::Str(name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(*line))),
                (
                    "kind",
                    Value::Str(match kind {
                        DriftKind::Read => "read",
                        DriftKind::Defined => "defined",
                    }),
                ),
                (
                    "status",
                    Value::Str(match kind {
                        DriftKind::Read => "undefined",
                        DriftKind::Defined => "unread",
                    }),
                ),
            ]),
            Self::Asset(path) => fields.extend([
                ("t", Value::Str("note")),
                ("rel", Value::Str("assets")),
                ("name", Value::Str(path)),
                ("path", Value::Str(path)),
            ]),
            Self::Coupling {
                left,
                right,
                shared,
            } => fields.extend([
                ("t", Value::Str("note")),
                ("rel", Value::Str("coupling")),
                ("path", Value::Str(left)),
                ("other_path", Value::Str(right)),
                ("n", Value::Int(u64::from(*shared))),
            ]),
            Self::Hotspot { path, commits } => fields.extend([
                ("t", Value::Str("note")),
                ("rel", Value::Str("hotspots")),
                ("path", Value::Str(path)),
                ("commits", Value::Int(u64::from(*commits))),
            ]),
            Self::More { section, count } => fields.extend([
                ("t", Value::Str("more")),
                ("name", Value::Str(section)),
                ("n", Value::Int(*count as u64)),
            ]),
            Self::Notice(name) => {
                fields.extend([("t", Value::Str("note")), ("name", Value::Str(name))])
            }
        }
        json_object(&fields)
    }
}

/// Names that frameworks, runtimes or the language call implicitly (Java serialization hooks).
fn implicit(name: &str) -> bool {
    matches!(
        name,
        "main"
            | "init"
            | "new"
            | "default"
            | "constructor"
            | "setup"
            | "teardown"
            | "readObject"
            | "writeObject"
            | "readResolve"
            | "writeReplace"
            | "readObjectNoData"
            | "toJSON"
            | "toString"
            | "valueOf"
            | "then"
            | "__construct"
            | ".onLoad"
            | ".onAttach"
            | ".onUnload"
            | ".onDetach"
    ) || (name.starts_with("__") && name.ends_with("__"))
        // An operator stands in no call.
        || !name.is_empty() && !name.contains(|ch: char| ch.is_alphanumeric() || ch == '_')
}

/// Methods called through a supertype outside the root, by construction or by a body without
/// a named type: overrides (`@Override`, `override`), constructors, and methods of enum constant
/// or anonymous class bodies.
fn called_implicitly(index: &Index, node: u32) -> bool {
    let Some(symbol) = index.derived.symbol_at(node as usize) else {
        return false;
    };
    if symbol.kind() != SymKind::Method {
        return false;
    }
    let signature = index.string(symbol.signature);
    if signature.contains("@Override")
        || signature
            .split_whitespace()
            .any(|word| matches!(word, "override" | "abstract"))
    {
        return true;
    }
    if symbol.parent == u32::MAX {
        return false;
    }
    let Some(parent) = index.derived.symbol_at(symbol.parent as usize) else {
        return false;
    };
    !parent.kind().is_type() || parent.name == symbol.name
}

pub fn render(
    index: &Index,
    filter: &Filter,
    root: &std::path::Path,
    history: Option<&History>,
    all: bool,
    json: bool,
    budget: usize,
) -> String {
    let mut writer = Writer::new(json, budget);
    // Dead and unused rest on absent references: state an incomplete analysis first.
    if let Some(note) = super::coverage_note(index, filter, Coverage::ParseErrors, None) {
        writer.line(
            &note,
            &[("t", Value::Str("note")), ("name", Value::Str(&note))],
        );
    }
    // History coverage must survive a cut in any of the finding sections.
    if history.is_none() {
        writer.fact(&AuditFact::Notice("git unavailable"));
    } else if history.is_some_and(|history| history.shallow) {
        writer.fact(&AuditFact::Notice("shallow git: visible parents only"));
    }
    if writer.is_full() {
        return writer.finish_unquantified();
    }
    let owners = member_owners(index);
    crate::infra::alloc_stats::stage("audit-owners");
    let Unreferenced {
        mut dead,
        mut unused,
        mut own_file,
    } = unreferenced(index, filter, &owners);
    crate::infra::alloc_stats::stage("audit-unreferenced");
    let mut outer = Outer::new(index, root);
    dead.retain(|&node| !outer.may_call(node, &owners));
    unused.retain(|&node| !outer.is_registered(node));
    crate::infra::alloc_stats::stage("audit-outer");
    let mut drift = drift(index, filter, root);
    crate::infra::alloc_stats::stage("audit-drift");
    let mut assets = unreferenced_assets(index, filter);
    crate::infra::alloc_stats::stage("audit-assets");
    let named = mentions::named(
        index,
        root,
        &mentions::Wanted {
            private: dead.clone(),
            exported: unused.iter().chain(&own_file).copied().collect(),
            assets: assets.clone(),
            settings: drift
                .iter()
                .filter(|one| one.read)
                .map(|one| one.name)
                .collect(),
        },
    );
    for found in [&mut dead, &mut unused, &mut own_file] {
        found.retain(|node| !named.symbols.contains(node));
    }
    assets.retain(|path| !named.assets.contains(path));
    drift.retain(|one| !one.read || !named.settings.contains(one.name));
    crate::infra::alloc_stats::stage("audit-mentions");
    let mut section =
        |keyword, reason, lines| write_section(&mut writer, keyword, reason, lines, all);
    for (name, reason, nodes) in [
        (
            "dead",
            "no indexed outside use, check dynamic dispatch",
            dead,
        ),
        (
            "unused",
            "no indexed outside use, check external clients",
            unused,
        ),
        (
            "own-file",
            "local references only, check external clients before hiding export",
            own_file,
        ),
    ] {
        let facts = nodes
            .into_iter()
            .map(|node| symbol_fact(index, node, name, all));
        section(name, reason, facts.collect());
    }
    crate::infra::alloc_stats::stage("audit-symbols");
    section(
        "cycles",
        "static groups, check type-only or lazy links",
        cycles(index, filter),
    );
    crate::infra::alloc_stats::stage("audit-cycles");
    section(
        "stale",
        "target unresolved, check generated docs",
        stale(index, filter, root),
    );
    crate::infra::alloc_stats::stage("audit-stale");
    section(
        "drift",
        "no indexed counterpart, check deployment settings",
        drift.iter().map(Drift::fact).collect(),
    );
    let assets = assets
        .into_iter()
        .map(|path| AuditFact::Asset(path.to_owned()));
    section(
        "assets",
        "no indexed reference, check dynamic paths",
        assets.collect(),
    );
    crate::infra::alloc_stats::stage("audit-rest");
    if let Some(history) = history {
        section(
            "coupling",
            "shared commits without an indexed link, check bulk edits",
            coupling(index, filter, history),
        );
        section(
            "hotspots",
            "top 10 by rank-weighted churn, renames split counts",
            hotspots(index, filter, history),
        );
    }
    crate::infra::alloc_stats::stage("audit-history");
    writer.finish()
}

fn write_section(
    writer: &mut Writer,
    keyword: &'static str,
    reason: &'static str,
    lines: Vec<AuditFact>,
    all: bool,
) {
    if lines.is_empty() {
        return;
    }
    // Writer counts a rejected record once. Charge only findings, including the ones
    // represented by a section summary that itself no longer fits.
    let limit = if all { usize::MAX } else { SECTION_LINES };
    if !writer.fact(&AuditFact::Section(keyword, if all { reason } else { "" })) {
        writer.skip(lines.len() - 1);
        return;
    }
    for (shown, fact) in lines.iter().take(limit).enumerate() {
        if !writer.fact(fact) {
            writer.skip(lines.len() - shown - 1);
            return;
        }
    }
    let count = lines.len().saturating_sub(limit);
    if count > 0
        && !writer.fact(&AuditFact::More {
            section: keyword.to_owned(),
            count,
        })
    {
        writer.skip(count - 1);
    }
}

fn symbol_fact(index: &Index, node: u32, section: &'static str, all: bool) -> AuditFact {
    let site = if all && section == "own-file" {
        index
            .derived
            .interface_parts(node)
            .flat_map(|part| index.derived.incoming(part))
            .filter(|edge| edge.is_exact() && edge.line > 0 && !own_use(index, node, edge.node))
            .map(|edge| match index.node(edge.node) {
                Node::Symbol(_) => LocalSite::Consumer(edge.line),
                Node::File(_) => LocalSite::File(edge.line),
            })
            .min()
    } else {
        None
    };
    AuditFact::Symbol {
        section,
        site,
        name: index.label(node).into_owned(),
        path: index.path_of(node).to_owned(),
        line: index.line_of(node),
    }
}

/// Owning type of each member symbol (methods declared outside their type included).
fn member_owners(index: &Index) -> HashMap<u32, u32> {
    let mut owners = HashMap::new();
    for (owner, symbol) in index.derived.symbols_iter().enumerate() {
        if symbol.kind().is_type() {
            for member in index.derived.members(owner as u32) {
                owners.insert(member, owner as u32);
            }
        }
    }
    owners
}

struct Unreferenced {
    /// Private symbols without any incoming edge.
    dead: Vec<u32>,
    /// Exports that nothing uses.
    unused: Vec<u32>,
    /// Exports with uses only in their own file within this index.
    own_file: Vec<u32>,
}

/// What code outside of the root can call or extend: seen in the source of the few candidates.
struct Outer<'a> {
    index: &'a Index,
    root: &'a std::path::Path,
    source: Option<(String, Vec<String>)>,
}

impl<'a> Outer<'a> {
    fn new(index: &'a Index, root: &'a std::path::Path) -> Self {
        Self {
            index,
            root,
            source: None,
        }
    }

    fn lines(&mut self, node: u32) -> &[String] {
        let path = self.index.path_of(node);
        if self.source.as_ref().is_none_or(|(known, _)| known != path) {
            let content = read_source(&self.root.join(path)).unwrap_or_default();
            let text = String::from_utf8_lossy(&content);
            let lines = text.lines().map(str::to_owned).collect();
            self.source = Some((path.to_owned(), lines));
        }
        self.source.as_ref().map_or(&[], |(_, lines)| lines)
    }

    /// Whether a framework or another package can reach a symbol without a word in the root: a
    /// method that is not private in a type with a base class or trait from outside may override
    /// one of it, an interface inside of `declare module` extends a type of another package.
    fn may_call(&mut self, node: u32, owners: &HashMap<u32, u32>) -> bool {
        let Some(symbol) = self.index.derived.symbol_at(node as usize) else {
            return false;
        };
        if self.is_registered(node) {
            return true;
        }
        let signature = self.index.string(symbol.signature);
        let language = self.index.file_of(node).file_type();
        let mut owner = symbol.parent;
        if language == Some(FileType::Swift) {
            // Extension methods belong to the extended type, outside their lexical scope.
            if owner == u32::MAX
                && !signature.split_whitespace().any(|word| word == "static")
                && let Some(&resolved) = owners.get(&node)
            {
                owner = resolved;
            }
            if self.swift_synthesized(symbol, owner) {
                return true;
            }
        }
        if symbol.kind() == SymKind::Method {
            let private = signature.split('(').next().is_some_and(|head| {
                head.split_whitespace()
                    .any(|word| word.eq_ignore_ascii_case("private") || word == "fileprivate")
            });
            // An anonymous PHP class has no named parent symbol to inspect for overrides.
            if owner == u32::MAX {
                return !private && language == Some(FileType::Php);
            }
            return !private && self.has_outer_base(owner, 0);
        }
        if !matches!(symbol.kind(), SymKind::Iface | SymKind::Alias) {
            return false;
        }
        let line = symbol.line as usize;
        let lines = self.lines(node);
        let width = |text: &str| text.len() - text.trim_start().len();
        let Some(own) = lines.get(line - 1).map(|text| width(text)) else {
            return false;
        };
        let around = lines[..line - 1]
            .iter()
            .rev()
            .find(|text| !text.trim().is_empty() && width(text) < own);
        around.is_some_and(|text| {
            text.trim_start().starts_with("declare module")
                || text.trim_start().starts_with("declare global")
        })
    }

    /// Swift inserts these references while synthesizing Codable and lowering result builders.
    fn swift_synthesized(&mut self, symbol: &SymbolRecord, owner: u32) -> bool {
        let Some(parent) = self.index.derived.symbol_at(owner as usize) else {
            return false;
        };
        let name = self.index.string(symbol.name);
        let signature = self.index.string(symbol.signature);
        if symbol.kind() == SymKind::Enum && name == "CodingKeys" {
            return base_names(signature).iter().any(|base| base == "CodingKey")
                && base_names(self.index.string(parent.signature))
                    .iter()
                    .any(|base| matches!(base.as_str(), "Codable" | "Decodable" | "Encodable"));
        }
        if !matches!(
            name,
            "buildBlock"
                | "buildExpression"
                | "buildEither"
                | "buildOptional"
                | "buildArray"
                | "buildPartialBlock"
                | "buildFinalResult"
                | "buildLimitedAvailability"
        ) || !signature.split_whitespace().any(|word| word == "static")
        {
            return false;
        }
        let line = parent.line as usize;
        self.lines(owner)
            .iter()
            .take(line)
            .rev()
            .take(2)
            .any(|text| text.split_whitespace().any(|word| word == "@resultBuilder"))
    }

    /// `#[bench]`, `@UIApplicationMain`, `{ onVisitLine(node) {} }`: an attribute hands the
    /// declaration to a tool, a member of an object goes where the object goes.
    fn is_registered(&mut self, node: u32) -> bool {
        const PASSIVE: [&str; 21] = [
            "dataclass",
            "dataclasses",
            "functools",
            "lru_cache",
            "final",
            "runtime_checkable",
            "allow",
            "expect",
            "inline",
            "cfg",
            "cfg_attr",
            "derive",
            "doc",
            "must_use",
            "repr",
            "cold",
            "deprecated",
            "available",
            "discardableResult",
            "Deprecated",
            "SuppressWarnings",
        ];
        let index = self.index;
        let script = matches!(
            index.file_of(node).file_type(),
            Some(FileType::JavaScript | FileType::TypeScript)
        );
        let symbol = index.derived.symbol_at(node as usize);
        let name = symbol.map_or("", |symbol| index.string(symbol.name));
        let line = symbol.map_or(0, |symbol| symbol.line as usize);
        let python = index.file_of(node).file_type() == Some(FileType::Python);
        let lines = self.lines(node);
        // `for name in globals()` finds each function of the file.
        if python && lines.iter().any(|text| text.contains("globals()")) {
            return true;
        }
        let Some((own, above)) = lines.get(..line).and_then(<[String]>::split_last) else {
            return false;
        };
        let width = |text: &str| text.len() - text.trim_start().len();
        // `Private Sub OnExit(..) Handles Me.Exit` of Visual Basic
        if own.contains(") Handles ") {
            return true;
        }
        if script {
            let member = own.trim_start();
            let member = member.strip_prefix("async ").unwrap_or(member);
            let is_member = member
                .strip_prefix(name)
                .is_some_and(|rest| rest.trim_start().starts_with([':', '(', ',']));
            let around = above
                .iter()
                .rev()
                .find(|text| !text.trim().is_empty() && width(text) < width(own));
            const OBJECTS: [&str; 7] = ["= {", "({", ": {", "[{", "? {", "return {", "default {"];
            return is_member
                && around.is_some_and(|text| {
                    text.trim() == "{" || OBJECTS.iter().any(|end| text.trim_end().ends_with(end))
                });
        }
        // `extension Tree: Hashable {` answers a protocol from outside.
        let around = above
            .iter()
            .rev()
            .find(|text| !text.trim().is_empty() && width(text) < width(own));
        if around
            .is_some_and(|text| text.trim_start().starts_with("extension ") && text.contains(": "))
        {
            return true;
        }
        let is_given = |text: &str| {
            let rest = text.strip_prefix("#[").or_else(|| text.strip_prefix('@'));
            rest.is_some_and(|rest| {
                // The author knows it.
                if rest.contains("dead_code")
                    || rest
                        .strip_prefix("expect(")
                        .or_else(|| rest.strip_prefix("allow("))
                        .is_some_and(|args| {
                            args.split([')', '=']).next().is_some_and(|lints| {
                                lints.split(',').any(|lint| lint.trim() == "unused")
                            })
                        })
                {
                    return true;
                }
                let word = rest
                    .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                    .next();
                !PASSIVE.contains(&word.unwrap_or(""))
            })
        };
        let above = above
            .iter()
            .rev()
            .map(|text| text.trim())
            .take_while(|text| text.starts_with("#[") || text.starts_with('@'));
        std::iter::once(own.trim()).chain(above).any(is_given)
    }

    fn has_outer_base(&mut self, class: u32, depth: usize) -> bool {
        const DEPTH: usize = 8;
        let index = self.index;
        let Some(symbol) = index.derived.symbol_at(class as usize) else {
            return false;
        };
        let inner: Vec<u32> = index
            .derived
            .outgoing(class)
            .iter()
            .filter(|edge| matches!(edge.kind(), EdgeKind::Inherits | EdgeKind::Implements))
            .map(|edge| edge.node)
            .collect();
        let known: HashSet<&str> = inner
            .iter()
            .filter_map(|&node| index.derived.symbol_at(node as usize))
            .map(|symbol| index.string(symbol.name))
            .collect();
        let mut bases = base_names(index.string(symbol.signature));
        if index.file_of(class).file_type() == Some(FileType::Php) {
            let (from, to) = (symbol.line as usize, symbol.end_line as usize);
            // `use ResetsPasswords;` inside of the class
            let traits = self.lines(class).iter().take(to).skip(from);
            let traits = traits.filter_map(|text| text.trim().strip_prefix("use "));
            for list in traits.filter(|list| !list.contains('(')) {
                let names = list.split([';', '{']).next().unwrap_or("").split(',');
                bases.extend(names.map(|name| last_name(name).to_owned()));
            }
        }
        bases
            .iter()
            .any(|base| !known.contains(base.as_str()) && base != "object")
            || depth < DEPTH
                && inner
                    .into_iter()
                    .any(|base| base != class && self.has_outer_base(base, depth + 1))
    }
}

/// `Page` of `\Filament\Pages\Page<T>`
fn last_name(name: &str) -> &str {
    let name = name.trim().split(['<', '(', '[', ' ']).next().unwrap_or("");
    name.rsplit(['\\', '.', ':']).next().unwrap_or(name)
}

/// The types that the head of a class names behind `extends`, `:`, `<` or in brackets.
fn base_names(signature: &str) -> Vec<String> {
    let head = signature.split('{').next().unwrap_or(signature);
    let mut lists: Vec<&str> = Vec::new();
    for word in [" extends ", " implements ", " with "] {
        if let Some((_, rest)) = head.split_once(word) {
            let end = [" implements ", " with ", " where "]
                .iter()
                .filter_map(|word| rest.find(word))
                .min();
            lists.push(&rest[..end.unwrap_or(rest.len())]);
        }
    }
    if lists.is_empty() {
        if let Some((_, rest)) = head.split_once(" : ").or_else(|| head.split_once(": ")) {
            lists.push(rest.split(" where ").next().unwrap_or(rest));
        } else if let Some((_, rest)) = head.split_once(" < ") {
            lists.push(rest);
        } else if head.trim_start().starts_with("class ")
            && let Some((_, rest)) = head.split_once('(')
        {
            lists.push(rest.rsplit_once(')').map_or(rest, |(list, _)| list));
        }
    }
    // Commas inside of `Map<K, V>` separate no bases.
    let mut names = Vec::new();
    for list in lists {
        let mut depth = 0_i32;
        for part in list.split(|ch: char| {
            depth += i32::from(ch == '<') - i32::from(ch == '>');
            ch == ',' && depth == 0
        }) {
            let name = last_name(part);
            if !name.is_empty() && !part.contains('=') {
                names.push(name.to_owned());
            }
        }
    }
    names
}

fn own_use(index: &Index, node: u32, user: u32) -> bool {
    index.derived.interface_parts(node).any(|part| {
        user == part
            || index
                .derived
                .symbol_at(part as usize)
                .is_some_and(|symbol| symbol.kind().is_type())
                && index.derived.members(part).any(|member| member == user)
    })
}

fn unreferenced(index: &Index, filter: &Filter, owners: &HashMap<u32, u32>) -> Unreferenced {
    let mut own_file = Vec::new();
    let mut dead = Vec::new();
    let mut unused = Vec::new();
    let mut seen_interfaces = HashSet::new();
    let library = is_go_library(index);
    let ambiguous: HashSet<u32> = index.derived.ambiguous_names().iter().copied().collect();
    for (id, symbol) in index.derived.symbols_iter().enumerate() {
        let node = id as u32;
        let kind = symbol.kind();
        // Declarations (C prototypes, in-class C++ declarations) hand their uses to the definition.
        if symbol.flags & (FLAG_TEST | FLAG_ENTRY | FLAG_GENERATED | FLAG_DECLARATION) != 0
            || !matches!(
                kind,
                SymKind::Fn
                    | SymKind::Method
                    | SymKind::Struct
                    | SymKind::Class
                    | SymKind::Enum
                    | SymKind::Iface
                    | SymKind::Trait
                    | SymKind::Alias
                    | SymKind::Macro
            )
            || index.file_of(node).role() != Role::Src
            // SQL functions are called from SQL text, which yields no call edges.
            || index.file_of(node).file_type() == Some(FileType::Sql)
            || implicit(index.string(symbol.name))
            || !filter.symbol(index, symbol)
            || implements_supertype(index, node, owners)
            || called_implicitly(index, node)
            || declared_by_abstract_type(index, node)
            || is_named_by_framework(index, node)
        {
            continue;
        }
        let canonical = index.derived.interface_canonical(node);
        if (canonical != node
            || index
                .derived
                .interface_groups()
                .binary_search_by_key(&node, |pair| pair[0])
                .is_ok())
            && !seen_interfaces.insert(canonical)
        {
            continue;
        }
        // Filters select candidates. A use of any declaration rules out a dead group.
        let parts = || index.derived.interface_parts(node);
        let incoming = || parts().flat_map(|part| index.derived.incoming(part));
        // Member uses count for their exporting type, with the same file/route boundary
        // as direct uses. A same-file caller outside the type does not use its export.
        let outside_file = |caller| {
            index.file_of(caller).path != index.file_of(node).path
                || matches!(index.node(caller), Node::Symbol(symbol) if symbol.kind() == SymKind::Op)
        };
        // A type inside of a function is no export, whatever its case.
        let inner = kind.is_type()
            && index
                .derived
                .symbol_at(symbol.parent as usize)
                .is_some_and(|parent| matches!(parent.kind(), SymKind::Fn | SymKind::Method));
        if symbol.exported == 0 || inner {
            // A name with ambiguous references may be one of their targets; a type whose members
            // are used from outside (`Type.CONSTANT`, static imports) is alive. Its own members
            // constructing it (`fn new() -> Self`) keep nothing alive.
            let own = |user: u32| {
                kind.is_type()
                    && parts().any(|part| {
                        user == part || index.derived.members(part).any(|member| member == user)
                    })
            };
            if incoming().all(|edge| own(edge.node))
                && !ambiguous.contains(&symbol.name)
                && !(kind.is_type()
                    && parts().any(|part| {
                        members_used_outside(index, part) || has_entry_member(index, part)
                    }))
            {
                dead.push(node);
            }
        } else if kind != SymKind::Method
            && export_semantics(index.file_of(node).file_type())
            // A framework route (`page /x`, `GET /api/x`) using it is its outside caller.
            && incoming().all(|edge| !outside_file(edge.node))
            && !ambiguous.contains(&symbol.name)
            && !(kind.is_type()
                && parts().any(|part| {
                    index.derived.members(part).any(|member| {
                        index.derived.incoming(member).iter().any(|edge| outside_file(edge.node))
                    })
                }))
        {
            // The public packages of a library are there for others.
            if library
                && index.file_of(node).file_type() == Some(FileType::Go)
                && !index
                    .path_of(node)
                    .split('/')
                    .any(|part| part == "internal")
            {
                continue;
            }
            let own = |user| own_use(index, node, user);
            let used = incoming().any(|edge| !own(edge.node));
            // Another export shows the type: it has to be one, too.
            let shown = kind.is_type()
                && incoming().filter(|edge| !own(edge.node)).any(|edge| {
                    let user = index.derived.symbol_at(edge.node as usize);
                    let name = index.string(symbol.name);
                    user.is_some_and(|user| {
                        let mut words = index
                            .string(user.signature)
                            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'));
                        user.exported != 0
                            && (user.kind().is_type() || words.any(|word| word == name))
                    })
                });
            // Python has no export: a name of a module is only of interest where nothing uses it.
            let python = index.file_of(node).file_type() == Some(FileType::Python);
            match used {
                false => unused.push(node),
                true if !python && !shown => own_file.push(node),
                true => {}
            }
        }
    }
    let by_path = |nodes: &mut Vec<u32>| {
        nodes.sort_by(|a, b| {
            index
                .path_of(*a)
                .cmp(index.path_of(*b))
                .then(index.line_of(*a).cmp(&index.line_of(*b)))
        })
    };
    by_path(&mut dead);
    by_path(&mut unused);
    by_path(&mut own_file);
    Unreferenced {
        dead,
        unused,
        own_file,
    }
}

/// A Go module without a program: what it exports is for others.
fn is_go_library(index: &Index) -> bool {
    let mut files = index.derived.files().iter();
    if !files.any(|file| index.string(file.path) == "go.mod") {
        return false;
    }
    !index
        .derived
        .symbols_iter()
        .enumerate()
        .any(|(node, symbol)| {
            let file = || index.file_of(node as u32);
            symbol.flags & FLAG_ENTRY != 0
                && index.string(symbol.name) == "main"
                && file().file_type() == Some(FileType::Go)
                && file().role() == Role::Src
        })
}

/// What a framework or the language finds by its place: declaration files of TypeScript, the
/// namespace `JSX`, special files of Next.js, functions of a Solidity library.
fn is_named_by_framework(index: &Index, node: u32) -> bool {
    let path = index.path_of(node);
    let name = path.rsplit('/').next().unwrap_or(path);
    match index.file_of(node).file_type() {
        Some(FileType::TypeScript | FileType::JavaScript) => {
            let special = matches!(
                name.split('.').next(),
                Some("not-found" | "error" | "global-error" | "loading" | "template" | "default")
            );
            [".d.ts", ".d.cts", ".d.mts"]
                .iter()
                .any(|end| name.ends_with(end))
                || index.label(node).contains(".JSX.")
                || special && (path.starts_with("app/") || path.contains("/app/"))
        }
        Some(FileType::Solidity) => index
            .derived
            .symbol_at(node as usize)
            .and_then(|symbol| index.derived.symbol_at(symbol.parent as usize))
            .is_some_and(|parent| index.string(parent.signature).starts_with("library ")),
        _ => false,
    }
}

/// Whether a member of the type is an entrypoint or test (`Program` with `static Main`).
fn has_entry_member(index: &Index, owner: u32) -> bool {
    index.derived.members(owner).any(|member| {
        index
            .derived
            .symbol_at(member as usize)
            .is_some_and(|symbol| symbol.flags & (FLAG_ENTRY | FLAG_TEST) != 0)
    })
}

/// Whether a member of the type `owner` has an incoming edge from outside the type.
fn members_used_outside(index: &Index, owner: u32) -> bool {
    let members = super::members_within(index, owner);
    members.iter().any(|&member| {
        index
            .derived
            .incoming(member)
            .iter()
            .any(|edge| edge.node != owner && members.binary_search(&edge.node).is_err())
    })
}

/// Methods declared by an interface or trait are contracts, not code that can be dead.
fn declared_by_abstract_type(index: &Index, node: u32) -> bool {
    let Some(symbol) = index.derived.symbol_at(node as usize) else {
        return false;
    };
    let parent = symbol.parent;
    parent != u32::MAX
        && index
            .derived
            .symbol_at(parent as usize)
            .is_some_and(|symbol| symbol.kind().is_abstract())
}

/// Languages whose `exported` marks a deliberate public API (unused exports make sense).
fn export_semantics(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(
            FileType::Go
                | FileType::Rust
                | FileType::TypeScript
                | FileType::JavaScript
                | FileType::Python
        )
    )
}

/// A method whose type has a supertype (interface, trait, base class) with a member of the same
/// name: called through dynamic dispatch, never dead by missing edges.
fn implements_supertype(index: &Index, node: u32, owners: &HashMap<u32, u32>) -> bool {
    let Some(&owner) = owners.get(&node) else {
        return false;
    };
    // Interned name ids compare equal exactly when the strings do, so the
    // per-member string resolution (and its memcmp) is unnecessary.
    let Some(name) = index
        .derived
        .symbol_at(node as usize)
        .map(|symbol| symbol.name)
    else {
        return false;
    };
    index
        .derived
        .outgoing(owner)
        .iter()
        .filter(|edge| matches!(edge.kind(), EdgeKind::Implements | EdgeKind::Inherits))
        .any(|edge| {
            index.derived.members(edge.node).any(|member| {
                index
                    .derived
                    .symbol_at(member as usize)
                    .is_some_and(|symbol| symbol.name == name)
            })
        })
}

fn cycles(index: &Index, filter: &Filter) -> Vec<AuditFact> {
    let included = super::map::included_modules(index, filter);
    let mut lines: Vec<AuditFact> = super::map::cycle_groups(index, &included)
        .into_iter()
        .map(|members| AuditFact::Cycle(members.into_iter().map(str::to_owned).collect()))
        .collect();
    lines.sort_by_key(OutputFact::text);
    lines
}

/// `CHANGELOG.md`, `HISTORY.md`, `docs/MIGRATION.md`: documents about earlier states.
fn tells_history(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_uppercase();
    [
        "CHANGELOG",
        "CHANGES",
        "HISTORY",
        "NEWS",
        "RELEASE",
        "MIGRAT",
        "UPGRAD",
    ]
    .iter()
    .any(|start| name.starts_with(start))
}

/// Reasons for a reference without a target that the text itself shows.
struct Documents<'a> {
    index: &'a Index,
    root: &'a std::path::Path,
    /// Files read so far: many references stand in one document.
    texts: RefCell<HashMap<String, Rc<str>>>,
    /// Symbols by name, worth its pass over the index only for many references.
    named: Option<HashMap<&'a str, Vec<u32>>>,
}

/// References from which on a table of all names is cheaper than a scan for each.
const MANY_REFERENCES: usize = 8;

impl<'a> Documents<'a> {
    fn new(index: &'a Index, root: &'a std::path::Path, references: usize) -> Self {
        let named = (references >= MANY_REFERENCES).then(|| {
            let mut named: HashMap<&str, Vec<u32>> = HashMap::new();
            for (node, symbol) in (0u32..).zip(index.derived.symbols_iter()) {
                named
                    .entry(index.string(symbol.name))
                    .or_default()
                    .push(node);
            }
            named
        });
        Documents {
            index,
            root,
            texts: RefCell::default(),
            named,
        }
    }

    fn read(&self, path: &str) -> Rc<str> {
        if let Some(text) = self.texts.borrow().get(path) {
            return Rc::clone(text);
        }
        let content = read_source(&self.root.join(path)).unwrap_or_default();
        let text: Rc<str> = String::from_utf8_lossy(&content).into();
        self.texts
            .borrow_mut()
            .insert(path.to_owned(), Rc::clone(&text));
        text
    }

    fn symbols_named(&self, name: &str) -> Vec<u32> {
        match &self.named {
            Some(named) => named.get(name).cloned().unwrap_or_default(),
            None => (0u32..)
                .zip(self.index.derived.symbols_iter())
                .filter(|(_, symbol)| self.index.string(symbol.name) == name)
                .map(|(node, _)| node)
                .collect(),
        }
    }

    /// Whether the target is neither explained by the text nor on disk without being indexed.
    fn misses(&self, path: &str, line: u32, text: &str) -> bool {
        // A path of the host starts at the root of its own tree, never at that of this machine.
        if let Some(target) = text.strip_prefix('/') {
            let Some(host) = host_root(path).map(|host| self.root.join(host)) else {
                return false;
            };
            // A few files of a host say nothing about folders they leave out.
            let known = host
                .join(target)
                .parent()
                .is_some_and(std::path::Path::is_dir)
                || host.join("usr/bin").is_dir();
            return known && !host.join(target).exists();
        }
        if self.explain(path, line, text) {
            return false;
        }
        // Paths count only below an existing top-level directory: examples like `a/b.lua`
        // in a convention table are no repository references.
        let first = text.split('/').next().unwrap_or_default();
        if text.contains('/') && !self.root.join(first).is_dir() {
            return false;
        }
        let text = text
            .rsplit_once(':')
            .filter(|(_, lines)| lines.chars().all(|ch| ch.is_ascii_digit() || ch == '-'))
            .map_or(text, |(path, _)| path);
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        !(self.root.join(dir).join(text).exists() || self.root.join(text).exists())
    }

    fn explain(&self, path: &str, line: u32, reference: &str) -> bool {
        // `[^1]: text` is a footnote, `[Tree](@ref)` a directive of Documenter.jl.
        let text = self.read(path);
        let own = text
            .lines()
            .nth((line as usize).saturating_sub(1))
            .unwrap_or("");
        if own.trim_start().starts_with("[^") || reference.starts_with("@ref") {
            return true;
        }
        // `release/vX.Y.Z`
        if reference.contains("X.Y") {
            return true;
        }
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let beside = |target: &str| {
            [format!("{folder}/{target}"), target.to_owned()]
                .into_iter()
                .map(|path| path.trim_start_matches('/').to_owned())
                .find(|path| self.root.join(path).is_file())
        };
        // `FAQ.md#license` with `<h3 name="license">`
        if let Some((target, anchor)) = reference.split_once('#') {
            if let Some(page) = beside(target) {
                let text = self.read(&page);
                return ["name", "id"].iter().any(|key| {
                    text.contains(&format!("{key}=\"{anchor}\""))
                        || text.contains(&format!("{key}='{anchor}'"))
                });
            }
            // A generated page can exist only after the docs build. Require the
            // actual heading in its source, not just a matching page name.
            return target.strip_suffix(".html").is_some_and(|stem| {
                [".rst", ".md"].iter().any(|end| {
                    beside(&format!("{stem}{end}"))
                        .is_some_and(|page| self.has_heading(&page, anchor))
                })
            });
        }
        // DocC finds an image by its name.
        if path.contains(".docc/") && !reference.contains('/') {
            let files = self.index.derived.files();
            let end = format!("/{reference}");
            return files
                .iter()
                .any(|file| self.index.string(file.path).ends_with(&end));
        }
        // The page `X.html` is made of `X.md`.
        if let Some(stem) = reference.strip_suffix(".html")
            && [".md", ".rst"]
                .iter()
                .any(|end| beside(&format!("{stem}{end}")).is_some())
        {
            return true;
        }
        // What a build writes is ignored and not there.
        let ignored = |entry: &str| {
            let entry = entry.trim().trim_matches('/');
            !entry.is_empty()
                && (reference == entry
                    || reference.ends_with(&format!("/{entry}"))
                    || reference.starts_with(&format!("{entry}/")))
        };
        if self.read(".gitignore").lines().any(ignored) {
            return true;
        }
        self.is_known_member(&reference.replace("::", "."))
    }

    fn has_heading(&self, page: &str, anchor: &str) -> bool {
        let Some(file) = super::names::file_index(self.index, page) else {
            return false;
        };
        let derived = &self.index.derived;
        let file = &derived.files()[file as usize];
        (file.first_symbol..file.first_symbol + file.symbol_count)
            .filter_map(|node| derived.symbol_at(node as usize))
            .filter(|symbol| symbol.kind() == SymKind::Heading)
            .any(|symbol| {
                self.index
                    .string(symbol.name)
                    .split(|ch: char| !ch.is_alphanumeric())
                    .filter(|word| !word.is_empty())
                    .map(str::to_lowercase)
                    .eq(anchor.split('-'))
            })
    }

    /// `AxiosError.ERR_NETWORK`: the file of the type, or of one it is built on, has the word.
    fn is_known_member(&self, reference: &str) -> bool {
        let Some((head, last)) = reference.rsplit_once('.') else {
            return false;
        };
        if reference.contains('/') {
            return false;
        }
        let head = head.rsplit('.').next().unwrap_or(head);
        let derived = &self.index.derived;
        // `Plug.Static` is a module.
        let declared = self
            .symbols_named(last)
            .into_iter()
            .any(|node| self.index.label(node).ends_with(reference));
        if declared || !self.symbols_named(reference).is_empty() {
            return true;
        }
        let mut nodes = self.symbols_named(head);
        nodes.retain(|&node| {
            derived
                .symbol_at(node as usize)
                .is_some_and(|symbol| symbol.kind().is_type())
        });
        let bases = nodes
            .iter()
            .flat_map(|&node| derived.outgoing(node))
            .filter(|edge| matches!(edge.kind(), EdgeKind::Inherits | EdgeKind::Implements));
        let bases: Vec<u32> = bases.map(|edge| edge.node).collect();
        nodes.extend(bases);
        let paths: BTreeSet<&str> = nodes.iter().map(|&node| self.index.path_of(node)).collect();
        paths.into_iter().any(|path| {
            self.read(path)
                .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                .any(|word| word == last)
        })
    }
}

/// Targets that this file or symbol names and the root does not hold, with their lines.
pub(super) fn missing(index: &Index, root: &std::path::Path, node: u32) -> Vec<(u32, String)> {
    let documents = Documents::new(index, root, 1);
    let path = index.path_of(node);
    let mut found: Vec<(u32, String)> = index
        .derived
        .stale()
        .iter()
        .filter(|record| record[0] == node && !tells_history(path))
        .map(|record| (record[1], index.string(record[2]).to_owned()))
        .filter(|(line, text)| documents.misses(path, *line, text))
        .collect();
    found.sort();
    found.dedup();
    found
}

fn stale(index: &Index, filter: &Filter, root: &std::path::Path) -> Vec<AuditFact> {
    let documents = Documents::new(index, root, index.derived.stale().len());
    let mut lines: Vec<(String, u32, String)> = index
        .derived
        .stale()
        .iter()
        .filter(|record| filter.file(index, index.file_of(record[0])))
        // What was removed belongs into a change log.
        .filter(|record| !tells_history(index.path_of(record[0])))
        .map(|record| {
            (
                index.path_of(record[0]).to_owned(),
                record[1],
                index.string(record[2]).to_owned(),
            )
        })
        .filter(|(path, line, text)| documents.misses(path, *line, text))
        .collect();
    lines.sort();
    lines.dedup();
    lines
        .into_iter()
        .map(|(path, line, reference)| AuditFact::Stale {
            reference,
            path,
            line,
        })
        .collect()
}

/// Asset files that no code, document, template or config references or imports.
fn unreferenced_assets<'a>(index: &'a Index, filter: &Filter) -> Vec<&'a str> {
    let symbols = index.symbol_count();
    index
        .derived
        .files()
        .iter()
        .enumerate()
        .filter(|(_, file)| file.role() == Role::Asset && filter.file(index, file))
        .filter(|(position, _)| {
            index
                .derived
                .incoming(symbols + *position as u32)
                .iter()
                .all(|edge| {
                    !matches!(
                        EdgeKind::from_u8(edge.kind),
                        Some(EdgeKind::References | EdgeKind::Imports)
                    )
                })
        })
        .map(|(_, file)| index.string(file.path))
        .collect()
}

/// A setting that one side does not know.
struct Drift<'a> {
    name: &'a str,
    path: &'a str,
    line: u32,
    /// Read and nowhere defined; otherwise defined and nowhere read.
    read: bool,
}

impl Drift<'_> {
    fn fact(&self) -> AuditFact {
        AuditFact::Drift {
            name: self.name.to_owned(),
            path: self.path.to_owned(),
            line: self.line,
            kind: if self.read {
                DriftKind::Read
            } else {
                DriftKind::Defined
            },
        }
    }
}

/// Variables read without a definition site and defined without a read site; only when the
/// root defines any environment variable (otherwise every read would be listed).
fn drift<'a>(index: &'a Index, filter: &Filter, root: &std::path::Path) -> Vec<Drift<'a>> {
    // Scope selects witnesses, never the evidence that can disprove a finding.
    let envs = index.derived.envs();
    if !envs.iter().any(|env| is_env_definition(env.source)) {
        return Vec::new();
    }
    let names = |reads: bool| -> BTreeSet<&str> {
        envs.iter()
            .filter(|env| is_env_read(env.source) == reads)
            .map(|env| index.string(env.name))
            .collect()
    };
    let (read, defined) = (names(true), names(false));
    // Unread definitions count only for runtime configuration: CI and Dockerfile variables are
    // often read by tools and base images, not by the code.
    let runtime = |source: u32| {
        crate::domain::graph::env_definition_source(source).is_some_and(|source| {
            matches!(
                source,
                EnvSource::EnvExample | EnvSource::Compose | EnvSource::Kubernetes
            )
        })
    };
    let unread: BTreeSet<&str> = envs
        .iter()
        .filter(|env| runtime(env.source) && filter.includes(index, env.node))
        .map(|env| index.string(env.name))
        .filter(|name| !read.contains(name))
        .collect();
    let wrapped = quoted_in_code(index, filter, root, &unread);
    let mut texts: HashMap<&str, String> = HashMap::new();
    let mut found = Vec::new();
    for env in envs {
        if !filter.includes(index, env.node) {
            continue;
        }
        let (name, path) = (index.string(env.name), index.path_of(env.node));
        let is_read = is_env_read(env.source);
        let one_sided = if is_read {
            !defined.contains(name) && !mentions::is_given(name)
        } else {
            runtime(env.source) && unread.contains(name) && !wrapped.contains(name)
        };
        if !one_sided {
            continue;
        }
        let text = texts.entry(path).or_insert_with(|| {
            let content = read_source(&root.join(path)).unwrap_or_default();
            String::from_utf8_lossy(&content).into_owned()
        });
        let own = text
            .lines()
            .nth((env.line as usize).saturating_sub(1))
            .unwrap_or("");
        let expected = if is_read {
            is_optional(own, name)
        } else {
            is_for_an_image(text, env.line)
                || is_env_example_of_laravel(index, root, path)
                || name.starts_with("ASPNETCORE_")
                || name.starts_with("DOTNET_")
        };
        if !expected {
            found.push(Drift {
                name,
                path,
                line: env.line,
                read: is_read,
            });
        }
    }
    found.sort_by_key(|one| (!one.read, one.name, one.path, one.line));
    found.dedup_by_key(|one| (one.read, one.name));
    // The one that is defined and nowhere read stands first, as before.
    found.sort_by_key(|one| one.read);
    found
}

/// Name, path, line and whether it is a read, for every setting that only one side knows.
pub(super) fn one_sided(
    index: &Index,
    filter: &Filter,
    root: &std::path::Path,
) -> Vec<(String, String, u32, bool)> {
    drift(index, filter, root)
        .into_iter()
        .map(|one| (one.name.to_owned(), one.path.to_owned(), one.line, one.read))
        .collect()
}

/// A read that names what counts without the setting, or asks whether it is there.
fn is_optional(line: &str, name: &str) -> bool {
    super::evidence::has_default(line, name)
        || line.contains(" -n ")
        || line.contains(" -z ")
        || line.contains("!= \"\"")
        || line.contains("== \"\"")
        // `${!PREFIX@}`: names that start with it
        || line.contains(&format!("${{!{name}"))
}

/// Whether the service of a compose file around the line runs a finished image: its program reads
/// the setting, not this project.
fn is_for_an_image(text: &str, line: u32) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let width = |text: &str| text.len() - text.trim_start().len();
    let Some(own) = lines.get(line as usize - 1) else {
        return false;
    };
    let (mut at, mut limit) = (line as usize - 1, width(own));
    let mut service = None;
    while at > 0 && limit > 0 {
        at -= 1;
        let text = lines[at];
        if text.trim().is_empty() || width(text) >= limit {
            continue;
        }
        if text.trim_end() == "services:" {
            break;
        }
        limit = width(text);
        service = Some(at);
    }
    let Some(service) = service else {
        return false;
    };
    let parts: Vec<&str> = lines[service + 1..]
        .iter()
        .take_while(|text| text.trim().is_empty() || width(text) > width(lines[service]))
        .map(|text| text.trim_start())
        .collect();
    let has = |key: &str| parts.iter().any(|text| text.starts_with(key));
    has("image:") && !has("build:")
}

/// The configuration that Laravel brings itself reads the usual names of `.env`.
fn is_env_example_of_laravel(index: &Index, root: &std::path::Path, path: &str) -> bool {
    if !path.ends_with(".env.example") {
        return false;
    }
    let folder = path.strip_suffix(".env.example").unwrap_or("");
    let manifest = format!("{folder}composer.json");
    index
        .derived
        .files()
        .iter()
        .any(|file| index.string(file.path) == manifest)
        && read_source(&root.join(&manifest))
            .is_ok_and(|text| String::from_utf8_lossy(&text).contains("\"laravel/framework\""))
}

/// Names of `candidates` written as string literals (`"NAME"`, `'NAME'`) in source files: read
/// through a wrapper (`mustMapEnv(&x, "NAME")`, `config["NAME"]`) the extractor cannot see.
fn quoted_in_code<'a>(
    index: &Index,
    filter: &Filter,
    root: &std::path::Path,
    candidates: &BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    use rayon::prelude::*;
    if candidates.is_empty() {
        return BTreeSet::new();
    }
    index
        .derived
        .files()
        .par_iter()
        .filter(|file| matches!(file.role(), Role::Src | Role::Test))
        .flat_map_iter(|file| {
            let content = read_source(&root.join(index.string(file.path))).unwrap_or_default();
            let text = String::from_utf8_lossy(&content);
            let selected = filter.file(index, file);
            let mut found = BTreeSet::new();
            for (at, quote) in text.match_indices(['"', '\'']) {
                // Outside the scope require a possible wrapper argument or indexed access.
                if !selected && !text[..at].trim_end().ends_with(['[', '(', ',']) {
                    continue;
                }
                let rest = &text[at + 1..];
                let end = rest.find(['"', '\'', '\n']).unwrap_or(rest.len());
                if rest[end..].starts_with(quote)
                    && let Some(&name) = candidates.get(&rest[..end])
                {
                    found.insert(name);
                }
            }
            found
        })
        .collect()
}

/// Co-change pairs with at least one source file and without any static edge between the two.
fn coupling(index: &Index, filter: &Filter, history: &History) -> Vec<AuditFact> {
    let files = index.derived.files();
    let file_index: HashMap<&str, u32> = files
        .iter()
        .enumerate()
        .map(|(id, file)| (index.string(file.path), id as u32))
        .collect();
    let mut linked: HashSet<(u32, u32)> = HashSet::new();
    for node in 0..index.derived.node_count() as u32 {
        let from = index.file_index_of(node);
        for edge in index.derived.outgoing(node) {
            let to = index.file_index_of(edge.node);
            if from != to {
                linked.insert((from.min(to), from.max(to)));
            }
        }
    }
    let mut pairs: Vec<(u32, String, AuditFact)> = history
        .co_change
        .iter()
        .filter_map(|(left, right, count)| {
            let (a, b) = (
                *file_index.get(left.as_str())?,
                *file_index.get(right.as_str())?,
            );
            let code = |file: u32| {
                matches!(
                    files[file as usize].role(),
                    Role::Src | Role::Config | Role::Manifest
                )
            };
            // Config and manifest pairs alone are mostly artifacts committed together.
            let source = |file: u32| files[file as usize].role() == Role::Src;
            let wanted = code(a)
                && code(b)
                && (source(a) || source(b))
                && filter.file(index, &files[a as usize])
                && filter.file(index, &files[b as usize]);
            (wanted && !linked.contains(&(a.min(b), a.max(b)))).then(|| {
                let fact = AuditFact::Coupling {
                    left: left.clone(),
                    right: right.clone(),
                    shared: *count,
                };
                (*count, fact.text(), fact)
            })
        })
        .collect();
    pairs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, _, fact)| fact).collect()
}

/// Churn x (1 + highest symbol rank in the file, normalized), top 10.
fn hotspots(index: &Index, filter: &Filter, history: &History) -> Vec<AuditFact> {
    let max_rank = index
        .derived
        .symbols_iter()
        .map(|symbol| symbol.rank)
        .fold(0.0f32, f32::max)
        .max(f32::EPSILON);
    let mut scored: Vec<(f32, String, AuditFact)> = index
        .derived
        .files()
        .iter()
        .filter(|file| file.role() == Role::Src && filter.file(index, file))
        .filter_map(|file| {
            let path = index.string(file.path);
            let churn = *history.churn.get(path)?;
            let rank = (file.first_symbol..file.first_symbol + file.symbol_count)
                .map(|symbol| {
                    index
                        .derived
                        .symbol_at(symbol as usize)
                        .map_or(0.0, |symbol| symbol.rank)
                        / max_rank
                })
                .fold(0.0f32, f32::max);
            let fact = AuditFact::Hotspot {
                path: path.to_owned(),
                commits: churn,
            };
            Some((churn as f32 * (1.0 + rank), fact.text(), fact))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(HOTSPOTS)
        .map(|(_, _, fact)| fact)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::base_names;

    #[test]
    fn the_bases_of_a_class_are_read() {
        for (signature, expected) in [
            (
                "final class A extends \\X\\Page implements B, C",
                "Page B C",
            ),
            ("class A(Base, metaclass=M):", "Base"),
            ("public class A : Base<int, K>, IDo", "Base IDo"),
            ("class A < Base", "Base"),
            ("class A extends B<K, V> with C", "B C"),
            ("class A", ""),
            ("interface A", ""),
        ] {
            assert_eq!(base_names(signature).join(" "), expected, "{signature}");
        }
    }
}
