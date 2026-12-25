//! `audit`: dead code, unused exports, cycles, stale doc references, env drift, hidden coupling
//! and hotspots (`docs/documentation.md`, Resolution and Command line).

use std::collections::{BTreeSet, HashMap, HashSet};

use super::output::{OutputFact, Value, Writer, json_object};
use super::{Filter, Index, Node};
use crate::domain::facts::Coverage;
use crate::domain::facts::{
    EnvSource, FLAG_DECLARATION, FLAG_ENTRY, FLAG_GENERATED, FLAG_TEST, SymKind,
};
use crate::domain::filetype::FileType;
use crate::domain::graph::{EdgeKind, is_env_definition, is_env_read};
use crate::domain::history::History;
use crate::domain::role::Role;
use crate::infra::scan::read_source;

const SECTION_LINES: usize = 15;
const HOTSPOTS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DriftKind {
    Read,
    Defined,
}

enum AuditFact {
    Section(String),
    Symbol {
        section: &'static str,
        name: String,
        path: String,
        line: u32,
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
            Self::Section(name) => name.clone(),
            Self::Symbol {
                name, path, line, ..
            } => format!("{name} {path}:{line}"),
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
            Self::Section(name) => {
                fields.extend([("t", Value::Str("sec")), ("name", Value::Str(name))])
            }
            Self::Symbol {
                section,
                name,
                path,
                line,
            } => fields.extend([
                ("t", Value::Str("note")),
                ("rel", Value::Str(section)),
                ("name", Value::Str(name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(*line))),
            ]),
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
    ) || (name.starts_with("__") && name.ends_with("__"))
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
    let owners = member_owners(index);
    let Unreferenced {
        mut dead,
        unused,
        own_file,
    } = unreferenced(index, filter, &owners);
    let mut outer = Outer::new(index, root);
    dead.retain(|&node| !outer.may_call(node));
    section(
        &mut writer,
        "dead",
        dead.iter()
            .map(|&node| symbol_fact(index, node, "dead"))
            .collect(),
    );
    section(
        &mut writer,
        "unused",
        unused
            .iter()
            .map(|&node| symbol_fact(index, node, "unused"))
            .collect(),
    );
    section(
        &mut writer,
        "own-file",
        own_file
            .iter()
            .map(|&node| symbol_fact(index, node, "own-file"))
            .collect(),
    );
    section(&mut writer, "cycles", cycles(index, filter));
    section(&mut writer, "stale", stale(index, filter, root));
    section(&mut writer, "drift", drift(index, filter, root));
    section(&mut writer, "assets", unreferenced_assets(index, filter));
    match history {
        Some(history) => {
            section(&mut writer, "coupling", coupling(index, filter, history));
            section(&mut writer, "hotspots", hotspots(index, filter, history));
        }
        None => {
            writer.fact(&AuditFact::Notice("git unavailable"));
        }
    }
    writer.finish()
}

fn section(writer: &mut Writer, keyword: &str, lines: Vec<AuditFact>) {
    if lines.is_empty() {
        return;
    }
    writer.fact(&AuditFact::Section(keyword.to_owned()));
    for (shown, fact) in lines.iter().enumerate() {
        if shown >= SECTION_LINES {
            writer.fact(&AuditFact::More {
                section: keyword.to_owned(),
                count: lines.len() - shown,
            });
            break;
        }
        writer.fact(fact);
    }
}

