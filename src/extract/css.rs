//! CSS stylesheets: class and id selectors as symbols, relative `@import` and `url(...)`
//! targets as path references, and static `class` attributes in web sources as selector
//! mentions (`docs/documentation.md`, Formats and Facts).

use crate::domain::facts::{self, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol};

const MAX_SELECTOR_CHARS: usize = 160;

pub fn extract(text: &str) -> Facts {
    let mut facts = Facts::default();
    let bytes = text.as_bytes();
    let mut line = 1u32;
    let mut index = 0usize;
    let mut prelude = String::new();
    let mut prelude_line = 1u32;
    let mut frames: Vec<RuleFrame> = Vec::new();
    let mut seen_imports: Vec<(u32, String)> = Vec::new();

    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\n' {
            line = line.saturating_add(1);
            index += 1;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            if let Some(close) = text[index + 2..].find("*/") {
                let end = index + 2 + close + 2;
                line = line.saturating_add(text[index..end].matches('\n').count() as u32);
                index = end;
            } else {
                break;
            }
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            let end = string_end(bytes, index, byte);
            if !prelude.trim().is_empty() {
                prelude.push_str(&text[index..end]);
            }
            line = line.saturating_add(text[index..end].matches('\n').count() as u32);
            index = end;
            continue;
        }
        if byte == b'u' && bytes[index..].starts_with(b"url(") {
            let start = index + 4;
            let end = text[start..]
                .find(')')
                .map_or(bytes.len(), |offset| start + offset);
            let raw = text[start..end].trim().trim_matches(['"', '\'']);
            if is_path_literal(raw) {
                push_path(&mut facts, raw, line);
            }
            line = line.saturating_add(text[index..end].matches('\n').count() as u32);
            index = (end + 1).min(bytes.len());
            continue;
        }
        match byte {
            b'{' => {
                let selector = prelude.trim();
                let mut rule = RuleFrame::default();
                let line_start = if selector.is_empty() {
                    line
                } else {
                    prelude_line
                };
                if selector.starts_with('@') {
                    // `@media`, `@supports`, `@container`: their body contains rules.
                    if selector.starts_with("@keyframes")
                        || selector.starts_with("@-webkit-keyframes")
                    {
                        push_at_name(&mut facts, selector, line_start, &mut rule);
                    }
                } else if !selector.is_empty() {
                    push_selectors(&mut facts, selector, line_start, &mut rule);
                }
                frames.push(rule);
                prelude.clear();
                index += 1;
            }
            b'}' => {
                if let Some(frame) = frames.pop() {
                    for symbol in frame.symbols {
                        if let Some(symbol) = facts.symbols.get_mut(symbol as usize) {
                            symbol.end_line = line;
                        }
                    }
                    if let Some(rule) = frame.rule
                        && let Some(symbol) = facts.symbols.get_mut(rule as usize)
                    {
                        symbol.end_line = line;
                    }
                }
                prelude.clear();
                index += 1;
            }
            b';' => {
                let statement = prelude.trim();
                if statement.starts_with("@import")
                    && let Some(target) = import_target(statement)
                    && !seen_imports
                        .iter()
                        .any(|(seen_line, seen)| *seen_line == prelude_line && seen == target)
                {
                    push_path(&mut facts, target, prelude_line);
                    seen_imports.push((prelude_line, target.to_owned()));
                }
                prelude.clear();
                index += 1;
            }
            _ => {
                if prelude.trim().is_empty() {
                    if byte.is_ascii_whitespace() {
                        index += 1;
                        continue;
                    }
                    prelude_line = line;
                }
                if byte.is_ascii_whitespace() {
                    prelude.push(' ');
                } else {
                    prelude.push(byte as char);
                }
                index += 1;
            }
        }
    }
    facts.lines = text.lines().count() as u32;
    facts
}

#[derive(Default)]
struct RuleFrame {
    symbols: Vec<u32>,
    rule: Option<u32>,
}

