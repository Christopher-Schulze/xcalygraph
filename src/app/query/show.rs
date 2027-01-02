//! `show`: the card of one symbol or file (`docs/documentation.md`, Query semantics).

use crate::extract::call_outcomes::outcome;
use crate::extract::site_guards::guards;
use crate::extract::test_checks::{Check, check};
use std::collections::{HashMap, HashSet};
use std::path::Path;

use rayon::prelude::*;

use super::creation::{self, CREATING};
use super::output::{Value, Writer};
use super::{Filter, Index, Node};
use crate::domain::facts::{Coverage, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{EdgeKind, is_env_write};
use crate::infra::store::derived::EdgeRecord;

mod deferred;
pub mod overloads;
mod returned;

/// Absolute byte offset and complete source lines of an indexed function.
pub(super) fn function_lines(source: &str, line: u32, end: u32) -> Option<(usize, &str)> {
    let row = line.checked_sub(1)? as usize;
    let mut starts =
        std::iter::once(0).chain(memchr::memchr_iter(b'\n', source.as_bytes()).map(|at| at + 1));
    let offset = starts.nth(row)?;
    let stop = starts
        .nth(end.checked_sub(line)? as usize)
        .unwrap_or(source.len());
    let body = source.get(offset..stop)?;
    Some((offset, body))
}

// Cite each source line separately. Newlines can terminate Go statements.
pub(super) fn source_lines(detail: &mut String, text: &str, first: u32) {
    let end = text.floor_char_boundary(240);
    for (i, row) in text[..end].lines().enumerate() {
        if i == 6 {
            detail.push_str(" …");
            return;
        }
        let row = row.trim();
        if i == 0 || !row.is_empty() {
            detail.push_str(&format!(" :{} {row}", first + i as u32));
        }
    }
    if end < text.len() {
        detail.push('…');
    }
}

pub(super) fn snippet(node: tree_sitter::Node<'_>, source: &str) -> String {
    abbreviated(&source[node.byte_range()])
}

pub(super) fn abbreviated(raw: &str) -> String {
    if raw.len() > 120 || raw.contains(['\n', '\r']) {
        return format!(
            "{}…",
            raw.lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect::<String>()
        );
    }
    raw.to_owned()
}

pub(super) fn write_scope(writer: &mut Writer, path: &str, line: u32, byte: usize, detail: &str) {
    writer.location_line(
        "scope",
        path,
        line,
        &format!("+{byte} {detail}"),
        &[
            ("t", Value::Str("scope")),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(line))),
            ("byte", Value::Int(byte as u64)),
            ("text", Value::Str(detail)),
            ("conf", Value::Str("exact")),
        ],
    );
}

/// Lines per section unless `--all`.
const SECTION_LINES: usize = 10;
/// Document sections per symbol unless `--all`.
const DOCUMENTS: usize = 2;
/// Indentation levels of neighbours under a hit of `find`.
const CARD_INDENT: usize = 2;

struct EdgeDisplay<'a> {
    marker: &'a str,
    relation: &'a str,
    depth: usize,
    /// Visual nesting, independent of graph distance for test links.
    indent: usize,
    /// The used node when the line of the use is written; a declaration line otherwise.
    used: Option<u32>,
    exact: bool,
    /// The line of the overload that a caller uses, on a card for several.
    overload: Option<u32>,
}

pub struct ShowOptions<'a> {
    pub root: &'a Path,
    pub depth: usize,
    /// Lift the section caps.
    pub all: bool,
    /// List every use site behind the card.
    pub sites: bool,
    pub json: bool,
    pub budget: usize,
}

const INCOMING: [EdgeKind; 7] = [
    EdgeKind::Calls,
    EdgeKind::Uses,
    EdgeKind::References,
    EdgeKind::Runs,
    EdgeKind::Queries,
    EdgeKind::Writes,
    EdgeKind::Embeds,
];
/// A file is used by whoever imports it.
const INCOMING_FILE: [EdgeKind; 8] = [
    EdgeKind::Calls,
    EdgeKind::Uses,
    EdgeKind::References,
    EdgeKind::Runs,
    EdgeKind::Queries,
    EdgeKind::Writes,
    EdgeKind::Embeds,
    EdgeKind::Imports,
];
const OUTGOING: [EdgeKind; 9] = [
    EdgeKind::Calls,
    EdgeKind::Tests,
    EdgeKind::Uses,
    EdgeKind::References,
    EdgeKind::Runs,
    EdgeKind::Queries,
    EdgeKind::Writes,
    EdgeKind::Imports,
    EdgeKind::Embeds,
];

