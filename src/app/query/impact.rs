//! `impact`: changed and affected symbols, tests and run commands (`docs/documentation.md`, Query semantics).

mod arguments;
mod go;
mod left;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::output::{Value, Writer};
use super::{Filter, Index, Node, copies, creation};
use crate::app::error::AppError;
use crate::domain::corpus::FileRecord as CorpusRecord;
use crate::domain::encoding;
use crate::domain::facts::{FLAG_ENTRY, FLAG_TEST, Facts, RefKind, SourceIdentityKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::EdgeKind;
use crate::domain::role::Role;
use crate::extract;
use crate::extract::test_checks::{Check, Kind};
use crate::infra::git;
use crate::infra::scan::read_source;
use crate::infra::store::derived::EdgeRecord;

const AFFECTING: [EdgeKind; 9] = [
    EdgeKind::Calls,
    EdgeKind::Uses,
    EdgeKind::Inherits,
    EdgeKind::Implements,
    EdgeKind::References,
    EdgeKind::Queries,
    EdgeKind::Writes,
    EdgeKind::Embeds,
    EdgeKind::Runs,
];

/// Lines per section; tests and run commands are never displaced by long change lists.
/// Run commands get their budget reserved first (half the budget at most).
const CHANGED_LINES: usize = 15;
const AFFECTED_LINES: usize = 25;
const TEST_LINES: usize = 15;
/// Tests whose source is read for what they check, and calls of the change per test.
const CHECKED_TESTS: usize = 300;
const CHECKED_CALLS: usize = 8;
/// Further changed definitions named behind a dependent that uses several.
const MORE_CAUSES: usize = 3;
/// Test names per run command before it runs the whole package or crate instead.
const RUN_NAMES: usize = 20;
/// Run commands shown; a change reaching more packages needs a full test run anyway.
const RUN_LINES: usize = 8;

/// Note of a target whose exported signature changed.
const SIGNATURE: &str = "sig";

/// A changed symbol or file and what changed about it.
struct Target {
    node: u32,
    /// `sig` for an exported signature change, `new` for a symbol absent at the revision,
    /// `new N` for a new file with N symbols.
    note: String,
    /// Further BFS seeds summarized by this line (the symbols of a new file, the members of a
    /// named type).
    seeds: Vec<u32>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DefinitionKey {
    kind: SymKind,
    parts: Vec<String>,
}

struct Definition {
    key: DefinitionKey,
    flags: u8,
    signature: Option<String>,
    /// Complete supported interface members, used only to distinguish repeated declarations.
    interface_members: Option<String>,
    line: u32,
    end: u32,
    /// Field names of a type.
    fields: Vec<String>,
    matched: bool,
    ambiguous: bool,
    local: bool,
    signature_changed: bool,
}

struct RevisionFile {
    path: String,
    file_type: Option<FileType>,
    role: crate::domain::role::Role,
    package: Option<String>,
    content: Vec<u8>,
    symbols: Vec<Definition>,
    /// Environment variables that it read or defined.
    settings: Vec<String>,
    /// Code of the declarations, see [`copies`].
    codes: Vec<copies::Code>,
    incomplete: bool,
}

struct CurrentFile {
    file: u32,
    path: String,
    size: u64,
    file_type: Option<FileType>,
    package: Option<String>,
    hash: Option<u128>,
    symbols: Vec<Definition>,
    incomplete: bool,
}

struct Change {
    diff: git::FileDiff,
    previous: Option<RevisionFile>,
    current: Option<CurrentFile>,
    path_only: Option<&'static str>,
}

struct RevisionLocation<'a> {
    name: String,
    path: &'a str,
    line: u32,
    ambiguous: bool,
}

struct Move<'a> {
    previous: RevisionLocation<'a>,
    path: &'a str,
    line: u32,
    signature_changed: bool,
}

/// A symbol or file that still names a removed definition, and its first line that does.
struct Survivor {
    node: u32,
    line: u32,
    name: String,
}

/// What brought a dependent into the answer.
enum Reason<'a> {
    /// The node it uses and the relation.
    Edge(u32, EdgeRecord),
    Removed(&'a Survivor),
}

#[derive(Clone, Copy, Default)]
struct DiffOutput<'a> {
    removed: &'a [RevisionLocation<'a>],
    moved: &'a [Move<'a>],
    survivors: &'a [Survivor],
    incomplete: &'a [(&'a str, &'a str)],
    path_only: &'a [(String, &'static str)],
    /// Declarations that still have the code a changed one had.
    left_copies: &'a [u32],
    /// Settings of the changed files that only one side knows: name, path, line, read.
    settings: &'a [(String, String, u32, bool)],
    /// Functions that use a field its type no longer has.
    readers: &'a [Survivor],
    /// Documents that still name a removed definition.
    documents: &'a [Survivor],
    /// Files and resources that a changed function no longer releases.
    releases: &'a [(String, super::release::Found)],
}

pub struct ImpactOptions<'a> {
    pub root: &'a Path,
    /// Fact shards for current definitions and surviving references.
    pub store: &'a crate::infra::store::Store,
    pub depth: usize,
    /// Lift the section caps.
    pub all: bool,
    pub json: bool,
    pub budget: usize,
    /// Git history of this HEAD, when available: files that keep changing with the target.
    pub history: Option<&'a crate::domain::history::History>,
}

/// Co-changed files shown per answer.
const MAX_CO_CHANGED: usize = 5;

/// Files that changed together with a target's file and have no edge to it, most shared commits
/// first: path, shared commits and the commits touching the target's file.
fn co_changed(
    index: &Index,
    filter: &Filter,
    targets: &BTreeSet<u32>,
    history: Option<&crate::domain::history::History>,
) -> Vec<(String, u32, u32)> {
    let Some(history) = history else {
        return Vec::new();
    };
    let targets: BTreeSet<u32> = targets
        .iter()
        .map(|&node| index.file_index_of(node))
        .collect();
    let files = index.derived.files();
    let path = |file: u32| index.string(files[file as usize].path);
    let target_paths: BTreeSet<&str> = targets.iter().map(|&file| path(file)).collect();
    let mut found: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for (left, right, shared) in &history.co_change {
        for (target, other) in [(left, right), (right, left)] {
            if target_paths.contains(target.as_str()) && !target_paths.contains(other.as_str()) {
                let commits = history.churn.get(target).copied().unwrap_or(*shared);
                let entry = found.entry(other).or_default();
                if *shared > entry.0 {
                    *entry = (*shared, commits);
                }
            }
        }
    }
    if found.is_empty() {
        return Vec::new();
    }
    let mut linked: HashSet<u32> = HashSet::new();
    for &file in &targets {
        let owned = &files[file as usize];
        let symbols = owned.first_symbol..owned.first_symbol + owned.symbol_count;
        for member in symbols.chain(std::iter::once(index.symbol_count() + file)) {
            let edges = index.derived.outgoing(member).iter();
            let edges = edges.chain(index.derived.incoming(member));
            linked.extend(edges.map(|edge| index.file_index_of(edge.node)));
        }
    }
    let unlinked: HashSet<&str> = (0..files.len() as u32)
        .filter(|&file| found.contains_key(path(file)) && !linked.contains(&file))
        .filter(|&file| filter.file(index, &files[file as usize]))
        .map(path)
        .collect();
    found.retain(|other, _| unlinked.contains(other));
    let mut ordered: Vec<(String, u32, u32)> = found
        .into_iter()
        .map(|(path, (shared, commits))| (path.to_owned(), shared, commits))
        .collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ordered.truncate(MAX_CO_CHANGED);
    ordered
}

/// Targets from NAME arguments.
pub fn named(
    index: &Index,
    filter: &Filter,
    names: &[String],
    json: bool,
    budget: usize,
) -> Result<Vec<u32>, AppError> {
    let mut targets = Vec::new();
    for name in names {
        targets.extend(super::names::resolve_overloads(
            index, filter, name, json, budget,
        )?);
    }
    Ok(targets)
}

pub fn render_names(
    index: &Index,
    filter: &Filter,
    targets: &[u32],
    options: &ImpactOptions,
) -> String {
    let targets: Vec<Target> = targets
        .iter()
        .map(|&node| Target {
            node,
            note: String::new(),
            seeds: match index.node(node) {
                // A file stands for everything it declares.
                Node::File(file) => {
                    (file.first_symbol..file.first_symbol + file.symbol_count).collect()
                }
                Node::Symbol(_) => super::members_within(index, node),
            },
        })
        .collect();
    render(index, filter, &targets, None, options)
}

