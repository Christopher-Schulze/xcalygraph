//! Who writes and reads a field: `show Store.size`. The index holds the names of the fields of a
//! type; their uses are read from the sources that hold the word when somebody asks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rayon::prelude::*;

use super::output::{Value, Writer};
use super::{Filter, Index, Node};
use crate::domain::corpus::FileRecord as CorpusRecord;
use crate::domain::facts::{self, Facts};
use crate::domain::filetype::FileType;
use crate::domain::graph::EdgeKind;
use crate::domain::role::Role;
use crate::extract::field_uses::{Access, FieldUse, Receiver, reads_bare_fields, uses};
use crate::infra::scan::read_source;

/// Lines per section without `--all`.
const SECTION_LINES: usize = 10;
/// Lines named for one method and one kind of use.
const NAMED_LINES: usize = 4;
/// Fields that a search names.
const SEARCHED: usize = 3;
/// Places named whose receiver nothing types.
const OPEN_PLACES: usize = 4;

/// A field of a type.
pub struct Field {
    owner: u32,
    name: String,
}

struct Source {
    file: u32,
    text: String,
    uses: Vec<FieldUse>,
}

/// Fields that `Type.field`, or `field` alone, names.
pub fn lookup(index: &Index, filter: &Filter, root: &Path, name: &str) -> Vec<Field> {
    let normalized = name.trim().replace("::", ".");
    let (owner, field) = match normalized.rsplit_once('.') {
        Some((owner, field)) => (Some(owner), field),
        None => (None, normalized.as_str()),
    };
    let word = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '@');
    if field.is_empty() || !field.chars().all(word) {
        return Vec::new();
    }
    let field = field.trim_start_matches('@');
    let owners: Option<Vec<u32>> = owner.map(|owner| {
        let mut found = super::names::lookup(index, filter, owner);
        found.retain(|&node| is_type(index, node));
        found
    });
    let wanted = |node: u32| match &owners {
        Some(owners) => owners.contains(&node),
        None => filter.node(index, node),
    };
    let mut found: Vec<u32> = index
        .derived
        .fields()
        .iter()
        .filter(|record| wanted(record.symbol))
        .filter(|record| {
            index
                .string(record.names)
                .split(',')
                .any(|name| name == field)
        })
        .map(|record| record.symbol)
        .collect();
    if found.is_empty() {
        // Untyped fields are no part of the index: `this.size = 1`, `@size = 1`.
        found = sources(index, filter, root, field, None)
            .iter()
            .flat_map(|source| {
                let own = source.uses.iter().filter(|found| {
                    found.receiver == Receiver::Own && found.access != Access::Read
                });
                own.filter_map(|found| {
                    enclosing_type(index, innermost(index, source.file, found.line)?)
                })
                .collect::<BTreeSet<u32>>()
            })
            .filter(|&node| wanted(node))
            .collect();
    }
    found.sort_unstable();
    found.dedup();
    // A field that a type inherits is the field of the type above it.
    let all: BTreeSet<u32> = found.iter().copied().collect();
    found.retain(|&node| {
        above(index, node)
            .iter()
            .all(|parent| *parent == node || !all.contains(parent))
    });
    found
        .into_iter()
        .map(|owner| Field {
            owner,
            name: field.to_owned(),
        })
        .collect()
}

fn is_type(index: &Index, node: u32) -> bool {
    matches!(index.node(node), Node::Symbol(symbol) if symbol.kind().is_type())
}

/// The files of the languages of a field, or of all, that hold its name, with its uses.
fn sources(
    index: &Index,
    filter: &Filter,
    root: &Path,
    field: &str,
    language: Option<FileType>,
) -> Vec<Source> {
    let files = index.derived.files();
    (0..files.len())
        .into_par_iter()
        .filter_map(|file| {
            let record = &files[file];
            let file_type = record.file_type()?;
            let related = language.is_none_or(|language| language.family() == file_type.family());
            if !related || !filter.file(index, record) || !has_fields(file_type) {
                return None;
            }
            let content = read_source(&root.join(index.string(record.path))).ok()?;
            let written = memchr::memmem::find(&content, field.as_bytes()).is_some()
                // `setSize:` of Objective-C
                || file_type == FileType::ObjC;
            if !written {
                return None;
            }
            let text = String::from_utf8(content).ok()?;
            let uses = uses(file_type, &text, field);
            (!uses.is_empty()).then_some(Source {
                file: file as u32,
                text,
                uses,
            })
        })
        .collect()
}