pub fn render(
    index: &Index,
    filter: &Filter,
    node: u32,
    name: &str,
    options: &ShowOptions<'_>,
) -> String {
    let mut writer = Writer::new(options.json, options.budget);
    writer.read_sources(options.root);
    let cap = if options.all {
        usize::MAX
    } else {
        SECTION_LINES
    };
    header(index, &mut writer, node);
    let file = index.file_of(node);
    let language = file.file_type();
    let selected = if name.contains(':')
        && file.role().is_extracted()
        && matches!(
            language,
            Some(
                FileType::Go
                    | FileType::Ruby
                    | FileType::Python
                    | FileType::C
                    | FileType::Cpp
                    | FileType::ObjC
                    | FileType::CSharp
                    | FileType::Dart
                    | FileType::Php
                    | FileType::Swift
                    | FileType::Zig
                    | FileType::Java
                    | FileType::Kotlin
                    | FileType::Scala
                    | FileType::Groovy
                    | FileType::Apex
                    | FileType::VbNet
                    | FileType::Pascal
                    | FileType::Julia
                    | FileType::Lisp
                    | FileType::R
                    | FileType::Elixir
                    | FileType::Erlang
                    | FileType::TypeScript
                    | FileType::JavaScript
                    | FileType::Rust
                    | FileType::Bash
            )
        )
        && let Some((file, line)) = super::names::cited_line(index, name)
        && index.string(index.derived.files()[file as usize].path) == index.path_of(node)
    {
        Some(line)
    } else {
        None
    };
    deferred::write(index, &mut writer, node, selected, options.sites);
    if let (Node::Symbol(symbol), Some(language)) = (index.node(node), language)
        && matches!(symbol.kind(), SymKind::Fn | SymKind::Method)
        && file.role().is_extracted()
        && !filter.exact
    {
        super::release::write(
            &mut writer,
            index.path_of(node),
            language,
            (symbol.line, symbol.end_line),
            selected,
            options.sites,
        );
    }
    let returned = returned::write_scopes(index, &mut writer, node, options.sites, selected);
    if let (Some(line), Some(language)) = (selected, language)
        && !matches!(language, FileType::Go | FileType::Python)
    {
        super::local::write(&mut writer, index.path_of(node), line, language);
    }
    let has_subtypes = if let Node::Symbol(_) = index.node(node) {
        members(index, filter, &mut writer, node, cap, &HashSet::new());
        // Methods of a `partial` class belong to each of its parts.
        let mut listed: HashSet<u32> = index.derived.members(node).collect();
        for part in index.derived.interface_parts(node) {
            if part == node || !filter.node(index, part) {
                continue;
            }
            header(index, &mut writer, part);
            members(index, filter, &mut writer, part, cap, &listed);
            listed.extend(index.derived.members(part));
        }
        let mut supertypes: Vec<_> = index
            .derived
            .interface_parts(node)
            .filter(|&part| filter.node(index, part))
            .flat_map(|part| {
                matching_edges(
                    index,
                    filter,
                    index.derived.outgoing(part),
                    &[EdgeKind::Inherits, EdgeKind::Implements],
                )
            })
            .collect();
        supertypes.sort_by(|a, b| {
            kind_order(a.kind())
                .cmp(&kind_order(b.kind()))
                .then(rank_of(index, b.node).total_cmp(&rank_of(index, a.node)))
                .then(a.node.cmp(&b.node))
                .then(b.is_exact().cmp(&a.is_exact()))
        });
        relation(index, &mut writer, ("^", "sup"), &supertypes, cap, None, 0);
        let subtypes = edges(
            index,
            filter,
            index.derived.incoming(node),
            &[EdgeKind::Inherits, EdgeKind::Implements],
        );
        relation(
            index,
            &mut writer,
            ("v", "sub"),
            &subtypes,
            cap,
            Some(node),
            0,
        );
        !subtypes.is_empty()
    } else {
        let file = index.file_of(node);
        let top: Vec<u32> = (file.first_symbol..file.first_symbol + file.symbol_count)
            .filter(|&s| {
                index
                    .derived
                    .symbol_at(s as usize)
                    .is_some_and(|symbol| symbol.parent == u32::MAX && filter.symbol(index, symbol))
            })
            .collect();
        let top = outline(index, filter, top, cap.saturating_mul(3));
        for (shown, symbol) in top.iter().enumerate() {
            if shown >= cap.saturating_mul(3) {
                writer.skip(top.len() - shown);
                break;
            }
            // The headings above it stand in the same list.
            index.write_listed(&mut writer, *symbol, None, None);
        }
        false
    };
    let has_incoming = traverse(
        index,
        filter,
        &mut writer,
        node,
        options.depth,
        cap,
        Direction::In,
    );
    let used_through_members = member_users(index, filter, &mut writer, node, cap);
    traverse(
        index,
        filter,
        &mut writer,
        node,
        options.depth,
        cap,
        Direction::Out,
    );
    let missing = super::audit::missing(index, options.root, node);
    for (shown, (line, target)) in missing.iter().enumerate() {
        if shown >= cap {
            writer.skip(missing.len() - shown);
            break;
        }
        writer.location_line(
            &format!("! missing {target}"),
            index.path_of(node),
            *line,
            "",
            &[
                ("t", Value::Str("note")),
                ("rel", Value::Str("stale")),
                ("name", Value::Str(target)),
                ("path", Value::Str(index.path_of(node))),
                ("line", Value::Int(u64::from(*line))),
            ],
        );
    }
    let tests = tests_of(index, filter, node);
    write_tests(index, &mut writer, &tests, cap, 0);
    let documented = documents(index, filter, &mut writer, node, options.all);
    envs(index, filter, &mut writer, node, cap);
    if options.sites {
        direct_sites(index, filter, &mut writer, node);
    }
    if !has_subtypes && !has_incoming && !used_through_members && !documented && tests.is_empty() {
        super::write_inbound_note(
            index,
            filter,
            &mut writer,
            index
                .derived
                .interface_parts(node)
                .chain(super::members_within(index, node)),
            false,
        );
    }
    let ambiguous = index.file_of(node).ambiguous;
    if ambiguous > 0 {
        let text = format!(
            "! {ambiguous} ambiguous references in {}",
            index.path_of(node)
        );
        writer.line(
            &text,
            &[("t", Value::Str("note")), ("name", Value::Str(&text))],
        );
    }
    if let Some(value) = returned {
        value.write(&mut writer);
    }
    writer.finish()
}