/// Targets from `git diff REV` (work tree included) with exported signature changes.
pub fn render_diff(
    index: &Index,
    filter: &Filter,
    rev: &str,
    options: &ImpactOptions,
) -> Result<String, AppError> {
    let mut diffs = git::diff(options.root, rev)
        .ok_or_else(|| AppError::Invalid(format!("git diff against '{rev}' unavailable")))?;
    let records = options
        .store
        .read_files()
        .map_err(|error| AppError::Invalid(format!("cannot read index file records: {error}")))?;
    let indexed_paths: BTreeSet<&str> = index
        .derived
        .files()
        .iter()
        .map(|file| index.string(file.path))
        .collect();
    let revision_sizes = revision_sizes(options.root, &diffs, &indexed_paths)?;
    let path_only_current = path_only_current_paths(&diffs, &records, &indexed_paths);
    let paths = patch_paths(&diffs, &records, &indexed_paths, &revision_sizes);
    let ranges_of = |paths: &[String], as_text| {
        git::ranges(options.root, rev, paths, as_text).ok_or_else(|| {
            AppError::Invalid(format!("git diff ranges against '{rev}' unavailable"))
        })
    };
    let mut ranges = ranges_of(&paths, false)?;
    // Git gives no lines for UTF-16 and for the attribute `-diff`; the index has their text.
    let unlisted: Vec<String> = paths
        .into_iter()
        .filter(|path| !ranges.contains_key(path) && has_lines(&records, path))
        .collect();
    ranges.extend(ranges_of(&unlisted, true)?);
    for diff in &mut diffs {
        if !diff.deleted
            && let Some(ranges) = ranges.get(&diff.path)
        {
            diff.ranges.clone_from(ranges);
        }
    }
    diffs.retain(|diff| {
        diff.deleted
            || diff.untracked
            || !diff.ranges.is_empty()
            || path_only_revision(diff, &revision_sizes)
            || path_only_current.contains(&diff.path)
    });
    let mut changes = collect_changes(
        index,
        options.store,
        options.root,
        diffs,
        &records,
        &revision_sizes,
        &path_only_current,
    )?;
    for change in &mut changes {
        if let (Some(previous), Some(current)) = (&mut change.previous, &mut change.current)
            && previous.package == current.package
        {
            match_local(&mut previous.symbols, &mut current.symbols);
        }
    }
    // An incomplete same-language file may hide a move, so unmatched identities stay uncertain.
    let incomplete_current: BTreeSet<_> = changes
        .iter()
        .filter_map(|change| {
            change
                .current
                .as_ref()
                .filter(|file| file.incomplete)
                .map(|file| file.file_type)
        })
        .collect();
    let incomplete_revision: BTreeSet<_> = changes
        .iter()
        .filter_map(|change| {
            change
                .previous
                .as_ref()
                .filter(|file| file.incomplete)
                .map(|file| file.file_type)
        })
        .collect();
    for change in &mut changes {
        if let Some(previous) = &mut change.previous
            && (previous.incomplete || incomplete_current.contains(&previous.file_type))
        {
            for symbol in previous.symbols.iter_mut().filter(|symbol| !symbol.matched) {
                symbol.ambiguous = true;
            }
        }
        if let Some(current) = &mut change.current
            && (current.incomplete || incomplete_revision.contains(&current.file_type))
        {
            for symbol in current.symbols.iter_mut().filter(|symbol| !symbol.matched) {
                symbol.ambiguous = true;
            }
        }
    }
    let moves = match_moves(&mut changes, options.root, rev)?;
    let targets = changed_targets(index, filter, &changes);
    let mut removed = Vec::new();
    let mut removed_names: BTreeSet<String> = BTreeSet::new();
    for change in &changes {
        let Some(previous) = &change.previous else {
            continue;
        };
        if change.path_only.is_some() {
            continue;
        }
        if !filter.removed_file(&previous.path, previous.file_type, previous.role) {
            continue;
        }
        for symbol in previous.symbols.iter().filter(|symbol| !symbol.matched) {
            if !filter.removed_symbol(symbol.key.kind, symbol.flags)
                || (symbol.ambiguous && filter.exact)
            {
                continue;
            }
            removed.push(RevisionLocation {
                name: symbol.key.parts.join("."),
                path: &previous.path,
                line: symbol.line,
                ambiguous: symbol.ambiguous,
            });
            if !symbol.ambiguous
                && let Some(name) = symbol.key.parts.last()
            {
                removed_names.insert(name.to_owned());
            }
        }
    }
    removed.sort_by(|a, b| {
        a.path
            .cmp(b.path)
            .then(a.name.cmp(&b.name))
            .then(a.line.cmp(&b.line))
    });
    let mut moved = Vec::new();
    for &(old_file, old_symbol, new_file, new_symbol) in &moves {
        let (Some(previous), Some(current)) =
            (&changes[old_file].previous, &changes[new_file].current)
        else {
            continue;
        };
        if !filter.removed_file(&previous.path, previous.file_type, previous.role) {
            continue;
        }
        let old = &previous.symbols[old_symbol];
        let new = &current.symbols[new_symbol];
        if !filter.removed_symbol(old.key.kind, old.flags) {
            continue;
        }
        let current_node =
            index.derived.files()[current.file as usize].first_symbol + new_symbol as u32;
        if !index
            .derived
            .symbol_at(current_node as usize)
            .is_some_and(|symbol| filter.symbol(index, symbol))
        {
            if !filter.exact {
                removed.push(RevisionLocation {
                    name: old.key.parts.join("."),
                    path: &previous.path,
                    line: old.line,
                    ambiguous: false,
                });
                if let Some(name) = old.key.parts.last() {
                    removed_names.insert(name.to_owned());
                }
            }
            continue;
        }
        if !filter.exact
            && !same_scope(previous, current)
            && let Some(name) = old.key.parts.last()
        {
            removed_names.insert(name.to_owned());
        }
        if filter.exact {
            continue;
        }
        moved.push(Move {
            previous: RevisionLocation {
                name: old.key.parts.join("."),
                path: &previous.path,
                line: old.line,
                ambiguous: false,
            },
            path: &current.path,
            line: new.line,
            signature_changed: matches!(
                index.node(index.derived.files()[current.file as usize].first_symbol + new_symbol as u32),
                Node::Symbol(symbol) if symbol.exported != 0
            ) && old.signature.as_ref().zip(new.signature.as_ref())
                .is_some_and(|(before, after)| before != after),
        });
    }
    let (gone_fields, readers) = if filter.exact {
        (Vec::new(), Vec::new())
    } else {
        left::removed_fields(index, filter, options.root, &changes)
    };
    for field in &gone_fields {
        removed.push(RevisionLocation {
            name: field.name.clone(),
            path: &field.path,
            line: field.line,
            ambiguous: false,
        });
    }
    let mut survivors = Vec::new();
    let mut documents = Vec::new();
    if !filter.exact {
        let (code, text) = surviving_references(index, filter, options.store, &removed_names)?;
        survivors = code;
        documents = text;
    }
    let settings = left::settings(index, filter, options.root, &changes);
    let releases = if filter.exact {
        Vec::new()
    } else {
        left::lost_releases(options.root, filter, index, &changes)
    };
    let mut incomplete = Vec::new();
    let mut path_only = BTreeMap::new();
    for change in &changes {
        if let Some(side) = change.path_only {
            path_only.insert(change.diff.path.clone(), side);
        }
        if let Some(previous) = &change.previous
            && previous.incomplete
        {
            incomplete.push((previous.path.as_str(), "revision"));
        }
        if let Some(current) = &change.current
            && current.incomplete
        {
            incomplete.push((current.path.as_str(), "current"));
        }
    }
    let path_only: Vec<_> = path_only.into_iter().collect();
    let mut left_copies = left_copies(index, options.root, &changes);
    left_copies.retain(|&copy| filter.includes(index, copy));
    Ok(render(
        index,
        filter,
        &targets,
        Some(DiffOutput {
            removed: &removed,
            moved: &moved,
            survivors: &survivors,
            incomplete: &incomplete,
            path_only: &path_only,
            left_copies: &left_copies,
            settings: &settings,
            documents: &documents,
            readers: &readers,
            releases: &releases,
        }),
        options,
    ))
}

/// Copies of a declaration that the diff changed and its copies kept. A declaration that is gone
/// from its file was merged or moved, so what remains of it is meant to stay.
fn left_copies(index: &Index, root: &Path, changes: &[Change]) -> Vec<u32> {
    let mut changed: Vec<copies::Code> = Vec::new();
    for change in changes {
        let (Some(previous), Some(current)) = (&change.previous, &change.current) else {
            continue;
        };
        let Ok(content) = read_source(&root.join(&current.path)) else {
            continue;
        };
        let file = &index.derived.files()[current.file as usize];
        let present: Vec<(&str, SymKind, Option<u128>)> = (file.first_symbol
            ..file.first_symbol + file.symbol_count)
            .filter_map(|node| index.derived.symbol_at(node as usize))
            .map(|symbol| {
                let kind = symbol.kind();
                let code = copies::fingerprint(&content, kind, symbol.line, symbol.end_line);
                (index.string(symbol.name), kind, code)
            })
            .collect();
        changed.extend(previous.codes.iter().filter_map(|(name, kind, code)| {
            let mut same = present.iter().filter(|it| it.0 == name && it.1 == *kind);
            let kept = same.clone().any(|it| it.2 == Some(*code));
            (same.next().is_some() && !kept).then(|| (name.clone(), *kind, *code))
        }));
    }
    if changed.is_empty() {
        return Vec::new();
    }
    copies::with_code(index, root, &changed)
}

/// Reference kinds through which code depends on a definition.
const DEPENDING_REFS: [RefKind; 6] = [
    RefKind::Call,
    RefKind::Type,
    RefKind::Inherit,
    RefKind::Implement,
    RefKind::Value,
    RefKind::ImplementLiteral,
];

/// Current symbols (or files) that still name a removed definition and whose reference resolves
/// to no current symbol of that name: the dependents the refreshed graph can no longer show.
/// Name-based, hence inferred. Reads fact shards only when something was removed.
fn surviving_references(
    index: &Index,
    filter: &Filter,
    store: &crate::infra::store::Store,
    names: &BTreeSet<String>,
) -> Result<(Vec<Survivor>, Vec<Survivor>), AppError> {
    if names.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    // A document names a definition only while no other one has the name.
    let known: BTreeSet<&str> = index
        .derived
        .symbols_iter()
        .map(|symbol| index.string(symbol.name))
        .collect();
    let mut documents: Vec<Survivor> = Vec::new();
    let records = store
        .read_files()
        .map_err(|error| AppError::Invalid(format!("cannot read index file records: {error}")))?;
    let mut expected: Vec<Vec<&CorpusRecord>> = (0..crate::infra::store::SHARDS)
        .map(|_| Vec::new())
        .collect();
    for record in records.iter().filter(|record| record.role.is_extracted()) {
        expected[crate::infra::store::shard_of(&record.path)].push(record);
    }
    let positions: HashMap<&str, usize> = index
        .derived
        .files()
        .iter()
        .enumerate()
        .map(|(position, file)| (index.string(file.path), position))
        .collect();
    // A request by path names no symbol: `fetch("/users/1")` asked for `GET /users/{id}`.
    let gone: Vec<left::Route> = names
        .iter()
        .filter_map(|name| left::Route::read(name))
        .collect();
    let present = if gone.is_empty() {
        Vec::new()
    } else {
        left::routes(index)
    };
    let asks = |reference: &crate::domain::facts::Ref| {
        gone.iter().any(|route| route.answers(reference))
            && !present.iter().any(|route| route.answers(reference))
    };
    let mut found: BTreeMap<u32, (u32, String)> = BTreeMap::new();
    for (shard, expected_files) in expected.iter().enumerate() {
        if expected_files.is_empty() {
            continue;
        }
        let files = store.read_shard(shard).map_err(|error| {
            AppError::RecoverFacts(format!(
                "fact shard {shard:02} cannot be read ({error}); run 'silphscope index'"
            ))
        })?;
        if files.len() != expected_files.len()
            || files
                .iter()
                .zip(expected_files)
                .any(|((path, content_hash, _), record)| {
                    path != &record.path || *content_hash != record.hash
                })
        {
            return Err(AppError::RecoverFacts(format!(
                "fact shard {shard:02} does not match indexed sources; run 'silphscope index'"
            )));
        }
        for (path, _, facts) in &files {
            let Some(&position) = positions.get(path.as_str()) else {
                return Err(AppError::RecoverFacts(format!(
                    "fact shard {shard:02} references a file missing from derived data; run 'silphscope index'"
                )));
            };
            let record = &index.derived.files()[position];
            for reference in &facts.refs {
                if reference.kind == RefKind::Mention
                    && let Some(name) = reference.name.as_str().rsplit(['.', ':']).next()
                    && names.contains(name)
                    && !known.contains(name)
                {
                    let file = index.symbol_count() + position as u32;
                    if filter.includes(index, file) {
                        documents.push(Survivor {
                            node: file,
                            line: reference.line,
                            name: reference.name.to_string(),
                        });
                    }
                    continue;
                }
                if !DEPENDING_REFS.contains(&reference.kind)
                    || !names.contains(reference.name.as_str()) && !asks(reference)
                {
                    continue;
                }
                let node = reference
                    .scope
                    .map_or(index.symbol_count() + position as u32, |scope| {
                        record.first_symbol + scope
                    });
                let resolved = index.derived.outgoing(node).iter().any(|edge| {
                    edge.line == reference.line
                        && index.label(edge.node).rsplit(['.', ':']).next()
                            == Some(reference.name.as_str())
                });
                if !resolved && filter.includes(index, node) {
                    let first = (reference.line, reference.name.to_string());
                    let known = found.entry(node).or_insert_with(|| first.clone());
                    if first < *known {
                        *known = first;
                    }
                }
            }
        }
    }
    let survivors = found.into_iter();
    documents.sort_by(|a, b| {
        index
            .path_of(a.node)
            .cmp(index.path_of(b.node))
            .then(a.line.cmp(&b.line))
    });
    Ok((
        survivors
            .map(|(node, (line, name))| Survivor { node, line, name })
            .collect(),
        documents,
    ))
}

