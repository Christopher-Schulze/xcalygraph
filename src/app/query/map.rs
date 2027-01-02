//! `map`: orientation on an unknown tree (`docs/documentation.md`, Query semantics).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use rayon::prelude::*;

use super::output::{OutputFact, Value, Writer, json_object};
use super::{Filter, Index, Node};
use crate::domain::facts::Coverage;
use crate::domain::facts::{FLAG_ENTRY, FLAG_GENERATED, FLAG_TEST, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{
    EdgeKind, ModuleEdge, env_definition_source, is_env_definition, is_env_read, is_env_write,
};
use crate::domain::hash::FastSet;
use crate::domain::role::Role;

const MODULE_LINES: usize = 40;
const AREA_LINES: usize = 12;
/// Smaller areas named behind them.
const SMALL_AREAS: usize = 24;
/// Contents shown per area.
const AREA_KINDS: usize = 3;
const VCS_FOLDERS: [&str; 3] = [".git", ".hg", ".svn"];
const SECTION_LINES: usize = 10;
const EXTERNAL_LINES: usize = 15;
const MODULE_DEPTH: usize = 3;
/// Names shown per module.
const MODULE_NAMES: usize = 3;
/// Programs up to which the reach of each is counted.
const MOST_PROGRAMS: usize = 64;
/// Nodes visited for that by all programs together.
const REACHED_NODES: usize = 1 << 20;

struct Section {
    keyword: &'static str,
    lines: Vec<RenderedFact>,
    cut: usize,
}

struct RenderedFact {
    text: String,
    json: String,
}

impl RenderedFact {
    fn from_fact(fact: &impl OutputFact) -> Self {
        Self {
            text: fact.text(),
            json: fact.json_line(),
        }
    }
}

struct SymbolFact {
    relation: &'static str,
    name: String,
    path: String,
    line: u32,
}

enum MapFact {
    Section(String),
    Notice(String),
    Root {
        name: String,
        files: u64,
        symbols: u64,
        languages: Vec<String>,
    },
    Module {
        name: String,
        files: u32,
        symbols: u32,
        top: Vec<String>,
    },
    Symbol(SymbolFact),
    Task {
        symbol: SymbolFact,
        runs: Vec<String>,
    },
    Api {
        symbol: SymbolFact,
        signature: Option<String>,
        handlers: Vec<String>,
    },
    Cycle(Vec<String>),
    Layer {
        depth: u32,
        members: Vec<String>,
    },
    External {
        name: String,
        uses: u32,
    },
    Env {
        name: String,
        reads: u32,
        sources: Vec<String>,
        first: Option<(String, u32)>,
    },
    More {
        text: String,
        count: u64,
    },
}

impl OutputFact for MapFact {
    fn text(&self) -> String {
        match self {
            Self::Section(name) | Self::Notice(name) => name.clone(),
            Self::Root {
                name,
                files,
                symbols,
                languages,
            } => format!(
                "{name} {files} files {symbols} symbols {}",
                languages.join(" ")
            )
            .trim_end()
            .to_owned(),
            Self::Module {
                name,
                files,
                symbols,
                top,
            } => format!("{name} {files}f {symbols}s {}", top.join(" "))
                .trim_end()
                .to_owned(),
            Self::Symbol(symbol) => symbol.text(),
            Self::Task { symbol, runs } => {
                let mut text = symbol.text();
                if !runs.is_empty() {
                    text.push_str(" > ");
                    text.push_str(&runs.join(", "));
                }
                text
            }
            Self::Api {
                symbol,
                signature,
                handlers,
            } => {
                let mut text = if let Some(signature) = signature {
                    format!(
                        "{} {signature} {}:{}",
                        symbol.name, symbol.path, symbol.line
                    )
                } else {
                    symbol.text()
                };
                if !handlers.is_empty() {
                    text.push_str(" < ");
                    text.push_str(&handlers.join(", "));
                }
                text
            }
            Self::Cycle(members) => members.join(" <-> "),
            Self::Layer { depth, members } => format!("{depth} {}", members.join(" ")),
            Self::External { name, uses } => format!("{name} {uses}"),
            Self::Env {
                name,
                reads,
                sources,
                first,
            } => env_text(name, *reads, sources, first.as_ref()),
            Self::More { text, .. } => text.clone(),
        }
    }

    fn json_line(&self) -> String {
        let summary = match self {
            Self::Root { languages, .. } => Some(languages.join(" ")),
            Self::Module { top, .. } => Some(top.join(" ")),
            Self::Cycle(members) => Some(members.join(" <-> ")),
            Self::Layer { members, .. } => Some(members.join(" ")),
            Self::Env { sources, .. } => Some(env_sources(sources)),
            _ => None,
        };
        let mut fields = Vec::new();
        match self {
            Self::Section(name) => {
                fields.extend([("t", Value::Str("sec")), ("name", Value::Str(name))])
            }
            Self::Notice(name) => {
                fields.extend([("t", Value::Str("note")), ("name", Value::Str(name))])
            }
            Self::Root {
                name,
                files,
                symbols,
                ..
            } => fields.extend([
                ("t", Value::Str("root")),
                ("name", Value::Str(name)),
                ("n", Value::Int(*files)),
                ("sig", Value::Str(summary.as_deref().unwrap_or_default())),
                ("symbols", Value::Int(*symbols)),
            ]),
            Self::Module {
                name,
                files,
                symbols,
                ..
            } => fields.extend([
                ("t", Value::Str("mod")),
                ("name", Value::Str(name)),
                ("n", Value::Int(u64::from(*symbols))),
                ("sig", Value::Str(summary.as_deref().unwrap_or_default())),
                ("files", Value::Int(u64::from(*files))),
            ]),
            Self::Symbol(symbol) => symbol_fields(&mut fields, symbol),
            Self::Task { symbol, runs } => {
                symbol_fields(&mut fields, symbol);
                if !runs.is_empty() {
                    fields.push(("runs", Value::Strings(runs)));
                }
            }
            Self::Api {
                symbol,
                signature,
                handlers,
            } => {
                symbol_fields(&mut fields, symbol);
                if let Some(signature) = signature {
                    fields.push(("sig", Value::Str(signature)));
                }
                if !handlers.is_empty() {
                    fields.push(("handlers", Value::Strings(handlers)));
                }
            }
            Self::Cycle(members) => fields.extend([
                ("t", Value::Str("cycle")),
                ("name", Value::Str(summary.as_deref().unwrap_or_default())),
                ("n", Value::Int(members.len() as u64)),
                ("members", Value::Strings(members)),
            ]),
            Self::Layer { depth, members } => fields.extend([
                ("t", Value::Str("layer")),
                ("n", Value::Int(u64::from(*depth))),
                ("name", Value::Str(summary.as_deref().unwrap_or_default())),
                ("members", Value::Strings(members)),
            ]),
            Self::External { name, uses } => fields.extend([
                ("t", Value::Str("ext")),
                ("name", Value::Str(name)),
                ("n", Value::Int(u64::from(*uses))),
            ]),
            Self::Env {
                name, reads, first, ..
            } => {
                fields.extend([
                    ("t", Value::Str("env")),
                    ("name", Value::Str(name)),
                    ("n", Value::Int(u64::from(*reads))),
                    ("sig", Value::Str(summary.as_deref().unwrap_or_default())),
                ]);
                if let Some((path, line)) = first {
                    fields.push(("path", Value::Str(path)));
                    fields.push(("line", Value::Int(u64::from(*line))));
                }
            }
            Self::More { count, .. } => {
                fields.extend([("t", Value::Str("more")), ("n", Value::Int(*count))])
            }
        }
        json_object(&fields)
    }
}

impl SymbolFact {
    fn text(&self) -> String {
        if self.name == self.path {
            self.path.clone()
        } else {
            format!("{} {}:{}", self.name, self.path, self.line)
        }
    }
}

fn symbol_fields<'a>(fields: &mut Vec<(&'static str, Value<'a>)>, symbol: &'a SymbolFact) {
    fields.extend([
        ("t", Value::Str("sym")),
        ("rel", Value::Str(symbol.relation)),
        ("name", Value::Str(&symbol.name)),
        ("path", Value::Str(&symbol.path)),
        ("line", Value::Int(u64::from(symbol.line))),
    ]);
}

