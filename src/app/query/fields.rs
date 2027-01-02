//! Who writes and reads a field: `show Store.size`. The index holds the names of the fields of a
//! type; their uses are read from the sources that hold the word when somebody asks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rayon::prelude::*;

use super::output::{Value, Writer};
use super::{Filter, Index, Node};
use crate::domain::corpus::FileRecord as CorpusRecord;
use crate::domain::facts::{self, Facts, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::EdgeKind;
use crate::domain::role::Role;
use crate::extract::field_uses::{Access, FieldUse, Receiver, reads_bare_fields, uses};
use crate::extract::sql_columns;
use crate::infra::scan::read_source;

mod values;

/// Lines per section without `--all`.
const SECTION_LINES: usize = 10;
/// Lines named for one method and one kind of use.
const NAMED_LINES: usize = 4;
/// Fields that a search names.
const SEARCHED: usize = 3;
/// Variables followed to the value that types them.
const VALUE_STEPS: usize = 6;
/// Places named whose receiver nothing types.
const OPEN_PLACES: usize = 4;

/// A field of a type.
pub struct Field {
    owner: u32,
    name: String,
}

struct Source {
    file: u32,
    /// The C# that a Razor or XAML file was read as.
    code: Option<String>,
    text: String,
    uses: Vec<FieldUse>,
}

/// Fields that `Type.field`, or `field` alone, names.
pub fn lookup(index: &Index, filter: &Filter, root: &Path, name: &str) -> Vec<Field> {
    // `src/Row.cs::Row.Size` where several types carry the name.
    let (inside, name) = match name.trim().split_once("::") {
        Some((path, rest)) if let Some(file) = super::names::file_index(index, path) => {
            (Some(file), rest)
        }
        _ => (None, name.trim()),
    };
    let held = |node: u32| {
        inside.is_none_or(|file| {
            let mut parts = index.derived.interface_parts(node);
            parts.any(|part| index.file_index_of(part) == file)
        })
    };
    let normalized = name.replace("::", ".");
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
        found.retain(|&node| (is_type(index, node) || is_table(index, node)) && held(node));
        found
    });
    // The part of a `partial` class that declares the field.
    let owners = owners.map(|owners| -> BTreeSet<u32> {
        let parts = owners
            .iter()
            .flat_map(|&node| index.derived.interface_parts(node));
        parts.collect()
    });
    let wanted = |node: u32| match &owners {
        Some(owners) => owners.contains(&node),
        None => filter.node(index, node) && held(node),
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
        // Untyped fields are no part of the index: `this.size = 1`, `@size = 1`. They stand inside
        // of their type, so only files that hold a part of a possible one are read.
        let types: Vec<u32> = match &owners {
            Some(owners) => owners.iter().copied().collect(),
            None => {
                let mut types = index
                    .derived
                    .symbols_where(|symbol| symbol.kind().is_type());
                types.retain(|&node| wanted(node));
                types
            }
        };
        let mut holds = vec![false; index.derived.files().len()];
        for node in types {
            holds[index.file_index_of(node) as usize] = true;
        }
        found = sources(index, filter, root, field, None, |file| {
            holds[file as usize]
        })
        .iter()
        .flat_map(|source| {
            let own = source
                .uses
                .iter()
                .filter(|found| found.receiver == Receiver::Own && found.access != Access::Read);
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

/// A table or view of SQL, whose fields are its columns.
fn is_table(index: &Index, node: u32) -> bool {
    matches!(index.node(node), Node::Symbol(symbol) if symbol.kind() == SymKind::Table)
}

/// Where a field is used, with the sources that say it.
struct Uses {
    sources: Vec<Source>,
    found: Vec<(u32, u32, FieldUse, Match)>,
    /// `SELECT *`: places that take every column.
    whole: Vec<(u32, u32)>,
    declaration: Option<(u32, u32)>,
}

/// The statements that name a column, from the files that use its table.
fn column_uses(index: &Index, filter: &Filter, root: &Path, field: &Field) -> Uses {
    let own = index.file_index_of(field.owner);
    let users = index.derived.incoming(field.owner).iter();
    let mut files: BTreeSet<u32> = users.map(|edge| index.file_index_of(edge.node)).collect();
    files.insert(own);
    let table = match index.node(field.owner) {
        Node::Symbol(symbol) => index.string(symbol.name),
        Node::File(_) => "",
    };
    let mut all = Uses {
        sources: Vec::new(),
        found: Vec::new(),
        whole: Vec::new(),
        declaration: None,
    };
    for file in files {
        let record = &index.derived.files()[file as usize];
        let Some(file_type) = record.file_type() else {
            continue;
        };
        let Ok(content) = read_source(&root.join(index.string(record.path))) else {
            continue;
        };
        let text = String::from_utf8_lossy(&content).into_owned();
        if file == own {
            all.declaration = declared_column(index, field, &text).map(|line| (file, line));
        }
        if filter.file(index, record) {
            for found in sql_columns::uses(file_type, &text, table, &field.name) {
                if found.all {
                    all.whole.push((file, found.line));
                    continue;
                }
                let node = innermost(index, file, found.line).unwrap_or(u32::MAX);
                let certainty = match found.sure {
                    true => Match::Exact,
                    false => Match::Inferred,
                };
                let place = FieldUse {
                    line: found.line,
                    receiver: Receiver::Own,
                    access: found.access,
                    declares: false,
                    called: false,
                };
                all.found.push((file, node, place, certainty));
            }
        }
        all.sources.push(Source {
            file,
            code: None,
            text,
            uses: Vec::new(),
        });
    }
    all
}

/// The line inside of `CREATE TABLE` that starts with the name of the column.
fn declared_column(index: &Index, field: &Field, text: &str) -> Option<u32> {
    let Node::Symbol(table) = index.node(field.owner) else {
        return None;
    };
    let lines = (1_u32..).zip(text.lines());
    let inside = lines.filter(|(line, _)| (table.line..=table.end_line).contains(line));
    let named = |text: &str| {
        let words = text.split(|ch: char| !ch.is_alphanumeric() && ch != '_');
        words.into_iter().any(|word| word == field.name)
    };
    inside
        .filter(|(_, text)| named(text))
        .map(|(line, _)| line)
        .next()
}

/// The files `among` all of the languages of a field, or of all, that hold its name, with its uses.
fn sources(
    index: &Index,
    filter: &Filter,
    root: &Path,
    field: &str,
    language: Option<FileType>,
    among: impl Fn(u32) -> bool + Sync,
) -> Vec<Source> {
    let files = index.derived.files();
    (0..files.len())
        .into_par_iter()
        .filter_map(|file| {
            let record = &files[file];
            let file_type = record.file_type()?;
            let related = language.is_none_or(|language| language.family() == file_type.family());
            if !related
                || !among(file as u32)
                || !filter.file(index, record)
                || !has_fields(file_type)
            {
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
            let code = written_code(file_type, index.string(record.path), &text);
            let uses = match &code {
                Some(code) => uses(FileType::CSharp, code, field),
                None => uses(file_type, &text, field),
            };
            (!uses.is_empty()).then_some(Source {
                file: file as u32,
                code,
                text,
                uses,
            })
        })
        .collect()
}

/// A Razor or XAML file as C# on the same lines.
fn written_code(file_type: FileType, path: &str, text: &str) -> Option<String> {
    #[cfg(feature = "lang-csharp")]
    if file_type == FileType::Razor {
        return Some(crate::extract::razor::code_of(path, text));
    }
    #[cfg(feature = "lang-csharp")]
    if file_type == FileType::Xaml {
        return Some(crate::extract::xaml::code_of(path, text));
    }
    let _ = (file_type, path, text);
    None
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

/// Adds the names that `typedef struct row row_t, *row_p;` gives the types of C in `related`:
/// `row->width` of a `row_p` reads the field of `struct row`.
fn typedefs(index: &Index, owner: u32, related: &mut BTreeSet<u32>) {
    let family = |node: u32| {
        let file_type = index.file_of(node).file_type();
        matches!(
            file_type,
            Some(FileType::C | FileType::Cpp | FileType::ObjC)
        )
    };
    if !family(owner) {
        return;
    }
    // A pointer to a function has no fields.
    let aliases: Vec<(u32, &str)> = (0..index.symbol_count())
        .filter_map(|node| {
            let Node::Symbol(symbol) = index.node(node) else {
                return None;
            };
            let written = index
                .string(symbol.signature)
                .strip_prefix("typedef ")
                .filter(|written| symbol.kind() == SymKind::Alias && !written.contains('('))?;
            let target = written
                .split(|ch: char| ch.is_whitespace() || ch == '*')
                .find(|word| {
                    !matches!(
                        *word,
                        "" | "const" | "volatile" | "struct" | "union" | "class"
                    )
                })?;
            family(node).then_some((node, target))
        })
        .collect();
    loop {
        let known = related.len();
        for &(node, target) in &aliases {
            let named = related.iter().any(|&other| {
                matches!(index.node(other), Node::Symbol(symbol)
                    if index.string(symbol.name) == target)
            });
            if named {
                related.insert(node);
            }
        }
        if related.len() == known {
            return;
        }
    }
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

/// The views and components that see the members of `_ViewImports.cshtml` or `_Imports.razor`.
fn views_below(index: &Index, owner: u32) -> Vec<u32> {
    let path = index.path_of(owner);
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let ending = match name {
        "_ViewImports.cshtml" => ".cshtml",
        "_Imports.razor" => ".razor",
        _ => return Vec::new(),
    };
    let files = index.derived.files().iter();
    files
        .filter(|file| {
            let path = index.string(file.path);
            let inside = path
                .strip_prefix(folder)
                .is_some_and(|rest| folder.is_empty() || rest.starts_with('/'));
            inside && path.ends_with(ending) && file.symbol_count > 0
        })
        .map(|file| file.first_symbol)
        .collect()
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

/// Adds the typed parameters and variables of Go. The index keeps only those that a call reads;
/// `func mail(u User) string { return u.Email }` reads a field alone.
fn go_locals(path: &str, text: &str, facts: &mut Facts) {
    let Some(tree) = super::local::parse(path, text, FileType::Go) else {
        return;
    };
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        stack.extend(node.named_children(&mut node.walk()));
        let (names, written) = match node.kind() {
            "parameter_declaration" | "var_spec" => (
                node.children_by_field_name("name", &mut node.walk())
                    .collect::<Vec<_>>(),
                node.child_by_field_name("type"),
            ),
            // `u := User{}`, `u := &User{}`
            "short_var_declaration" => {
                let one = |field| {
                    let list: tree_sitter::Node<'_> = node.child_by_field_name(field)?;
                    (list.named_child_count() == 1).then(|| list.named_child(0))?
                };
                let value = one("right").map(|value| {
                    if value.kind() == "unary_expression" {
                        value.child_by_field_name("operand").unwrap_or(value)
                    } else {
                        value
                    }
                });
                let made = value
                    .filter(|value| value.kind() == "composite_literal")
                    .and_then(|value| value.child_by_field_name("type"));
                (one("left").into_iter().collect(), made)
            }
            _ => continue,
        };
        let Some(written) = written.map(|written| &text[written.byte_range()]) else {
            continue;
        };
        let line = node.start_position().row as u32 + 1;
        let scope = facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| (symbol.line..=symbol.end_line).contains(&line))
            .max_by_key(|(_, symbol)| (symbol.line, std::cmp::Reverse(symbol.end_line)))
            .map(|(at, _)| at as u32);
        for name in names {
            let name = &text[name.byte_range()];
            let known = facts.bindings.iter().any(|binding| {
                binding.scope == scope && binding.line == line && binding.name == name
            });
            if !known {
                facts.bindings.push(facts::Binding {
                    scope,
                    name: name.into(),
                    type_name: written.trim_start_matches('*').into(),
                    line,
                    visibility: None,
                    value_byte: node.start_byte() as u32,
                    declared: node.kind() != "short_var_declaration",
                });
            }
        }
    }
}

/// `Name` for a field `_name` declared with `[ObservableProperty]`.
#[cfg(feature = "lang-csharp")]
fn generated_property(
    sources: &[Source],
    declaration: Option<(u32, u32)>,
    field: &str,
) -> Option<String> {
    let (file, line) = declaration?;
    let source = sources.iter().find(|source| source.file == file)?;
    let lines: Vec<&str> = source.text.lines().take(line as usize).collect();
    // The attributes stand between the member before and the field.
    let marked = lines
        .iter()
        .rev()
        .enumerate()
        .take_while(|(above, text)| *above == 0 || text.trim_start().starts_with('['))
        .any(|(_, text)| text.contains("[ObservableProperty"));
    marked.then(|| crate::extract::property_of(field))
}

/// The card of a field: declaration, writers, readers.
/// Functions that still use a field its type no longer declares, with the first line. `None` where
/// the type has it in another form: inherited, as a method or property, or assigned to itself.
/// Places whose receiver nothing types stay out.
pub(super) fn remaining(
    index: &Index,
    filter: &Filter,
    root: &Path,
    owner: u32,
    name: &str,
) -> Option<Vec<(u32, u32)>> {
    let field = Field {
        owner,
        name: name.to_owned(),
    };
    let mut related = above(index, owner);
    related.extend(reach(index, owner, |node| index.derived.incoming(node)));
    // A type above or below that has the field answers for it.
    let declared = index.derived.fields().iter().any(|record| {
        related.contains(&record.symbol)
            && index.string(record.names).split(',').any(|own| own == name)
    });
    let mut members = related
        .iter()
        .chain(std::iter::once(&owner))
        .flat_map(|&node| index.derived.members(node));
    if declared || members.any(|node| matches!(index.node(node), Node::Symbol(symbol) if index.string(symbol.name) == name))
    {
        return None;
    }
    let language = index.file_of(owner).file_type();
    let sources = sources(index, filter, root, name, language, |_| true);
    let context = Context::new(index, root, &field, related);
    let mut first: BTreeMap<u32, u32> = BTreeMap::new();
    for source in &sources {
        for (_, node, found, certainty) in context.matches(source) {
            if found.receiver == Receiver::Own && found.access != Access::Read {
                return None;
            }
            if certainty != Match::Open && node != owner {
                let line = first.entry(node).or_insert(found.line);
                *line = (*line).min(found.line);
            }
        }
    }
    Some(first.into_iter().collect())
}

pub fn render(
    index: &Index,
    filter: &Filter,
    root: &Path,
    field: &Field,
    all: bool,
    json: bool,
    budget: usize,
) -> String {
    if is_table(index, field.owner) {
        let uses = column_uses(index, filter, root, field);
        return write_card(index, filter, field, uses, all, json, budget);
    }
    let language = index.file_of(field.owner).file_type();
    let mut related = above(index, field.owner);
    related.extend(reach(index, field.owner, |node| {
        index.derived.incoming(node)
    }));
    related.extend(views_below(index, field.owner));
    typedefs(index, field.owner, &mut related);
    let sources = sources(index, filter, root, &field.name, language, |_| true);
    let context = Context::new(index, root, field, related);
    let found: Vec<(u32, u32, FieldUse, Match)> = sources
        .par_iter()
        .flat_map_iter(|source| context.matches(source))
        .collect();
    let declaration = context.declaration(&sources);
    #[cfg(feature = "lang-csharp")]
    let mut found = found;
    // The code reads the property that is generated from the field.
    #[cfg(feature = "lang-csharp")]
    if let Some(property) = generated_property(&sources, declaration, &field.name) {
        let property = Field {
            owner: field.owner,
            name: property,
        };
        let sources = self::sources(index, filter, root, &property.name, language, |_| true);
        let context = Context::new(index, root, &property, context.related);
        found.par_extend(
            sources
                .par_iter()
                .flat_map_iter(|source| context.matches(source)),
        );
    }
    let uses = Uses {
        sources,
        found,
        whole: Vec::new(),
        declaration,
    };
    write_card(index, filter, field, uses, all, json, budget)
}

fn write_card(
    index: &Index,
    filter: &Filter,
    field: &Field,
    uses: Uses,
    all: bool,
    json: bool,
    budget: usize,
) -> String {
    let Uses {
        sources,
        found,
        whole,
        declaration,
    } = uses;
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
    let mut sites = BTreeMap::<u32, BTreeMap<u32, values::FieldSite>>::new();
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
        if all
            && certainty == Match::Exact
            && found.receiver == Receiver::Own
            && (found.access == Access::Write
                || (found.access == Access::Read
                    && index.derived.files()[file as usize].file_type() == Some(FileType::Python)))
            && node != u32::MAX
            && let Some(owner) = enclosing_type(index, node)
            && let Node::Symbol(symbol) = index.node(owner)
        {
            let site =
                sites
                    .entry(file)
                    .or_default()
                    .entry(found.line)
                    .or_insert(values::FieldSite {
                        owner: index.string(symbol.name),
                        writer: None,
                    });
            if found.access == Access::Write {
                site.writer = Some(node);
            }
        }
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
        let shown = if all {
            further.len()
        } else {
            further.len().min(NAMED_LINES - 1)
        };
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
    } else if !whole.is_empty() {
        let places: Vec<String> = whole
            .iter()
            .take(OPEN_PLACES)
            .map(|&(file, line)| {
                let path = index.string(index.derived.files()[file as usize].path);
                format!("{path}:{line}")
            })
            .collect();
        let more = match whole.len() - places.len() {
            0 => String::new(),
            rest => format!(" +{rest}"),
        };
        note(format!(
            "! read with every column (*): {}{more}",
            places.join(" ")
        ));
    } else if !used && is_table(index, field.owner) {
        note("! no indexed statement names it, properties of an ORM are not read".to_owned());
    } else if !used {
        note("! no use in the indexed sources, reflection and external use unknown".to_owned());
    }
    // Keep every existing use and uncertainty notice ahead of local value evidence.
    let mut transitions = Vec::new();
    for source in &sources {
        let Some(lines) = sites.get(&source.file) else {
            continue;
        };
        values::write(
            &mut writer,
            index,
            filter,
            source,
            &field.name,
            lines,
            &mut transitions,
        );
    }
    for site in transitions {
        super::show::write_scope(&mut writer, site.path, site.line, site.byte, &site.context);
    }
    writer.finish()
}

#[derive(Clone, Copy)]
struct Place {
    file: u32,
    line: u32,
}

/// The type of a receiver: its simple name, whether the source states it, and the file whose
/// declarations gave it, which tells types of one name apart.
struct Typed {
    name: String,
    declared: bool,
    home: Option<u32>,
}

struct Context<'i> {
    index: &'i Index,
    root: &'i Path,
    field: &'i Field,
    related: BTreeSet<u32>,
    names: BTreeSet<&'i str>,
    /// Other types of these names that have a field of the name, too.
    others: BTreeSet<u32>,
    /// No other type has a field of the name.
    unique: bool,
}

impl<'i> Context<'i> {
    fn new(index: &'i Index, root: &'i Path, field: &'i Field, related: BTreeSet<u32>) -> Self {
        let names: BTreeSet<&str> = related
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
        let others = index
            .derived
            .fields()
            .iter()
            .filter(|record| !related.contains(&record.symbol))
            .filter(|record| {
                matches!(index.node(record.symbol), Node::Symbol(symbol)
                    if names.contains(index.string(symbol.name)))
                    && index
                        .string(record.names)
                        .split(',')
                        .any(|name| name == field.name)
            })
            .map(|record| record.symbol)
            .collect();
        Context {
            index,
            root,
            field,
            related,
            names,
            others,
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
        let own = |found: &FieldUse, node: u32| {
            node == self.field.owner && !matches!(found.receiver, Receiver::Path(_))
        };
        // The markup of a component stands in front of its declarations.
        place(&|_, found, node| own(found, node) && found.declares)
            .or_else(|| place(&|_, found, node| own(found, node)))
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
                        && words.any(|word| {
                            matches!(word, "private" | "protected" | "public" | "readonly")
                        })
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
                    match self.component_value(source, found.line) {
                        Some(true) | None => Match::Exact,
                        Some(false) => continue,
                    }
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
                    match self.same_type(Some(source.file)) {
                        Some(true) => Match::Exact,
                        Some(false) => continue,
                        None => Match::Inferred,
                    }
                }
                Receiver::Path(path) => {
                    let place = Place {
                        file: source.file,
                        line: found.line,
                    };
                    let typed = facts
                        .as_ref()
                        .and_then(|facts| self.type_of(facts, path, place, around, 0));
                    match typed {
                        Some(typed) if self.names.contains(typed.name.as_str()) => {
                            match self.same_type(typed.home) {
                                Some(true) if typed.declared => Match::Exact,
                                Some(false) => continue,
                                _ => Match::Inferred,
                            }
                        }
                        Some(_) => continue,
                        None if found.called => continue,
                        // `Shop.Views.Row.Size`: the type by its name, or a namespace
                        None if let Some(own) = self.stated_type(file_type, path) => {
                            if !own {
                                continue;
                            }
                            Match::Exact
                        }
                        // Ruby writes a method of any object the same way.
                        None if self.unique && file_type != FileType::Ruby => Match::Inferred,
                        None => Match::Open,
                    }
                }
            };
            // The context of a page follows from its code (`src/extract/xaml.rs`).
            let guessed = file_type == FileType::Xaml
                && matches!(&found.receiver, Receiver::Path(path)
                    if path.starts_with("guess_") || path.starts_with("page_context"));
            result.push((
                source.file,
                node.unwrap_or(u32::MAX),
                found.clone(),
                if guessed {
                    certainty.max(Match::Inferred)
                } else {
                    certainty
                },
            ));
        }
        result
    }

    /// Whether `<Row Item="first" />` hands the field over: `((Row)null).Item = this.first` in the
    /// written C#. For a parameter that is a string the value is a text.
    fn component_value(&self, source: &Source, line: u32) -> Option<bool> {
        let code = source.code.as_deref()?.lines().nth(line as usize - 1)?;
        let end = code.find(&format!(" = this.{};", self.field.name))?;
        let (tag, parameter) = code[..end].rsplit_once(")null).")?;
        let tag = tag.rsplit("((").next()?;
        let tag = tag.rsplit('.').next()?;
        let holder = self.facts(source.file, &source.text);
        let written = self.field_type(&holder, source.file, None, tag, parameter);
        Some(written.is_some_and(|(written, _)| written != "string"))
    }

    /// Whether a path of C# is the owner by its full name; `Some(false)` for a namespace and for
    /// a type of another one.
    fn stated_type(&self, file_type: FileType, path: &str) -> Option<bool> {
        if file_type.family() != FileType::CSharp {
            return None;
        }
        let modules = self.index.derived.modules();
        let namespace = modules.iter().any(|module| {
            let name = self.index.string(module.name);
            name == path
                || name
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('.'))
        });
        if namespace {
            return Some(false);
        }
        let last = path.rsplit('.').next().unwrap_or(path);
        if !self.names.contains(last) {
            return None;
        }
        if path.contains('.') {
            return Some(self.has_full_name(path, file_type == FileType::Xaml));
        }
        self.others.is_empty().then_some(true)
    }

    /// Whether the owner or a type related to it has the name with its namespace, which is the
    /// inner part of one unless it is `whole`.
    fn has_full_name(&self, written: &str, whole: bool) -> bool {
        self.related.iter().any(|&node| {
            let label = self.index.label(node);
            label
                .strip_suffix(written)
                .is_some_and(|before| before.is_empty() || !whole && before.ends_with('.'))
        })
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
        let mut facts = crate::extract::extract(&record, text.as_bytes());
        if record.file_type == Some(FileType::Go) {
            go_locals(&record.path, text, &mut facts);
        }
        facts
    }

    /// Whether a type of the name of the owner is the owner: `None` where several types have the
    /// name and the file that writes it declares none of them and uses several or none.
    fn same_type(&self, home: Option<u32>) -> Option<bool> {
        if self.others.is_empty() {
            return Some(true);
        }
        let home = home?;
        let here = |node: &u32| self.index.file_index_of(*node) == home;
        if self.related.iter().any(here) {
            return Some(true);
        }
        if self.others.iter().any(here) {
            return Some(false);
        }
        let file = &self.index.derived.files()[home as usize];
        let edges = (file.first_symbol..file.first_symbol + file.symbol_count)
            .flat_map(|node| self.index.derived.outgoing(node));
        let (mut own, mut other) = (false, false);
        for edge in edges {
            own |= self.related.contains(&edge.node);
            other |= self.others.contains(&edge.node);
        }
        (own != other).then_some(own)
    }

    fn type_of(
        &self,
        facts: &Facts,
        path: &str,
        place: Place,
        around: Option<u32>,
        depth: usize,
    ) -> Option<Typed> {
        let mut steps = path.split('.');
        let head = steps.next()?;
        let mut known = match head {
            "this" | "self" => {
                let Node::Symbol(symbol) = self.index.node(around?) else {
                    return None;
                };
                Typed {
                    name: self.index.string(symbol.name).to_owned(),
                    declared: true,
                    home: Some(place.file),
                }
            }
            _ => self.bound(facts, head, place, depth)?,
        };
        for step in steps {
            let (written, home) =
                self.field_type(facts, place.file, known.home, &known.name, step)?;
            known = Typed {
                name: plain(&written)?,
                declared: known.declared,
                home: Some(home),
            };
        }
        Some(known)
    }

    /// The type of a local, a parameter or a field without a receiver.
    fn bound(&self, facts: &Facts, name: &str, place: Place, depth: usize) -> Option<Typed> {
        if depth > VALUE_STEPS {
            return None;
        }
        let Place { file, line } = place;
        let here = |name: String, declared| {
            Some(Typed {
                name,
                declared,
                home: Some(file),
            })
        };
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
                if let Some(value) = binding.type_name.strip_prefix(facts::TYPEOF_PREFIX) {
                    return self.value_type(facts, value, place, depth);
                }
                if let Some(call) = binding.type_name.strip_suffix("()") {
                    return self.result_type(call);
                }
                // `for _, row := range rows`: the type of a Go collection is that of its elements.
                if let Some(rows) = binding.type_name.strip_prefix(facts::GO_RANGE_PREFIX) {
                    return self.type_of(facts, rows, place, None, depth + 1);
                }
                let written = plain(&binding.type_name)?;
                // `Music.Row row` where the owner is `Shop.Row`
                let path = binding.type_name.trim_end_matches('?');
                let file_type = self.index.derived.files()[file as usize].file_type();
                let csharp = file_type.is_some_and(|it| it.family() == FileType::CSharp);
                let whole = file_type == Some(FileType::Xaml);
                let plain = path.contains('.') && !path.contains(['<', '[', '(']);
                if csharp
                    && plain
                    && self.names.contains(written.as_str())
                    && !self.has_full_name(path, whole)
                {
                    return here(path.to_owned(), true);
                }
                return here(written, binding.declared);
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
                return module.then(|| here(String::new(), true)).flatten();
            };
            // `func (r *Row) grow()`
            let method = &facts.symbols[at];
            let receiver = method.signature.strip_prefix("func (");
            if receiver.and_then(|rest| rest.split_whitespace().next()) == Some(name)
                && !method.owner.is_empty()
            {
                return here(plain(&method.owner)?, true);
            }
            if method.kind().is_type()
                && let Some((written, home)) =
                    self.field_type(facts, file, Some(file), &method.name, name)
            {
                return Some(Typed {
                    name: plain(&written)?,
                    declared: true,
                    home: Some(home),
                });
            }
            scope = method.parent;
        }
    }

    /// The type of `a` in `var a = b.Rows` and in `foreach (var a in b.Rows)`.
    fn value_type(&self, facts: &Facts, value: &str, place: Place, depth: usize) -> Option<Typed> {
        let Some(path) = value.strip_suffix(facts::STEP_ITEM) else {
            let typed = self.type_of(facts, value, place, None, depth + 1)?;
            return Some(Typed {
                declared: false,
                ..typed
            });
        };
        let path = path.trim_end_matches('.');
        let (written, home) = match path.rsplit_once('.') {
            Some((holder, name)) => {
                let class = self.type_of(facts, holder, place, None, depth + 1)?;
                self.field_type(facts, place.file, class.home, &class.name, name)?
            }
            None => facts
                .symbols
                .iter()
                .filter(|symbol| symbol.kind().is_type())
                .find_map(|symbol| {
                    self.field_type(facts, place.file, Some(place.file), &symbol.name, path)
                })?,
        };
        let written = written.strip_prefix(facts::FULL_TYPE_PREFIX)?;
        let element = crate::domain::dotnet_text::element(written)?;
        Some(Typed {
            name: plain(element)?,
            declared: false,
            home: Some(home),
        })
    }

    /// The type that every function of the name states as its result: `Row` of
    /// `static async Task<Row> Load(..)`.
    fn result_type(&self, call: &str) -> Option<Typed> {
        let name = call.rsplit('.').next()?;
        let mut result: Option<Typed> = None;
        for node in 0..self.index.symbol_count() {
            let Node::Symbol(symbol) = self.index.node(node) else {
                continue;
            };
            if !symbol.kind().is_callable() || self.index.string(symbol.name) != name {
                continue;
            }
            let signature = self.index.string(symbol.signature);
            let at = signature
                .match_indices(name)
                .map(|(at, _)| at)
                .find(|&at| signature[at + name.len()..].starts_with(['(', '<']))?;
            let written = signature[..at].trim_end().rsplit(' ').next()?;
            let written = written
                .strip_prefix("Task<")
                .or_else(|| written.strip_prefix("ValueTask<"))
                .and_then(|inner| inner.strip_suffix('>'))
                .unwrap_or(written);
            let found = plain(written.trim_end_matches('?'))?;
            if result.as_ref().is_some_and(|known| known.name != found) {
                return None;
            }
            result = Some(Typed {
                name: found,
                declared: false,
                home: Some(symbol.file),
            });
        }
        result
    }

    /// The declared type of a field of a type and the file that states it: this file, the one
    /// where the type was named, the only one, or the nearest, which is the code behind a page.
    fn field_type(
        &self,
        facts: &Facts,
        file: u32,
        home: Option<u32>,
        owner: &str,
        field: &str,
    ) -> Option<(String, u32)> {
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
        if home.is_none_or(|home| home == file)
            && let Some(written) = stated(facts)
        {
            return Some((written, file));
        }
        let holders: Vec<u32> = self
            .index
            .derived
            .fields()
            .iter()
            .filter(|record| {
                matches!(self.index.node(record.symbol), Node::Symbol(symbol)
                    if self.index.string(symbol.name) == owner)
                    && self
                        .index
                        .string(record.names)
                        .split(',')
                        .any(|name| name == field)
            })
            .map(|record| self.index.file_index_of(record.symbol))
            .collect();
        let near = |other: u32| {
            let path = |file: u32| {
                self.index
                    .string(self.index.derived.files()[file as usize].path)
            };
            let own = path(home.unwrap_or(file));
            own.bytes()
                .zip(path(other).bytes())
                .take_while(|(a, b)| a == b)
                .count()
        };
        let holder = match holders.as_slice() {
            [] => return None,
            &[only] => only,
            several if home.is_some_and(|home| several.contains(&home)) => home?,
            several => {
                let nearest = several.iter().map(|&other| near(other)).max()?;
                let mut nearest = several.iter().filter(|&&other| near(other) == nearest);
                let found = *nearest.next()?;
                if nearest.next().is_some() {
                    return None;
                }
                found
            }
        };
        if holder == file {
            return stated(facts).map(|written| (written, file));
        }
        let path = self
            .index
            .string(self.index.derived.files()[holder as usize].path);
        let text = String::from_utf8(read_source(&self.root.join(path)).ok()?).ok()?;
        stated(&self.facts(holder, &text)).map(|written| (written, holder))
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