/// Symbols whose range intersects a changed range; an enclosing symbol is dropped when one of
/// its children is hit.
fn innermost_hits(
    index: &Index,
    filter: &Filter,
    symbols: &[u32],
    ranges: &[(u32, u32)],
) -> Vec<u32> {
    let hit: Vec<u32> = symbols
        .iter()
        .copied()
        .filter(|&s| {
            index.derived.symbol_at(s as usize).is_some_and(|symbol| {
                filter.symbol(index, symbol)
                    && symbol.kind() != SymKind::Mod
                    && ranges
                        .iter()
                        .any(|&(start, end)| symbol.line <= end && start <= symbol.end_line)
            })
        })
        .collect();
    hit.iter()
        .copied()
        .filter(|&s| {
            !hit.iter().any(|&other| {
                other != s
                    && index
                        .derived
                        .symbol_at(other as usize)
                        .is_some_and(|symbol| symbol.parent == s)
            })
        })
        .collect()
}

fn definitions(facts: &Facts, identities: &[Option<String>]) -> Option<Vec<Definition>> {
    facts
        .symbols
        .iter()
        .enumerate()
        .map(|(index, symbol)| {
            let mut parents = Vec::new();
            let mut current = symbol.parent;
            let mut remaining = facts.symbols.len();
            while let Some(parent) = current {
                if remaining == 0 {
                    return None;
                }
                remaining -= 1;
                let enclosing = facts.symbols.get(parent as usize)?;
                parents.push(enclosing.name.as_ref());
                current = enclosing.parent;
                if current.is_none_or(|parent| !facts.symbols[parent as usize].kind().is_type())
                    && enclosing.kind() == SymKind::Method
                    && !enclosing.owner.is_empty()
                {
                    parents.push(enclosing.owner.as_ref());
                }
            }
            if !symbol.owner.is_empty() && parents.first() != Some(&symbol.owner.as_ref()) {
                parents.insert(0, &symbol.owner);
            }
            parents.reverse();
            parents.push(&symbol.name);
            Some(Definition {
                key: DefinitionKey {
                    kind: symbol.kind(),
                    parts: parents.into_iter().map(str::to_owned).collect(),
                },
                flags: symbol.flags,
                signature: identities.get(index).cloned().flatten(),
                interface_members: u32::try_from(index).ok().and_then(|index| {
                    facts
                        .source_identity(SourceIdentityKind::InterfaceMembers, index)
                        .map(str::to_owned)
                }),
                line: symbol.line,
                end: symbol.end_line,
                fields: facts
                    .fields
                    .iter()
                    .filter(|fields| fields.owner as usize == index)
                    .flat_map(|fields| {
                        fields
                            .names
                            .iter()
                            .map(crate::domain::facts::FieldName::token)
                    })
                    .collect(),
                matched: false,
                ambiguous: false,
                local: false,
                signature_changed: false,
            })
        })
        .collect()
}

fn revision_file(
    root: &Path,
    object: &str,
    size: u64,
    path: &str,
    file_type: Option<FileType>,
    keep_content: bool,
) -> Result<RevisionFile, AppError> {
    let content = git::blob(root, object).map_err(|error| {
        AppError::Invalid(format!("revision blob for '{path}' unavailable: {error}"))
    })?;
    if content.len() as u64 != size {
        return Err(AppError::Invalid(format!(
            "revision blob for '{path}' changed size during diff analysis"
        )));
    }
    let content = encoding::text_bytes(content);
    // A file deleted since REV has no current record; classify it from its REV content.
    let classification = crate::domain::role::classify(&crate::domain::role::FileFacts {
        path,
        size,
        content: Some(&content),
        cpp_sibling: false,
    });
    let file_type = file_type.or(classification.file_type);
    let record = CorpusRecord {
        path: path.to_owned(),
        size,
        mtime_ns: 0,
        identity: None,
        hash: 0,
        role: crate::domain::role::Role::Src,
        file_type,
    };
    let parsed = extract::extract_with_identities(&record, &content);
    let facts = parsed.facts;
    // Definitions of settings are facts of configuration files only.
    let defined = if classification.role == crate::domain::role::Role::Config {
        let record = CorpusRecord {
            role: classification.role,
            ..record
        };
        extract::extract_with_identities(&record, &content)
            .facts
            .env_defs
    } else {
        Vec::new()
    };
    let codes = facts.symbols.iter().filter_map(|symbol| {
        let kind = symbol.kind();
        let code = copies::fingerprint(&content, kind, symbol.line, symbol.end_line)?;
        Some((symbol.name.to_string(), kind, code))
    });
    Ok(RevisionFile {
        codes: codes.collect(),
        path: path.to_owned(),
        file_type,
        role: classification.role,
        settings: facts
            .envs
            .iter()
            .map(|env| env.name.to_string())
            .chain(defined.iter().map(|env| env.name.to_string()))
            .collect(),
        package: facts.package.clone(),
        symbols: definitions(&facts, &parsed.identities).ok_or_else(|| {
            AppError::Invalid(format!("invalid revision definitions in '{path}'"))
        })?,
        content: if keep_content { content } else { Vec::new() },
        incomplete: parsed.incomplete,
    })
}

fn revision_sizes(
    root: &Path,
    diffs: &[git::FileDiff],
    indexed_paths: &BTreeSet<&str>,
) -> Result<HashMap<String, u64>, AppError> {
    let mut sizes = HashMap::new();
    for diff in diffs {
        if !diff.deleted && !indexed_paths.contains(diff.path.as_str()) {
            continue;
        }
        let Some(object) = &diff.old_object else {
            continue;
        };
        if !diff.old_regular
            || crate::domain::role::is_sensitive(&diff.path)
            || sizes.contains_key(object)
        {
            continue;
        }
        let size = git::object_size(root, object).map_err(|error| {
            AppError::Invalid(format!(
                "revision blob metadata for '{}' unavailable: {error}",
                diff.path
            ))
        })?;
        sizes.insert(object.clone(), size);
    }
    Ok(sizes)
}

fn path_only_revision(diff: &git::FileDiff, revision_sizes: &HashMap<String, u64>) -> bool {
    let Some(object) = &diff.old_object else {
        return false;
    };
    !diff.old_regular
        || crate::domain::role::is_sensitive(&diff.path)
        || revision_sizes
            .get(object)
            .is_none_or(|&size| !crate::domain::role::needs_content(&diff.path, size))
}

fn path_only_current_paths(
    diffs: &[git::FileDiff],
    records: &[CorpusRecord],
    indexed_paths: &BTreeSet<&str>,
) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for diff in diffs {
        if diff.deleted || diff.untracked || !indexed_paths.contains(diff.path.as_str()) {
            continue;
        }
        let Ok(position) = records.binary_search_by(|record| record.path.cmp(&diff.path)) else {
            continue;
        };
        if !crate::domain::role::needs_content(&diff.path, records[position].size) {
            paths.insert(diff.path.clone());
        }
    }
    paths
}

/// Whether the index reads the file as lines of text.
fn has_lines(records: &[CorpusRecord], path: &str) -> bool {
    records
        .binary_search_by(|record| record.path.as_str().cmp(path))
        .is_ok_and(|position| {
            let record = &records[position];
            record.role.is_extracted()
                && record.role != crate::domain::role::Role::Asset
                && !record.file_type.is_some_and(FileType::is_binary_document)
        })
}

fn patch_paths(
    diffs: &[git::FileDiff],
    records: &[CorpusRecord],
    indexed_paths: &BTreeSet<&str>,
    revision_sizes: &HashMap<String, u64>,
) -> Vec<String> {
    let mut paths = BTreeSet::new();
    for diff in diffs {
        if diff.deleted || diff.untracked || !indexed_paths.contains(diff.path.as_str()) {
            continue;
        }
        let Ok(position) = records.binary_search_by(|record| record.path.cmp(&diff.path)) else {
            continue;
        };
        if !crate::domain::role::needs_content(&diff.path, records[position].size) {
            continue;
        }
        if let Some(object) = &diff.old_object {
            let Some(&revision_size) = revision_sizes.get(object) else {
                continue;
            };
            if !crate::domain::role::needs_content(&diff.path, revision_size) {
                continue;
            }
        }
        paths.insert(diff.path.clone());
    }
    paths.into_iter().collect()
}

