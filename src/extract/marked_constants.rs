//! Constants whose every read carries a mark: module attributes of Elixir (`@limit`) and macros
//! of Erlang (`?LIMIT`). The mark needs no parser, so one pass over the bytes serves both
//! extraction paths; no local can hide such a name.

use super::constant_reads::{Scopes, line_symbol, value};
use super::engine::Spans;
use crate::domain::facts::{self, Facts, RefKind, SymKind, Symbol};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;

/// Attributes that Elixir and its libraries give a meaning of their own.
const RESERVED: &[&str] = &[
    "after_compile",
    "after_verify",
    "before_compile",
    "behaviour",
    "callback",
    "compile",
    "deprecated",
    "derive",
    "describetag",
    "dialyzer",
    "doc",
    "enforce_keys",
    "external_resource",
    "fallback_to_any",
    "file",
    "for",
    "impl",
    "macrocallback",
    "moduledoc",
    "moduletag",
    "nifs",
    "on_definition",
    "on_load",
    "opaque",
    "optional_callbacks",
    "protocol",
    "shortdoc",
    "since",
    "spec",
    "tag",
    "type",
    "typedoc",
    "typep",
    "vsn",
];

/// Macros that Erlang defines itself.
const PREDEFINED: &[&str] = &[
    "FEATURE_AVAILABLE",
    "FEATURE_ENABLED",
    "FILE",
    "FUNCTION_ARITY",
    "FUNCTION_NAME",
    "LINE",
    "MACHINE",
    "MODULE",
    "MODULE_STRING",
    "OTP_RELEASE",
];

#[derive(PartialEq)]
enum Role {
    Defines,
    Reads,
    /// `@doc`, `@spec`.
    Reserved,
}

/// A marked name and its first byte.
struct Mark<'s> {
    start: usize,
    name: &'s str,
    role: Role,
}

pub(super) fn add(file_type: FileType, source: &[u8], spans: &Spans, facts: &mut Facts) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let marks = match file_type {
        FileType::Elixir => elixir(text),
        FileType::Erlang => erlang(text),
        _ => return,
    };
    if file_type == FileType::Elixir {
        // The grammar takes `@limit nil` for a call of `limit`.
        facts.refs.retain(|reference| {
            reference.kind != RefKind::Call
                || marks
                    .binary_search_by_key(&(reference.byte as usize), |mark| mark.start)
                    .is_err()
        });
    }
    let comment = if file_type == FileType::Erlang {
        '%'
    } else {
        '#'
    };
    let scopes = Scopes::new(spans);
    let mut defined: FastSet<(Option<u32>, &str)> = FastSet::default();
    let mut seen: FastSet<(Option<u32>, &str)> = FastSet::default();
    let mut lines = Lines {
        text,
        byte: 0,
        line: 1,
    };
    for mark in marks {
        if mark.role == Role::Reserved {
            continue;
        }
        let line = lines.at(mark.start);
        let scope = scopes.at(mark.start);
        let is_callable = |scope: u32| {
            let symbol = facts.symbols.get(scope as usize);
            symbol.is_some_and(|symbol| symbol.kind().is_callable())
        };
        let mut module = scope;
        while let Some(function) = module.filter(|&scope| is_callable(scope)) {
            module = facts.symbols[function as usize].parent;
        }
        // `@router target` inside `quote` in a function sets it for another module.
        if mark.role == Role::Defines && module == scope {
            if defined.insert((scope, mark.name)) {
                facts.symbols.push(Symbol {
                    parent: scope,
                    exported: file_type == FileType::Erlang,
                    ..line_symbol(text, SymKind::Const, mark.name, mark.start, line, comment)
                });
            }
            continue;
        }
        // An attribute holds from its line on and never inside a nested module.
        if file_type == FileType::Elixir && !defined.contains(&(module, mark.name)) {
            continue;
        }
        if seen.insert((scope, mark.name)) {
            let byte = u32::try_from(mark.start).unwrap_or(facts::NO_BYTE);
            facts.refs.push(value(mark.name, None, scope, line, byte));
        }
    }
}