fn has_fields(file_type: FileType) -> bool {
    reads_bare_fields(file_type)
        || matches!(
            file_type,
            FileType::C
                | FileType::ObjC
                | FileType::Go
                | FileType::Rust
                | FileType::Zig
                | FileType::Python
                | FileType::Php
                | FileType::JavaScript
                | FileType::TypeScript
                | FileType::Vue
                | FileType::Svelte
                | FileType::Astro
        )
}

/// The innermost symbol of a file around a line.
fn innermost(index: &Index, file: u32, line: u32) -> Option<u32> {
    let record = &index.derived.files()[file as usize];
    (record.first_symbol..record.first_symbol + record.symbol_count)
        .filter_map(|node| match index.node(node) {
            Node::Symbol(symbol) if (symbol.line..=symbol.end_line).contains(&line) => {
                Some((symbol.line, std::cmp::Reverse(symbol.end_line), node))
            }
            _ => None,
        })
        .max()
        .map(|(_, _, node)| node)
}

fn enclosing_type(index: &Index, node: u32) -> Option<u32> {
    let mut node = node;
    while !is_type(index, node) {
        match index.node(node) {
            Node::Symbol(symbol) if symbol.parent != u32::MAX => node = symbol.parent,
            _ => return None,
        }
    }
    Some(node)
}

/// The types above a type, itself included.
fn above(index: &Index, node: u32) -> BTreeSet<u32> {
    reach(index, node, |node| index.derived.outgoing(node))
}

fn reach<'i>(
    index: &'i Index,
    node: u32,
    edges: impl Fn(u32) -> &'i [crate::infra::store::derived::EdgeRecord],
) -> BTreeSet<u32> {
    let mut found: BTreeSet<u32> = index.derived.interface_parts(node).collect();
    let mut open: Vec<u32> = found.iter().copied().collect();
    while let Some(node) = open.pop() {
        for edge in edges(node) {
            if !matches!(edge.kind(), EdgeKind::Inherits | EdgeKind::Implements)
                || !is_type(index, edge.node)
            {
                continue;
            }
            for part in index.derived.interface_parts(edge.node) {
                if found.insert(part) {
                    open.push(part);
                }
            }
        }
    }
    found
}

/// One line per declaration when a name stands for fields of several types.
pub fn render_choice(index: &Index, fields: &[Field], json: bool, budget: usize) -> String {
    let mut writer = Writer::new(json, budget);
    for field in fields {
        let label = format!("{}.{}", index.label(field.owner), field.name);
        writer.location_line(
            "field",
            index.path_of(field.owner),
            index.line_of(field.owner),
            &format!(" {}.{}", index.short_label(field.owner), field.name),
            &[
                ("t", Value::Str("hit")),
                ("kind", Value::Str("field")),
                ("name", Value::Str(&label)),
                ("path", Value::Str(index.path_of(field.owner))),
                ("line", Value::Int(u64::from(index.line_of(field.owner)))),
            ],
        );
    }
    writer.finish()
}

/// The fields that a search for one word names, when no symbol of the index does.
pub fn named(index: &Index, filter: &Filter, terms: &str) -> Vec<Field> {
    let word = terms.trim();
    let plain = !word.is_empty() && word.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
    if !plain || !super::names::lookup(index, filter, word).is_empty() {
        return Vec::new();
    }
    index
        .derived
        .fields()
        .iter()
        .filter(|record| filter.node(index, record.symbol))
        .filter(|record| {
            index
                .string(record.names)
                .split(',')
                .any(|name| name == word)
        })
        .map(|record| Field {
            owner: record.symbol,
            name: word.to_owned(),
        })
        .take(SEARCHED)
        .collect()
}

/// How sure it is that a use means the field.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    Exact,
    Inferred,
    Open,
}

