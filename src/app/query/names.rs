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
    if found.is_empty() {
        found = lookup_loosely(index, filter, name);
    }
    for node in &mut found {
        *node = whole_unit(index, *node);
    }
    found.retain(|&node| filter.includes(index, node));
    one_per_group(index, &mut found);
    found
}

/// Spellings that agents copy from code, links and tools: `send()`, `client.py#L16-L20`, the end
/// of a path. Only asked when the name as written is nothing.
fn lookup_loosely(index: &Index, filter: &Filter, name: &str) -> Vec<u32> {
    let name = name.trim();
    let mut plain = name.to_owned();
    if let Some((path, lines)) = name.split_once("#L") {
        let digits: String = lines.chars().take_while(char::is_ascii_digit).collect();
        plain = format!("{path}:{digits}");
    } else if name.ends_with(')')
        && let Some((callee, _)) = name.split_once('(')
    {
        callee.clone_into(&mut plain);
    }
    if plain != name {
        let found = lookup_unfiltered(index, filter, &plain);
        if !found.is_empty() {
            return found;
        }
    }
    // `client.py`, `client.py:16` and `client.py::send` below any folder.
    let (file, rest) = match plain.find("::").or_else(|| plain.rfind(':')) {
        Some(at) => plain.split_at(at),
        None => (plain.as_str(), ""),
    };
    if file.contains('.') && !file.is_empty() {
        let end = format!("/{}", file.trim_start_matches("./").trim_start_matches('/'));
        let mut paths = Vec::new();
        for record in index.derived.files() {
            let path = index.string(record.path);
            if path.ends_with(&end) {
                paths.push(path.to_owned());
            }
        }
        let found: Vec<u32> = paths
            .iter()
            .flat_map(|path| lookup_unfiltered(index, filter, &format!("{path}{rest}")))
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Symbols whose name differs in case alone. A field or setting of the exact name comes first.
pub fn in_any_case(index: &Index, filter: &Filter, name: &str) -> Vec<u32> {
    let wanted = name.trim().replace("::", ".").to_lowercase();
    let same = |node: u32, symbol: &SymbolRecord| {
        let last = wanted.rsplit('.').next().unwrap_or(&wanted);
        index.string(symbol.name).to_lowercase() == last && {
            let label = index.label(node).replace("::", ".").to_lowercase();
            label == wanted || has_qualified_suffix(&label, &wanted)
        }
    };
    let found = (0u32..)
        .zip(index.derived.symbols_iter())
        .filter(|(node, symbol)| filter.symbol(index, symbol) && same(*node, symbol))
        .map(|(node, _)| node)
        .collect();
    prefer_definitions(index, found)
}

/// Up to three names that differ from the asked one by a slip of the keyboard.
fn near(index: &Index, name: &str) -> Vec<String> {
    let last = name
        .trim_end_matches(')')
        .split('(')
        .next()
        .unwrap_or(name)
        .rsplit(['.', ':', '/'])
        .next()
        .unwrap_or(name)
        .to_lowercase();
    if last.chars().count() < 4 {
        return Vec::new();
    }
    // `AsyncClient.sned` asks for a member of that class before one of another.
    let owner = name
        .replace("::", ".")
        .to_lowercase()
        .rsplit_once('.')
        .map(|(owner, _)| format!("{owner}."));
    let mut found: Vec<(usize, f32, String)> = Vec::new();
    for (node, symbol) in (0u32..).zip(index.derived.symbols_iter()) {
        let own = index.string(symbol.name);
        if own.len().abs_diff(last.len()) > 1 || symbol.kind() == SymKind::Heading {
            continue;
        }
        let distance = slips(&last, &own.to_lowercase());
        if distance <= 1 {
            let place = format!(
                "{} {}:{}",
                index.short_label(node),
                index.path_of(node),
                symbol.line
            );
            let other = owner.as_ref().is_some_and(|owner| {
                let label = format!(".{}", index.label(node).replace("::", ".").to_lowercase());
                !label.contains(&format!(".{owner}"))
            });
            found.push((usize::from(other), symbol.rank, place));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)).then(a.2.cmp(&b.2)));
    found.dedup_by(|a, b| a.2 == b.2);
    if found.first().is_some_and(|best| best.0 == 0) {
        found.retain(|other| other.0 == 0);
    }
    found.into_iter().take(3).map(|(.., place)| place).collect()
}

/// 1 for one changed, missing, additional or swapped letter, 0 for none, 2 for more.
fn slips(left: &str, right: &str) -> usize {
    let (left, right): (Vec<char>, Vec<char>) = (left.chars().collect(), right.chars().collect());
    let start = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let end = left[start..]
        .iter()
        .rev()
        .zip(right[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (
        &left[start..left.len() - end],
        &right[start..right.len() - end],
    );
    match (a, b) {
        ([], []) => 0,
        ([_], [] | [_]) | ([], [_]) => 1,
        ([a1, a2], [b1, b2]) if a1 == b2 && a2 == b1 => 1,
        _ => 2,
    }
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

/// `path:last` for a cited line behind the end of the file, whose card then answers.
pub(super) fn behind_the_end(index: &Index, name: &str) -> Option<String> {
    let (file, line) = cited_line(index, name)?;
    let record = &index.derived.files()[file as usize];
    (record.lines > 0 && line > record.lines)
        .then(|| format!("{}:{}", index.string(record.path), record.lines))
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

pub fn resolve_candidates(
    index: &Index,
    name: &str,
    json: bool,
    budget: usize,
    found: Vec<u32>,
) -> Result<u32, AppError> {
    match found.as_slice() {
        [only] => Ok(*only),
        [] => {
            let near = near(index, name);
            let near = if near.is_empty() {
                String::new()
            } else {
                format!("; near: {}", near.join(", "))
            };
            Err(AppError::NoMatch(format!(
                "no symbol or file matches '{name}'{near}"
            )))
        }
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