fn collect_changes(
    index: &Index,
    store: &crate::infra::store::Store,
    root: &Path,
    diffs: Vec<git::FileDiff>,
    records: &[CorpusRecord],
    revision_sizes: &HashMap<String, u64>,
    path_only_current: &BTreeSet<String>,
) -> Result<Vec<Change>, AppError> {
    let mut shards = HashMap::new();
    let mut changes = Vec::new();
    for diff in diffs {
        let file = (!diff.deleted)
            .then(|| {
                index
                    .derived
                    .files()
                    .iter()
                    .position(|file| index.string(file.path) == diff.path)
            })
            .flatten();
        if !diff.deleted && file.is_none() {
            continue;
        }
        let current = if let Some(file) = file {
            let record = &index.derived.files()[file];
            let corpus_record = records
                .binary_search_by(|entry| entry.path.as_str().cmp(diff.path.as_str()))
                .ok()
                .and_then(|position| records.get(position))
                .ok_or_else(|| {
                    AppError::Invalid(format!("index file record missing for '{}'", diff.path))
                })?;
            if corpus_record.role != record.role() || corpus_record.file_type != record.file_type()
            {
                return Err(AppError::Invalid(format!(
                    "index file record disagrees for '{}'",
                    diff.path
                )));
            }
            let verify_empty = matches!(
                record.role(),
                crate::domain::role::Role::Src
                    | crate::domain::role::Role::Test
                    | crate::domain::role::Role::Gen
            ) && record.file_type().is_some_and(FileType::is_code);
            let source = if record.symbol_count > 0 || verify_empty {
                if !crate::domain::role::needs_content(&corpus_record.path, corpus_record.size) {
                    return Err(AppError::Invalid(format!(
                        "index file record disagrees for '{}'",
                        diff.path
                    )));
                }
                Some(corpus_record)
            } else {
                None
            };
            let facts = if record.symbol_count == 0 {
                None
            } else {
                let source = source.ok_or_else(|| {
                    AppError::Invalid(format!("index file record missing for '{}'", diff.path))
                })?;
                let shard = crate::infra::store::shard_of(&diff.path);
                if let std::collections::hash_map::Entry::Vacant(entry) = shards.entry(shard) {
                    let entries = store.read_shard(shard).map_err(|error| {
                        AppError::RecoverFacts(format!(
                            "cannot read index facts for '{}': {error}; run 'silphscope index'",
                            diff.path
                        ))
                    })?;
                    entry.insert(entries);
                }
                Some(
                    shards
                        .get(&shard)
                        .and_then(|entries: &Vec<(String, u128, Facts)>| {
                            entries.iter().find(|(path, content_hash, _)| {
                                path == &diff.path && *content_hash == source.hash
                            })
                        })
                        .map(|(_, _, facts)| facts)
                        .ok_or_else(|| {
                            AppError::RecoverFacts(format!(
                                "index facts for '{}' do not match the source; run 'silphscope index'",
                                diff.path
                            ))
                        })?,
                )
            };
            let (symbols, hash, incomplete) = if facts.is_some() || verify_empty {
                let source = source.ok_or_else(|| {
                    AppError::Invalid(format!("index file record missing for '{}'", diff.path))
                })?;
                let content = read_source(&root.join(&diff.path))
                    .map_err(AppError::io(format!("read source '{}'", diff.path)))?;
                if xxhash_rust::xxh3::xxh3_128(&content) != source.hash {
                    return Err(AppError::Invalid(format!(
                        "source changed during diff analysis: '{}'",
                        diff.path
                    )));
                }
                let parsed = extract::extract_with_identities(source, &content);
                let symbols = match facts {
                    Some(facts)
                        if parsed.facts.symbols == facts.symbols
                            && parsed.facts.package == facts.package =>
                    {
                        definitions(facts, &parsed.identities).ok_or_else(|| {
                            AppError::Invalid(format!("index facts disagree for '{}'", diff.path))
                        })?
                    }
                    None if parsed.facts.symbols.is_empty() => Vec::new(),
                    _ => {
                        return Err(AppError::Invalid(format!(
                            "index facts disagree for '{}'; run 'silphscope index'",
                            diff.path
                        )));
                    }
                };
                (symbols, Some(source.hash), parsed.incomplete)
            } else {
                (Vec::new(), None, false)
            };
            if symbols.len() != record.symbol_count as usize {
                return Err(AppError::Invalid(format!(
                    "index facts disagree for '{}'; run 'silphscope index'",
                    diff.path
                )));
            }
            if let Some(facts) = facts {
                for (offset, symbol) in facts.symbols.iter().enumerate() {
                    let derived = index
                        .derived
                        .symbol_at(record.first_symbol as usize + offset)
                        .ok_or_else(|| {
                            AppError::Invalid(format!(
                                "index facts disagree for '{}'; run 'silphscope index'",
                                diff.path
                            ))
                        })?;
                    let parent = match symbol.parent {
                        Some(parent) if (parent as usize) < facts.symbols.len() => {
                            record.first_symbol.checked_add(parent)
                        }
                        Some(_) => None,
                        None => Some(u32::MAX),
                    };
                    let special = symbol.kind() == SymKind::Heading
                        || (symbol.kind() == SymKind::Op && symbol.name.contains(' '));
                    // A registered address has the name of its routers in front.
                    let renamed = special && symbol.kind() == SymKind::Op;
                    if !renamed && index.string(derived.name) != &*symbol.name
                        || derived.kind() != symbol.kind()
                        || derived.line != symbol.line
                        || derived.end_line != symbol.end_line
                        || (!special && index.string(derived.signature) != &*symbol.signature)
                        || Some(derived.parent) != parent
                    {
                        return Err(AppError::Invalid(format!(
                            "index facts disagree for '{}'; run 'silphscope index'",
                            diff.path
                        )));
                    }
                }
            }
            Some(CurrentFile {
                file: file as u32,
                path: diff.path.clone(),
                size: corpus_record.size,
                file_type: record.file_type(),
                package: facts.and_then(|facts| facts.package.clone()),
                hash,
                symbols,
                incomplete,
            })
        } else {
            None
        };
        let old_size = diff
            .old_object
            .as_ref()
            .and_then(|object| revision_sizes.get(object))
            .copied();
        let old_path_only = path_only_revision(&diff, revision_sizes);
        let path_only = if old_path_only {
            Some("path-only revision")
        } else if path_only_current.contains(&diff.path) {
            Some("path-only current")
        } else {
            None
        };
        let previous = if diff.untracked || diff.old_object.is_none() || path_only.is_some() {
            None
        } else {
            Some(revision_file(
                root,
                diff.old_object.as_deref().ok_or_else(|| {
                    AppError::Invalid(format!(
                        "revision blob identity missing for '{}'",
                        diff.path
                    ))
                })?,
                old_size.ok_or_else(|| {
                    AppError::Invalid(format!("revision blob size missing for '{}'", diff.path))
                })?,
                &diff.path,
                current.as_ref().and_then(|file| file.file_type),
                // The code of both sides tells whether a function lost a release.
                diff.deleted
                    || current.as_ref().is_some_and(|file| {
                        matches!(
                            file.file_type,
                            Some(
                                FileType::Go
                                    | FileType::Python
                                    | FileType::TypeScript
                                    | FileType::JavaScript
                            )
                        )
                    }),
            )?)
        };
        if previous.is_some() || current.is_some() || path_only.is_some() {
            changes.push(Change {
                diff,
                previous,
                current,
                path_only,
            });
        }
    }
    Ok(changes)
}

fn match_local(previous: &mut [Definition], current: &mut [Definition]) {
    let mut groups: BTreeMap<DefinitionKey, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (index, old) in previous.iter().enumerate() {
        groups.entry(old.key.clone()).or_default().0.push(index);
    }
    for (index, new) in current.iter().enumerate() {
        groups.entry(new.key.clone()).or_default().1.push(index);
    }
    for (old_indices, new_indices) in groups.values() {
        for &old_index in old_indices {
            let Some(signature) = previous[old_index].signature.as_deref() else {
                continue;
            };
            let members = previous[old_index].interface_members.as_deref();
            if old_indices
                .iter()
                .filter(|&&index| {
                    previous[index].signature.as_deref() == Some(signature)
                        && previous[index].interface_members.as_deref() == members
                })
                .take(2)
                .count()
                != 1
            {
                continue;
            }
            let mut candidates = new_indices.iter().copied().filter(|&index| {
                current[index].signature.as_deref() == Some(signature)
                    && current[index].interface_members.as_deref() == members
            });
            let (Some(new_index), None) = (candidates.next(), candidates.next()) else {
                continue;
            };
            previous[old_index].matched = true;
            current[new_index].matched = true;
            current[new_index].local = true;
        }
        let old_left: Vec<usize> = old_indices
            .iter()
            .copied()
            .filter(|&index| !previous[index].matched)
            .collect();
        let new_left: Vec<usize> = new_indices
            .iter()
            .copied()
            .filter(|&index| !current[index].matched)
            .collect();
        if old_left.len() == 1 && new_left.len() == 1 {
            let changed = previous[old_left[0]]
                .signature
                .as_ref()
                .zip(current[new_left[0]].signature.as_ref())
                .map(|(old, new)| old != new);
            previous[old_left[0]].matched = true;
            let new = &mut current[new_left[0]];
            new.matched = true;
            new.local = true;
            new.signature_changed = changed == Some(true);
            new.ambiguous = changed.is_none();
        } else if old_left.len() == new_left.len()
            && old_left.iter().zip(&new_left).all(|(&old, &new)| {
                previous[old].signature.is_some()
                    && previous[old].signature == current[new].signature
                    && previous[old].interface_members == current[new].interface_members
            })
        {
            // Namesakes such as the `wrapper` of each decorator: as many as before, in one order.
            for (old, new) in old_left.into_iter().zip(new_left) {
                previous[old].matched = true;
                current[new].matched = true;
                current[new].local = true;
            }
        } else if !old_left.is_empty() && !new_left.is_empty() {
            for index in old_left {
                previous[index].ambiguous = true;
            }
            for index in new_left {
                current[index].ambiguous = true;
            }
        }
    }
}

fn same_scope(previous: &RevisionFile, current: &CurrentFile) -> bool {
    if previous.file_type != current.file_type
        || previous.package.is_none()
        || previous.package != current.package
    {
        return false;
    }
    matches!(
        previous.file_type,
        Some(
            FileType::Go
                | FileType::Java
                | FileType::Kotlin
                | FileType::Scala
                | FileType::Groovy
                | FileType::CSharp
                | FileType::VbNet
                | FileType::Php
        )
    ) && crate::resolve::modules::parent_dir(&previous.path)
        == crate::resolve::modules::parent_dir(&current.path)
}

fn uncertain_scope(previous: &RevisionFile, current: &CurrentFile) -> bool {
    previous.file_type == current.file_type
        && previous.package.is_some()
        && previous.package == current.package
        && matches!(
            previous.file_type,
            Some(
                FileType::Java
                    | FileType::Kotlin
                    | FileType::Scala
                    | FileType::Groovy
                    | FileType::CSharp
                    | FileType::VbNet
                    | FileType::Php
            )
        )
        && crate::resolve::modules::parent_dir(&previous.path)
            != crate::resolve::modules::parent_dir(&current.path)
}

fn similar_content(previous: &[u8], current: &[u8]) -> bool {
    let largest = previous.len().max(current.len());
    if largest < 32 {
        return false;
    }
    let shared = previous
        .split(|&byte| byte == b'\n')
        .zip(current.split(|&byte| byte == b'\n'))
        .filter(|(old, new)| old.len() > 2 && old == new)
        .fold(0usize, |sum, (line, _)| sum.saturating_add(line.len() + 1));
    shared.saturating_mul(4) >= largest.saturating_mul(3)
}

fn file_scoped(file_type: Option<FileType>) -> bool {
    matches!(
        file_type,
        Some(
            FileType::TypeScript
                | FileType::JavaScript
                | FileType::Vue
                | FileType::Svelte
                | FileType::Astro
                | FileType::Python
                | FileType::Rust
                | FileType::Bash
                | FileType::C
                | FileType::Cpp
                | FileType::ObjC
                | FileType::Elixir
                | FileType::Erlang
                | FileType::Lua
                | FileType::Zig
                | FileType::Julia
                | FileType::OCaml
                | FileType::Fortran
                | FileType::Pascal
                | FileType::Lisp
                | FileType::Solidity
                | FileType::PowerShell
                | FileType::Robot
                | FileType::Dart
        )
    )
}