fn env_sources(sources: &[String]) -> String {
    if sources.is_empty() {
        "-".to_owned()
    } else {
        sources.join(",")
    }
}

fn env_text(name: &str, reads: u32, sources: &[String], first: Option<&(String, u32)>) -> String {
    let sources = env_sources(sources);
    let first = first.map_or_else(String::new, |(path, line)| format!(" {path}:{line}"));
    format!("{name} {reads}r {sources}{first}")
}

pub fn render(
    index: &Index,
    filter: &Filter,
    root: &Path,
    root_name: &str,
    json: bool,
    budget: usize,
) -> String {
    let included = included_modules(index, filter);
    let mut head = vec![RenderedFact::from_fact(&root_line(
        index, filter, root_name,
    ))];
    // Orientation claims no absence: only files that contribute few or no facts are worth a line.
    if let Some(note) = super::coverage_note(index, filter, Coverage::MatchLimit, None) {
        head.push(RenderedFact::from_fact(&MapFact::Notice(note)));
    }
    let mut sections = vec![
        Section {
            keyword: "",
            lines: head,
            cut: 0,
        },
        section("areas", areas(index, filter, root), usize::MAX),
        section("modules", modules(index, filter), MODULE_LINES),
        section("entry", entrypoints(index, filter), SECTION_LINES),
        section("tasks", tasks(index, filter), SECTION_LINES),
        section("hubs", hubs(index, filter), SECTION_LINES),
        section("api", api(index, filter), SECTION_LINES),
        section("cycles", cycles(index, &included), SECTION_LINES),
        section("layers", layers(index, &included), SECTION_LINES),
        section("ext", externals(index, &included), EXTERNAL_LINES),
        section("env", envs(index, filter), SECTION_LINES),
    ];
    sections.retain(|section| !section.lines.is_empty());
    // The budget cuts from the lowest-priority section upward.
    // Reserve truncation space under the same bound as every other writer. Tiny budgets can
    // return a compact notice or the minimal JSON truncation object when needed.
    let limit = budget
        .saturating_mul(super::output::BYTES_PER_TOKEN)
        .saturating_sub(super::output::footer_len(json));
    let keyword_size = |keyword: &str| -> usize {
        match (keyword.is_empty(), json) {
            (true, _) => 0,
            (false, true) => {
                json_object(&[("t", Value::Str("sec")), ("name", Value::Str(keyword))]).len()
            }
            (false, false) => super::output::escaped_text_len(keyword) + 1,
        }
    };
    let size = |sections: &[Section]| -> usize {
        sections
            .iter()
            .map(|section| {
                keyword_size(section.keyword)
                    + section
                        .lines
                        .iter()
                        .map(|fact| {
                            if json {
                                fact.json.len()
                            } else {
                                super::output::escaped_text_len(&fact.text) + 1
                            }
                        })
                        .sum::<usize>()
            })
            .sum()
    };
    let mut dropped = 0;
    while size(&sections) > limit && !sections.is_empty() {
        if sections.len() == 1 {
            dropped += sections[0].lines.len() + sections[0].cut;
            sections.clear();
            break;
        }
        let Some(last) = sections.last_mut() else {
            break;
        };
        if last.lines.pop().is_some() {
            last.cut += 1;
        }
        if last.lines.is_empty() {
            let cut = last.cut;
            sections.pop();
            if let Some(previous) = sections.last_mut() {
                previous.cut += cut + 1;
            }
        }
    }
    let mut writer = Writer::new(json, budget);
    let mut cut = 0;
    for section in &sections {
        if !section.keyword.is_empty() {
            writer.fact(&MapFact::Section(section.keyword.to_owned()));
        }
        for fact in &section.lines {
            writer.rendered_fact(&fact.text, &fact.json);
        }
        cut += section.cut;
    }
    writer.skip(cut + dropped);
    writer.finish()
}

