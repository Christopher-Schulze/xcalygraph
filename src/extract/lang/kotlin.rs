//! Kotlin: public by default, JUnit and Kotest tests, top-level `main` entry, framework
//! annotations as entrypoints; imports and annotations as in Java.

use super::Pack;
use super::java::{header, jvm_flags, jvm_import};
use crate::domain::facts::{self, Binding, Facts, KOTLIN_RECEIVER_PREFIX};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};
use crate::extract::fast::lexer::{Lexer, Tok, Token};

#[cfg(grammar_patched_kotlin)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::kotlin()
}

#[cfg(not(grammar_patched_kotlin))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_kotlin_ng::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Kotlin,
    language,
    query: include_str!("../queries/kotlin.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(jvm_import),
        builtin,
    },
};

fn exported(definition: &Definition) -> bool {
    !header(definition)
        .split_whitespace()
        .any(|word| word == "private")
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    jvm_flags(definition, context, FileType::Kotlin, &[], false)
}

/// Kotlin standard library types and collection builders visible without import; function
/// names a class may shadow (`check`, `require`, `run`) stay references.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "Int"
            | "Long"
            | "Short"
            | "Byte"
            | "Double"
            | "Float"
            | "Boolean"
            | "Char"
            | "Unit"
            | "Any"
            | "Nothing"
            | "Number"
            | "Array"
            | "List"
            | "MutableList"
            | "Map"
            | "MutableMap"
            | "Set"
            | "MutableSet"
            | "Collection"
            | "Iterable"
            | "Sequence"
            | "Pair"
            | "Triple"
            | "Result"
            | "Throwable"
            | "Exception"
            | "RuntimeException"
            | "IllegalArgumentException"
            | "IllegalStateException"
            | "break"
            | "continue"
            | "println"
            | "print"
            | "listOf"
            | "listOfNotNull"
            | "mutableListOf"
            | "emptyList"
            | "mapOf"
            | "mutableMapOf"
            | "emptyMap"
            | "setOf"
            | "mutableSetOf"
            | "emptySet"
            | "arrayOf"
            | "sequenceOf"
            | "buildList"
            | "buildMap"
            | "buildString"
            | "Override"
            | "Deprecated"
            | "Suppress"
            | "JvmStatic"
            | "JvmOverloads"
            | "Throws"
            | "true"
            | "false"
            | "null"
            | "it"
            | "this"
    )
}

/// Record Kotlin's implicit receiver for trailing `apply { }` and `run { }` lambdas as a
/// scoped `this` binding carrying the receiver expression. Shared by the fast skim and the
/// engine path so both produce identical facts.
pub(crate) fn receiver_lambda_bindings(source: &[u8], facts: &mut Facts) {
    let toks: Vec<Token> = Lexer::new_kt(source).collect();
    if toks.iter().any(|token| token.bad) {
        return;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|(index, _)| index)
        .collect();
    let s = |index: usize| &toks[sig[index]];
    let punct = |index: usize, byte: u8| -> bool {
        index < sig.len()
            && s(index).kind == Tok::Punct
            && source.get(s(index).start as usize) == Some(&byte)
    };
    let word = |index: usize, text: &str| -> bool {
        index < sig.len()
            && s(index).kind == Tok::Word
            && source
                .get(s(index).start as usize..s(index).end as usize)
                .is_some_and(|slice| slice == text.as_bytes())
    };
    let mut found: Vec<Binding> = Vec::new();
    for index in 2..sig.len().saturating_sub(1) {
        // `with(cat) { go() }`, `buildList { add(1) }`
        let close = index + 1;
        let given = if word(index, "with") && punct(close, b'(') {
            matching_close(source, &sig, &toks, close)
        } else {
            None
        };
        let made = [
            "buildList",
            "buildMap",
            "buildSet",
            "buildString",
            "sequence",
        ]
        .iter()
        .any(|name| word(index, name))
            && !punct(index - 1, b'.');
        let brace = given.map_or(index + 1, |close| close + 1);
        if (given.is_some() || made)
            && punct(brace, b'{')
            && let Some(end) = matching_brace(source, &sig, &toks, brace)
        {
            let receiver = given
                .and_then(|close| source.get(s(index + 1).end as usize..s(close).start as usize))
                .and_then(|slice| std::str::from_utf8(slice).ok())
                .map(str::trim)
                .filter(|text| text.len() <= facts::QUALIFIER_TEXT_BUDGET && !text.contains('\n'))
                .unwrap_or("?");
            found.push(Binding {
                scope: enclosing_symbol_scope(facts, s(brace).line),
                name: Name::from("this"),
                type_name: format!("{KOTLIN_RECEIVER_PREFIX}{receiver}").into(),
                line: s(brace).line,
                visibility: Some(s(brace).start..s(end).end),
                value_byte: s(brace).start,
                declared: false,
            });
            continue;
        }
        if !(word(index, "apply") || word(index, "run"))
            || !punct(index - 1, b'.')
            || !punct(index + 1, b'{')
            || s(index + 1).line != s(index).line
        {
            continue;
        }
        let Some(close) = matching_brace(source, &sig, &toks, index + 1) else {
            continue;
        };
        let mut last = index - 1;
        if last > 0 && punct(last - 1, b'?') {
            last -= 1;
        }
        let Some(start) = receiver_expression_start(source, &sig, &toks, last) else {
            continue;
        };
        if start >= last {
            continue;
        }
        let receiver = source
            .get(s(start).start as usize..s(last - 1).end as usize)
            .and_then(|slice| std::str::from_utf8(slice).ok())
            .map(str::trim)
            .unwrap_or_default();
        if receiver.is_empty()
            || receiver.len() > facts::QUALIFIER_TEXT_BUDGET
            || receiver.contains('\n')
        {
            continue;
        }
        let line = s(index + 1).line;
        let open = s(index + 1).start;
        let end = s(close).end;
        let scope = enclosing_symbol_scope(facts, line);
        found.push(Binding {
            scope,
            name: Name::from("this"),
            type_name: format!("{KOTLIN_RECEIVER_PREFIX}{receiver}").into(),
            line,
            visibility: Some(open..end),
            value_byte: open,
            declared: false,
        });
    }
    if found.is_empty() {
        return;
    }
    facts.bindings.extend(found);
    facts.bindings.sort_by(|a, b| {
        (
            a.line,
            &a.name,
            &a.type_name,
            a.scope,
            a.visibility.as_ref().map(|range| (range.start, range.end)),
            a.value_byte,
            a.declared,
        )
            .cmp(&(
                b.line,
                &b.name,
                &b.type_name,
                b.scope,
                b.visibility.as_ref().map(|range| (range.start, range.end)),
                b.value_byte,
                b.declared,
            ))
    });
    facts.bindings.dedup();
}