/// The card of a field: declaration, writers, readers.
pub fn render(
    index: &Index,
    filter: &Filter,
    root: &Path,
    field: &Field,
    all: bool,
    json: bool,
    budget: usize,
) -> String {
    let language = index.file_of(field.owner).file_type();
    let mut related = above(index, field.owner);
    related.extend(reach(index, field.owner, |node| {
        index.derived.incoming(node)
    }));
    let sources = sources(index, filter, root, &field.name, language);
    let context = Context::new(index, root, field, related);
    let found: Vec<(u32, u32, FieldUse, Match)> = sources
        .par_iter()
        .flat_map_iter(|source| context.matches(source))
        .collect();
    let declaration = context.declaration(&sources);
    let mut writer = Writer::new(json, budget);
    let owner_path = index.path_of(field.owner);
    let label = format!("{}.{}", index.label(field.owner), field.name);
    let short = format!("{}.{}", index.short_label(field.owner), field.name);
    let (path, line) =
        declaration.map_or((owner_path, index.line_of(field.owner)), |(file, line)| {
            (
                index.string(index.derived.files()[file as usize].path),
                line,
            )
        });
    let text = sources
        .iter()
        .find(|source| index.string(index.derived.files()[source.file as usize].path) == path)
        .and_then(|source| source.text.lines().nth(line as usize - 1))
        .map(|text| facts::clip_space(text.trim(), 160))
        .unwrap_or_default();
    writer.line(
        &format!("{path}:{line} field {short}"),
        &[
            ("t", Value::Str("sym")),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(line))),
            ("kind", Value::Str("field")),
            ("name", Value::Str(&label)),
            ("sig", Value::Str(&text)),
        ],
    );
    if !writer.is_json() && !text.is_empty() {
        writer.line(&text, &[]);
    }
    // Per method and kind of use one line; tests behind the code they check.
    let mut lines: BTreeMap<(Access, bool, u32, u32, Match), Vec<u32>> = BTreeMap::new();
    let mut open: Vec<(u32, u32)> = Vec::new();
    for (file, node, found, certainty) in found {
        if declaration == Some((file, found.line)) && found.access == Access::Read {
            continue;
        }
        if certainty == Match::Open {
            open.push((file, found.line));
            continue;
        }
        if certainty == Match::Inferred && filter.exact {
            continue;
        }
        let test = index.derived.files()[file as usize].role() == Role::Test;
        lines
            .entry((found.access, test, file, node, certainty))
            .or_default()
            .push(found.line);
    }
    let used = !lines.is_empty();
    let cap = if all { usize::MAX } else { SECTION_LINES };
    let mut written: BTreeMap<Access, usize> = BTreeMap::new();
    for ((access, test, file, node, certainty), mut at) in lines {
        let count = written.entry(access).or_default();
        *count += 1;
        if *count > cap {
            writer.skip(1);
            continue;
        }
        at.sort_unstable();
        at.dedup();
        let (marker, relation) = match access {
            Access::Write => ("w", "write"),
            Access::Update => ("rw", "update"),
            Access::Read => ("r", "read"),
        };
        let path = index.string(index.derived.files()[file as usize].path);
        let name = if node == u32::MAX {
            path.to_owned()
        } else {
            index.label(node).into_owned()
        };
        let prefix = if node == u32::MAX {
            marker.to_owned()
        } else {
            format!("{marker} {}", index.short_label(node))
        };
        let further: Vec<String> = at.iter().skip(1).map(u32::to_string).collect();
        let shown = further.len().min(NAMED_LINES - 1);
        let mut suffix = String::new();
        for line in &further[..shown] {
            suffix.push(',');
            suffix.push_str(line);
        }
        if further.len() > shown {
            suffix.push_str(&format!("+{}", further.len() - shown));
        }
        if certainty == Match::Inferred {
            suffix.push('?');
        }
        if test {
            suffix.push_str(" test");
        }
        let also = further.join(",");
        writer.location_line(
            &prefix,
            path,
            at[0],
            &suffix,
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str(relation)),
                ("kind", Value::Str("field")),
                ("name", Value::Str(&name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(at[0]))),
                ("also", Value::Str(&also)),
                (
                    "conf",
                    Value::Str(if certainty == Match::Exact {
                        "exact"
                    } else {
                        "inferred"
                    }),
                ),
            ],
        );
    }
    let mut note = |text: String| {
        writer.line(
            &text,
            &[("t", Value::Str("note")), ("name", Value::Str(&text))],
        );
    };
    open.sort_unstable();
    open.dedup();
    if !open.is_empty() {
        let places: Vec<String> = open
            .iter()
            .take(OPEN_PLACES)
            .map(|&(file, line)| {
                format!(
                    "{}:{line}",
                    index.string(index.derived.files()[file as usize].path)
                )
            })
            .collect();
        let rest = open.len() - places.len();
        let more = if rest > 0 {
            format!(" +{rest}")
        } else {
            String::new()
        };
        note(format!(
            "! {} uses of {} on a receiver of unknown type: {}{more}",
            open.len(),
            field.name,
            places.join(" ")
        ));
    } else if !used {
        note("! no use in the indexed sources, reflection and external use unknown".to_owned());
    }
    writer.finish()
}