fn section(keyword: &'static str, mut lines: Vec<MapFact>, cap: usize) -> Section {
    let cut = lines.len().saturating_sub(cap);
    lines.truncate(cap);
    Section {
        keyword,
        lines: lines.iter().map(RenderedFact::from_fact).collect(),
        cut,
    }
}

/// Every top-level folder with its files, symbols and contents, so a folder an agent would not
/// open still shows up; `path-only` files are indexed by name, their content was not analyzed.
/// A last line names top-level folders the index excludes.
fn areas(index: &Index, filter: &Filter, root: &Path) -> Vec<MapFact> {
    #[derive(Default)]
    struct Area<'a> {
        files: u32,
        symbols: u32,
        kib: u64,
        kinds: BTreeMap<&'a str, u32>,
    }
    let mut areas: BTreeMap<&str, Area> = BTreeMap::new();
    let mut denied: Vec<&str> = Vec::new();
    for file in index.derived.files() {
        if !filter.file(index, file) {
            continue;
        }
        let path = index.string(file.path);
        if path.ends_with('/') {
            denied.push(path);
            continue;
        }
        let name = path.split_once('/').map_or(".", |(first, _)| first);
        let area = areas.entry(name).or_default();
        area.files += 1;
        area.symbols += file.symbol_count;
        area.kib += u64::from(file.kib);
        let kind = match file.file_type() {
            Some(file_type) if file.role().is_extracted() => file_type.id(),
            _ => "path-only",
        };
        *area.kinds.entry(kind).or_default() += 1;
    }
    // Only a complete view can tell what is missing from it.
    let unfiltered = filter.paths.is_none() && filter.langs.is_empty() && !filter.no_tests;
    let excluded = if unfiltered {
        let mut folders = excluded_folders(root, &areas);
        // A folder without read permission has its own line.
        folders.retain(|name| !denied.iter().any(|path| path.trim_end_matches('/') == name));
        folders
    } else {
        Vec::new()
    };
    let mut ordered: Vec<(&str, Area)> = areas.into_iter().collect();
    ordered.sort_by(|a, b| b.1.files.cmp(&a.1.files).then(a.0.cmp(b.0)));
    let small = ordered.split_off(ordered.len().min(AREA_LINES));
    let mut lines: Vec<MapFact> = ordered
        .into_iter()
        .map(|(name, area)| {
            let mut kinds: Vec<(&str, u32)> = area.kinds.into_iter().collect();
            kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            MapFact::Module {
                name: name.to_owned(),
                files: area.files,
                symbols: area.symbols,
                top: std::iter::once(human_size(area.kib))
                    .chain(
                        kinds
                            .iter()
                            .take(AREA_KINDS)
                            .map(|(kind, count)| format!("{kind}:{count}")),
                    )
                    .collect(),
            }
        })
        .collect();
    if !small.is_empty() {
        let shown = small.len().min(SMALL_AREAS);
        let names: Vec<String> = small[..shown]
            .iter()
            .map(|(name, area)| format!("{name} {}f", area.files))
            .collect();
        let more = match small.len() - shown {
            0 => String::new(),
            more => format!(" +{more}"),
        };
        lines.push(MapFact::Notice(format!(
            "smaller {}{more}",
            names.join(", ")
        )));
    }
    if !excluded.is_empty() {
        lines.push(MapFact::Notice(format!("excluded {}", excluded.join(" "))));
    }
    if !denied.is_empty() {
        let shown = denied.len().min(AREA_LINES);
        let more = denied.len() - shown;
        let mut note = format!("! no permission: {}", denied[..shown].join(" "));
        if more > 0 {
            note.push_str(&format!(" +{more}"));
        }
        lines.push(MapFact::Notice(note));
    }
    lines
}