/// Users and tests outside the type that reach it only through a member:
/// `<m USER PATH:LINE MEMBER`. Returns whether any member has one.
fn member_users(
    index: &Index,
    filter: &Filter,
    writer: &mut Writer,
    node: u32,
    cap: usize,
) -> bool {
    let members = super::members_within(index, node);
    if members.is_empty() {
        return false;
    }
    let mut seen: HashSet<u32> = index
        .derived
        .interface_parts(node)
        .chain(members.iter().copied())
        .collect();
    let mut users: Vec<(&EdgeRecord, u32)> = Vec::new();
    for &member in &members {
        for edge in index.derived.incoming(member) {
            let uses = edge.kind() == EdgeKind::Tests || INCOMING.contains(&edge.kind());
            if uses
                && filter.edge(edge)
                && filter.node(index, edge.node)
                && !seen.contains(&edge.node)
            {
                users.push((edge, member));
            }
        }
    }
    if users.is_empty() {
        return false;
    }
    // A direct caller still proves use, but needs no second line via a member.
    for part in index.derived.interface_parts(node) {
        for edge in index.derived.incoming(part) {
            if INCOMING.contains(&edge.kind()) {
                seen.insert(edge.node);
            }
        }
    }
    users.sort_by(|(a, _), (b, _)| {
        rank_of(index, b.node)
            .total_cmp(&rank_of(index, a.node))
            .then(a.node.cmp(&b.node))
            .then(b.is_exact().cmp(&a.is_exact()))
            .then(kind_order(a.kind()).cmp(&kind_order(b.kind())))
            .then(a.line.cmp(&b.line))
    });
    users.retain(|(edge, _)| seen.insert(edge.node));
    for (shown, (edge, member)) in users.iter().enumerate() {
        if shown >= cap {
            writer.skip(users.len() - shown);
            break;
        }
        let path = index.path_of(edge.node);
        let label = index.label(edge.node);
        let name = match index.node(*member) {
            Node::Symbol(symbol) => index.string(symbol.name),
            Node::File(_) => continue,
        };
        let marker = if path == label {
            "<m".to_owned()
        } else {
            format!("<m {}", index.short_label(edge.node))
        };
        let inferred = if edge.is_exact() { "" } else { "?" };
        writer.location_line(
            &marker,
            path,
            edge.line,
            &format!(" {name}{inferred}"),
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str("in")),
                ("kind", Value::Str(edge.kind().id())),
                ("name", Value::Str(&label)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(edge.line))),
                ("member", Value::Str(name)),
                (
                    "conf",
                    Value::Str(if edge.is_exact() { "exact" } else { "inferred" }),
                ),
            ],
        );
    }
    true
}

fn callers<'a>(
    index: &'a Index,
    filter: &Filter,
    node: u32,
) -> impl Iterator<Item = &'a EdgeRecord> {
    let classes = creation::of(index, node).map_or(Vec::new(), |creation| creation.classes);
    let created = classes
        .into_iter()
        .flat_map(|class| index.derived.incoming(class));
    index
        .derived
        .incoming(node)
        .iter()
        .chain(created)
        .filter(move |edge| {
            edge.kind() == EdgeKind::Calls
                && edge.node != node
                && filter.edge(edge)
                && filter.includes(index, edge.node)
        })
}

/// Keep the ranked card first. A direct site is independent of traversal
/// deduplication (including self calls and several kinds to the same target).
fn direct_sites(index: &Index, filter: &Filter, writer: &mut Writer, node: u32) {
    let file_node = index.symbol_count() + index.file_index_of(node);
    // Emit each test-to-caller site once. Its caller-to-focus sites
    // already appear on the card, so there is no product of both sets.
    let indirect = callers(index, filter, node)
        .map(|caller| (caller.node, true, index.derived.incoming(caller.node)));
    for (from, incoming, records) in [
        (node, false, index.derived.outgoing(node)),
        (node, true, index.derived.incoming(node)),
        (
            file_node,
            false,
            if node == file_node {
                &[][..]
            } else {
                index.derived.outgoing(file_node)
            },
        ),
    ]
    .into_iter()
    .chain(indirect)
    {
        let via = incoming && from != node;
        let nested = !incoming && from != node;
        for record in records {
            if !OUTGOING.contains(&record.kind())
                || !filter.edge(record)
                || (incoming && record.node == node)
                || (nested && record.kind() != EdgeKind::Imports)
                || (via && record.kind() != EdgeKind::Tests)
                || !filter.includes(index, record.node)
            {
                continue;
            }
            let (source, target) = if incoming {
                (record.node, from)
            } else {
                (from, record.node)
            };
            index
                .derived
                .visit_occurrences(source, target, record, |edge| {
                    let exact = edge.confidence == crate::domain::graph::Confidence::Exact;
                    if !exact && filter.exact {
                        return;
                    }
                    let owner = if edge.owner == 0 {
                        source
                    } else {
                        let file = index.file_of(source);
                        if edge.owner > file.symbol_count {
                            return;
                        }
                        file.first_symbol + edge.owner - 1
                    };
                    if (nested && owner != node) || !filter.includes(index, owner) {
                        return;
                    }
                    let known = edge.byte != crate::domain::facts::NO_BYTE;
                    if !known && edge.kind == EdgeKind::Imports {
                        // The lists above name the import with its line already.
                        return;
                    }
                    if writer.is_full() {
                        writer.skip(1);
                        return;
                    }
                    let path = index.path_of(source);
                    let name = index.label(owner);
                    let destination = index.label(target);
                    let target_path = index.path_of(target);
                    let target_line = index.line_of(target);
                    let byte = if known {
                        Value::Int(u64::from(edge.byte))
                    } else {
                        Value::Str("")
                    };
                    let (prefix, suffix) = if writer.is_json() {
                        (String::new(), String::new())
                    } else {
                        let mark = if exact { "" } else { "?" };
                        let at = if known {
                            format!("+{}", edge.byte)
                        } else {
                            String::new()
                        };
                        (
                            // The asked symbol is one end of every row; only the other end is news.
                            match (via, owner == node) {
                                (true, _) => format!("@2 {}", index.short_label(owner)),
                                (false, true) => "@".to_owned(),
                                // A use outside of any symbol: the path behind it says so.
                                (false, false) if name == path => "@".to_owned(),
                                (false, false) => format!("@ {}", index.short_label(owner)),
                            },
                            if target == node {
                                format!("{at} {}{mark}", edge.kind.id())
                            } else {
                                format!(
                                    "{at} {}{mark} {} {target_path}:{target_line}",
                                    edge.kind.id(),
                                    index.short_label(target)
                                )
                            },
                        )
                    };
                    writer.location_line(
                        &prefix,
                        path,
                        edge.line,
                        &suffix,
                        &[
                            ("t", Value::Str(if via { "via" } else { "site" })),
                            ("role", Value::Str(edge.kind.id())),
                            ("owner", Value::Str(&name)),
                            ("owner_line", Value::Int(u64::from(index.line_of(owner)))),
                            ("path", Value::Str(path)),
                            ("line", Value::Int(u64::from(edge.line))),
                            ("byte", byte),
                            ("target", Value::Str(&destination)),
                            ("target_path", Value::Str(target_path)),
                            ("target_line", Value::Int(u64::from(target_line))),
                            ("conf", Value::Str(if exact { "exact" } else { "inferred" })),
                        ],
                    );
                });
        }
    }
}