fn match_moves(
    changes: &mut [Change],
    root: &Path,
    rev: &str,
) -> Result<Vec<(usize, usize, usize, usize)>, AppError> {
    let mut candidates = Vec::new();
    let mut uncertain = Vec::new();
    let mut content = HashMap::new();
    let mut comparisons = HashMap::new();
    let has_deletion = changes
        .iter()
        .any(|change| change.diff.deleted && change.previous.is_some());
    let has_addition = changes
        .iter()
        .any(|change| change.diff.old_object.is_none() && change.current.is_some());
    let mut rename_paths = BTreeSet::new();
    for change in changes.iter() {
        let is_deleted_candidate = change.diff.deleted && change.previous.is_some();
        let is_added_candidate = !change.diff.deleted
            && change.diff.old_object.is_none()
            && change.current.as_ref().is_some_and(|current| {
                crate::domain::role::needs_content(&current.path, current.size)
            });
        if is_deleted_candidate || is_added_candidate {
            rename_paths.insert(change.diff.path.clone());
        }
    }
    let renames = if has_deletion && has_addition {
        git::renames(root, rev, &rename_paths.into_iter().collect::<Vec<_>>()).ok_or_else(|| {
            AppError::Invalid(format!("git rename detection against '{rev}' unavailable"))
        })?
    } else {
        Vec::new()
    };
    let rename_pairs: std::collections::HashSet<(&str, &str)> = renames
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_str()))
        .collect();
    let mut by_key: BTreeMap<DefinitionKey, Vec<(usize, usize)>> = BTreeMap::new();
    for (file, change) in changes.iter().enumerate() {
        if let Some(current) = &change.current {
            for (symbol, definition) in current
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, definition)| !definition.matched && !definition.ambiguous)
            {
                by_key
                    .entry(definition.key.clone())
                    .or_default()
                    .push((file, symbol));
            }
        }
    }
    for (old_file, change) in changes.iter().enumerate() {
        let Some(previous) = &change.previous else {
            continue;
        };
        for (old_symbol, old) in previous
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| !symbol.matched && !symbol.ambiguous)
        {
            let Some(matches) = by_key.get(&old.key) else {
                continue;
            };
            for &(new_file, new_symbol) in matches {
                let next = &changes[new_file];
                let Some(current) = &next.current else {
                    continue;
                };
                if previous.path == current.path || previous.file_type != current.file_type {
                    continue;
                }
                let new = &current.symbols[new_symbol];
                let renamed =
                    rename_pairs.contains(&(previous.path.as_str(), current.path.as_str()));
                let possible = file_scoped(previous.file_type)
                    && change.diff.deleted
                    && next.diff.old_object.is_none()
                    && old
                        .signature
                        .as_ref()
                        .zip(new.signature.as_ref())
                        .is_some_and(|(old, new)| old == new);
                let (identical, similar) = if !renamed
                    && !same_scope(previous, current)
                    && change.diff.deleted
                    && next.diff.old_object.is_none()
                {
                    let pair = (old_file, new_file);
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        comparisons.entry(pair)
                    {
                        let bytes = match content.entry(current.path.clone()) {
                            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                let bytes = read_source(&root.join(&current.path)).map_err(
                                    AppError::io(format!("cannot read '{}'", current.path)),
                                )?;
                                if Some(xxhash_rust::xxh3::xxh3_128(&bytes)) != current.hash {
                                    return Err(AppError::Invalid(format!(
                                        "source changed during diff analysis: '{}'",
                                        current.path
                                    )));
                                }
                                entry.insert(bytes)
                            }
                        };
                        let equal = *bytes == previous.content;
                        entry.insert((equal, !equal && similar_content(&previous.content, bytes)));
                    }
                    comparisons
                        .get(&pair)
                        .map_or((false, false), |&(equal, similar)| {
                            (equal, possible && similar)
                        })
                } else {
                    (false, false)
                };
                if same_scope(previous, current) || renamed || identical || similar {
                    candidates.push((old_file, old_symbol, new_file, new_symbol));
                } else if uncertain_scope(previous, current) || possible {
                    uncertain.push((old_file, old_symbol, new_file, new_symbol));
                }
            }
        }
    }
    let mut old_counts = HashMap::new();
    let mut new_counts = HashMap::new();
    for &(old_file, old_symbol, new_file, new_symbol) in &candidates {
        *old_counts.entry((old_file, old_symbol)).or_insert(0usize) += 1;
        *new_counts.entry((new_file, new_symbol)).or_insert(0usize) += 1;
    }
    let mut moves = Vec::new();
    for &(old_file, old_symbol, new_file, new_symbol) in &candidates {
        let unique_old = old_counts.get(&(old_file, old_symbol)) == Some(&1);
        let unique_new = new_counts.get(&(new_file, new_symbol)) == Some(&1);
        if let Some(previous) = &mut changes[old_file].previous {
            if unique_old && unique_new {
                previous.symbols[old_symbol].matched = true;
            } else {
                previous.symbols[old_symbol].ambiguous = true;
            }
        }
        if let Some(current) = &mut changes[new_file].current {
            if unique_old && unique_new {
                current.symbols[new_symbol].matched = true;
            } else {
                current.symbols[new_symbol].ambiguous = true;
            }
        }
        if unique_old && unique_new {
            moves.push((old_file, old_symbol, new_file, new_symbol));
        }
    }
    for (old_file, old_symbol, new_file, new_symbol) in uncertain {
        let old_matched = changes[old_file]
            .previous
            .as_ref()
            .is_some_and(|file| file.symbols[old_symbol].matched);
        let new_matched = changes[new_file]
            .current
            .as_ref()
            .is_some_and(|file| file.symbols[new_symbol].matched);
        if old_matched || new_matched {
            continue;
        }
        if let Some(previous) = &mut changes[old_file].previous {
            previous.symbols[old_symbol].ambiguous = true;
        }
        if let Some(current) = &mut changes[new_file].current {
            current.symbols[new_symbol].ambiguous = true;
        }
    }
    Ok(moves)
}

fn changed_targets(index: &Index, filter: &Filter, changes: &[Change]) -> Vec<Target> {
    let mut targets = Vec::new();
    for change in changes {
        let Some(current) = &change.current else {
            continue;
        };
        if current.incomplete || change.path_only.is_some() {
            continue;
        }
        let record = &index.derived.files()[current.file as usize];
        if !filter.file(index, record) {
            continue;
        }
        let symbols: Vec<u32> =
            (record.first_symbol..record.first_symbol + record.symbol_count).collect();
        let file_node = index.symbol_count() + current.file;
        if change.diff.old_object.is_none() {
            let seeds: Vec<u32> = symbols
                .iter()
                .copied()
                .filter(|&node| {
                    index
                        .derived
                        .symbol_at(node as usize)
                        .is_some_and(|symbol| filter.symbol(index, symbol))
                })
                .collect();
            targets.push(Target {
                node: file_node,
                note: format!("new {}", seeds.len()),
                seeds,
            });
            continue;
        }
        let hit = innermost_hits(index, filter, &symbols, &change.diff.ranges);
        for &node in &hit {
            // The index has more: Ruby methods that a constant of another file names.
            let Some(definition) = current.symbols.get((node - record.first_symbol) as usize)
            else {
                continue;
            };
            let note = if definition.ambiguous && filter.exact {
                ""
            } else if definition.ambiguous {
                "uncertain"
            } else if !definition.local {
                "new"
            } else if definition.signature_changed
                && matches!(index.node(node), Node::Symbol(symbol) if symbol.exported != 0)
            {
                SIGNATURE
            } else {
                ""
            };
            targets.push(Target {
                node,
                note: note.to_owned(),
                seeds: Vec::new(),
            });
        }
        if hit.is_empty() {
            targets.push(Target {
                node: file_node,
                note: String::new(),
                seeds: Vec::new(),
            });
        }
    }
    targets
}

