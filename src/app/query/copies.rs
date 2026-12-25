//! Copies of a declaration: the same code under the same name elsewhere. Who edits one has to know
//! the others, and no edge leads there. Read from the source at query time.

use std::collections::HashMap;
use std::path::Path;

use super::{Index, Node};
use crate::domain::facts::SymKind;
use crate::domain::role::Role;
use crate::infra::scan::read_source;

/// Shorter declarations agree by chance: a getter, a forwarding call.
const LEAST_LINES: u32 = 4;
const LEAST_BYTES: usize = 100;
/// Declarations read for one answer; a name used more often is a convention, no copy.
const MOST_READ: usize = 64;

/// Name, kind and fingerprint of the code that a copy shares.
pub type Code = (String, SymKind, u128);

/// The declarations with the code of `node`, white space aside, in index order.
pub fn of(index: &Index, root: &Path, node: u32) -> Vec<u32> {
    let Node::Symbol(symbol) = index.node(node) else {
        return Vec::new();
    };
    let Ok(content) = read_source(&root.join(index.path_of(node))) else {
        return Vec::new();
    };
    let Some(code) = fingerprint(&content, symbol.kind(), symbol.line, symbol.end_line) else {
        return Vec::new();
    };
    let name = index.string(symbol.name).to_owned();
    let mut found = with_code(index, root, &[(name, symbol.kind(), code)]);
    found.retain(|&other| other != node);
    found
}

/// The codes looked for under one name and the declarations of that name.
#[derive(Default)]
struct Wanted {
    codes: Vec<u128>,
    candidates: Vec<u32>,
}

/// Every declaration that has one of `codes`, in index order.
pub fn with_code(index: &Index, root: &Path, codes: &[Code]) -> Vec<u32> {
    let mut wanted: HashMap<(&str, SymKind), Wanted> = HashMap::new();
    // Name lengths looked for, one bit each: most symbols end here, before any hashing.
    let mut lengths = 0u64;
    let length = |name: &str| 1u64 << name.len().min(63);
    for (name, kind, code) in codes {
        lengths |= length(name);
        let entry = wanted.entry((name.as_str(), *kind)).or_default();
        entry.codes.push(*code);
    }
    for (node, symbol) in (0u32..).zip(index.derived.symbols_iter()) {
        if copied(symbol.kind(), symbol.line, symbol.end_line)
            && let name = index.string(symbol.name)
            && lengths & length(name) != 0
            && let Some(entry) = wanted.get_mut(&(name, symbol.kind()))
            && matches!(index.file_of(node).role(), Role::Src | Role::Test)
        {
            entry.candidates.push(node);
        }
    }
    let mut found: Vec<u32> = Vec::new();
    for ((_, kind), Wanted { codes, candidates }) in wanted {
        if candidates.len() > MOST_READ {
            continue;
        }
        found.extend(candidates.into_iter().filter(|&node| {
            let Node::Symbol(symbol) = index.node(node) else {
                return false;
            };
            read_source(&root.join(index.path_of(node)))
                .ok()
                .and_then(|content| fingerprint(&content, kind, symbol.line, symbol.end_line))
                .is_some_and(|code| codes.contains(&code))
        }));
    }
    found.sort_unstable();
    found
}

fn copied(kind: SymKind, line: u32, end: u32) -> bool {
    (kind.is_callable() || kind == SymKind::Class) && end.saturating_sub(line) + 1 >= LEAST_LINES
}

/// Fingerprint of the lines of a declaration with single spaces and without the words that only
/// export it; `None` where equal code says nothing.
pub fn fingerprint(content: &[u8], kind: SymKind, line: u32, end: u32) -> Option<u128> {
    if !copied(kind, line, end) {
        return None;
    }
    let text = String::from_utf8_lossy(content);
    let words = text
        .lines()
        .skip(line.checked_sub(1)? as usize)
        .take((end - line + 1) as usize)
        .flat_map(str::split_whitespace)
        .skip_while(|word| matches!(*word, "export" | "default" | "pub" | "public"));
    let mut code = String::new();
    for word in words {
        code.push_str(word);
        code.push(' ');
    }
    (code.len() >= LEAST_BYTES).then(|| xxhash_rust::xxh3::xxh3_128(code.as_bytes()))
}