fn symbol_fact(index: &Index, node: u32, section: &'static str) -> AuditFact {
    AuditFact::Symbol {
        section,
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
    /// Exports that only their own file uses: the export is needless, not the code.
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
            let content =
                crate::infra::scan::read_source(&self.root.join(path)).unwrap_or_default();
            let text = String::from_utf8_lossy(&content);
            let lines = text.lines().map(str::to_owned).collect();
            self.source = Some((path.to_owned(), lines));
        }
        self.source.as_ref().map_or(&[], |(_, lines)| lines)
    }

    /// Whether a framework or another package can reach a symbol without a word in the root: a
    /// method that is not private in a type with a base class or trait from outside may override
    /// one of it, an interface inside of `declare module` extends a type of another package.
    fn may_call(&mut self, node: u32) -> bool {
        let Some(symbol) = self.index.derived.symbol_at(node as usize) else {
            return false;
        };
        let signature = self.index.string(symbol.signature);
        if symbol.kind() == SymKind::Method {
            let private = signature
                .split('(')
                .next()
                .is_some_and(|head| head.split_whitespace().any(|word| word == "private"));
            return !private && symbol.parent != u32::MAX && self.has_outer_base(symbol.parent, 0);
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

fn unreferenced(index: &Index, filter: &Filter, owners: &HashMap<u32, u32>) -> Unreferenced {
    let mut own_file = Vec::new();
    let mut dead = Vec::new();
    let mut unused = Vec::new();
    let mut seen_interfaces = HashSet::new();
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
        if symbol.exported == 0 {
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
                && !index.derived.is_ambiguous_name(index.string(symbol.name))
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
            && !index.derived.is_ambiguous_name(index.string(symbol.name))
            && !(kind.is_type()
                && parts().any(|part| {
                    index.derived.members(part).any(|member| {
                        index.derived.incoming(member).iter().any(|edge| outside_file(edge.node))
                    })
                }))
        {
            let used = incoming().any(|edge| edge.node != node);
            // Python has no export: a name of a module is only of interest where nothing uses it.
            let python = index.file_of(node).file_type() == Some(FileType::Python);
            match used {
                false => unused.push(node),
                true if !python => own_file.push(node),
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

fn stale(index: &Index, filter: &Filter, root: &std::path::Path) -> Vec<AuditFact> {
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
        // Ignored or untracked files exist on disk without being indexed.
        .filter(|(path, _, text)| {
            // Paths count only below an existing top-level directory: examples like `a/b.lua`
            // in a convention table are no repository references.
            let first = text.split('/').next().unwrap_or_default();
            if text.contains('/') && !root.join(first).is_dir() {
                return false;
            }
            let text = text
                .rsplit_once(':')
                .filter(|(_, lines)| lines.chars().all(|ch| ch.is_ascii_digit() || ch == '-'))
                .map_or(text.as_str(), |(path, _)| path);
            let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
            !(text.contains('/') || text.contains('.'))
                || !(root.join(dir).join(text).exists() || root.join(text).exists())
        })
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
fn unreferenced_assets(index: &Index, filter: &Filter) -> Vec<AuditFact> {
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
        .map(|(_, file)| AuditFact::Asset(index.string(file.path).to_owned()))
        .collect()
}

/// Variables read without a definition site and defined without a read site; only when the
/// root defines any environment variable (otherwise every read would be listed).
fn drift(index: &Index, filter: &Filter, root: &std::path::Path) -> Vec<AuditFact> {
    let envs = index.derived.envs();
    let defined: BTreeSet<&str> = envs
        .iter()
        .filter(|env| is_env_definition(env.source) && filter.includes(index, env.node))
        .map(|env| index.string(env.name))
        .collect();
    if defined.is_empty() {
        return Vec::new();
    }
    let read: BTreeSet<&str> = envs
        .iter()
        .filter(|env| is_env_read(env.source) && filter.includes(index, env.node))
        .map(|env| index.string(env.name))
        .collect();
    let mut lines = Vec::new();
    for env in envs
        .iter()
        .filter(|env| is_env_read(env.source) && filter.includes(index, env.node))
    {
        let name = index.string(env.name);
        if !defined.contains(name) {
            lines.push(AuditFact::Drift {
                name: name.to_owned(),
                path: index.path_of(env.node).to_owned(),
                line: env.line,
                kind: DriftKind::Read,
            });
        }
    }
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
    for env in envs
        .iter()
        .filter(|env| runtime(env.source) && filter.includes(index, env.node))
    {
        let name = index.string(env.name);
        if unread.contains(name) && !wrapped.contains(name) {
            lines.push(AuditFact::Drift {
                name: name.to_owned(),
                path: index.path_of(env.node).to_owned(),
                line: env.line,
                kind: DriftKind::Defined,
            });
        }
    }
    lines.sort_by_key(OutputFact::text);
    let mut seen = BTreeSet::new();
    lines.retain(|fact| match fact {
        AuditFact::Drift { name, kind, .. } => {
            let kind = match kind {
                DriftKind::Read => "read",
                DriftKind::Defined => "defined",
            };
            seen.insert((kind, name.clone()))
        }
        _ => true,
    });
    lines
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
    let paths: Vec<&str> = index
        .derived
        .files()
        .iter()
        .filter(|file| matches!(file.role(), Role::Src | Role::Test) && filter.file(index, file))
        .map(|file| index.string(file.path))
        .collect();
    paths
        .par_iter()
        .flat_map_iter(|path| {
            let text = read_source(&root.join(path)).unwrap_or_default();
            let text = String::from_utf8_lossy(&text).into_owned();
            candidates
                .iter()
                .filter(|name| {
                    text.contains(&format!("\"{name}\"")) || text.contains(&format!("'{name}'"))
                })
                .copied()
                .collect::<Vec<_>>()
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