fn render(
    index: &Index,
    filter: &Filter,
    targets: &[Target],
    diff: Option<DiffOutput<'_>>,
    options: &ImpactOptions,
) -> String {
    let revision = diff.is_some();
    let diff = diff.unwrap_or_default();
    let DiffOutput {
        survivors,
        incomplete,
        ..
    } = diff;
    let mut writer = Writer::new(options.json, options.budget);
    writer.read_sources(options.root);
    let cap = |lines: usize| if options.all { usize::MAX } else { lines };
    let run_lines_cap = cap(RUN_LINES);
    let incomplete_current: BTreeSet<&str> = incomplete
        .iter()
        .filter_map(|(path, side)| (*side == "current").then_some(*path))
        .collect();
    let target_nodes: BTreeSet<u32> = targets
        .iter()
        .flat_map(|target| std::iter::once(target.node).chain(target.seeds.iter().copied()))
        .flat_map(|node| index.derived.interface_parts(node))
        .collect();
    // Reverse BFS over dependent edges, ordered by depth, then rank. A dependent is exact only
    // when some shortest chain to a target consists of exact edges; within one depth an exact
    // chain wins over an inferred one found earlier.
    let mut depth_of: HashMap<u32, usize> = target_nodes.iter().map(|&node| (node, 0)).collect();
    let mut exact_of: HashMap<u32, bool> = target_nodes.iter().map(|&node| (node, true)).collect();
    let mut frontier: Vec<u32> = target_nodes.iter().copied().collect();
    let mut affected: Vec<(usize, u32, bool)> = Vec::new();
    // The relation that brought a dependent here: what it uses, and where.
    let mut reason: HashMap<u32, Reason> = HashMap::new();
    // Further changed nodes that a direct dependent uses, with the line.
    let mut also: HashMap<u32, Vec<(u32, EdgeRecord, bool)>> = HashMap::new();
    let mut tests: BTreeMap<u32, bool> = BTreeMap::new();
    // What a test calls of the change itself.
    let mut direct: BTreeMap<u32, Vec<(u32, EdgeRecord)>> = BTreeMap::new();
    let mut generated: BTreeSet<u32> = BTreeSet::new();
    for depth in 1..=options.depth.max(1) {
        let mut layer = Vec::new();
        // Surviving references to removed definitions are inferred direct dependents.
        if depth == 1 {
            for survivor in survivors.iter().chain(diff.readers) {
                let node = survivor.node;
                if incomplete_current.contains(index.path_of(node)) {
                    continue;
                }
                if let std::collections::hash_map::Entry::Vacant(slot) = depth_of.entry(node) {
                    slot.insert(1);
                    exact_of.insert(node, false);
                    reason.insert(node, Reason::Removed(survivor));
                    layer.push(node);
                }
            }
        }
        // What uses generated code depends on what that was made from: nobody edits it, so it is
        // no step and no line of its own.
        let mut open = std::mem::take(&mut frontier);
        let mut next_open = 0;
        while let Some(&node) = open.get(next_open) {
            next_open += 1;
            let chain_exact = exact_of[&node];
            // `authConfig.registerFn` that nobody calls by name: whoever gets the object may.
            if let Some(object) = passed_object(index, node)
                && let std::collections::hash_map::Entry::Vacant(slot) = depth_of.entry(object)
            {
                slot.insert(depth);
                exact_of.insert(object, false);
                layer.push(object);
            }
            let created = creation::of(index, node);
            let mut runs: Vec<(EdgeRecord, bool)> = index
                .derived
                .incoming(node)
                .iter()
                .map(|&edge| (edge, true))
                .collect();
            if let Some(creation) = created {
                for class in creation.classes {
                    let edges = index.derived.incoming(class).iter();
                    runs.extend(
                        edges
                            .filter(|edge| creation::CREATING.contains(&edge.kind()))
                            .map(|&edge| (edge, creation.only)),
                    );
                }
                runs.extend(creation.chained.into_iter().map(|constructor| {
                    let edge = EdgeRecord {
                        node: constructor,
                        line: index.line_of(constructor),
                        kind: EdgeKind::Calls as u8,
                        confidence: crate::domain::graph::Confidence::Exact as u8,
                        position: 0,
                    };
                    (edge, creation.only)
                }));
            }
            for (edge, only) in &runs {
                let chain_exact = chain_exact && *only;
                if incomplete_current.contains(index.path_of(edge.node)) {
                    continue;
                }
                if edge.kind() == EdgeKind::Tests {
                    if filter.edge(edge) && filter.includes(index, edge.node) {
                        let exact = chain_exact && edge.is_exact();
                        if !filter.exact || exact {
                            if depth == 1 {
                                direct.entry(edge.node).or_default().push((node, *edge));
                            }
                            tests
                                .entry(edge.node)
                                .and_modify(|previous| *previous |= exact)
                                .or_insert(exact);
                        }
                    }
                    continue;
                }
                if !AFFECTING.contains(&edge.kind()) || !filter.edge(edge) {
                    continue;
                }
                let exact = chain_exact && edge.is_exact();
                match depth_of.get(&edge.node) {
                    Some(&seen) if seen < depth => {}
                    Some(_) => {
                        let mut other = (node, *edge, exact);
                        if exact && exact_of.insert(edge.node, true) == Some(false) {
                            let now = Reason::Edge(node, *edge);
                            if let Some(Reason::Edge(before, edge)) = reason.insert(edge.node, now)
                            {
                                other = (before, edge, false);
                            }
                        }
                        let known = match reason.get(&edge.node) {
                            Some(Reason::Edge(used, _)) => Some(*used),
                            _ => None,
                        };
                        if depth == 1 && known != Some(other.0) {
                            also.entry(edge.node).or_default().push(other);
                        }
                    }
                    None => {
                        depth_of.insert(edge.node, depth);
                        exact_of.insert(edge.node, exact);
                        reason.insert(edge.node, Reason::Edge(node, *edge));
                        let file = index.file_of(edge.node);
                        if file.role() == Role::Gen && !target_nodes.contains(&edge.node) {
                            generated.insert(index.file_index_of(edge.node));
                            open.push(edge.node);
                        } else {
                            layer.push(edge.node);
                        }
                    }
                }
            }
        }
        let mut next = Vec::new();
        for node in layer {
            if is_test(index, node) {
                let exact = exact_of[&node];
                if filter.includes(index, node) && (!filter.exact || exact) {
                    tests
                        .entry(node)
                        .and_modify(|previous| *previous |= exact)
                        .or_insert(exact);
                }
                continue;
            }
            if filter.node(index, node) {
                affected.push((depth, node, exact_of[&node]));
            }
            next.push(node);
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    // Whoever imports a named file depends on it, whatever it uses of it. A file whose use is
    // already listed is not repeated.
    let mut listed: HashSet<u32> = affected
        .iter()
        .map(|&(_, node, _)| node)
        .chain(tests.keys().copied())
        .map(|node| index.file_index_of(node))
        .collect();
    for target in targets
        .iter()
        .filter(|target| matches!(index.node(target.node), Node::File(_)))
    {
        for edge in index.derived.incoming(target.node) {
            if edge.kind() != EdgeKind::Imports
                || !filter.edge(edge)
                || target_nodes.contains(&edge.node)
                || !filter.includes(index, edge.node)
                || !listed.insert(index.file_index_of(edge.node))
            {
                continue;
            }
            if is_test(index, edge.node) {
                tests.insert(edge.node, edge.is_exact());
            } else {
                affected.push((1, edge.node, edge.is_exact()));
            }
        }
    }
    // A caller that no longer fits is what is left to do; it comes before those that only depend.
    let resigned: Vec<u32> = targets
        .iter()
        .filter(|target| target.note == SIGNATURE)
        .map(|target| target.node)
        .collect();
    let mut misfits = arguments::misfits(index, &mut writer, &resigned);
    for reader in diff.readers {
        misfits
            .entry(reader.node)
            .or_insert_with(|| (reader.line, format!("uses removed {}", reader.name)));
    }
    let rank = |node: u32| match index.node(node) {
        Node::Symbol(symbol) => symbol.rank,
        Node::File(_) => 0.0,
    };
    affected.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(misfits.contains_key(&b.1).cmp(&misfits.contains_key(&a.1)))
            .then(rank(b.1).total_cmp(&rank(a.1)))
            .then(a.1.cmp(&b.1))
    });
    // Reserve package-level commands before any notices, targets, dependents or tests.
    let commands = run_lines(index, &tests);
    let run_record = |command: &str| -> (String, String) {
        let text = format!("r {command}");
        let record = super::output::json_object(&[
            ("t", Value::Str("edge")),
            ("rel", Value::Str("run")),
            ("name", Value::Str(command)),
        ]);
        (text, record)
    };
    let run_size = |command: &str| -> usize {
        let (text, record) = run_record(command);
        if options.json {
            record.len()
        } else {
            super::output::escaped_text_len(&text) + 1
        }
    };
    let wanted: usize = commands
        .iter()
        .take(run_lines_cap)
        .map(|(_, compact)| run_size(compact))
        .sum();
    let reserved = writer.reserve(
        wanted.min(
            options
                .budget
                .saturating_mul(super::output::BYTES_PER_TOKEN)
                / 2,
        ),
    );
    write_changes(
        index,
        &mut writer,
        targets,
        diff,
        &misfits,
        cap(CHANGED_LINES),
    );
    for (path, release) in diff.releases {
        release.write(&mut writer, path);
    }
    for (name, path, line, read) in diff.settings {
        let (side, status) = if *read {
            ("read", "undefined")
        } else {
            ("defined", "unread")
        };
        writer.line(
            &format!("! {side} {name} {path}:{line} {status}"),
            &[
                ("t", Value::Str("note")),
                ("rel", Value::Str("drift")),
                ("name", Value::Str(name)),
                ("path", Value::Str(path)),
                ("line", Value::Int(u64::from(*line))),
                ("kind", Value::Str(side)),
                ("status", Value::Str(status)),
            ],
        );
    }
    let places = diff
        .left_copies
        .iter()
        .map(|&copy| super::place(index, copy));
    super::write_places(&mut writer, "copy not changed", places.collect(), 0);
    let texts = diff.documents.iter().map(|text| {
        let path = index.path_of(text.node);
        format!("{path}:{}({})", text.line, text.name)
    });
    super::write_places(&mut writer, "still named", texts.collect(), 0);
    if !target_nodes.is_empty() && affected.is_empty() {
        super::write_inbound_note(
            index,
            filter,
            &mut writer,
            target_nodes.iter().copied(),
            !tests.is_empty(),
        );
    }
    // Under which condition each direct caller gets to the one changed thing it calls.
    let calls: Vec<(u32, u32, EdgeRecord)> = affected
        .iter()
        .take(cap(AFFECTED_LINES))
        .filter(|(depth, node, _)| *depth == 1 && !also.contains_key(node))
        .filter_map(|(_, node, _)| match reason.get(node) {
            Some(Reason::Edge(used, edge)) if edge.kind() == EdgeKind::Calls => {
                Some((*node, *used, *edge))
            }
            _ => None,
        })
        .collect();
    let conditions =
        super::show::in_each_file(index, options.root, &calls, |reader, pair, edge| {
            super::show::condition_of_all(index, reader, pair, edge)
        });
    let mut conditions: HashMap<u32, String> = calls
        .iter()
        .zip(conditions)
        .filter_map(|((node, _, _), condition)| Some((*node, condition?)))
        .collect();
    for (shown, (depth, node, exact)) in affected.iter().enumerate() {
        if shown >= cap(AFFECTED_LINES) {
            more(&mut writer, affected.len() - shown, "affected");
            break;
        }
        let label = index.label(*node);
        let path = index.path_of(*node);
        let line = index.line_of(*node);
        let mark = if *exact { "" } else { "?" };
        let user = if label == path {
            format!("< {depth}")
        } else {
            format!("< {depth} {}", index.short_label(*node))
        };
        // `>47 if ready Store.Get`: the line that reaches the change or the dependent before it.
        let primary = reason.get(node);
        let mut why = primary.map(|reason| {
            let (used, edge) = match reason {
                Reason::Edge(used, edge) => (*used, edge),
                // The remark behind it names the field.
                Reason::Removed(gone) if misfits.contains_key(node) => {
                    return (gone.line, EdgeKind::Calls, None, None);
                }
                Reason::Removed(gone) => {
                    return (gone.line, EdgeKind::Calls, Some(gone.name.clone()), None);
                }
            };
            let when = conditions.remove(node);
            let named = *depth > 1 || target_nodes.len() > 1;
            let used = named.then(|| index.short_label(used).into_owned());
            (edge.line, edge.kind(), used, when)
        });
        let mut suffix = mark.to_owned();
        let has_call =
            matches!(primary, Some(Reason::Edge(_, edge)) if edge.kind() == EdgeKind::Calls);
        let current = (revision && *depth == 1 && (has_call || also.contains_key(node)))
            .then(|| go::Calls::read(index, &mut writer, *node))
            .flatten();
        if let Some((_, _, _, when)) = &mut why
            && let Some(Reason::Edge(used, edge)) = primary
            && let Some(role) = current
                .as_ref()
                .and_then(|calls| calls.usage(index, *used, edge))
        {
            *when = Some(match when.take() {
                Some(guard) => format!("{guard}, {role}"),
                None => role,
            });
        }
        let also_text: Vec<String>;
        let mut record = vec![
            ("t", Value::Str("edge")),
            ("rel", Value::Str("in")),
            ("name", Value::Str(&label)),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(line))),
            ("n", Value::Int(*depth as u64)),
            (
                "conf",
                Value::Str(if *exact { "exact" } else { "inferred" }),
            ),
        ];
        if let Some((site, kind, used, when)) = &why {
            suffix.push_str(&format!(" >{site}"));
            record.push(("site", Value::Int(u64::from(*site))));
            if *kind != EdgeKind::Calls {
                suffix.push_str(&format!(" {}", kind.id()));
            }
            record.push(("kind", Value::Str(kind.id())));
            if let Some(used) = used {
                suffix.push_str(&format!(" {used}"));
                record.push(("via", Value::Str(used)));
            }
            if let Some(when) = when {
                suffix.push_str(&format!(" {when}"));
                record.push(("when", Value::Str(when)));
            }
            let mut shown = BTreeSet::new();
            let mut others = Vec::new();
            let mut more = 0;
            for (other, edge, exact) in also.get(node).into_iter().flatten() {
                if !shown.insert(*other) {
                    continue;
                }
                if others.len() == MORE_CAUSES {
                    more += 1;
                    continue;
                }
                let mark = if *exact { "" } else { "?" };
                let mut detail = format!("{} {}{mark}", edge.line, index.short_label(*other));
                if let Some(role) = current
                    .as_ref()
                    .and_then(|calls| calls.usage(index, *other, edge))
                {
                    detail.push(' ');
                    detail.push_str(&role);
                }
                suffix.push_str(&format!(", >{detail}"));
                others.push(detail);
            }
            if more > 0 {
                suffix.push_str(&format!(" +{more}"));
            }
            also_text = others;
            if !also_text.is_empty() {
                record.push(("also", Value::Strings(&also_text)));
            }
        }
        if let Some((site, misfit)) = misfits.get(node) {
            suffix.push_str(&format!(" ! :{site} {misfit}"));
            record.push(("misfit", Value::Str(misfit)));
            record.push(("misfit_line", Value::Int(u64::from(*site))));
        }
        writer.location_line(&user, path, line, &suffix, &record);
    }
    if !generated.is_empty() {
        let files = generated.iter();
        let paths = files.map(|&file| index.string(index.derived.files()[file as usize].path));
        let first = paths.min().unwrap_or("");
        let more = match generated.len() - 1 {
            0 => String::new(),
            more => format!(" +{more}"),
        };
        writer.line(
            &format!("! generated from it: {first}{more}"),
            &[
                ("t", Value::Str("note")),
                ("name", Value::Str("generated")),
                ("path", Value::Str(first)),
                ("count", Value::Int(generated.len() as u64)),
            ],
        );
    }
    // The tests that check the change come first, then those that only need it to succeed, that
    // say nothing, and those that reach it through others.
    let calls: Vec<(u32, u32, EdgeRecord)> = tests
        .keys()
        .take(CHECKED_TESTS)
        .flat_map(|test| {
            let calls = direct.get(test).into_iter().flatten().take(CHECKED_CALLS);
            calls.map(|(used, edge)| (*test, *used, *edge))
        })
        .collect();
    let found = super::show::in_each_file(index, options.root, &calls, |reader, pair, edge| {
        super::show::check_of_all(index, reader, pair, edge)
    });
    let mut checks: HashMap<u32, Check> = HashMap::new();
    for ((test, _, _), check) in calls.iter().zip(found) {
        if let Some(check) = check {
            let best = checks.entry(*test).or_insert(check);
            *best = check.min(*best);
        }
    }
    let mut listed: Vec<(u8, u32, bool, Option<Check>)> = Vec::with_capacity(tests.len());
    for (&test, &exact) in &tests {
        let check = checks.get(&test).copied();
        let order = match check.map(|check| check.kind) {
            _ if misfits.contains_key(&test) => 0,
            Some(Kind::Result | Kind::Error | Kind::Receiver) => 0,
            Some(Kind::Success) => 1,
            None if direct.contains_key(&test) => 2,
            None => 3,
        };
        listed.push((order, test, exact, check));
    }
    listed.sort_by_key(|&(order, test, _, _)| (order, test));
    for (shown, (_, test, exact, check)) in listed.into_iter().enumerate() {
        if shown >= cap(TEST_LINES) {
            more(&mut writer, tests.len() - shown, "tests");
            break;
        }
        let label = index.label(test);
        let path = index.path_of(test);
        let line = index.line_of(test);
        let mark = if exact { "" } else { "?" };
        let name = if label == path {
            "t".to_owned()
        } else {
            format!("t {}", index.short_label(test))
        };
        let mut suffix = mark.to_owned();
        let mut record = vec![
            ("t", Value::Str("edge")),
            ("rel", Value::Str("test")),
            ("name", Value::Str(&label)),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(line))),
            ("conf", Value::Str(if exact { "exact" } else { "inferred" })),
        ];
        if let Some(check) = check {
            suffix.push_str(&format!(" {}:{}", check.kind.text(), check.line));
            record.push(("check", Value::Str(check.kind.id())));
            record.push(("check_line", Value::Int(u64::from(check.line))));
        }
        if let Some((site, misfit)) = misfits.get(&test) {
            suffix.push_str(&format!(" ! :{site} {misfit}"));
            record.push(("misfit", Value::Str(misfit)));
            record.push(("misfit_line", Value::Int(u64::from(*site))));
        }
        writer.location_line(&name, path, line, &suffix, &record);
    }
    for (path, shared, commits) in co_changed(index, filter, &target_nodes, options.history) {
        writer.line(
            &format!("c {path} {shared}/{commits}"),
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str("cochange")),
                ("path", Value::Str(&path)),
                ("count", Value::Int(u64::from(shared))),
                ("commits", Value::Int(u64::from(commits))),
                ("conf", Value::Str("inferred")),
            ],
        );
    }
    writer.release(reserved);
    let shown_commands = commands.len().min(run_lines_cap);
    for (shown, (precise, compact)) in commands.iter().enumerate() {
        if shown >= run_lines_cap {
            more(&mut writer, commands.len() - shown, "run commands");
            break;
        }
        // The precise command only while every later command still fits in its short form;
        // otherwise the package-level one; a command that fits in neither form is counted.
        let later: usize = commands[shown + 1..shown_commands]
            .iter()
            .map(|(_, compact)| run_size(compact))
            .sum();
        let command = if run_size(precise) + later <= writer.remaining() {
            precise
        } else {
            compact
        };
        writer.line(
            &format!("r {command}"),
            &[
                ("t", Value::Str("edge")),
                ("rel", Value::Str("run")),
                ("name", Value::Str(command)),
            ],
        );
    }
    writer.finish()
}