fn header(index: &Index, writer: &mut Writer, node: u32) {
    match index.node(node) {
        Node::Symbol(symbol) => {
            let path = index.path_of(node);
            let qualified = index.qualified(symbol);
            // The version or part of the document decides what a section is worth.
            let around = if symbol.kind() == SymKind::Heading {
                index.sections(node).join(" > ")
            } else {
                String::new()
            };
            let text = format!(
                "{path}:{}-{} {} {}",
                symbol.line,
                symbol.end_line,
                symbol.kind().id(),
                if around.is_empty() {
                    index.short_label(node)
                } else {
                    index.string(symbol.name).into()
                }
            );
            let signature = index.string(symbol.signature);
            let doc = index.string(symbol.doc);
            let record = [
                ("t", Value::Str("sym")),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(symbol.line))),
                ("end", Value::Int(u64::from(symbol.end_line))),
                ("kind", Value::Str(symbol.kind().id())),
                ("name", Value::Str(&qualified)),
                ("sig", Value::Str(signature)),
                ("doc", Value::Str(doc)),
                ("section", Value::Str(&around)),
            ];
            writer.line(&text, &record);
            if !writer.is_json() {
                if !around.is_empty() {
                    writer.line(&format!("in {around}"), &[]);
                }
                if !signature.is_empty() {
                    writer.line(signature, &[]);
                }
                if !doc.is_empty() {
                    writer.line(&format!("// {doc}"), &[]);
                }
            }
        }
        Node::File(file) => {
            let path = index.string(file.path);
            let role = file.role();
            let language = file.file_type();
            let kind = language.map_or(role.id(), |file_type| file_type.id());
            let coverage = if !role.is_extracted() {
                Some("path-only")
            } else if file.coverage() >= Coverage::Failed
                && file.lines == 0
                && file.symbol_count == 0
            {
                Some(file.coverage().label())
            } else if matches!(
                language,
                Some(FileType::Image | FileType::Audio | FileType::Video)
            ) {
                Some("metadata")
            } else {
                None
            };
            let doc = crate::domain::facts::first_sentence(index.string(file.doc));
            let tag = ("t", Value::Str("file"));
            let location = ("path", Value::Str(path));
            let format = ("kind", Value::Str(kind));
            let summary = ("doc", Value::Str(&doc));
            if let Some(status) = coverage {
                writer.line(
                    &format!("{path} {kind} {status}"),
                    &[
                        tag,
                        location,
                        format,
                        ("coverage", Value::Str(status)),
                        summary,
                    ],
                );
            } else {
                writer.line(
                    &format!(
                        "{path} {kind} {} lines {} symbols",
                        file.lines, file.symbol_count
                    ),
                    &[
                        tag,
                        location,
                        format,
                        ("lines", Value::Int(u64::from(file.lines))),
                        ("symbols", Value::Int(u64::from(file.symbol_count))),
                        summary,
                    ],
                );
            }
            if !writer.is_json() && !doc.is_empty() {
                writer.line(&format!("// {doc}"), &[]);
            }
        }
    }
}

fn members(
    index: &Index,
    filter: &Filter,
    writer: &mut Writer,
    node: u32,
    cap: usize,
    listed: &HashSet<u32>,
) {
    let sections = index.headings_within(node).into_iter().filter(
        |&inner| matches!(index.node(inner), Node::Symbol(symbol) if symbol.parent == node),
    );
    let mut members: Vec<u32> = index
        .derived
        .members(node)
        .chain(sections)
        .filter(|&member| filter.node(index, member) && !listed.contains(&member))
        .collect();
    super::names::written_methods(index, &mut members);
    for (shown, member) in members.iter().enumerate() {
        if shown >= cap {
            writer.skip(members.len() - shown);
            break;
        }
        let Node::Symbol(symbol) = index.node(*member) else {
            continue;
        };
        let path = index.path_of(*member);
        let qualified = index.qualified(symbol);
        writer.location_line(
            &format!("m {}", index.summary(symbol)),
            path,
            symbol.line,
            "",
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str("member")),
                ("name", Value::Str(&qualified)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(symbol.line))),
                ("sig", Value::Str(index.string(symbol.signature))),
            ],
        );
    }
    if let Some(fields) = index
        .derived
        .fields()
        .iter()
        .find(|fields| fields.symbol == node)
    {
        let names = index.string(fields.names);
        writer.line(
            &format!("f {names}"),
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str("fields")),
                ("name", Value::Str(names)),
            ],
        );
    }
}

fn matching_edges<'a>(
    index: &Index,
    filter: &Filter,
    list: &'a [EdgeRecord],
    kinds: &[EdgeKind],
) -> impl Iterator<Item = &'a EdgeRecord> {
    let outgoing = kinds == OUTGOING;
    list.iter().filter(move |edge| {
        kinds.contains(&edge.kind())
            && filter.edge(edge)
            && filter.node(index, edge.node)
            && (!outgoing || !is_selector(index, edge.node))
    })
}

fn edges<'a>(
    index: &Index,
    filter: &Filter,
    list: &'a [EdgeRecord],
    kinds: &[EdgeKind],
) -> Vec<&'a EdgeRecord> {
    let mut found: Vec<_> = matching_edges(index, filter, list, kinds).collect();
    // Calls before type uses and references; within a kind by rank.
    found.sort_by(|a, b| {
        kind_order(a.kind())
            .cmp(&kind_order(b.kind()))
            .then(rank_of(index, b.node).total_cmp(&rank_of(index, a.node)))
            .then(a.node.cmp(&b.node))
    });
    found
}

