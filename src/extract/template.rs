//! Code in the markup of Vue, Svelte and Astro components. Each expression is copied to its own
//! place in the script text as a statement, so the parser of the script reads it with the
//! right lines; names that a loop, a slot or a snippet declares hide the names of the script
//! inside their element or block.

use super::markup::markup_tag;
use super::sfc::matching_brace;
use crate::domain::facts::Facts;
use std::ops::Range;

/// Names that the markup declares for a part of the file.
pub(super) struct Local {
    range: Range<usize>,
    /// The value they come from, read outside of them: `items` in `v-for="item in items"`.
    source: Range<usize>,
    names: Vec<String>,
}

/// Copies `code` as `;(code)` over the bytes around it, or as `;{code}` where it holds
/// statements. `open` and `close` are the quotes or braces.
pub(super) fn place(text: &str, blanked: &mut [u8], open: usize, code: Range<usize>, close: usize) {
    let written = &text[code.clone()];
    let body = written.trim_start();
    // `{...attrs}` passes `attrs` on.
    let spread = usize::from(body.starts_with("...")) * 3;
    let code = code.start + written.len() - body.len() + spread..code.end;
    let comment = body.starts_with("/*")
        && body
            .find("*/")
            .is_some_and(|end| body[end + 2..].trim().is_empty());
    if comment || text[code.clone()].trim().is_empty() {
        return;
    }
    let separator = (0..open)
        .rev()
        .find(|&at| blanked[at] != b'\n')
        .filter(|&at| blanked[at] == b' ');
    let statements = text[code.clone()].contains(';');
    blanked[code.clone()].copy_from_slice(&text.as_bytes()[code]);
    let (left, right) = match separator {
        Some(separator) => {
            blanked[separator] = b';';
            if statements {
                (b'{', b'}')
            } else {
                (b'(', b')')
            }
        }
        // `{first}{second}`: no room in front.
        None => (b';', b';'),
    };
    blanked[open] = left;
    blanked[close] = right;
}

/// Vue: `{{ total }}`, `:title="name"`, `@click="save"`, `v-if="open"`, `v-for="a in items"` and
/// `v-slot="{ row }"` or `#cell="{ row }"`.
pub(super) fn vue(text: &str, skipped: &[Range<usize>], blanked: &mut [u8]) -> Vec<Local> {
    let bytes = text.as_bytes();
    let mut locals = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if let Some(range) = skipped.iter().find(|range| range.contains(&at)) {
            at = range.end;
            continue;
        }
        if bytes[at..].starts_with(b"{{")
            && let Some(end) = text[at..].find("}}").map(|end| at + end)
        {
            place(text, blanked, at + 1, at + 2..end, end);
            at = end + 2;
            continue;
        }
        let Some(tag) = (bytes[at] == b'<').then(|| markup_tag(text, at)).flatten() else {
            at += 1;
            continue;
        };
        if !tag.closing {
            let mut element = None;
            for (name, quote, value) in attributes(text, at + 1 + tag.name.len(), tag.end) {
                let close = value.end;
                let written = &text[value.clone()];
                let slot = name.starts_with("v-slot") || name.starts_with('#');
                let mut declare = |names: Vec<String>, source: Range<usize>| {
                    if !names.is_empty() {
                        let end = *element
                            .get_or_insert_with(|| element_end(text, at, tag.name, tag.end));
                        locals.push(Local {
                            range: at..end,
                            source,
                            names,
                        });
                    }
                };
                if slot {
                    declare(pattern_names(written), 0..0);
                } else if name == "v-for" {
                    let split = [" in ", " of "].iter().find_map(|word| {
                        let place = written.find(word)?;
                        Some((place, place + word.len()))
                    });
                    if let Some((names, source)) = split {
                        let source = value.start + source..value.end;
                        declare(pattern_names(&written[..names]), source.clone());
                        place(text, blanked, quote, source, close);
                    }
                } else if name.starts_with([':', '@']) || name.starts_with("v-") {
                    place(text, blanked, quote, value, close);
                }
            }
        }
        at = tag.end;
    }
    locals
}