struct Context<'i> {
    index: &'i Index,
    root: &'i Path,
    field: &'i Field,
    related: BTreeSet<u32>,
    names: BTreeSet<&'i str>,
    /// No other type has a field of the name.
    unique: bool,
}

impl<'i> Context<'i> {
    fn new(index: &'i Index, root: &'i Path, field: &'i Field, related: BTreeSet<u32>) -> Self {
        let names = related
            .iter()
            .filter_map(|&node| match index.node(node) {
                Node::Symbol(symbol) => Some(index.string(symbol.name)),
                Node::File(_) => None,
            })
            .collect();
        let family = index.file_of(field.owner).file_type().map(FileType::family);
        let unique = index.derived.fields().iter().all(|record| {
            related.contains(&record.symbol)
                || index
                    .file_of(record.symbol)
                    .file_type()
                    .map(FileType::family)
                    != family
                || index
                    .string(record.names)
                    .split(',')
                    .all(|name| name != field.name)
        });
        Context {
            index,
            root,
            field,
            related,
            names,
            unique,
        }
    }

    /// The first place in the body of the owner that names the field, methods aside.
    fn declaration(&self, sources: &[Source]) -> Option<(u32, u32)> {
        let place = |fits: &dyn Fn(&Source, &FieldUse, u32) -> bool| {
            sources.iter().find_map(|source| {
                source.uses.iter().find_map(|found| {
                    let node = innermost(self.index, source.file, found.line)?;
                    fits(source, found, node).then_some((source.file, found.line))
                })
            })
        };
        let inside = |node: u32| enclosing_type(self.index, node) == Some(self.field.owner);
        place(&|_, found, node| {
            node == self.field.owner && !matches!(found.receiver, Receiver::Path(_))
        })
        // `@interface Row` beside `@implementation Row`
        .or_else(|| {
            place(&|_, found, node| {
                is_type(self.index, node)
                    && self.belongs(node)
                    && !matches!(found.receiver, Receiver::Path(_))
            })
        })
        // `constructor(private size: number)`, `__construct(private int $size)`
        .or_else(|| {
            place(&|source, found, node| {
                let line = source.text.lines().nth(found.line as usize - 1);
                let mut words = line
                    .unwrap_or_default()
                    .split(|ch: char| !ch.is_alphanumeric());
                inside(node)
                    && found.receiver == Receiver::Bare
                    && words
                        .any(|word| matches!(word, "private" | "protected" | "public" | "readonly"))
            })
        })
        .or_else(|| {
            place(&|_, found, node| {
                inside(node) && found.receiver == Receiver::Own && found.access != Access::Read
            })
        })
    }