fn push_selectors(facts: &mut Facts, selector: &str, line: u32, rule: &mut RuleFrame) {
    let mut seen = Vec::new();
    for part in split_selectors(selector) {
        let tokens = selector_tokens(part);
        for token in tokens {
            if seen.iter().any(|known: &String| known == &token) {
                continue;
            }
            seen.push(token.clone());
            let kind = if token.starts_with('.') {
                SymKind::Class
            } else {
                SymKind::Var
            };
            let id = facts.symbols.len() as u32;
            facts.symbols.push(Symbol {
                kind: Some(kind),
                name: token.into(),
                line,
                end_line: facts.lines.max(line),
                signature: facts::clip_space(selector, MAX_SELECTOR_CHARS).into(),
                exported: true,
                ..Symbol::default()
            });
            rule.symbols.push(id);
        }
    }
}

fn push_at_name(facts: &mut Facts, selector: &str, line: u32, rule: &mut RuleFrame) {
    let Some(name) = selector.split_whitespace().nth(1) else {
        return;
    };
    let name = name.trim_matches(['"', '\'']);
    if name.is_empty() {
        return;
    }
    let id = facts.symbols.len() as u32;
    facts.symbols.push(Symbol {
        kind: Some(SymKind::Fn),
        name: format!("@{name}").into(),
        line,
        end_line: facts.lines.max(line),
        signature: facts::clip_space(selector, MAX_SELECTOR_CHARS).into(),
        exported: true,
        ..Symbol::default()
    });
    rule.rule = Some(id);
}

/// Class selectors `.name` and id selectors `#name` in one selector part, skipping strings,
/// attribute selectors, pseudo arguments and comments. CSS identifier syntax: ASCII letters,
/// digits, `_` and `-`, starting with a non-digit or `-`.
fn selector_tokens(selector: &str) -> Vec<String> {
    let bytes = selector.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    let mut bracket_depth = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'"' | b'\'' => {
                index = string_end(bytes, index, bytes[index]);
            }
            b'[' => {
                bracket_depth += 1;
                index += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                index += 1;
            }
            b'.' | b'#' if bracket_depth == 0 => {
                let marker = bytes[index];
                let start = index + 1;
                let mut end = start;
                while end < bytes.len() && is_ident_byte(bytes[end]) {
                    end += 1;
                }
                if end > start && valid_ident(&selector[start..end]) {
                    let token = format!("{}{}", marker as char, &selector[start..end]);
                    if !tokens.iter().any(|known| known == &token) {
                        tokens.push(token);
                    }
                }
                index = end.max(index + 1);
            }
            _ => {
                index += 1;
            }
        }
    }
    tokens
}

fn split_selectors(selector: &str) -> Vec<&str> {
    let bytes = selector.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'"' | b'\'' => index = string_end(bytes, index, bytes[index]),
            b'[' => {
                bracket_depth += 1;
                index += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                index += 1;
            }
            b'(' => {
                paren_depth += 1;
                index += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                index += 1;
            }
            b',' if bracket_depth == 0 && paren_depth == 0 => {
                parts.push(&selector[start..index]);
                start = index + 1;
                index += 1;
            }
            _ => index += 1,
        }
    }
    parts.push(&selector[start..]);
    parts
}

fn import_target(statement: &str) -> Option<&str> {
    let rest = statement.strip_prefix("@import")?.trim_start();
    let target = if let Some(after) = rest.strip_prefix("url(") {
        after
            .split(')')
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches(['"', '\''])
    } else {
        let quote = rest.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
        rest[1..].split(quote).next().unwrap_or_default().trim()
    };
    is_path_literal(target).then_some(target)
}

fn push_path(facts: &mut Facts, target: &str, line: u32) {
    if facts.refs.iter().any(|reference| {
        reference.kind == RefKind::Path && reference.line == line && reference.name == target
    }) {
        return;
    }
    facts.refs.push(Ref {
        kind: RefKind::Path,
        name: target.into(),
        qualifier: None,
        scope: None,
        line,
        arity: NO_ARITY,
        byte: NO_BYTE,
    });
}

