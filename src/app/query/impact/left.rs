//! What a diff took away and something else still asks for: fields of a type, routes that a client
//! requests and settings that one side no longer knows.

use super::{Change, Filter, Index, Survivor};
#[cfg(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
))]
use crate::app::query::fields::remaining;
use crate::app::query::release::{Found, regressions};
use crate::app::query::show::function_lines;
use crate::domain::facts::{ROUTE_USE, Ref, SymKind};
use crate::infra::scan::read_source;
use std::collections::BTreeSet;
use std::path::Path;

/// The field reader comes with the languages that need its value rules.
#[cfg(not(any(
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-swift",
    feature = "lang-zig"
)))]
fn remaining(_: &Index, _: &Filter, _: &Path, _: u32, _: &str) -> Option<Vec<(u32, u32)>> {
    None
}

/// A field that a type had at the revision and lacks now.
pub(super) struct RemovedField {
    pub name: String,
    /// Type and its line at the revision.
    pub path: String,
    pub line: u32,
}

/// Removed fields and the functions that still use them on that type.
pub(super) fn removed_fields(
    index: &Index,
    filter: &Filter,
    root: &Path,
    changes: &[Change],
) -> (Vec<RemovedField>, Vec<Survivor>) {
    let mut removed = Vec::new();
    let mut survivors: Vec<Survivor> = Vec::new();
    for change in changes {
        let (Some(previous), Some(current)) = (&change.previous, &change.current) else {
            continue;
        };
        if previous.incomplete || current.incomplete {
            continue;
        }
        let first = index.derived.files()[current.file as usize].first_symbol;
        for old in previous.symbols.iter().filter(|old| !old.fields.is_empty()) {
            // The same type in the same file, once on both sides.
            let mut same = current
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, new)| new.key == old.key);
            let (Some((at, new)), None) = (same.next(), same.next()) else {
                continue;
            };
            let owner = first + at as u32;
            for field in old
                .fields
                .iter()
                .filter(|field| !new.fields.contains(field))
            {
                let name = format!("{}.{field}", old.key.parts.join("."));
                let Some(users) = remaining(index, filter, root, owner, field) else {
                    continue;
                };
                for (node, line) in users {
                    if survivors.iter().all(|known| known.node != node) {
                        survivors.push(Survivor {
                            node,
                            line,
                            name: name.clone(),
                        });
                    }
                }
                removed.push(RemovedField {
                    name,
                    path: previous.path.clone(),
                    line: old.line,
                });
            }
        }
    }
    (removed, survivors)
}

/// Resources that a changed function released on every exit before and leaves open now.
pub(super) fn lost_releases(
    root: &Path,
    filter: &Filter,
    index: &Index,
    changes: &[Change],
) -> Vec<(String, Found)> {
    let mut lost = Vec::new();
    for change in changes {
        let (Some(previous), Some(current)) = (&change.previous, &change.current) else {
            continue;
        };
        let Some(language) = previous.file_type.filter(|_| {
            !previous.incomplete && !current.incomplete && !previous.content.is_empty()
        }) else {
            continue;
        };
        let first = index.derived.files()[current.file as usize].first_symbol;
        let Ok(before) = std::str::from_utf8(&previous.content) else {
            continue;
        };
        let content = read_source(&root.join(&current.path)).unwrap_or_default();
        let after = String::from_utf8_lossy(&content);
        for old in &previous.symbols {
            if !matches!(old.key.kind, SymKind::Fn | SymKind::Method) {
                continue;
            }
            let mut same = current
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, new)| new.key == old.key);
            let (Some((at, new)), None) = (same.next(), same.next()) else {
                continue;
            };
            if !filter.includes(index, first + at as u32) {
                continue;
            }
            let text = |source, line, end| function_lines(source, line, end).map(|(_, text)| text);
            if text(before, old.line, old.end) == text(&after, new.line, new.end) {
                continue;
            }
            let found = regressions(
                &current.path,
                language,
                (before, old.line, old.end),
                (&after, new.line, new.end),
            );
            lost.extend(found.into_iter().map(|row| (current.path.clone(), row)));
        }
    }
    lost
}

/// `GET /users/{id}`, `/users/:id` or `page /users/[id]` as method and segments; a segment that
/// takes any value is `*`.
pub(super) struct Route {
    method: String,
    path: Vec<String>,
}

impl Route {
    pub(super) fn read(name: &str) -> Option<Self> {
        let (method, path) = match name.split_once(' ') {
            Some((method, path)) => (method, path),
            None => ("", name),
        };
        if !path.starts_with('/') || path.len() == 1 {
            return None;
        }
        let path = path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(|part| {
                let open = part.starts_with([':', '*', '<']) || part.contains(['{', '[']);
                if open { "*" } else { part }.to_owned()
            })
            .collect();
        Some(Route {
            method: method.to_ascii_uppercase(),
            path,
        })
    }

    /// Whether a request of the source asks for this route. A fixed part of the request may fall
    /// on an open one of the route, never the other way round.
    pub(super) fn answers(&self, reference: &Ref) -> bool {
        let Some(purpose) = reference
            .qualifier
            .as_deref()
            .and_then(|qualifier| qualifier.strip_prefix(ROUTE_USE))
        else {
            return false;
        };
        let method = purpose.trim_end_matches('?').to_ascii_uppercase();
        let same = method.is_empty() || self.method.is_empty() || method == self.method;
        let asked: Vec<&str> = reference
            .name
            .split('?')
            .next()
            .unwrap_or_default()
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        same && asked.len() == self.path.len()
            && self
                .path
                .iter()
                .zip(asked)
                .all(|(own, asked)| own == "*" || own == asked)
    }
}

/// Routes that the project answers now.
pub(super) fn routes(index: &Index) -> Vec<Route> {
    index
        .derived
        .symbols_iter()
        .filter(|symbol| symbol.kind() == SymKind::Op)
        .filter_map(|symbol| Route::read(index.string(symbol.name)))
        .collect()
}

/// Settings of the changed files that only one side knows, as `audit` words them.
pub(super) fn settings(
    index: &Index,
    filter: &Filter,
    root: &Path,
    changes: &[Change],
) -> Vec<(String, String, u32, bool)> {
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    let mut before: BTreeSet<&str> = BTreeSet::new();
    for change in changes {
        paths.insert(change.diff.path.as_str());
        if let Some(previous) = &change.previous {
            before.extend(previous.settings.iter().map(String::as_str));
        }
    }
    let touched = index.derived.envs().iter().any(|env| {
        paths.contains(index.path_of(env.node)) || before.contains(index.string(env.name))
    });
    if !touched {
        return Vec::new();
    }
    let now: BTreeSet<&str> = index
        .derived
        .envs()
        .iter()
        .filter(|env| paths.contains(index.path_of(env.node)))
        .map(|env| index.string(env.name))
        .collect();
    crate::app::query::audit::one_sided(index, filter, root)
        .into_iter()
        // Only what this diff brought in or dropped, never old findings of the same files.
        .filter(|(name, ..)| now.contains(name.as_str()) != before.contains(name.as_str()))
        .collect()
}