struct Lines<'s> {
    text: &'s str,
    byte: usize,
    line: u32,
}

impl Lines<'_> {
    /// The line of a byte behind the one asked for before.
    fn at(&mut self, byte: usize) -> u32 {
        let passed = &self.text.as_bytes()[self.byte..byte];
        self.line += memchr::memchr_iter(b'\n', passed).count() as u32;
        self.byte = byte;
        self.line
    }
}

/// The byte behind the literal that opens at `at` and closes with `close`; `inside` gets the
/// range of every `#{..}`, which `level` strings enclose.
fn literal_end(
    bytes: &[u8],
    mut at: usize,
    close: &[u8],
    escapes: bool,
    inside: Option<(&mut Vec<(usize, usize)>, usize)>,
) -> usize {
    let mut inserted = Vec::new();
    let level = inside.as_ref().map_or(0, |&(_, level)| level);
    let end = loop {
        let Some(&byte) = bytes.get(at) else {
            break bytes.len();
        };
        if bytes[at..].starts_with(close) {
            break at + close.len();
        }
        if escapes && byte == b'\\' {
            at += 2;
        } else if inside.is_some() && bytes[at..].starts_with(b"#{") {
            let end = braces_end(bytes, at + 2, level);
            inserted.push((at + 2, end));
            at = end;
        } else {
            at += 1;
        }
    };
    if let Some((inside, _)) = inside {
        inside.extend(inserted);
    }
    end.min(bytes.len())
}

/// Strings inside the code of strings, before the rest of the file counts as text.
const MAX_INSERTED: usize = 32;

/// The byte behind the `}` that closes code opened before `at`.
fn braces_end(bytes: &[u8], mut at: usize, level: usize) -> usize {
    if level > MAX_INSERTED {
        return bytes.len();
    }
    let mut depth = 1usize;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'{' => depth += 1,
            b'}' if depth == 1 => return at + 1,
            b'}' => depth -= 1,
            b'"' => {
                at = literal_end(
                    bytes,
                    at + 1,
                    b"\"",
                    true,
                    Some((&mut Vec::new(), level + 1)),
                );
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// The name that starts at `at`.
fn name_at(text: &str, at: usize) -> &str {
    let bytes = text.as_bytes();
    let length = bytes[at..].iter().take_while(|&&byte| is_word(byte));
    &text[at..at + length.count()]
}

fn elixir(text: &str) -> Vec<Mark<'_>> {
    let bytes = text.as_bytes();
    let mut marks = Vec::new();
    // Code still to read: the file, and what strings insert.
    let mut open = vec![(0, bytes.len())];
    while let Some((mut at, end)) = open.pop() {
        while at < end {
            let behind_word = at > 0 && is_word(bytes[at - 1]);
            match bytes[at] {
                b'#' => at = memchr::memchr(b'\n', &bytes[at..end]).map_or(end, |line| at + line),
                b'"' | b'\'' => {
                    let quote = &bytes[at..=at];
                    let close = match bytes[at..].starts_with(&[quote[0]; 3]) {
                        true => &bytes[at..at + 3],
                        false => quote,
                    };
                    at = literal_end(bytes, at + close.len(), close, true, Some((&mut open, 0)));
                }
                // `~w(a b)` inserts, `~S(a b)` does not.
                b'~' if !behind_word && bytes.get(at + 1).is_some_and(u8::is_ascii_alphabetic) => {
                    let inserts = bytes[at + 1].is_ascii_lowercase();
                    let mut opens = at + 1;
                    while bytes.get(opens).is_some_and(u8::is_ascii_alphanumeric) {
                        opens += 1;
                    }
                    let closing = [match bytes.get(opens) {
                        Some(b'(') => b')',
                        Some(b'[') => b']',
                        Some(b'{') => b'}',
                        Some(b'<') => b'>',
                        Some(&quote @ (b'"' | b'\'' | b'/' | b'|')) => quote,
                        _ => {
                            at = opens;
                            continue;
                        }
                    }; 3];
                    let heredoc =
                        matches!(closing[0], b'"' | b'\'') && bytes[opens..].starts_with(&closing);
                    let close = &closing[..if heredoc { 3 } else { 1 }];
                    let inside = inserts.then_some((&mut open, 0));
                    at = literal_end(bytes, opens + close.len(), close, true, inside);
                }
                // `?"` and `?\n` are characters.
                b'?' if !behind_word => {
                    at += if bytes.get(at + 1) == Some(&b'\\') {
                        3
                    } else {
                        2
                    };
                }
                b'@' => {
                    let name = name_at(text, at + 1);
                    if name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_') {
                        marks.push(Mark {
                            start: at + 1,
                            name,
                            role: if RESERVED.contains(&name) {
                                Role::Reserved
                            } else if sets_attribute(text, at, name) {
                                Role::Defines
                            } else {
                                Role::Reads
                            },
                        });
                    }
                    at += 1 + name.len();
                }
                _ => at += 1,
            }
        }
    }
    marks.sort_unstable_by_key(|mark| mark.start);
    marks
}