fn human_size(kib: u64) -> String {
    if kib >= 1024 * 1024 {
        format!("{:.1}G", kib as f64 / (1024.0 * 1024.0))
    } else if kib >= 1024 {
        format!("{:.1}M", kib as f64 / 1024.0)
    } else {
        format!("{kib}K")
    }
}

/// Top-level folders without an indexed file: pruned, ignored or empty.
fn excluded_folders<T>(root: &Path, areas: &BTreeMap<&str, T>) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !areas.contains_key(name.as_str()) && !VCS_FOLDERS.contains(&name.as_str()))
        .collect();
    names.sort_unstable();
    names
}

fn root_line(index: &Index, filter: &Filter, root_name: &str) -> MapFact {
    let mut languages: BTreeMap<&str, u32> = BTreeMap::new();
    let mut files = 0;
    for file in index.derived.files() {
        if !filter.file(index, file) {
            continue;
        }
        files += 1;
        if matches!(file.role(), Role::Src | Role::Test | Role::Gen)
            && let Some(file_type) = file.file_type()
        {
            *languages.entry(file_type.id()).or_default() += 1;
        }
    }
    let mut ordered: Vec<(&str, u32)> = languages.into_iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let symbols = index
        .derived
        .symbols_iter()
        .filter(|symbol| filter.symbol(index, symbol))
        .count();
    let languages: Vec<String> = ordered
        .iter()
        .map(|(id, count)| format!("{id}:{count}"))
        .collect();
    MapFact::Root {
        name: root_name.to_owned(),
        files,
        symbols: symbols as u64,
        languages,
    }
}

