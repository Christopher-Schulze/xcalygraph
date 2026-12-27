//! NAME forms of `show`, `impact` and `path` (`docs/documentation.md`, Command line): `qualified.name`,
//! `path:line`, `path::name`, bare name.

use std::borrow::Cow;

use super::{Filter, Index, Node};
use crate::app::error::AppError;
use crate::domain::facts::SymKind;
use crate::domain::filetype::FileType;
use crate::domain::graph::{has_qualified_suffix, path_segment};
use crate::infra::store::derived::SymbolRecord;

/// Resolves NAME to nodes: one when unique, several for an ambiguous name, none otherwise.
/// Every form obeys the shared filter; an excluded file or `path:line` target is no match.
pub fn lookup(index: &Index, filter: &Filter, name: &str) -> Vec<u32> {
    let mut found = lookup_unfiltered(index, filter, name);
    for node in &mut found {
        *node = whole_unit(index, *node);
    }
    found.retain(|&node| filter.includes(index, node));
    one_per_group(index, &mut found);
    found
}

/// The unit that a file is as a whole: `show etc/systemd/system/app.service` asks for the service.
fn whole_unit(index: &Index, node: u32) -> u32 {
    let Node::File(file) = index.node(node) else {
        return node;
    };
    let only = file.first_symbol;
    match index.derived.symbol_at(only as usize) {
        Some(symbol)
            if file.symbol_count == 1
                && symbol.kind() == SymKind::Svc
                && symbol.line == 1
                && symbol.end_line >= file.lines =>
        {
            only
        }
        _ => node,
    }
}

/// Of several declarations of one type the one that stands for it, else the first.
fn one_per_group(index: &Index, found: &mut Vec<u32>) {
    let all = found.clone();
    let mut seen = std::collections::HashSet::new();
    found.retain(|&node| {
        let canonical = index.derived.interface_canonical(node);
        (node == canonical || !all.contains(&canonical)) && seen.insert(canonical)
    });
}

fn lookup_unfiltered(index: &Index, filter: &Filter, name: &str) -> Vec<u32> {
    // A literal indexed path wins before whitespace trimming or locator syntax.
    let raw_name = name;
    if let Some(file) = file_index(index, raw_name) {
        return vec![index.symbol_count() + file];
    }
    let name = name.trim();
    if name != raw_name
        && let Some(file) = file_index(index, name)
    {
        return vec![index.symbol_count() + file];
    }
    if let Some((path, line)) = name.rsplit_once(':')
        && !path.ends_with(':')
        && let Ok(line) = line.parse::<u32>()
    {
        return at_line(index, path, line);
    }
    if let Some((path, symbol)) = name.split_once("::")
        && (path.contains('/') || path.contains('.'))
        && file_index(index, path).is_some()
    {
        return in_file(index, filter, path, symbol);
    }
    // `.card`, `#top`: a selector is its whole name, the dot separates nothing.
    if name.starts_with(['.', '#']) {
        let named = (0u32..)
            .zip(index.derived.symbols_iter())
            .filter(|(_, symbol)| index.string(symbol.name) == name)
            .filter(|(_, symbol)| filter.symbol(index, symbol))
            .map(|(node, _)| node)
            .collect::<Vec<_>>();
        if !named.is_empty() {
            return named;
        }
    }
    crate::infra::alloc_stats::stage("lookup-file");
    let normalized = name.replace("::", ".");
    let qualified = normalized.contains('.');
    // Both passes below imply the dotted qualified name ends with the needle, so its last
    // segment bounds the symbol name (`name_candidate`); the full qualified name is built only
    // for those candidates instead of once per symbol.
    let seg = normalized.rsplit('.').next().unwrap_or(&normalized);
    let mut candidates: Vec<u32> = Vec::new();
    for (node, symbol) in index.derived.symbols_iter().enumerate() {
        if name_candidate(index, symbol, seg) && filter.symbol(index, symbol) {
            candidates.push(node as u32);
        }
    }
    let dotted = |node: u32| -> String {
        match index.node(node) {
            Node::Symbol(symbol) => index.qualified(symbol).replace("::", "."),
            Node::File(_) => String::new(),
        }
    };
    let exact: Vec<u32> = candidates
        .iter()
        .copied()
        .filter(|&node| dotted(node) == normalized)
        .collect();
    crate::infra::alloc_stats::stage("lookup-exact");
    // A heading of a document names the code it is about, it never hides it.
    let heading = |&node: &u32| matches!(index.node(node), Node::Symbol(symbol) if symbol.kind() == SymKind::Heading);
    if !exact.iter().all(heading) {
        return prefer_definitions(index, exact);
    }
    let mut found: Vec<u32> = if qualified {
        candidates
            .iter()
            .copied()
            .filter(|&node| has_qualified_suffix(&dotted(node), &normalized))
            .collect()
    } else {
        candidates
            .iter()
            .copied()
            .filter(|&node| {
                matches!(index.node(node), Node::Symbol(symbol) if index.string(symbol.name) == normalized)
            })
            .collect()
    };
    crate::infra::alloc_stats::stage("lookup-fallback");
    if !exact.is_empty() {
        found.retain(|node| !heading(node));
        if found.is_empty() {
            found = exact;
        }
    }
    prefer_definitions(index, found)
}