fn kind_order(kind: EdgeKind) -> u8 {
    match kind {
        EdgeKind::Calls | EdgeKind::Tests => 0,
        EdgeKind::Inherits | EdgeKind::Implements => 1,
        EdgeKind::Runs | EdgeKind::Queries | EdgeKind::Writes => 2,
        EdgeKind::Uses => 3,
        _ => 4,
    }
}

fn rank_of(index: &Index, node: u32) -> f32 {
    match index.node(node) {
        Node::Symbol(symbol) => symbol.rank,
        Node::File(_) => 0.0,
    }
}

/// One related node: `<marker> <label> <path>:<line>[?]`; `site` prints the reference line
/// instead of the definition line (incoming edges).
/// Up to `cap` tests of the symbol and one command to run them, so a change can be verified
/// without a second call.
pub fn verification(
    index: &Index,
    filter: &Filter,
    writer: &mut Writer,
    node: u32,
    cap: usize,
    indent: usize,
) {
    let found = tests_of(index, filter, node);
    write_tests(index, writer, &found, cap, indent);
    let reachable = found
        .iter()
        .take(cap)
        .map(|test| (test.edge.node, test.exact))
        .collect();
    if let Some((command, _)) = super::impact::run_lines(index, &reachable).first() {
        let prefix = "  ".repeat(indent);
        writer.line(
            &format!("{prefix}r {command}"),
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str("run")),
                ("name", Value::Str(command)),
            ],
        );
    }
}

/// Callers and callees of a symbol, at most `cap` of each.
pub fn neighbours(index: &Index, filter: &Filter, writer: &mut Writer, node: u32, cap: usize) {
    if !matches!(index.node(node), Node::Symbol(_)) {
        return;
    }
    let mut incoming = edges(index, filter, index.derived.incoming(node), &INCOMING);
    for class in creation::of(index, node).map_or(Vec::new(), |creation| creation.classes) {
        let created = edges(index, filter, index.derived.incoming(class), &CREATING);
        incoming.extend(
            created
                .into_iter()
                .filter(|edge| edge.kind() == EdgeKind::Calls),
        );
    }
    relation(
        index,
        writer,
        ("<", "in"),
        &incoming,
        cap,
        Some(node),
        CARD_INDENT,
    );
    for edge in incoming.iter().filter(|edge| is_route(index, edge.node)) {
        let callers = edges(index, filter, index.derived.incoming(edge.node), &INCOMING);
        relation(
            index,
            writer,
            ("<", "in"),
            &callers,
            cap,
            Some(edge.node),
            CARD_INDENT + 1,
        );
    }
    let outgoing = edges(index, filter, index.derived.outgoing(node), &OUTGOING);
    relation(
        index,
        writer,
        (">", "out"),
        &outgoing,
        cap,
        None,
        CARD_INDENT,
    );
}

/// The card of a rule names the markup that uses it, but the card of a component would drown in
/// the classes of its elements.
fn is_selector(index: &Index, node: u32) -> bool {
    matches!(index.node(node), Node::Symbol(symbol)
        if crate::domain::graph::is_selector(index.string(symbol.name)))
}

/// What a framework calls by a name (`POST /api/posts`, `job mail.send`) stands for its handler:
/// whoever uses it, uses the handler.
fn is_route(index: &Index, node: u32) -> bool {
    matches!(index.node(node), Node::Symbol(symbol)
    if symbol.kind() == crate::domain::facts::SymKind::Op
        && {
            let label = index.label(node);
            let named = ["command ", "hook ", "job ", "schedule "];
            label.contains(" /") || named.iter().any(|kind| label.starts_with(kind))
        })
}

fn relation(
    index: &Index,
    writer: &mut Writer,
    (marker, rel): (&str, &str),
    list: &[&EdgeRecord],
    cap: usize,
    used: Option<u32>,
    indent: usize,
) {
    // Supertypes collapse across all parts of the owner. For other relations,
    // only a proven group can collapse two physical declarations.
    let supertypes = rel == "sup";
    let mut distinct;
    let list = if list.len() < 2 || (!supertypes && index.derived.interface_groups().is_empty()) {
        list
    } else {
        let mut positions: HashMap<(u32, EdgeKind), usize> = HashMap::new();
        distinct = Vec::with_capacity(list.len());
        for &edge in list {
            let canonical = match index.derived.interface_group(edge.node) {
                Some(group) => group,
                None if supertypes => edge.node,
                None => {
                    distinct.push(edge);
                    continue;
                }
            };
            let key = (canonical, edge.kind());
            let position = *positions.entry(key).or_insert(distinct.len());
            if position == distinct.len() {
                distinct.push(edge);
            } else if edge.is_exact() && !distinct[position].is_exact() {
                distinct[position] = edge;
            }
        }
        &distinct
    };
    for (shown, edge) in list.iter().enumerate() {
        if shown >= cap {
            writer.skip(list.len() - shown);
            break;
        }
        write_edge(
            index,
            writer,
            edge,
            EdgeDisplay {
                marker,
                relation: rel,
                depth: 0,
                indent,
                used,
                exact: edge.is_exact(),
                overload: None,
            },
        );
    }
}