/// Module tree by path, depth max 3: deeper modules fold into their ancestor at depth 3.
fn modules(index: &Index, filter: &Filter) -> Vec<MapFact> {
    struct Entry {
        files: u32,
        symbols: u32,
        members: Vec<u32>,
    }
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    let mut module_key: HashMap<u32, String> = HashMap::new();
    for (id, module) in index.derived.modules().iter().enumerate() {
        let name = index.string(module.name);
        let separator = if name.contains("::") { "::" } else { "/" };
        let folded: Vec<&str> = name.split(separator).take(MODULE_DEPTH).collect();
        module_key.insert(id as u32, folded.join(separator));
    }
    for file in index.derived.files() {
        if !filter.file(index, file) || !matches!(file.role(), Role::Src | Role::Gen) {
            continue;
        }
        let Some(key) = module_key.get(&file.module) else {
            continue;
        };
        let entry = entries.entry(key.clone()).or_insert(Entry {
            files: 0,
            symbols: 0,
            members: Vec::new(),
        });
        entry.files += 1;
        for symbol_id in file.first_symbol..file.first_symbol + file.symbol_count {
            let Some(symbol) = index.derived.symbol_at(symbol_id as usize) else {
                continue;
            };
            if !filter.symbol(index, symbol) || symbol.flags & (FLAG_TEST | FLAG_GENERATED) != 0 {
                continue;
            }
            entry.symbols += 1;
            entry.members.push(symbol_id);
        }
    }
    // The largest modules, shown in path order.
    let mut largest: Vec<(String, Entry)> = entries
        .into_iter()
        .filter(|(_, entry)| entry.symbols > 0)
        .collect();
    largest.sort_by(|a, b| b.1.symbols.cmp(&a.1.symbols).then(a.0.cmp(&b.0)));
    // `playwright.config` with one constant beside modules of hundreds.
    let tiny = largest
        .first()
        .map_or(0, |(_, entry)| (entry.symbols / 50).min(3));
    let total = largest.len();
    largest.retain(|(_, entry)| entry.symbols > tiny);
    largest.truncate(MODULE_LINES);
    let hidden = total - largest.len();
    largest.sort_by(|a, b| a.0.cmp(&b.0));
    let mut lines: Vec<MapFact> = largest
        .into_par_iter()
        .map(|(name, entry)| MapFact::Module {
            name,
            files: entry.files,
            symbols: entry.symbols,
            top: interface_names(index, filter, &module_key, &entry.members),
        })
        .collect();
    if hidden > 0 {
        lines.push(MapFact::More {
            text: format!("+{hidden} smaller modules"),
            count: hidden as u64,
        });
    }
    lines
}

/// The names of a module that most files of other listed modules use, tests left out: its
/// interface. A use of a member counts for its type, because `new` alone says nothing. Types and
/// functions of high rank follow where fewer names are used from outside.
fn interface_names(
    index: &Index,
    filter: &Filter,
    listed: &HashMap<u32, String>,
    members: &[u32],
) -> Vec<String> {
    let symbol_of = |id: u32| index.derived.symbol_at(id as usize);
    let name_of = |id: u32| symbol_of(id).map_or("", |symbol| index.string(symbol.name));
    let rank_of = |id: u32| symbol_of(id).map_or(0.0, |symbol| symbol.rank);
    let types: HashMap<&str, u32> = members
        .iter()
        .filter(|&&id| symbol_of(id).is_some_and(|symbol| symbol.kind().is_type()))
        .map(|&id| (name_of(id), index.derived.interface_canonical(id)))
        .collect();
    // `Store.Get` belongs to `Store`, wherever its body stands.
    let owner = |id: u32| {
        let label = index.short_label(id);
        let scope = label.strip_suffix(name_of(id))?;
        let scope = scope.trim_end_matches(['.', ':', '#']);
        let last = scope.rsplit(['.', ':', '#']).next()?;
        types.get(last).copied()
    };
    let mut users: HashMap<u32, HashSet<u32>> = HashMap::new();
    for &member in members {
        let own = listed.get(&index.file_of(member).module);
        let outside = index.derived.incoming(member).iter().filter(|edge| {
            let user = index.file_of(edge.node);
            user.role() != Role::Test && listed.get(&user.module) != own && filter.edge(edge)
        });
        let mut files = outside
            .map(|edge| index.file_index_of(edge.node))
            .peekable();
        if files.peek().is_none() {
            continue;
        }
        let canonical = index.derived.interface_canonical(member);
        users
            .entry(owner(member).unwrap_or(canonical))
            .or_default()
            .extend(files);
    }
    // Only three distinct names are shown. Keep the best member for each name in order,
    // with an outside use always ahead of a rank-only candidate.
    let mut top = Vec::with_capacity(MODULE_NAMES);
    let offer = |top: &mut Vec<(usize, f32, u32)>, count: usize, id: u32| {
        let rank = rank_of(id);
        let at = top.partition_point(|&(uses, score, node)| {
            uses.cmp(&count)
                .then(score.total_cmp(&rank))
                .then(id.cmp(&node))
                .is_gt()
        });
        if at == MODULE_NAMES {
            return;
        }
        let name = name_of(id);
        if let Some(old) = top.iter().position(|&(_, _, node)| name_of(node) == name) {
            if old < at {
                return;
            }
            top.remove(old);
        } else if top.len() == MODULE_NAMES {
            top.pop();
        }
        top.insert(at, (count, rank, id));
    };
    for (id, files) in users {
        offer(&mut top, files.len(), id);
    }
    if top.len() < MODULE_NAMES {
        let mut has_plain = false;
        for &id in members {
            let kind = symbol_of(id).map(|symbol| symbol.kind());
            // An unused macro is the include guard of a header.
            if kind.is_some_and(|kind| {
                kind.is_type() || (kind.is_callable() && kind != SymKind::Macro)
            }) && owner(id).is_none()
            {
                has_plain = true;
                offer(&mut top, 0, id);
            }
        }
        // A module of values alone still shows them.
        if !has_plain {
            for &id in members {
                offer(&mut top, 0, id);
            }
        }
    }
    top.into_iter()
        .map(|(_, _, id)| name_of(id).to_owned())
        .collect()
}