/// Whether `symbol` can match a dotted needle whose last segment is `seg`. Every pass in
/// `lookup_unfiltered` implies the dotted qualified name ends with `seg`, and except for
/// whole-name records it also ends with the dotted symbol name, so one suffix relation must
/// hold between the two. Whole-name records (their stored name is not built from the symbol
/// name) and names starting with `:` (a `::` could span the prefix boundary) always pass.
fn name_candidate(index: &Index, symbol: &SymbolRecord, seg: &str) -> bool {
    if symbol.whole != 0 {
        return true;
    }
    let name = index.string(symbol.name);
    if name.starts_with(':') {
        return true;
    }
    let dotted: Cow<'_, str> = if name.contains("::") {
        Cow::Owned(name.replace("::", "."))
    } else {
        Cow::Borrowed(name)
    };
    dotted.ends_with(seg) || seg.ends_with(dotted.as_ref())
}

/// Among same-named matches, non-test symbols win.
fn prefer_definitions(index: &Index, found: Vec<u32>) -> Vec<u32> {
    if found.len() < 2 {
        return found;
    }
    let primary: Vec<u32> = found
        .iter()
        .copied()
        .filter(|&node| matches!(index.node(node), Node::Symbol(symbol) if symbol.flags & crate::domain::facts::FLAG_TEST == 0))
        .collect();
    let mut kept = if primary.is_empty() { found } else { primary };
    // `Row` means the class, whose card names its constructors.
    let canonical = |node: u32| index.derived.interface_canonical(node);
    let classes: std::collections::HashSet<u32> = kept
        .iter()
        .copied()
        .filter(|&node| matches!(index.node(node), Node::Symbol(symbol) if symbol.kind().is_type()))
        .map(canonical)
        .collect();
    kept.retain(|&node| match index.node(node) {
        Node::Symbol(symbol) if symbol.parent != u32::MAX => {
            !classes.contains(&canonical(symbol.parent))
        }
        _ => true,
    });
    // `procedure Clear;` in a class and `procedure TRow.Clear` below it are one routine.
    let paired: Vec<(bool, String)> = kept
        .iter()
        .map(|&node| match index.node(node) {
            Node::Symbol(symbol) if index.file_of(node).file_type() == Some(FileType::Pascal) => {
                let declared = symbol.flags & crate::domain::facts::FLAG_DECLARATION != 0;
                let qualified = index.qualified(symbol);
                let mut parts = qualified.rsplit('.');
                let name = parts.next().unwrap_or_default();
                (
                    declared,
                    format!("{}.{name}", parts.next().unwrap_or_default()),
                )
            }
            _ => (false, String::new()),
        })
        .collect();
    let count = |declared: bool, name: &str| {
        paired
            .iter()
            .filter(|(other, qualified)| *other == declared && qualified == name)
            .count()
    };
    let mut entries = paired.iter();
    kept.retain(|_| {
        entries.next().is_none_or(|(declared, name)| {
            !*declared || name.is_empty() || count(true, name) > count(false, name)
        })
    });
    kept
}

pub(super) fn file_index(index: &Index, path: &str) -> Option<u32> {
    let path = path.trim_start_matches("./");
    let files = index.derived.files();
    // Files are sorted by (segment, path): binary-search the segment range by path.
    let segment = path_segment(path);
    let seg_of =
        |file: &crate::infra::store::derived::FileRecord| path_segment(index.string(file.path));
    let lo = files.partition_point(|file| seg_of(file) < segment);
    let hi = files.partition_point(|file| seg_of(file) <= segment);
    files[lo..hi]
        .binary_search_by_key(&path, |file| index.string(file.path))
        .ok()
        .map(|position| (lo + position) as u32)
}

/// `path:line` with an indexed path.
pub(super) fn cited_line(index: &Index, name: &str) -> Option<(u32, u32)> {
    let name = name.trim();
    if file_index(index, name).is_some() {
        return None;
    }
    let (path, line) = name.rsplit_once(':')?;
    Some((file_index(index, path)?, line.parse().ok()?))
}

/// The declarations that a cited line starts beside the chosen `node`, as NAMEs of their own:
/// `model.ts::Used.create` for `model.ts:1` with `class Used { static create() {} }`.
pub fn others_on_line(index: &Index, name: &str, node: u32) -> Vec<String> {
    let Some((file, line)) = cited_line(index, name) else {
        return Vec::new();
    };
    let record = &index.derived.files()[file as usize];
    let path = index.string(record.path);
    let mut found: Vec<String> = Vec::new();
    for other in record.first_symbol..record.first_symbol + record.symbol_count {
        let starts = index
            .derived
            .symbol_at(other as usize)
            .is_some_and(|symbol| symbol.line == line);
        if starts && index.short_label(other) != index.short_label(node) {
            let mut locator = format!("{path}::{}", index.short_label(other));
            // A name with a space, `layout /` of a route, stays one shell word.
            if locator.contains(char::is_whitespace) && !locator.contains('\'') {
                locator = format!("'{locator}'");
            }
            if !found.contains(&locator) {
                found.push(locator);
            }
        }
    }
    found
}