/// Astro: every `{...}` of the markup is JSX, whose own scopes the parser knows.
pub(super) fn astro(text: &str, skipped: &[Range<usize>], blanked: &mut [u8]) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if let Some(range) = skipped.iter().find(|range| range.contains(&at)) {
            at = range.end;
            continue;
        }
        if bytes[at] != b'{' {
            at += 1;
            continue;
        }
        let Some(close) = matching_brace(bytes, at) else {
            return;
        };
        place(text, blanked, at, at + 1..close, close);
        at = close + 1;
    }
}

/// Svelte: the names of `{#each items as item, i}`, `{#snippet row(item)}`, `{#await p then v}`,
/// `{:then v}`, `{@const total = 1}` and `let:item`.
pub(super) fn svelte_locals(text: &str, skipped: &[Range<usize>]) -> Vec<Local> {
    let bytes = text.as_bytes();
    let mut locals: Vec<Local> = Vec::new();
    // Open blocks with their keyword and the locals that end with them.
    let mut open: Vec<(&str, Vec<usize>)> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if let Some(range) = skipped.iter().find(|range| range.contains(&at)) {
            at = range.end;
            continue;
        }
        if bytes[at] == b'<'
            && let Some(tag) = markup_tag(text, at)
            && !tag.closing
            && let Some(first) = text[at..tag.end].find("let:")
        {
            let names: Vec<String> = text[at + first..tag.end]
                .split("let:")
                .skip(1)
                .filter_map(|rest| pattern_names(rest.split([' ', '>', '=', '/']).next()?).pop())
                .collect();
            locals.push(Local {
                range: at..element_end(text, at, tag.name, tag.end),
                source: 0..0,
                names,
            });
        }
        let Some(close) = (bytes[at] == b'{')
            .then(|| matching_brace(bytes, at))
            .flatten()
        else {
            at += 1;
            continue;
        };
        let code = text[at + 1..close].trim();
        let mut words = code.splitn(2, char::is_whitespace);
        let (keyword, rest) = (words.next().unwrap_or_default(), words.next().unwrap_or(""));
        let names = match keyword {
            "#each" => rest
                .split_once(" as ")
                .map(|(_, names)| pattern_names(names.split(" (").next().unwrap_or(names))),
            "#snippet" => rest
                .split_once('(')
                .map(|(_, names)| pattern_names(names.trim_end_matches(')'))),
            "#await" => rest
                .split_once(" then ")
                .map(|(_, names)| pattern_names(names)),
            ":then" | ":catch" => Some(pattern_names(rest)),
            "@const" => rest.split_once('=').map(|(names, _)| pattern_names(names)),
            _ => None,
        };
        if let Some(block) = keyword.strip_prefix('#') {
            open.push((block, Vec::new()));
        }
        if let Some(names) = names.filter(|names| !names.is_empty()) {
            if let Some((_, held)) = open.last_mut() {
                held.push(locals.len());
            }
            locals.push(Local {
                range: close + 1..text.len(),
                source: 0..0,
                names,
            });
        }
        if let Some(ended) = keyword.strip_prefix('/')
            && open.last().is_some_and(|(block, _)| *block == ended)
            && let Some((_, held)) = open.pop()
        {
            for local in held {
                locals[local].range.end = at;
            }
        }
        at = close + 1;
    }
    locals
}

/// Overwrites the uses of the markup's own names with underscores before the text is read: a
/// reference keeps only its first place, so a hidden use must not stand in front of a real one.
pub(super) fn hide(locals: &[Local], scripts: &[Range<usize>], blanked: &mut [u8]) {
    for local in locals {
        let mut at = local.range.start;
        while at < local.range.end {
            if let Some(range) = scripts.iter().find(|range| range.contains(&at)) {
                at = range.end;
                continue;
            }
            if local.source.contains(&at) {
                at = local.source.end;
                continue;
            }
            if !is_name(blanked[at]) {
                at += 1;
                continue;
            }
            let start = at;
            while at < local.range.end && is_name(blanked[at]) {
                at += 1;
            }
            let member = start > 0 && blanked[start - 1] == b'.';
            let word = &blanked[start..at];
            if !member && local.names.iter().any(|name| name.as_bytes() == word) {
                blanked[start..at].fill(b'_');
            }
        }
    }
}