/// Symbols and files a start runs or uses, counted up to a limit: what a program is about.
fn reach(index: &Index, filter: &Filter, start: u32, limit: usize) -> usize {
    // A file stands for what it declares.
    let mut open: Vec<u32> = match index.node(start) {
        Node::File(file) => (file.first_symbol..file.first_symbol + file.symbol_count).collect(),
        Node::Symbol(_) => Vec::new(),
    };
    open.push(start);
    let mut seen: FastSet<u32> = open.iter().copied().collect();
    while let Some(node) = open.pop() {
        for edge in index.derived.outgoing(node) {
            if seen.len() >= limit {
                return limit;
            }
            if filter.edge(edge) && filter.includes(index, edge.node) && seen.insert(edge.node) {
                open.push(edge.node);
            }
        }
    }
    seen.len()
}

fn symbol_line(index: &Index, node: u32, rel: &'static str) -> SymbolFact {
    let label = index.label(node);
    let path = index.path_of(node);
    let line = index.line_of(node);
    SymbolFact {
        relation: rel,
        name: label.into_owned(),
        path: path.to_owned(),
        line,
    }
}

/// Programs first, then what a framework calls, the most used first. Tests start by themselves, and
/// an annotated class starts nothing: its methods do.
fn entrypoints(index: &Index, filter: &Filter) -> Vec<MapFact> {
    let mut found: Vec<(bool, f32, u32)> = Vec::new();
    for (id, symbol) in index.derived.symbols_iter().enumerate() {
        if symbol.flags & FLAG_ENTRY == 0 {
            continue;
        }
        let id = id as u32;
        let kind = symbol.kind();
        let file = index.file_of(id);
        // `@main struct Tool` of Swift is a program.
        let class = kind.is_type() && file.file_type() != Some(FileType::Swift);
        // Rails calls the public methods of a controller.
        let hidden = file.file_type() == Some(FileType::Ruby) && symbol.exported == 0;
        let starts = symbol.flags & FLAG_TEST == 0
            && file.role() != Role::Test
            && !matches!(kind, SymKind::Task | SymKind::Svc)
            && !class
            && !hidden;
        if starts && filter.symbol(index, symbol) {
            let name = index.string(symbol.name);
            let called = kind.is_callable() && !name.eq_ignore_ascii_case("main");
            found.push((called, symbol.rank, id));
        }
    }
    for (id, file) in index.derived.files().iter().enumerate() {
        // A file is the entry when none of its symbols is (a manifest `bin` with helpers).
        let first = file.first_symbol as usize;
        let entry_symbol = (first..first + file.symbol_count as usize).any(|id| {
            index
                .derived
                .symbol_at(id)
                .is_some_and(|symbol| symbol.flags & FLAG_ENTRY != 0)
        });
        if file.entry != 0 && !entry_symbol && filter.file(index, file) {
            found.push((false, 0.0, index.symbol_count() + id as u32));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)).then(a.2.cmp(&b.2)));
    // The program that reaches most comes first, helper scripts behind it.
    let programs = found.iter().take_while(|(called, _, _)| !called).count();
    if programs <= MOST_PROGRAMS {
        let limit = REACHED_NODES / programs.max(1);
        let mut ordered: Vec<_> = found[..programs]
            .par_iter()
            .map(|&program| {
                let generated = index.file_of(program.2).role() == Role::Gen;
                let reached = reach(index, filter, program.2, limit);
                ((generated, std::cmp::Reverse(reached)), program)
            })
            .collect();
        ordered.sort_by_key(|(order, _)| *order);
        for (place, (_, program)) in found.iter_mut().zip(ordered) {
            *place = program;
        }
    }
    found
        .into_iter()
        .map(|(_, _, node)| MapFact::Symbol(symbol_line(index, node, "entry")))
        .collect()
}