fn write_changes(
    index: &Index,
    writer: &mut Writer,
    targets: &[Target],
    diff: DiffOutput<'_>,
    misfits: &HashMap<u32, (u32, String)>,
    cap: usize,
) {
    let DiffOutput {
        removed,
        moved,
        incomplete,
        path_only,
        ..
    } = diff;
    let note_count = incomplete.len() + path_only.len();
    for shown in 0..note_count.min(cap) {
        let (path, message) = if shown < path_only.len() {
            let (path, name) = &path_only[shown];
            (path.as_str(), (*name).to_owned())
        } else {
            let (path, side) = incomplete[shown - path_only.len()];
            (path, format!("incomplete {side}"))
        };
        writer.line(
            &format!("! {message} {path}"),
            &[
                ("t", Value::Str("note")),
                ("name", Value::Str(&message)),
                ("path", Value::Str(path)),
            ],
        );
    }
    if note_count > cap {
        more(writer, note_count - cap, "diff notes");
    }
    // Code changes first; config, docs and other files after.
    let mut ordered: Vec<&Target> = targets.iter().collect();
    ordered.sort_by_key(|target| !matches!(index.node(target.node), Node::Symbol(_)));
    // `~ Store.Write src/store.cs:12,30,44`: overloads that stand together.
    let mut joined: HashMap<u32, Vec<u32>> = HashMap::new();
    if !writer.is_json() {
        let mut heads: HashMap<(String, u32), u32> = HashMap::new();
        ordered.retain(|target| {
            let named = matches!(index.node(target.node), Node::Symbol(_));
            if !named || !target.note.is_empty() || misfits.contains_key(&target.node) {
                return true;
            }
            let key = (
                index.label(target.node).into_owned(),
                index.file_index_of(target.node),
            );
            match heads.get(&key) {
                Some(&head) => {
                    joined
                        .entry(head)
                        .or_default()
                        .push(index.line_of(target.node));
                    false
                }
                None => {
                    heads.insert(key, target.node);
                    true
                }
            }
        });
    }
    for (shown, target) in ordered.iter().enumerate() {
        if shown >= cap {
            more(writer, ordered.len() - shown, "changed");
            break;
        }
        let label = index.label(target.node);
        let path = index.path_of(target.node);
        let line = index.line_of(target.node);
        let mut text = if label == path {
            format!("~ {path}:{line}")
        } else {
            format!("~ {} {path}:{line}", index.short_label(target.node))
        };
        for other in joined.get(&target.node).into_iter().flatten() {
            text.push_str(&format!(",{other}"));
        }
        if !target.note.is_empty() {
            text.push(' ');
            text.push_str(&target.note);
            if target.note == "uncertain" {
                text.push('?');
            }
        }
        let mut record = vec![
            ("t", Value::Str("sym")),
            ("rel", Value::Str("chg")),
            ("name", Value::Str(&label)),
            ("path", Value::Str(path)),
            ("line", Value::Int(u64::from(line))),
            ("kind", Value::Str(&target.note)),
            (
                "conf",
                Value::Str(if target.note == "uncertain" {
                    "inferred"
                } else {
                    ""
                }),
            ),
        ];
        // An edited caller can still pass the old arguments.
        if let Some((site, misfit)) = misfits.get(&target.node) {
            text.push_str(&format!(" ! :{site} {misfit}"));
            record.push(("misfit", Value::Str(misfit)));
            record.push(("misfit_line", Value::Int(u64::from(*site))));
        }
        writer.line(&text, &record);
    }
    for previous in removed {
        let kind = if previous.ambiguous {
            "uncertain"
        } else {
            "removed"
        };
        let marker = if previous.ambiguous { "?" } else { "" };
        writer.line(
            &format!(
                "~ {} {}:{} {kind}{marker}",
                previous.name, previous.path, previous.line
            ),
            &[
                ("t", Value::Str("sym")),
                ("rel", Value::Str("chg")),
                ("name", Value::Str(&previous.name)),
                ("path", Value::Str(previous.path)),
                ("line", Value::Int(u64::from(previous.line))),
                ("kind", Value::Str(kind)),
                (
                    "conf",
                    Value::Str(if previous.ambiguous { "inferred" } else { "" }),
                ),
            ],
        );
    }
    for movement in moved {
        let previous = &movement.previous;
        let signature = if movement.signature_changed {
            " sig?"
        } else {
            ""
        };
        writer.line(
            &format!(
                "~ {} {}:{} -> {}:{} moved?{signature}",
                previous.name, previous.path, previous.line, movement.path, movement.line,
            ),
            &[
                ("t", Value::Str("sym")),
                ("rel", Value::Str("chg")),
                ("name", Value::Str(&previous.name)),
                ("path", Value::Str(previous.path)),
                ("line", Value::Int(u64::from(previous.line))),
                ("kind", Value::Str("moved")),
                ("new_path", Value::Str(movement.path)),
                ("new_line", Value::Int(u64::from(movement.line))),
                ("conf", Value::Str("inferred")),
                (
                    "sig_change",
                    Value::Str(if movement.signature_changed {
                        "changed"
                    } else {
                        ""
                    }),
                ),
            ],
        );
    }
}

fn more(writer: &mut Writer, count: usize, what: &str) {
    if !writer.line(
        &format!("+{count} more {what}"),
        &[
            ("t", Value::Str("more")),
            ("name", Value::Str(what)),
            ("n", Value::Int(count as u64)),
        ],
    ) {
        writer.skip(count.saturating_sub(1));
    }
}

/// The object constant around a member without users of its own.
fn passed_object(index: &Index, node: u32) -> Option<u32> {
    let Node::Symbol(member) = index.node(node) else {
        return None;
    };
    let incoming = index.derived.incoming(node);
    let used = incoming.iter().any(|edge| AFFECTING.contains(&edge.kind()));
    if member.parent == u32::MAX || used {
        return None;
    }
    let Node::Symbol(object) = index.node(member.parent) else {
        return None;
    };
    matches!(object.kind(), SymKind::Const | SymKind::Var).then_some(member.parent)
}

fn is_test(index: &Index, node: u32) -> bool {
    match index.node(node) {
        Node::Symbol(symbol) => {
            let flags = symbol.flags;
            if index.file_of(node).file_type() == Some(FileType::Rust) {
                flags & (FLAG_TEST | FLAG_ENTRY) == FLAG_TEST | FLAG_ENTRY
            } else {
                flags & FLAG_TEST != 0
            }
        }
        Node::File(file) => file.role() == crate::domain::role::Role::Test,
    }
}

/// Quote one argument for the POSIX shell that consumes the rendered command.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn shell_arg(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'_' | b'-' | b'.' | b'/' | b':' | b'+' | b'@' | b'=' | b','
                )
        })
    {
        value.to_owned()
    } else {
        shell_quote(value)
    }
}

/// Pytest selectors are emitted only for top-level functions and one-level `Test*` classes.
/// Nested functions and non-collectable classes remain test facts without a run command.
fn python_selector(index: &Index, node: u32) -> Option<String> {
    let Node::Symbol(symbol) = index.node(node) else {
        return None;
    };
    let mut classes = Vec::new();
    let mut parent = symbol.parent;
    for _ in 0..index.derived.symbol_count() {
        if parent == u32::MAX {
            break;
        }
        let ancestor = index.derived.symbol_at(parent as usize)?;
        match ancestor.kind() {
            SymKind::Class => {
                let name = index.string(ancestor.name);
                if !name.starts_with("Test") {
                    return None;
                }
                classes.push(name.to_owned());
            }
            SymKind::Mod => {}
            _ => return None,
        }
        parent = ancestor.parent;
    }
    if parent != u32::MAX || classes.len() > 1 {
        return None;
    }
    classes.reverse();
    classes.push(index.string(symbol.name).to_owned());
    Some(classes.join("::"))
}

/// Go's test loader accepts Test or a non-lowercase suffix, and a single *T
/// parameter. TestMain(*M) is suite setup, while TestMain(*T) is a normal test.
fn go_test_entry(name: &str, signature: &str) -> bool {
    let Some(suffix) = name.strip_prefix("Test") else {
        return false;
    };
    if suffix.starts_with(char::is_lowercase) {
        return false;
    }
    let Some((_, params)) = signature.split_once('(') else {
        return false;
    };
    let Some(params) = params.strip_suffix(')') else {
        return false;
    };
    let Some((param, ty)) = params.trim_end_matches(',').split_once('*') else {
        return false;
    };
    !param.contains(',')
        && !ty.contains([',', '*', '(', ')'])
        && ty.rsplit('.').next().is_some_and(|tail| tail.trim() == "T")
}