    fn matches(&self, source: &Source) -> Vec<(u32, u32, FieldUse, Match)> {
        let record = &self.index.derived.files()[source.file as usize];
        let Some(file_type) = record.file_type() else {
            return Vec::new();
        };
        let needs_facts = source
            .uses
            .iter()
            .any(|found| matches!(found.receiver, Receiver::Path(_)));
        let facts = needs_facts.then(|| self.facts(source.file, &source.text));
        let mut result = Vec::new();
        for found in &source.uses {
            let node = innermost(self.index, source.file, found.line);
            let around = node.and_then(|node| enclosing_type(self.index, node));
            let own = match around {
                Some(around) => self.belongs(around),
                None => node.is_some_and(|node| self.implements(node)),
            };
            let certainty = match &found.receiver {
                Receiver::Own => {
                    if !own {
                        continue;
                    }
                    Match::Exact
                }
                Receiver::Bare => {
                    let method = node.filter(|&node| Some(node) != around);
                    let in_body = method.is_none() && own && node == around;
                    let nested = || self.surrounds(node);
                    if !in_body
                        && (!reads_bare_fields(file_type)
                            || !(own || nested())
                            || method.is_none_or(|method| self.shadowed(source, method)))
                    {
                        continue;
                    }
                    // The declaration itself, and those of the types above and below.
                    if in_body && (found.declares || !reads_bare_fields(file_type)) {
                        continue;
                    }
                    Match::Exact
                }
                Receiver::Made(class) => {
                    if !self.names.contains(class.as_str()) {
                        continue;
                    }
                    Match::Exact
                }
                Receiver::Path(path) => {
                    let typed = facts
                        .as_ref()
                        .and_then(|facts| self.type_of(facts, path, found.line, around));
                    match typed {
                        Some((name, declared)) if self.names.contains(name.as_str()) => {
                            if declared {
                                Match::Exact
                            } else {
                                Match::Inferred
                            }
                        }
                        Some(_) => continue,
                        None if found.called => continue,
                        // Ruby writes a method of any object the same way.
                        None if self.unique && file_type != FileType::Ruby => Match::Inferred,
                        None => Match::Open,
                    }
                }
            };
            result.push((
                source.file,
                node.unwrap_or(u32::MAX),
                found.clone(),
                certainty,
            ));
        }
        result
    }

    /// The owner, a type above or below it, or another part of one of them.
    fn belongs(&self, node: u32) -> bool {
        // `@interface Row` and `@implementation Row` of Objective-C are one class.
        let part = || match self.index.node(node) {
            Node::Symbol(symbol) => {
                self.index.file_of(node).file_type() == Some(FileType::ObjC)
                    && self.names.contains(self.index.string(symbol.name))
            }
            Node::File(_) => false,
        };
        self.related.contains(&node) || part()
    }

    /// `impl Row { fn size }` and `int Row::size()` stand outside of their type.
    fn implements(&self, node: u32) -> bool {
        let label = self.index.label(node);
        let mut parts = label.rsplit(['.', ':']).filter(|part| !part.is_empty());
        parts.next();
        parts.next().is_some_and(|owner| {
            let owner = owner.split('<').next().unwrap_or(owner);
            self.names.contains(owner)
        })
    }

    /// Whether a type further out has the field: a lambda or nested class reads it as well.
    fn surrounds(&self, node: Option<u32>) -> bool {
        let mut node = node;
        while let Some(at) = node {
            if self.belongs(at) {
                return true;
            }
            node = match self.index.node(at) {
                Node::Symbol(symbol) if symbol.parent != u32::MAX => Some(symbol.parent),
                _ => None,
            };
        }
        false
    }

    /// A parameter or local of the method carries the name.
    fn shadowed(&self, source: &Source, method: u32) -> bool {
        let Node::Symbol(symbol) = self.index.node(method) else {
            return false;
        };
        let name = self.field.name.as_str();
        let signature = self.index.string(symbol.signature);
        let parameters = signature.split_once('(').map_or("", |(_, rest)| rest);
        let parameter = parameters
            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .any(|word| word == name);
        parameter
            || source.uses.iter().any(|found| {
                found.declares
                    && found.receiver == Receiver::Bare
                    && (symbol.line..=symbol.end_line).contains(&found.line)
            })
    }

    fn facts(&self, file: u32, text: &str) -> Facts {
        let record = &self.index.derived.files()[file as usize];
        let record = CorpusRecord {
            path: self.index.string(record.path).to_owned(),
            size: text.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: record.role(),
            file_type: record.file_type(),
        };
        crate::extract::extract(&record, text.as_bytes())
    }

    /// The simple name of the type of a receiver and whether the source states it.
    fn type_of(
        &self,
        facts: &Facts,
        path: &str,
        line: u32,
        around: Option<u32>,
    ) -> Option<(String, bool)> {
        let mut steps = path.split('.');
        let head = steps.next()?;
        let mut known = match head {
            "this" | "self" => {
                let Node::Symbol(symbol) = self.index.node(around?) else {
                    return None;
                };
                (self.index.string(symbol.name).to_owned(), true)
            }
            _ => self.bound(facts, head, line)?,
        };
        for step in steps {
            let written = self.field_type(facts, &known.0, step)?;
            known = (plain(&written)?, known.1);
        }
        Some(known)
    }