fn write_edge(
    index: &Index,
    writer: &mut Writer,
    edge: &EdgeRecord,
    display: EdgeDisplay<'_>,
) -> bool {
    let path = index.path_of(edge.node);
    let line = match display.used {
        Some(_) => edge.line,
        None => index.line_of(edge.node),
    };
    let (repeats, more) = display
        .used
        .map(|used| repeated_lines(index, (edge.node, used), edge))
        .unwrap_or_default();
    let label = index.label(edge.node);
    let inferred = if display.exact { "" } else { "?" };
    let indent = "  ".repeat(display.indent);
    let kind = match edge.kind() {
        EdgeKind::Calls | EdgeKind::Tests | EdgeKind::Inherits | EdgeKind::Implements => {
            String::new()
        }
        other => format!(" {}", other.id()),
    };
    let prefix = if path == label {
        format!("{indent}{}", display.marker)
    } else {
        format!(
            "{indent}{} {}",
            display.marker,
            index.short_label(edge.node)
        )
    };
    let mut suffix = String::new();
    let mut record = vec![
        ("t", Value::Str("edge")),
        ("rel", Value::Str(display.relation)),
        ("kind", Value::Str(edge.kind().id())),
        ("name", Value::Str(&label)),
        ("path", Value::Str(path)),
        ("line", Value::Int(u64::from(line))),
        (
            "conf",
            Value::Str(if display.exact { "exact" } else { "inferred" }),
        ),
        ("n", Value::Int(display.depth as u64 + 1)),
    ];
    write_repeats(&mut suffix, &mut record, &repeats, more);
    let check = display
        .used
        .filter(|_| edge.kind() == EdgeKind::Tests && display.marker == "t")
        .and_then(|used| test_check(index, writer, edge.node, used, line, &repeats));
    let check_line = check.map(|check| u64::from(check.line));
    if let Some(check) = &check {
        record.push(("check", Value::Str(check.kind.id())));
        record.push(("check_line", Value::Int(u64::from(check.line))));
    }
    let condition = display
        .used
        .filter(|_| edge.kind() == EdgeKind::Calls && more == 0)
        .and_then(|used| condition(index, writer, edge.node, used, line, &repeats));
    if let Some(condition) = &condition {
        record.push(("when", Value::Str(condition)));
    }
    let condition = condition
        .as_ref()
        .map_or(String::new(), |text| format!(" {text}"));
    // `checks result:14`: the line only where it is another one.
    let check = check.map_or(String::new(), |check| {
        let own = check_line == Some(u64::from(line));
        let at = if own {
            String::new()
        } else {
            format!(":{}", check.line)
        };
        format!(" {}{at}", check.kind.text())
    });
    let overload = display.overload.map_or(String::new(), |line| {
        record.push(("overload", Value::Int(u64::from(line))));
        format!(" m:{line}")
    });
    let suffix = format!("{suffix}{kind}{inferred}{overload}{condition}{check}");
    writer.location_line(&prefix, path, line, &suffix, &record)
}

/// Under which condition a caller runs the used symbol, if all its lines have the same one.
pub(super) fn condition(
    index: &Index,
    writer: &mut Writer,
    caller: u32,
    used: u32,
    line: u32,
    repeats: &[u64],
) -> Option<String> {
    let Node::Symbol(used) = index.node(used) else {
        return None;
    };
    let repeats = repeats.iter().filter_map(|&line| u32::try_from(line).ok());
    let lines: Vec<u32> = std::iter::once(line).chain(repeats).collect();
    let name = index.string(used.name);
    let condition = condition_at(index, writer, caller, &lines, name);
    let failure = failure(
        index,
        writer,
        caller,
        &lines,
        name,
        index.string(used.signature),
    );
    match (condition, failure) {
        (Some(condition), Some(failure)) => Some(format!("{condition}, {failure}")),
        (condition, failure) => condition.or(failure.map(str::to_owned)),
    }
}

/// What a caller does with the failure of a call, if all its lines do the same.
fn failure(
    index: &Index,
    writer: &mut Writer,
    caller: u32,
    lines: &[u32],
    name: &str,
    signature: &str,
) -> Option<&'static str> {
    let body = match index.node(caller) {
        Node::Symbol(symbol) => symbol.line..symbol.end_line + 1,
        Node::File(_) => 1..u32::MAX,
    };
    let file_type = index.file_of(caller).file_type()?;
    let source = writer.lexed(index.path_of(caller))?;
    let mut found = lines
        .iter()
        .map(|&line| outcome(file_type, source, body.clone(), line, name, signature));
    let first = found.next()??;
    found.all(|other| other == Some(first)).then_some(first)
}

/// The condition that all these lines of `node`, which name `name`, have in common.
pub(super) fn condition_at(
    index: &Index,
    writer: &mut Writer,
    node: u32,
    lines: &[u32],
    name: &str,
) -> Option<String> {
    let body = match index.node(node) {
        Node::Symbol(symbol) => symbol.line..symbol.end_line,
        Node::File(_) => 1..u32::MAX,
    };
    let file_type = index.file_of(node).file_type()?;
    let source = writer.source(index.path_of(node))?;
    let at = |line: u32| guards(file_type, source, body.clone(), line, name);
    let (&first, others) = lines.split_first()?;
    let first = at(first);
    let same = others.iter().all(|&line| at(line) == first);
    (same && !first.is_empty()).then(|| first.join(", "))
}

/// Under which condition `user` gets to `used`, whichever of its lines does it: a second line
/// without the condition leaves none to name. `edge` is the relation of `used` or of `user`.
pub(super) fn condition_of_all(
    index: &Index,
    writer: &mut Writer,
    (user, used): (u32, u32),
    edge: &EdgeRecord,
) -> Option<String> {
    let mut lines: Vec<u64> = Vec::new();
    index.derived.visit_occurrences(user, used, edge, |site| {
        lines.push(u64::from(site.line));
    });
    condition(index, writer, user, used, edge.line, &lines)
}

/// Asks `read` about uses in many places: files in parallel, each file read once. The answers
/// come in the order of `asked`.
pub(super) fn in_each_file<T: Send>(
    index: &Index,
    root: &Path,
    asked: &[(u32, u32, EdgeRecord)],
    read: impl Fn(&mut Writer, (u32, u32), &EdgeRecord) -> Option<T> + Sync,
) -> Vec<Option<T>> {
    let mut by_file: Vec<(u32, usize)> = asked
        .iter()
        .enumerate()
        .map(|(at, &(user, _, _))| (index.file_index_of(user), at))
        .collect();
    by_file.sort_unstable();
    let files: Vec<&[(u32, usize)]> = by_file.chunk_by(|a, b| a.0 == b.0).collect();
    let found: Vec<(usize, Option<T>)> = files
        .into_par_iter()
        .flat_map_iter(|uses| {
            let mut reader = Writer::new(false, 0);
            reader.read_sources(root);
            let answers = uses.iter().map(|&(_, at)| {
                let (user, used, edge) = &asked[at];
                (at, read(&mut reader, (*user, *used), edge))
            });
            answers.collect::<Vec<_>>()
        })
        .collect();
    let mut answers: Vec<Option<T>> = asked.iter().map(|_| None).collect();
    for (at, answer) in found {
        answers[at] = answer;
    }
    answers
}