fn string_end(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == quote {
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn valid_ident(name: &str) -> bool {
    name.len() <= 120
        && !name.is_empty()
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_' || byte == b'-')
        && name.bytes().all(is_ident_byte)
}

fn is_path_literal(literal: &str) -> bool {
    let Some((stem, extension)) = literal.rsplit_once('.') else {
        return false;
    };
    let plain = literal
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | '@' | '+'));
    (3..=200).contains(&literal.len())
        && plain
        && !stem.is_empty()
        && !stem.ends_with('/')
        && (1..=5).contains(&extension.len())
        && extension.chars().all(|ch| ch.is_ascii_alphanumeric())
        && extension.chars().any(|ch| ch.is_ascii_alphabetic())
        && !literal.contains("://")
        && !literal.starts_with(['/', '#'])
        && (stem.contains('/')
            || matches!(
                extension,
                "css"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "ico"
                    | "woff"
                    | "woff2"
                    | "ttf"
                    | "otf"
                    | "eot"
                    | "mp4"
                    | "webm"
                    | "json"
                    | "md"
            ))
}

/// Adds static class attribute usages (`.name`) from JSX/TSX, Vue, Svelte, Astro and HTML
/// markup as mentions; dynamic expressions and template syntax are skipped.
pub fn class_usages(path: &str, text: &str, facts: &mut Facts) {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension);
    if !matches!(
        extension,
        Some("tsx" | "jsx" | "vue" | "svelte" | "astro" | "html" | "htm")
    ) {
        return;
    }
    let bytes = text.as_bytes();
    let mut line = 1u32;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            line += 1;
            index += 1;
            continue;
        }
        if bytes[index..].starts_with(b"<!--") {
            let end = text[index + 4..]
                .find("-->")
                .map_or(bytes.len(), |offset| index + 4 + offset + 3);
            line = line.saturating_add(text[index..end].matches('\n').count() as u32);
            index = end;
            continue;
        }
        if is_attr_start(bytes, index) {
            let name = if bytes[index..].starts_with(b"className") {
                "className"
            } else if bytes[index..].starts_with(b"class=") || bytes[index..].starts_with(b"class ")
            {
                "class"
            } else {
                ""
            };
            if !name.is_empty() {
                let after = index + name.len();
                let mut cursor = after;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if bytes.get(cursor) == Some(&b'=') {
                    cursor += 1;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    if let Some((literal, end)) = attribute_literal(text, cursor) {
                        let value_line = line;
                        for token in literal.split_ascii_whitespace() {
                            let token = token.trim_matches(['.', '#']);
                            if valid_ident(token) {
                                push_class_mention(facts, token, value_line);
                            }
                        }
                        line = line.saturating_add(text[index..end].matches('\n').count() as u32);
                        index = end;
                        continue;
                    }
                }
            }
        }
        index += 1;
    }
}

fn is_attr_start(bytes: &[u8], index: usize) -> bool {
    let before = index == 0 || matches!(bytes[index - 1], b' ' | b'\t' | b'\n' | b'\r' | b'<');
    before
        && (bytes[index..].starts_with(b"className")
            || bytes[index..].starts_with(b"class=")
            || bytes[index..].starts_with(b"class "))
}