fn matching_brace(source: &[u8], sig: &[usize], toks: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for index in open..sig.len() {
        let token = &toks[sig[index]];
        if token.kind != Tok::Punct {
            continue;
        }
        match source.get(token.start as usize) {
            Some(b'{') => depth += 1,
            Some(b'}') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn matching_close(source: &[u8], sig: &[usize], toks: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    (open..sig.len()).find(|&index| {
        let token = &toks[sig[index]];
        if token.kind == Tok::Punct {
            match source.get(token.start as usize) {
                Some(b'(') => depth += 1,
                Some(b')') => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        depth == 0
    })
}

fn matching_open(
    source: &[u8],
    sig: &[usize],
    toks: &[Token],
    close: usize,
    open_byte: u8,
    close_byte: u8,
) -> Option<usize> {
    let mut depth = 0usize;
    for index in (0..=close).rev() {
        let token = &toks[sig[index]];
        if token.kind != Tok::Punct {
            continue;
        }
        let byte = source.get(token.start as usize).copied()?;
        if byte == close_byte {
            depth += 1;
        } else if byte == open_byte {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn enclosing_symbol_scope(facts: &Facts, line: u32) -> Option<u32> {
    let mut best: Option<(u32, u32, usize)> = None;
    for (index, symbol) in facts.symbols.iter().enumerate() {
        if symbol.line > line || (symbol.end_line != 0 && line > symbol.end_line) {
            continue;
        }
        let end = if symbol.end_line == 0 {
            u32::MAX
        } else {
            symbol.end_line
        };
        let span = end.saturating_sub(symbol.line);
        let key = (span, u32::MAX - symbol.line, index);
        if best.is_none_or(|current| key < current) {
            best = Some(key);
        }
    }
    best.and_then(|(_, _, index)| u32::try_from(index).ok())
}

fn receiver_expression_start(
    source: &[u8],
    sig: &[usize],
    toks: &[Token],
    end: usize,
) -> Option<usize> {
    let mut start = end;
    loop {
        if start == 0 {
            return None;
        }
        let prev = start - 1;
        let token = &toks[sig[prev]];
        if token.kind == Tok::Punct {
            let byte = source.get(token.start as usize).copied()?;
            let open_byte = match byte {
                b')' => b'(',
                b']' => b'[',
                b'}' => b'{',
                _ => return (start < end).then_some(start),
            };
            let open = matching_open(source, sig, toks, prev, open_byte, byte)?;
            start = open;
            continue;
        }
        if matches!(token.kind, Tok::Word | Tok::Number | Tok::Str | Tok::Rune) {
            start = prev;
            if start >= 2
                && toks[sig[start - 1]].kind == Tok::Punct
                && source.get(toks[sig[start - 1]].start as usize) == Some(&b'.')
            {
                start -= 1;
                continue;
            }
            return Some(start);
        }
        return (start < end).then_some(start);
    }
}