/// What a test does with the function it calls: the strongest of its lines counts.
fn test_check(
    index: &Index,
    writer: &mut Writer,
    test: u32,
    used: u32,
    line: u32,
    repeats: &[u64],
) -> Option<Check> {
    let Node::Symbol(used) = index.node(used) else {
        return None;
    };
    let body = match index.node(test) {
        Node::Symbol(symbol) => symbol.line..symbol.end_line + 1,
        Node::File(_) => 1..u32::MAX,
    };
    let file_type = index.file_of(test).file_type()?;
    let name = index.string(used.name);
    let source = writer.lexed(index.path_of(test))?;
    let repeats = repeats.iter().filter_map(|&line| u32::try_from(line).ok());
    std::iter::once(line)
        .chain(repeats)
        .filter_map(|line| check(file_type, source, body.clone(), line, name))
        .min()
}

/// What a test does with a symbol, over every line that calls it.
pub(super) fn check_of_all(
    index: &Index,
    writer: &mut Writer,
    (test, used): (u32, u32),
    edge: &EdgeRecord,
) -> Option<Check> {
    let mut lines: Vec<u64> = Vec::new();
    index.derived.visit_occurrences(test, used, edge, |site| {
        lines.push(u64::from(site.line));
    });
    test_check(index, writer, test, used, edge.line, &lines)
}

/// Further lines on which `user` uses `used` with the certainty of the written line, and the
/// number of those left out or known with another certainty.
pub(super) fn repeated_lines(
    index: &Index,
    (user, used): (u32, u32),
    edge: &EdgeRecord,
) -> (Vec<u64>, usize) {
    const SHOWN: usize = 3;
    let mut lines: Vec<(u32, bool)> = Vec::new();
    index.derived.visit_occurrences(user, used, edge, |site| {
        let exact = site.confidence == crate::domain::graph::Confidence::Exact;
        if site.line != edge.line {
            lines.push((site.line, exact == edge.is_exact()));
        }
    });
    // One line can hold a use of either certainty; the written one counts.
    lines.sort_unstable_by_key(|&(line, same)| (line, !same));
    lines.dedup_by_key(|&mut (line, _)| line);
    let total = lines.len();
    let same = lines.into_iter().filter(|&(_, same)| same);
    let shown: Vec<u64> = same.take(SHOWN).map(|(line, _)| u64::from(line)).collect();
    let more = total - shown.len();
    (shown, more)
}

pub(super) fn write_repeats<'a>(
    suffix: &mut String,
    record: &mut Vec<(&'a str, Value<'a>)>,
    repeats: &'a [u64],
    more: usize,
) {
    for line in repeats {
        suffix.push_str(&format!(",{line}"));
    }
    if !repeats.is_empty() {
        record.push(("also", Value::Ints(repeats)));
    }
    if more > 0 {
        suffix.push_str(&format!("+{more}"));
        record.push(("more", Value::Int(more as u64)));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    In,
    Out,
}

/// Incoming or outgoing edges, `depth` hops, indented per hop; the cap counts all lines.
fn traverse(
    index: &Index,
    filter: &Filter,
    writer: &mut Writer,
    node: u32,
    depth: usize,
    cap: usize,
    direction: Direction,
) -> bool {
    let (marker, rel, kinds): (&str, &str, &[EdgeKind]) = match direction {
        Direction::In if matches!(index.node(node), Node::File(_)) => ("<", "in", &INCOMING_FILE),
        Direction::In => ("<", "in", &INCOMING),
        Direction::Out => (">", "out", &OUTGOING),
    };
    let node = index.derived.interface_canonical(node);
    let mut seen: HashSet<u32> = HashSet::from([node]);
    let mut written = 0usize;
    // Node, indentation and hops; a route is no hop of its own.
    let mut stack: Vec<(u32, usize, usize)> = vec![(node, 0, 0)];
    let mut pending_total = 0usize;
    while let Some((current, level, hops)) = stack.pop() {
        if hops >= depth.max(1) {
            continue;
        }
        let mut found: Vec<_> = index
            .derived
            .interface_parts(current)
            .filter(|&part| filter.includes(index, part))
            .flat_map(|part| {
                let list = match direction {
                    Direction::In => index.derived.incoming(part),
                    Direction::Out => index.derived.outgoing(part),
                };
                let list = edges(index, filter, list, kinds);
                list.into_iter()
                    .map(move |edge| (part, edge, edge.is_exact()))
            })
            .collect();
        let created = (direction == Direction::In)
            .then(|| creation::of(index, current))
            .flatten();
        let mut chained = Vec::new();
        if let Some(creation) = &created {
            for &class in &creation.classes {
                let list = edges(index, filter, index.derived.incoming(class), &CREATING);
                found.extend(
                    list.into_iter()
                        .filter(|edge| kinds.contains(&edge.kind()))
                        .map(|edge| (class, edge, edge.is_exact() && creation.only)),
                );
            }
            chained.extend(creation.chained.iter().map(|&constructor| EdgeRecord {
                node: constructor,
                line: index.line_of(constructor),
                kind: EdgeKind::Calls as u8,
                confidence: crate::domain::graph::Confidence::Exact as u8,
                position: 0,
            }));
        }
        let only = created.as_ref().is_some_and(|creation| creation.only);
        let list = edges(index, filter, &chained, kinds);
        found.extend(list.into_iter().map(|edge| (current, edge, only)));
        let mut children = Vec::new();
        for (part, edge, exact) in found {
            let target = index.derived.interface_canonical(edge.node);
            if !seen.insert(target) {
                continue;
            }
            if written >= cap {
                pending_total += 1;
                continue;
            }
            write_edge(
                index,
                writer,
                edge,
                EdgeDisplay {
                    marker,
                    relation: rel,
                    depth: level,
                    indent: level,
                    used: (direction == Direction::In).then_some(part),
                    exact,
                    overload: None,
                },
            );
            written += 1;
            children.push(target);
        }
        for child in children.into_iter().rev() {
            let hop = usize::from(direction == Direction::Out || !is_route(index, child));
            stack.push((child, level + 1, hops + hop));
        }
    }
    writer.skip(pending_total);
    written > 0
}

pub(super) struct TestLink<'a> {
    pub edge: &'a EdgeRecord,
    /// The symbol the test uses: the asked one or its caller.
    pub used: u32,
    pub caller: Option<&'a EdgeRecord>,
    pub exact: bool,
}