fn attribute_literal(text: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let byte = *bytes.get(start)?;
    if matches!(byte, b'"' | b'\'') {
        let end = string_end(bytes, start, byte);
        let inner = text[start + 1..end.saturating_sub(1).max(start + 1)].trim();
        if inner.contains(['{', '}', '<', '>', '`']) {
            return None;
        }
        return Some((inner, end));
    }
    if byte == b'{' {
        let mut cursor = start + 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if matches!(bytes.get(cursor), Some(b'"' | b'\'')) {
            let quote = bytes[cursor];
            let end = string_end(bytes, cursor, quote);
            let inner = text[cursor + 1..end.saturating_sub(1).max(cursor + 1)].trim();
            if !inner.contains(['{', '}', '<', '>', '`', '$']) {
                let close = text[end..].find('}').map_or(end, |offset| end + offset + 1);
                return Some((inner, close));
            }
        }
        if bytes.get(cursor) == Some(&b'`') {
            let end = string_end(bytes, cursor, b'`');
            let inner = text[cursor + 1..end.saturating_sub(1).max(cursor + 1)].trim();
            if !inner.contains("${") {
                let close = text[end..].find('}').map_or(end, |offset| end + offset + 1);
                return Some((inner, close));
            }
        }
    }
    None
}

fn push_class_mention(facts: &mut Facts, name: &str, line: u32) {
    let scope = facts
        .symbols
        .iter()
        .rposition(|symbol| symbol.line <= line && line <= symbol.end_line)
        .map(|position| position as u32);
    let target = format!(".{name}");
    if facts.refs.iter().any(|reference| {
        reference.kind == RefKind::Mention && reference.name == target && reference.line == line
    }) {
        return;
    }
    facts.refs.push(Ref {
        kind: RefKind::Mention,
        name: target.into(),
        qualifier: None,
        scope,
        line,
        arity: NO_ARITY,
        byte: NO_BYTE,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_imports_and_urls() {
        let text = "/* .ghost { color: red } */\n@import \"./reset.css\";\n\n.button, .button:hover {\n  background: url(../img/bg.png);\n  content: \".fake\";\n}\n@media (min-width: 1px) {\n  #app > .card[data-x=\".no\"] { color: blue; }\n}\n@keyframes spin { from { opacity: 0; } to { opacity: 1; } }\n";
        let facts = extract(text);
        let symbols: Vec<(&str, &str, u32, u32)> = facts
            .symbols
            .iter()
            .map(|symbol| {
                (
                    symbol.kind().id(),
                    symbol.name.as_ref(),
                    symbol.line,
                    symbol.end_line,
                )
            })
            .collect();
        assert_eq!(
            symbols,
            [
                ("class", ".button", 4, 7),
                ("var", "#app", 9, 9),
                ("class", ".card", 9, 9),
                ("fn", "@spin", 11, 11),
            ]
        );
        let refs: Vec<(u32, &str)> = facts
            .refs
            .iter()
            .map(|reference| (reference.line, reference.name.as_str()))
            .collect();
        assert_eq!(refs, [(2, "./reset.css"), (5, "../img/bg.png")]);
        assert_eq!(facts.refs[0].line, 2);
    }

    #[test]
    fn class_attributes_become_selector_mentions() {
        let text = "export function Page() {\n  return <div className=\"card featured\" className={cn(\"ignored\")} />;\n}\n";
        let mut facts = Facts::default();
        facts.symbols.push(Symbol {
            kind: Some(SymKind::Fn),
            name: "Page".into(),
            line: 1,
            end_line: 3,
            ..Symbol::default()
        });
        class_usages("src/page.tsx", text, &mut facts);
        let refs: Vec<(&str, u32, Option<u32>)> = facts
            .refs
            .iter()
            .map(|reference| (reference.name.as_str(), reference.line, reference.scope))
            .collect();
        assert_eq!(refs, [(".card", 2, Some(0)), (".featured", 2, Some(0))]);
    }

    #[test]
    fn dynamic_and_escaped_attributes_are_ignored() {
        let text = "<div class=\"{{ dynamic }} real\" data-class=\".fake\"></div><div class={foo}></div><div class={`template ${x}`}></div>\n";
        let mut facts = Facts::default();
        class_usages("index.html", text, &mut facts);
        let names: Vec<&str> = facts
            .refs
            .iter()
            .map(|reference| reference.name.as_str())
            .collect();
        assert!(names.is_empty(), "{names:?}");
    }
}