/// Commands that run exactly the selected tests: Go per module/package, Cargo per manifest,
/// pytest per node ID, and supported project runners. Unsupported tests stay listed as `t` facts.
/// Run commands as (precise, package-level): the second is shorter and still correct, running
/// the whole package, crate, project or suite; it replaces the first when the budget is short.
pub(super) fn run_lines(index: &Index, tests: &BTreeMap<u32, bool>) -> Vec<(String, String)> {
    let mut go: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut rust: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut python: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // (build tool, project directory) -> test classes.
    let mut jvm: BTreeMap<(JvmBuild, String), BTreeSet<String>> = BTreeMap::new();
    // .NET project directory -> fully qualified test names.
    let mut dotnet: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // SwiftPM package directory -> test classes.
    let mut swift: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Runner prefix -> test file paths (RSpec, Minitest, ExUnit, Dart), PHPUnit test names.
    let mut by_path: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut phpunit: BTreeSet<String> = BTreeSet::new();
    let mut zig = false;
    // Sorted for the binary searches in `nearest`; derived files are segment-ordered.
    let mut paths: Vec<&str> = index
        .derived
        .files()
        .iter()
        .map(|file| index.string(file.path))
        .collect();
    paths.sort_unstable();
    for &test in tests.keys() {
        let path = index.path_of(test);
        let runner = if path.ends_with("_spec.rb") {
            Some("bundle exec rspec")
        } else if path.ends_with(".rb") {
            Some("bundle exec ruby -Itest")
        } else if path.ends_with(".exs") {
            Some("mix test")
        } else if path.ends_with(".dart") {
            Some("dart test")
        } else {
            None
        };
        if let Some(runner) = runner {
            by_path.entry(runner).or_default().insert(path.to_owned());
            continue;
        }
        if path.ends_with(".zig") {
            zig = true;
            continue;
        }
        if path.ends_with(".php")
            && let Node::Symbol(symbol) = index.node(test)
            && index.string(symbol.name).starts_with("test")
        {
            phpunit.insert(index.string(symbol.name).to_owned());
            continue;
        }
        let file_type = index.file_of(test).file_type();
        let Node::Symbol(symbol) = index.node(test) else {
            let dir = parent(path);
            match file_type {
                Some(FileType::Go) => {
                    let module = nearest(&paths, dir, "go.mod").unwrap_or_default();
                    let relative = dir
                        .strip_prefix(module.as_str())
                        .unwrap_or(dir)
                        .trim_start_matches('/');
                    go.entry((module, relative.to_owned())).or_default();
                }
                Some(FileType::Rust) => {
                    if let Some(directory) = nearest(&paths, dir, "Cargo.toml") {
                        let manifest = if directory.is_empty() {
                            "Cargo.toml".to_owned()
                        } else {
                            format!("{directory}/Cargo.toml")
                        };
                        rust.entry(manifest).or_default();
                    }
                }
                Some(FileType::Python) => {
                    python
                        .entry(path.to_owned())
                        .or_default()
                        .insert(String::new());
                }
                _ => {}
            }
            continue;
        };
        let path = index.path_of(test);
        let name = index.string(symbol.name).to_owned();
        match file_type {
            Some(FileType::Go)
                if symbol.kind() == SymKind::Fn
                    && path.ends_with("_test.go")
                    && go_test_entry(&name, index.string(symbol.signature)) =>
            {
                let dir = parent(path);
                let module = nearest(&paths, dir, "go.mod").unwrap_or_default();
                let relative = dir
                    .strip_prefix(module.as_str())
                    .unwrap_or(dir)
                    .trim_start_matches('/');
                go.entry((module, relative.to_owned()))
                    .or_default()
                    .insert(name);
            }
            Some(FileType::Rust) if symbol.kind() == SymKind::Fn => {
                if let Some(directory) = nearest(&paths, parent(path), "Cargo.toml") {
                    let manifest = if directory.is_empty() {
                        "Cargo.toml".to_owned()
                    } else {
                        format!("{directory}/Cargo.toml")
                    };
                    rust.entry(manifest).or_default().insert(name);
                }
            }
            Some(FileType::Python) if symbol.flags & FLAG_TEST != 0 => {
                if let Some(selector) = python_selector(index, test) {
                    python.entry(path.to_owned()).or_default().insert(selector);
                }
            }
            Some(FileType::Java | FileType::Kotlin | FileType::Scala | FileType::Groovy)
                if symbol.parent != u32::MAX =>
            {
                let Some(parent_symbol) = index.derived.symbol_at(symbol.parent as usize) else {
                    continue;
                };
                let class = index.qualified(parent_symbol);
                let dir = parent(path);
                let build = ["build.gradle", "build.gradle.kts"]
                    .iter()
                    .find_map(|manifest| nearest(&paths, dir, manifest))
                    .map(|project| (JvmBuild::Gradle, project))
                    .or_else(|| {
                        nearest(&paths, dir, "pom.xml").map(|project| (JvmBuild::Maven, project))
                    });
                if let Some(key) = build {
                    jvm.entry(key).or_default().insert(class.into_owned());
                }
            }
            Some(FileType::Swift) if symbol.parent != u32::MAX => {
                let Some(parent_symbol) = index.derived.symbol_at(symbol.parent as usize) else {
                    continue;
                };
                let class = index.string(parent_symbol.name).to_owned();
                if let Some(package) = nearest(&paths, parent(path), "Package.swift") {
                    swift.entry(package).or_default().insert(class);
                }
            }
            Some(FileType::CSharp | FileType::VbNet) => {
                let qualified = index.qualified(symbol).into_owned();
                if let Some(project) = nearest_project(&paths, parent(path)) {
                    dotnet.entry(project).or_default().insert(qualified);
                }
            }
            _ => {}
        }
    }
    let mut lines = Vec::new();
    for ((module, package), names) in go {
        let names: Vec<String> = names.into_iter().collect();
        let package = if package.is_empty() {
            ".".to_owned()
        } else {
            format!("./{package}")
        };
        let prefix = if module.is_empty() {
            "go".to_owned()
        } else {
            format!("go -C {}", shell_arg(&module))
        };
        // Beyond a handful of names the whole package is the shorter and safer command.
        let whole = format!("{prefix} test {}", shell_arg(&package));
        if names.is_empty() || names.len() > RUN_NAMES {
            lines.push((whole.clone(), whole));
        } else {
            let pattern = format!("^({})$", names.join("|"));
            lines.push((format!("{whole} -run {}", shell_arg(&pattern)), whole));
        }
    }
    for (manifest, names) in rust {
        let names: Vec<String> = names.into_iter().collect();
        let whole = format!("cargo test --manifest-path {}", shell_arg(&manifest));
        if names.is_empty() || names.len() > RUN_NAMES {
            lines.push((whole.clone(), whole));
        } else {
            let names = names
                .iter()
                .map(|name| shell_arg(name))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push((format!("{whole} -- {names}"), whole));
        }
    }
    for (path, names) in python {
        let whole = format!("pytest {}", shell_arg(&path));
        let selectors: Vec<String> = names
            .iter()
            .filter(|name| !name.is_empty())
            .map(|name| shell_arg(&format!("{path}::{name}")))
            .collect();
        if names.contains("") || selectors.is_empty() || selectors.len() > RUN_NAMES {
            lines.push((whole.clone(), whole));
        } else {
            lines.push((format!("pytest {}", selectors.join(" ")), whole));
        }
    }
    for ((build, project), classes) in jvm {
        let classes: Vec<String> = classes.into_iter().collect();
        lines.push(match build {
            JvmBuild::Gradle => {
                let project = if project.is_empty() {
                    String::new()
                } else {
                    format!(" -p {}", shell_arg(&project))
                };
                let filters: Vec<String> = classes
                    .iter()
                    .map(|class| format!("--tests {}", shell_arg(class)))
                    .collect();
                (
                    format!("./gradlew{project} test {}", filters.join(" ")),
                    format!("./gradlew{project} test"),
                )
            }
            JvmBuild::Maven => {
                let project = if project.is_empty() {
                    String::new()
                } else {
                    format!(" -f {}", shell_arg(&format!("{project}/pom.xml")))
                };
                let selector = shell_arg(&format!("-Dtest={}", classes.join(",")));
                (
                    format!("mvn{project} test {selector}"),
                    format!("mvn{project} test"),
                )
            }
        });
    }
    for (package, classes) in swift {
        let package = if package.is_empty() {
            String::new()
        } else {
            format!(" --package-path {}", shell_arg(&package))
        };
        let classes: Vec<String> = classes.into_iter().collect();
        let selector = shell_quote(&classes.join("|"));
        lines.push((
            format!("swift test{package} --filter {selector}"),
            format!("swift test{package}"),
        ));
    }
    for (project, names) in dotnet {
        let project = if project.is_empty() {
            String::new()
        } else {
            format!(" {}", shell_arg(&project))
        };
        let filter: Vec<String> = names
            .iter()
            .map(|name| format!("FullyQualifiedName~{name}"))
            .collect();
        let filter = shell_arg(&filter.join("|"));
        lines.push((
            format!("dotnet test{project} --filter {filter}"),
            format!("dotnet test{project}"),
        ));
    }
    for (runner, paths) in by_path {
        let paths: Vec<String> = paths.into_iter().collect();
        if runner == "bundle exec ruby -Itest" {
            // Minitest runs one file per process; no shorter command is equally correct.
            lines.extend(paths.iter().map(|path| {
                let line = format!("{runner} {}", shell_arg(path));
                (line.clone(), line)
            }));
        } else {
            let paths = paths
                .iter()
                .map(|path| shell_arg(path))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push((format!("{runner} {paths}"), runner.to_owned()));
        }
    }
    if !phpunit.is_empty() {
        let names: Vec<String> = phpunit.into_iter().collect();
        let filter = shell_quote(&names.join("|"));
        lines.push((
            format!("vendor/bin/phpunit --filter {filter}"),
            "vendor/bin/phpunit".to_owned(),
        ));
    }
    if zig {
        lines.push(("zig build test".to_owned(), "zig build test".to_owned()));
    }
    lines
}

/// Directory of the nearest `.csproj`, `.vbproj` or `.fsproj` at or above `dir`.
fn nearest_project(paths: &[&str], dir: &str) -> Option<String> {
    let mut current = dir.to_owned();
    loop {
        let prefix = if current.is_empty() {
            String::new()
        } else {
            format!("{current}/")
        };
        let start = paths.partition_point(|path| *path < prefix.as_str());
        let found = paths[start..]
            .iter()
            .take_while(|path| path.starts_with(&prefix))
            .any(|path| {
                let rest = &path[prefix.len()..];
                !rest.contains('/')
                    && [".csproj", ".vbproj", ".fsproj"]
                        .iter()
                        .any(|suffix| rest.ends_with(suffix))
            });
        if found {
            return Some(current);
        }
        if current.is_empty() {
            return None;
        }
        current = parent(&current).to_owned();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum JvmBuild {
    Gradle,
    Maven,
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Directory of the nearest `manifest` at or above `dir`.
fn nearest(paths: &[&str], dir: &str, manifest: &str) -> Option<String> {
    let mut current = dir.to_owned();
    loop {
        let candidate = if current.is_empty() {
            manifest.to_owned()
        } else {
            format!("{current}/{manifest}")
        };
        if paths.binary_search(&candidate.as_str()).is_ok() {
            return Some(current);
        }
        if current.is_empty() {
            return None;
        }
        current = parent(&current).to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::definitions;
    use crate::domain::facts::{Facts, SymKind, Symbol};

    #[test]
    fn corrupt_symbol_parents_are_rejected_without_panicking_or_looping() {
        for parent in [0, 1, u32::MAX] {
            let facts = Facts {
                symbols: vec![Symbol {
                    kind: Some(SymKind::Fn),
                    name: "item".into(),
                    parent: Some(parent),
                    ..Symbol::default()
                }],
                ..Facts::default()
            };
            assert!(definitions(&facts, &[]).is_none(), "parent {parent}");
        }
    }
}