/// Drops the references to overwritten names.
pub(super) fn drop_hidden(locals: &[Local], facts: &mut Facts) {
    if locals.is_empty() {
        return;
    }
    let mut dropped = Vec::new();
    let mut position = 0_u32;
    facts.refs.retain(|reference| {
        let written = reference
            .qualifier
            .as_deref()
            .unwrap_or(reference.name.as_str());
        let head = written.split(|ch: char| !is_name_char(ch)).next();
        let hidden = head
            .is_some_and(|head| !head.is_empty() && head.bytes().all(|byte| byte == b'_'))
            && locals
                .iter()
                .any(|local| local.range.contains(&(reference.byte as usize)));
        if hidden {
            dropped.push(position);
        }
        position += 1;
        !hidden
    });
    super::sfc::drop_identities(&dropped, facts);
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte > 127
}

fn is_name_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$')
}

/// `name="value"` in a tag: the name, the place of the opening quote and the value.
fn attributes(text: &str, from: usize, end: usize) -> Vec<(&str, usize, Range<usize>)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = from;
    while at < end {
        if bytes[at].is_ascii_whitespace() || matches!(bytes[at], b'/' | b'>') {
            at += 1;
            continue;
        }
        let start = at;
        while at < end && !bytes[at].is_ascii_whitespace() && !matches!(bytes[at], b'=' | b'>') {
            at += 1;
        }
        let name = &text[start..at];
        if bytes.get(at) != Some(&b'=') {
            at = at.max(start + 1);
            continue;
        }
        at += 1;
        let Some(&quote @ (b'"' | b'\'')) = bytes.get(at) else {
            continue;
        };
        let Some(close) = memchr::memchr(quote, &bytes[at + 1..end]).map(|close| at + 1 + close)
        else {
            break;
        };
        found.push((name, at, at + 1..close));
        at = close + 1;
    }
    found
}

/// The byte behind the closing tag of the element that starts at `start`.
fn element_end(text: &str, start: usize, name: &str, tag_end: usize) -> usize {
    const VOID: [&str; 6] = ["br", "hr", "img", "input", "link", "meta"];
    if text[start..tag_end].ends_with("/>") || VOID.contains(&name) {
        return tag_end;
    }
    let mut depth = 1_usize;
    let mut at = tag_end;
    while let Some(next) = memchr::memchr(b'<', &text.as_bytes()[at..]) {
        at += next;
        let Some(tag) = markup_tag(text, at) else {
            at += 1;
            continue;
        };
        if tag.name == name {
            if tag.closing {
                depth -= 1;
                if depth == 0 {
                    return tag.end;
                }
            } else if !text[at..tag.end].ends_with("/>") {
                depth += 1;
            }
        }
        at = tag.end;
    }
    text.len()
}

/// The names a pattern declares: `item`, `(item, i)`, `{ id, name: label = 1 }`.
fn pattern_names(pattern: &str) -> Vec<String> {
    let mut names = Vec::new();
    let bytes = pattern.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        // A default value or a type declares nothing.
        if bytes[at] == b'=' {
            while at < bytes.len() && !matches!(bytes[at], b',' | b'}' | b')' | b']') {
                at += 1;
            }
            continue;
        }
        if !is_name(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && is_name(bytes[at]) {
            at += 1;
        }
        let key = pattern[at..].trim_start().starts_with(':') && pattern.contains('{');
        if !key && !bytes[start].is_ascii_digit() {
            names.push(pattern[start..at].to_owned());
        }
    }
    names
}