/// Innermost symbol of the file whose range contains the line; the file itself when none does.
fn at_line(index: &Index, path: &str, line: u32) -> Vec<u32> {
    let Some(file) = file_index(index, path) else {
        return Vec::new();
    };
    let record = &index.derived.files()[file as usize];
    let first = record.first_symbol;
    let innermost = (first..first + record.symbol_count)
        .filter(|&node| {
            index
                .derived
                .symbol_at(node as usize)
                .is_some_and(|symbol| symbol.line <= line && line <= symbol.end_line)
        })
        .min_by_key(|&node| {
            index
                .derived
                .symbol_at(node as usize)
                .map_or(u32::MAX, |symbol| symbol.end_line - symbol.line)
        });
    vec![innermost.unwrap_or(index.symbol_count() + file)]
}

fn in_file(index: &Index, filter: &Filter, path: &str, name: &str) -> Vec<u32> {
    let Some(file) = file_index(index, path) else {
        return Vec::new();
    };
    let record = &index.derived.files()[file as usize];
    let normalized = name.replace("::", ".");
    (record.first_symbol..record.first_symbol + record.symbol_count)
        .filter(|&node| {
            index
                .derived
                .symbol_at(node as usize)
                .is_some_and(|symbol| {
                    let qualified = index.qualified(symbol).replace("::", ".");
                    (index.string(symbol.name) == normalized
                        || has_qualified_suffix(&qualified, &normalized))
                        && filter.symbol(index, symbol)
                })
        })
        .collect()
}

/// Candidate list budget of an ambiguous NAME, lowered by a smaller `-b`.
pub const AMBIGUITY_BUDGET: usize = 600;

/// The declaration behind `export { local as name }`, only on a miss: scanning the facts costs a
/// read of every shard.
pub fn export_alias(
    index: &Index,
    filter: &Filter,
    store: &crate::infra::store::Store,
    name: &str,
    json: bool,
    budget: usize,
) -> Result<u32, AppError> {
    let name = name.trim();
    let (path, alias) = match name.split_once("::") {
        Some((path, alias)) if file_index(index, path).is_some() => {
            (Some(path.trim_start_matches("./")), alias)
        }
        _ => (None, name),
    };
    let table = store
        .read_files()
        .map_err(|error| AppError::Invalid(format!("cannot read index file records: {error}")))?;
    let mut expected: Vec<Vec<(&str, u128)>> = vec![Vec::new(); crate::infra::store::SHARDS];
    for record in table.iter().filter(|record| record.role.is_extracted()) {
        let shard = crate::infra::store::shard_of(&record.path);
        expected[shard].push((&record.path, record.hash));
    }
    let mut found = Vec::new();
    for (shard, expected) in expected.iter().enumerate() {
        // A shard without files answers nothing, and an update never writes it again.
        if expected.is_empty()
            || path.is_some_and(|path| crate::infra::store::shard_of(path) != shard)
        {
            continue;
        }
        let records = store.read_shard(shard).map_err(|error| {
            AppError::RecoverFacts(format!(
                "fact shard {shard:02} cannot be read ({error}); run 'silphscope index'"
            ))
        })?;
        let known = records.iter().map(|(path, hash, _)| (path.as_str(), *hash));
        if !known.eq(expected.iter().copied()) {
            return Err(AppError::RecoverFacts(format!(
                "fact shard {shard:02} does not match indexed sources; run 'silphscope index'"
            )));
        }
        for (file, _, facts) in records {
            if path.is_some_and(|path| path != file) {
                continue;
            }
            for import in &facts.imports {
                if import.reexport
                    && import.spec.is_empty()
                    && import.alias.as_deref() == Some(alias)
                    && let Some(local) = import.names.first()
                {
                    found.extend(in_file(index, filter, &file, local));
                }
            }
        }
    }
    found.sort_unstable();
    one_per_group(index, &mut found);
    resolve_candidates(index, name, json, budget, prefer_definitions(index, found))
}

/// Exactly one node for NAME; ambiguity lists the candidates (exit 3) within `budget`, no match
/// is exit 4.
pub fn resolve_one(
    index: &Index,
    filter: &Filter,
    name: &str,
    json: bool,
    budget: usize,
) -> Result<u32, AppError> {
    let found = lookup(index, filter, name);
    resolve_candidates(index, name, json, budget, found)
}

fn resolve_candidates(
    index: &Index,
    name: &str,
    json: bool,
    budget: usize,
    found: Vec<u32>,
) -> Result<u32, AppError> {
    match found.as_slice() {
        [only] => Ok(*only),
        [] => Err(AppError::NoMatch(format!(
            "no symbol or file matches '{name}'"
        ))),
        many => {
            let hits: Vec<super::find::Hit> = many
                .iter()
                .map(|&node| super::find::Hit { node, score: 0.0 })
                .collect();
            Err(AppError::Ambiguous(super::find::render(
                index, &hits, json, budget,
            )))
        }
    }
}