/// Tests of a symbol, direct ones and through one caller.
pub(super) fn tests_of<'a>(index: &'a Index, filter: &Filter, node: u32) -> Vec<TestLink<'a>> {
    let mut found: Vec<TestLink<'_>> = Vec::new();
    let mut positions: HashMap<u32, usize> = HashMap::new();
    let classes = creation::of(index, node).map_or(Vec::new(), |creation| creation.classes);
    let created = classes
        .iter()
        .flat_map(|&class| index.derived.incoming(class));
    let direct = index.derived.incoming(node).iter().chain(created);
    for edge in direct.filter(|edge| {
        edge.kind() == EdgeKind::Tests && filter.edge(edge) && filter.includes(index, edge.node)
    }) {
        if let Some(&position) = positions.get(&edge.node) {
            if edge.is_exact() && !found[position].exact {
                found[position] = TestLink {
                    edge,
                    used: node,
                    caller: None,
                    exact: true,
                };
            }
        } else {
            positions.insert(edge.node, found.len());
            found.push(TestLink {
                edge,
                used: node,
                caller: None,
                exact: edge.is_exact(),
            });
        }
    }
    for caller in callers(index, filter, node) {
        for edge in index.derived.incoming(caller.node) {
            if edge.kind() == EdgeKind::Tests
                && filter.edge(edge)
                && filter.includes(index, edge.node)
            {
                let exact = caller.is_exact() && edge.is_exact();
                if let Some(&position) = positions.get(&edge.node) {
                    if exact && !found[position].exact {
                        found[position] = TestLink {
                            edge,
                            used: caller.node,
                            caller: Some(caller),
                            exact,
                        };
                    }
                } else {
                    positions.insert(edge.node, found.len());
                    found.push(TestLink {
                        edge,
                        used: caller.node,
                        caller: Some(caller),
                        exact,
                    });
                }
            }
        }
    }
    found
}

fn write_tests(
    index: &Index,
    writer: &mut Writer,
    found: &[TestLink<'_>],
    cap: usize,
    indent: usize,
) {
    for (shown, test) in found.iter().enumerate() {
        if shown >= cap {
            writer.skip(found.len() - shown);
            break;
        }
        let marker = if test.caller.is_some() { "t2" } else { "t" };
        write_edge(
            index,
            writer,
            test.edge,
            EdgeDisplay {
                marker,
                relation: "test",
                depth: usize::from(test.caller.is_some()),
                indent,
                used: Some(test.used),
                exact: test.exact,
                overload: None,
            },
        );
    }
}

/// A page under one title lists its sections as well, as many levels as fit completely.
fn outline(index: &Index, filter: &Filter, top: Vec<u32>, room: usize) -> Vec<u32> {
    let is_heading = |node: u32| matches!(index.node(node), Node::Symbol(symbol) if symbol.kind() == SymKind::Heading);
    if !matches!(top[..], [only] if is_heading(only)) {
        return top;
    }
    let mut within = index.headings_within(top[0]);
    within.retain(|&node| filter.node(index, node));
    let mut listed = top.clone();
    let mut level = top;
    while !level.is_empty() {
        level = within
            .iter()
            .copied()
            .filter(|&node| {
                matches!(index.node(node), Node::Symbol(symbol) if level.contains(&symbol.parent))
            })
            .collect();
        if listed.len() + level.len() > room {
            break;
        }
        listed.extend(&level);
    }
    listed.sort_unstable_by_key(|&node| index.line_of(node));
    listed
}

/// Document sections that name a symbol: where its requirement or usage is written down.
fn documents(index: &Index, filter: &Filter, writer: &mut Writer, node: u32, all: bool) -> bool {
    if !matches!(index.node(node), Node::Symbol(_)) {
        return false;
    }
    let sections = edges(
        index,
        filter,
        index.derived.incoming(node),
        &[EdgeKind::Mentions],
    );
    let cap = if all { usize::MAX } else { DOCUMENTS };
    relation(index, writer, ("<", "in"), &sections, cap, Some(node), 0);
    !sections.is_empty()
}

fn envs(index: &Index, filter: &Filter, writer: &mut Writer, node: u32, cap: usize) {
    let envs = index.derived.envs();
    if envs.is_empty() || !filter.includes(index, node) {
        return;
    }
    let mut shown = 0;
    let mut skipped = 0;
    for env in envs {
        if env.node != node || (env.source != 0 && !is_env_write(env.source)) {
            continue;
        }
        if shown >= cap {
            skipped += 1;
            continue;
        }
        shown += 1;
        let name = index.string(env.name);
        let path = index.path_of(env.node);
        let write = is_env_write(env.source);
        writer.line(
            &format!(
                "{} {name} {path}:{}",
                if write { "w" } else { "e" },
                env.line
            ),
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str(if write { "env_write" } else { "env" })),
                ("name", Value::Str(name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(env.line))),
            ],
        );
    }
    if skipped > 0 {
        writer.skip(skipped);
    }
}
