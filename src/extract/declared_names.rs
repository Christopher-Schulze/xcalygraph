//! The names of `A, B = 1, 2`. Both extraction paths capture such a statement as one declaration
//! and keep its last name; this pass adds the others, so no parser has to know about them.

use super::constant_reads::{is_constant_name, remove};
use super::engine::Spans;
use super::tree_reads::powershell_variable;
use crate::domain::facts::{Facts, RefKind, SymKind, Symbol};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;

/// Takes the names apart that stand in front of one common value.
pub(super) fn add(file_type: FileType, source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    // Ruby reads every constant, also the further names of a declaration.
    let mut declared: FastSet<u32> = FastSet::default();
    for (index, &(start, end)) in spans.iter().enumerate() {
        let Some(symbol) = facts.symbols.get(index) else {
            break;
        };
        if !matches!(symbol.kind(), SymKind::Const | SymKind::Var) {
            continue;
        }
        let Some(declaration) = text.get(start..end).filter(|text| text.contains(',')) else {
            continue;
        };
        let line = symbol.line;
        let constant = file_type == FileType::Python && symbol.kind() == SymKind::Const;
        let names: Vec<(usize, &str)> = list(file_type, declaration)
            .into_iter()
            .filter(|(_, name)| !constant || is_constant_name(name))
            .collect();
        if names.len() < 2 || !names.iter().any(|&(_, name)| name == symbol.name.as_str()) {
            continue;
        }
        let symbol = symbol.clone();
        for (at, name) in names {
            declared.insert((start + at) as u32);
            let inside = declaration[..at]
                .bytes()
                .filter(|&byte| byte == b'\n')
                .count();
            let named = Symbol {
                name: name.into(),
                line: line + inside as u32,
                ..symbol.clone()
            };
            if name == symbol.name.as_str() {
                facts.symbols[index] = named;
            } else {
                facts.symbols.push(named);
            }
        }
    }
    if !declared.is_empty() {
        remove(&declared, &[RefKind::Value, RefKind::Type], facts);
    }
}

/// The names of `A, B = 1, 2`, `const (a, b) = pair()`, `First, Second int` with their places.
fn list(file_type: FileType, declaration: &str) -> Vec<(usize, &str)> {
    let mut names = Vec::new();
    let mut rest = declaration.trim_start();
    if let Some((word, behind)) = rest.split_once(char::is_whitespace)
        && matches!(word, "const" | "local" | "let")
    {
        rest = behind;
    }
    let comment = match file_type {
        FileType::Go => "//",
        FileType::Lua => "--",
        _ => "#",
    };
    loop {
        rest = rest.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '(' | '['));
        while rest.starts_with(comment) {
            let Some((_, behind)) = rest.split_once('\n') else {
                return names;
            };
            rest = behind.trim_start();
        }
        let at = declaration.len() - rest.len();
        let end = rest
            .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '!' | '\'' | '$' | ':')))
            .unwrap_or(rest.len());
        let word = &rest[..end];
        let name = if file_type == FileType::PowerShell {
            powershell_variable(word)
        } else {
            Some(word)
        };
        rest = &rest[end..];
        // `LOW <const>, HIGH <const>` of Lua.
        let behind = rest.trim_start();
        let behind = match behind
            .strip_prefix('<')
            .and_then(|text| text.split_once('>'))
        {
            Some((_, behind)) => behind,
            None => behind,
        };
        let behind =
            behind.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, ')' | ']'));
        // `First, Second int`
        let ends = behind.starts_with('=')
            || file_type == FileType::Go && !behind.starts_with([',', '.', '[', '(']);
        if (ends || behind.starts_with(','))
            && let Some(name) = name.filter(|name| {
                *name != "_" && name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
            })
        {
            names.push((at, name));
        }
        if ends {
            return names;
        }
        // The next part, also behind `*rest`, `row.name` and `rows[0]`.
        let Some(next) = behind
            .find([',', '='])
            .filter(|&at| behind[at..].starts_with(','))
        else {
            return names;
        };
        rest = &behind[next + 1..];
    }
}