/// Makefile targets, package scripts, CI jobs and services with what they run:
/// `<name> <path>:<line> > <target>, ...`; tasks running most first.
fn tasks(index: &Index, filter: &Filter) -> Vec<MapFact> {
    let mut found: Vec<(usize, String, MapFact)> = Vec::new();
    for (id, symbol) in index.derived.symbols_iter().enumerate() {
        if !matches!(symbol.kind(), SymKind::Task | SymKind::Svc) || !filter.symbol(index, symbol) {
            continue;
        }
        let node = id as u32;
        let runs: Vec<_> = index
            .derived
            .outgoing(node)
            .iter()
            .filter(|edge| edge.kind() == EdgeKind::Runs)
            .map(|edge| index.short_label(edge.node).into_owned())
            .collect();
        let run_count = runs.len();
        let fact = MapFact::Task {
            symbol: SymbolFact {
                name: index.short_label(node).into_owned(),
                ..symbol_line(index, node, "task")
            },
            runs,
        };
        found.push((run_count, fact.text(), fact));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found.into_iter().map(|(_, _, fact)| fact).collect()
}

/// API operations (OpenAPI `op`, Protobuf rpcs, GraphQL root fields) with their handlers:
/// `<name> [METHOD /path] <path>:<line> < <handler>, ...`; implemented operations first.
fn api(index: &Index, filter: &Filter) -> Vec<MapFact> {
    use crate::domain::filetype::FileType;
    let mut found: Vec<(bool, String, MapFact)> = Vec::new();
    for (id, symbol) in index.derived.symbols_iter().enumerate() {
        let file_type = index.file_of(id as u32).file_type();
        let root_field = symbol.parent != u32::MAX
            && index
                .derived
                .symbol_at(symbol.parent as usize)
                .is_some_and(|parent| {
                    matches!(
                        index.string(parent.name),
                        "Query" | "Mutation" | "Subscription"
                    )
                });
        let contract = symbol.kind() == SymKind::Op
            || (symbol.kind() == SymKind::Method && file_type == Some(FileType::Proto))
            || (symbol.kind() == SymKind::Method
                && file_type == Some(FileType::GraphQl)
                && root_field);
        if !contract || !filter.symbol(index, symbol) {
            continue;
        }
        let node = id as u32;
        let handlers: Vec<_> = index
            .derived
            .incoming(node)
            .iter()
            .filter(|edge| edge.kind() == EdgeKind::Implements)
            .map(|edge| index.label(edge.node).into_owned())
            .collect();
        let signature = (symbol.kind() == SymKind::Op)
            .then(|| index.string(symbol.signature))
            .filter(|signature| !signature.is_empty() && *signature != index.string(symbol.name))
            .map(str::to_owned);
        let has_no_handlers = handlers.is_empty();
        let fact = MapFact::Api {
            symbol: symbol_line(index, node, "api"),
            signature,
            handlers,
        };
        found.push((has_no_handlers, fact.text(), fact));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    found.into_iter().map(|(_, _, fact)| fact).collect()
}

fn hubs(index: &Index, filter: &Filter) -> Vec<MapFact> {
    let mut ranked: Vec<(f32, u32)> = index
        .derived
        .symbols_iter()
        .enumerate()
        .filter(|(_, symbol)| {
            filter.symbol(index, symbol) && symbol.flags & (FLAG_TEST | FLAG_GENERATED) == 0
        })
        .map(|(id, symbol)| (symbol.rank, id as u32))
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter(|&(_, node)| seen.insert(index.derived.interface_canonical(node)))
        .take(SECTION_LINES)
        .map(|(_, node)| MapFact::Symbol(symbol_line(index, node, "hub")))
        .collect()
}

/// Per module: whether any of its files passes the filter. Module-level sections (cycles,
/// layers, externals) show only these modules, so a path restriction never exposes others.
pub(super) fn included_modules(index: &Index, filter: &Filter) -> Vec<bool> {
    let mut included = vec![false; index.derived.modules().len()];
    for file in index.derived.files() {
        if let Some(flag) = included.get_mut(file.module as usize)
            && filter.file(index, file)
        {
            *flag = true;
        }
    }
    included
}

fn cycles(index: &Index, included: &[bool]) -> Vec<MapFact> {
    let mut lines: Vec<MapFact> = cycle_groups(index, included)
        .into_iter()
        .map(|members| MapFact::Cycle(members.into_iter().map(str::to_owned).collect()))
        .collect();
    lines.sort_by_key(OutputFact::text);
    lines
}

/// Strongly connected groups in the selected module subgraph, ordered within each group.
pub(super) fn cycle_groups<'a>(index: &'a Index, included: &[bool]) -> Vec<Vec<&'a str>> {
    let modules = index.derived.modules();
    let components = if included.iter().all(|&selected| selected) {
        modules.iter().map(|module| module.cycle).collect()
    } else {
        let edges: Vec<ModuleEdge> = index
            .derived
            .module_edges()
            .iter()
            .filter(|edge| included[edge.source as usize] && included[edge.target as usize])
            .map(|edge| ModuleEdge {
                source: edge.source,
                target: edge.target,
                count: edge.count,
            })
            .collect();
        crate::resolve::derive::strongly_connected(modules.len(), &edges)
    };
    let mut groups: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    for (id, module) in modules.iter().enumerate() {
        if included[id] {
            groups
                .entry(components[id])
                .or_default()
                .push(index.string(module.name));
        }
    }
    groups
        .into_values()
        .filter(|members| members.len() > 1)
        .map(|mut members| {
            members.sort_unstable();
            members
        })
        .collect()
}