/// `@limit 5` on a line of its own sets, `@limit -> ..` and `@limit + 1` read.
fn sets_attribute(text: &str, at: usize, name: &str) -> bool {
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let rest = &text[at + 1 + name.len()..];
    let value = rest.trim_start_matches([' ', '\t']);
    let word = value.split(|ch: char| !ch.is_alphanumeric()).next();
    text[line..at].trim().is_empty()
        && value.len() < rest.len()
        && !value.starts_with(|ch: char| "\r\n#=|<>)]}+*/,.&".contains(ch))
        && (!value.starts_with('-') || value[1..].starts_with(|ch: char| ch.is_ascii_digit()))
        && !matches!(
            word,
            Some("do" | "when" | "in" | "and" | "or" | "not" | "end")
        )
}

fn erlang(text: &str) -> Vec<Mark<'_>> {
    let bytes = text.as_bytes();
    let mut marks = Vec::new();
    let mut at = 0;
    let mut line_start = true;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'%' => {
                at = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |line| at + line);
                continue;
            }
            b'"' | b'\'' => {
                let triple = bytes[at..].starts_with(b"\"\"\"");
                let close = &bytes[at..at + if triple { 3 } else { 1 }];
                at = literal_end(bytes, at + close.len(), close, !triple, None);
                line_start = false;
                continue;
            }
            // `$"` and `$\n` are characters.
            b'$' => {
                at += if bytes.get(at + 1) == Some(&b'\\') {
                    3
                } else {
                    2
                };
                continue;
            }
            b'?' => {
                let name = name_at(text, at + 1);
                if name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
                    && !PREDEFINED.contains(&name)
                {
                    marks.push(Mark {
                        start: at + 1,
                        name,
                        role: Role::Reads,
                    });
                }
                at += 1 + name.len();
                continue;
            }
            b'-' if line_start => {
                let rest = text[at + 1..].trim_start_matches(' ');
                let name = rest
                    .strip_prefix("define")
                    .and_then(|rest| rest.trim_start_matches(' ').strip_prefix('('))
                    .map(str::trim_start);
                if let Some(rest) = name {
                    let start = text.len() - rest.len();
                    let name = name_at(text, start);
                    if !name.is_empty() {
                        marks.push(Mark {
                            start,
                            name,
                            role: Role::Defines,
                        });
                    }
                    at = start + name.len();
                    line_start = false;
                    continue;
                }
            }
            _ => {}
        }
        line_start = byte == b'\n' || (line_start && matches!(byte, b' ' | b'\t' | b'\r'));
        at += 1;
    }
    marks
}