    /// The type of a local, a parameter or a field without a receiver.
    fn bound(&self, facts: &Facts, name: &str, line: u32) -> Option<(String, bool)> {
        let mut scope = facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| (symbol.line..=symbol.end_line).contains(&line))
            .max_by_key(|(_, symbol)| (symbol.line, std::cmp::Reverse(symbol.end_line)))
            .map(|(at, _)| at as u32);
        loop {
            let binding = facts
                .bindings
                .iter()
                .filter(|binding| {
                    binding.scope == scope
                        && binding.line <= line
                        && binding.name.trim_start_matches('$') == name
                })
                .max_by_key(|binding| (binding.line, binding.value_byte));
            if let Some(binding) = binding {
                // `for _, row := range rows`: the type of a Go collection is that of its elements.
                if let Some(rows) = binding.type_name.strip_prefix(facts::GO_RANGE_PREFIX) {
                    return self.type_of(facts, rows, line, None);
                }
                return Some((plain(&binding.type_name)?, binding.declared));
            }
            let Some(at) = scope.map(|scope| scope as usize) else {
                // `os.Args`: a member of an imported module is no field.
                let module = facts.imports.iter().any(|import| {
                    import.alias.as_deref().unwrap_or_else(|| {
                        import
                            .spec
                            .rsplit(['/', '.', ':', '\\'])
                            .next()
                            .unwrap_or_default()
                    }) == name
                });
                return module.then(|| (String::new(), true));
            };
            // `func (r *Row) grow()`
            let method = &facts.symbols[at];
            let receiver = method.signature.strip_prefix("func (");
            if receiver.and_then(|rest| rest.split_whitespace().next()) == Some(name)
                && !method.owner.is_empty()
            {
                return Some((plain(&method.owner)?, true));
            }
            if facts.symbols[at].kind().is_type()
                && let Some(written) = self.field_type(facts, facts.symbols[at].name.as_str(), name)
            {
                return Some((plain(&written)?, true));
            }
            scope = facts.symbols[at].parent;
        }
    }

    /// The declared type of a field of a type, in this file or in the one of the type.
    fn field_type(&self, facts: &Facts, owner: &str, field: &str) -> Option<String> {
        let stated = |facts: &Facts| {
            facts
                .fields
                .iter()
                .filter(|group| facts.symbols[group.owner as usize].name == owner)
                .find_map(|group| {
                    let at = group
                        .names
                        .iter()
                        .position(|name| name.text() == Some(field))?;
                    group
                        .types
                        .get(at)
                        .filter(|written| !written.is_empty())
                        .cloned()
                })
        };
        if facts
            .symbols
            .iter()
            .any(|symbol| symbol.name == owner && symbol.kind().is_type())
        {
            return stated(facts);
        }
        let mut holders = self.index.derived.fields().iter().filter(|record| {
            matches!(self.index.node(record.symbol), Node::Symbol(symbol)
                if self.index.string(symbol.name) == owner)
                && self
                    .index
                    .string(record.names)
                    .split(',')
                    .any(|name| name == field)
        });
        let holder = holders.next()?.symbol;
        if holders.next().is_some() {
            return None;
        }
        let content = read_source(&self.root.join(self.index.path_of(holder))).ok()?;
        let text = String::from_utf8(content).ok()?;
        stated(&self.facts(self.index.file_index_of(holder), &text))
    }
}

/// `Row` of `*shop.Row`, `Row<int>` and `type:Row<int>`; nothing for a call or an expression.
fn plain(written: &str) -> Option<String> {
    let written = written
        .strip_prefix(facts::FULL_TYPE_PREFIX)
        .unwrap_or(written);
    // A slice of Go has no fields; `range` asks for its element.
    let written = written.trim_start_matches("[]").trim_start_matches('*');
    if written.contains(['(', '|', '&', '[', '{']) || written.contains(facts::TYPEOF_PREFIX) {
        return None;
    }
    let name = crate::extract::engine::type_name(written);
    let last = name.rsplit(['.', ':', '\\']).next()?;
    (!last.is_empty() && last.chars().all(|ch| ch.is_alphanumeric() || ch == '_'))
        .then(|| last.to_owned())
}