/// Modules per layer, top layer first; layer 0 has no dependencies inside the root.
fn layers(index: &Index, included: &[bool]) -> Vec<MapFact> {
    let modules = index.derived.modules();
    let has_edges: Vec<bool> = {
        let mut flags = vec![false; modules.len()];
        for edge in index.derived.module_edges() {
            flags[edge.source as usize] = true;
            flags[edge.target as usize] = true;
        }
        flags
    };
    let mut by_layer: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    for (id, module) in modules.iter().enumerate() {
        if has_edges[id] && included[id] {
            by_layer
                .entry(module.layer)
                .or_default()
                .push(index.string(module.name));
        }
    }
    if by_layer.len() < 2 {
        return Vec::new();
    }
    by_layer
        .into_iter()
        .rev()
        .map(|(layer, mut members)| {
            members.sort_unstable();
            MapFact::Layer {
                depth: layer,
                members: members.into_iter().map(str::to_owned).collect(),
            }
        })
        .collect()
}

fn externals(index: &Index, included: &[bool]) -> Vec<MapFact> {
    let mut uses: BTreeMap<&str, u32> = BTreeMap::new();
    for external in index.derived.externals() {
        if !included
            .get(external.module as usize)
            .copied()
            .unwrap_or(false)
        {
            continue;
        }
        *uses.entry(index.string(external.name)).or_default() += external.uses;
    }
    let mut ordered: Vec<(&str, u32)> = uses.into_iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    ordered
        .into_iter()
        .map(|(name, count)| {
            let name = name.trim_start_matches("ext:");
            MapFact::External {
                name: name.to_owned(),
                uses: count,
            }
        })
        .collect()
}

/// Per variable: read count, definition sources and the first read location.
fn envs(index: &Index, filter: &Filter) -> Vec<MapFact> {
    struct Usage<'a> {
        reads: u32,
        sources: Vec<&'static str>,
        first: Option<(&'a str, u32)>,
    }
    let mut usages: BTreeMap<&str, Usage> = BTreeMap::new();
    for env in index.derived.envs() {
        if is_env_write(env.source) || !filter.includes(index, env.node) {
            continue;
        }
        let usage = usages.entry(index.string(env.name)).or_insert(Usage {
            reads: 0,
            sources: Vec::new(),
            first: None,
        });
        if is_env_definition(env.source) {
            if let Some(source) = env_definition_source(env.source)
                && !usage.sources.contains(&source.id())
            {
                usage.sources.push(source.id());
            }
        } else {
            debug_assert!(is_env_read(env.source));
            usage.reads += 1;
            let site = (index.path_of(env.node), env.line);
            if usage.first.is_none_or(|first| site < first) {
                usage.first = Some(site);
            }
        }
    }
    let mut ordered: Vec<(&str, Usage)> = usages.into_iter().collect();
    ordered.sort_by(|a, b| b.1.reads.cmp(&a.1.reads).then(a.0.cmp(b.0)));
    ordered
        .into_iter()
        .map(|(name, usage)| MapFact::Env {
            name: name.to_owned(),
            reads: usage.reads,
            sources: usage.sources.into_iter().map(str::to_owned).collect(),
            first: usage.first.map(|(path, line)| (path.to_owned(), line)),
        })
        .collect()
}
