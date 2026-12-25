//! `export const { useUser, useLogin } = configureAuth(config)`: every name of a file-level
//! pattern comes from the value behind it, so what the value uses belongs to each of them.

use super::fast::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{Facts, NO_BYTE, Ref, SymKind};

/// A pattern with more names is a list of exports, not a value taken apart.
const NAMES: usize = 16;

/// `const { a, b } = require('x');`: an import, whose names the module graph resolves.
fn loads_module(source: &str) -> bool {
    let Some((_, value)) = source.split_once('=') else {
        return false;
    };
    let value = value.lines().next().unwrap_or("").trim();
    let call = value.strip_prefix("require(");
    let name = call.and_then(|call| call.trim_end_matches(';').strip_suffix(')'));
    name.is_some_and(|name| !name.contains(['(', '`']))
}

pub(super) fn add(source: &str, facts: &mut Facts) {
    // At the start of a line, where file-level declarations stand.
    let written = ["const {", "const [", "let {", "let [", "var {", "var ["]
        .iter()
        .any(|pattern| {
            memchr::memmem::find_iter(source.as_bytes(), pattern.as_bytes()).any(|at| {
                let before = source[..at]
                    .strip_suffix("export ")
                    .unwrap_or(&source[..at]);
                (before.is_empty() || before.ends_with('\n')) && !loads_module(&source[at..])
            })
        });
    if !written {
        return;
    }
    let tokens: Vec<Token> = Lexer::new_ts(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let text = |at: usize| {
        tokens
            .get(at)
            .map_or("", |it| &source[it.start as usize..it.end as usize])
    };
    let mut copies: Vec<Ref> = Vec::new();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < tokens.len() {
        let word = text(at);
        let opens = matches!(word, "const" | "let" | "var") && matches!(text(at + 1), "{" | "[");
        if depth > 0 || !opens {
            match word {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => depth = depth.saturating_sub(1),
                _ => {}
            }
            at += 1;
            continue;
        }
        let mut names: Vec<usize> = Vec::new();
        let mut inside = 0_usize;
        at += 1;
        while at < tokens.len() {
            match text(at) {
                "{" | "[" | "(" => inside += 1,
                "}" | "]" | ")" => {
                    inside -= 1;
                    if inside == 0 {
                        break;
                    }
                }
                _ if tokens[at].kind == Tok::Word && text(at + 1) != ":" => names.push(at),
                _ => {}
            }
            at += 1;
        }
        // The value ends with its statement.
        let start = at;
        let mut inside = 0_usize;
        while at < tokens.len() {
            match text(at) {
                "{" | "[" | "(" => inside += 1,
                "}" | "]" | ")" => inside = inside.saturating_sub(1),
                ";" if inside == 0 => break,
                "export" | "const" | "let" | "var" | "function" | "class" | "import" | "type"
                | "interface" | "async" | "if" | "for"
                    if inside == 0 && tokens[at].line > tokens[at - 1].line =>
                {
                    break;
                }
                _ => {}
            }
            at += 1;
        }
        let (Some(first), Some(last)) = (tokens.get(start), tokens.get(at.saturating_sub(1)))
        else {
            break;
        };
        let value = first.end..last.end;
        let symbols: Vec<u32> = names
            .iter()
            .filter_map(|&name| {
                let place = facts.symbols.iter().position(|symbol| {
                    symbol.line == tokens[name].line
                        && symbol.parent.is_none()
                        && matches!(symbol.kind(), SymKind::Const | SymKind::Var | SymKind::Fn)
                        && *symbol.name == *text(name)
                })?;
                u32::try_from(place).ok()
            })
            .collect();
        let Some((&owner, others)) = symbols.split_first() else {
            continue;
        };
        if symbols.len() > NAMES {
            continue;
        }
        for reference in &mut facts.refs {
            if reference.scope.is_some()
                || reference.byte == NO_BYTE
                || !value.contains(&reference.byte)
            {
                continue;
            }
            reference.scope = Some(owner);
            copies.extend(others.iter().map(|&other| Ref {
                scope: Some(other),
                ..reference.clone()
            }));
        }
    }
    facts.refs.extend(copies);
}
