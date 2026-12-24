//! CSS stylesheets: class and id selectors as symbols, relative `@import` and `url(...)`
//! targets as path references, and static `class` attributes in web sources as selector
//! mentions (`docs/documentation.md`, Formats and Facts).

use crate::domain::facts::{self, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol};
use crate::domain::hash::FastSet;

const MAX_SELECTOR_CHARS: usize = 160;

/// `nested`: SCSS or Less, with `//` comments, `&` for the selector around and mixins.
pub fn extract(text: &str, nested: bool) -> Facts {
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
        if nested && bytes[index..].starts_with(b"//") {
            index = memchr::memchr(b'\n', &bytes[index..]).map_or(bytes.len(), |end| index + end);
            continue;
        }
        // `.col-#{$n}`: a name that is only known when compiled.
        if nested && bytes[index..].starts_with(b"#{") {
            let end = memchr::memchr(b'}', &bytes[index..]).map_or(bytes.len(), |end| index + end);
            line = line.saturating_add(text[index..end].matches('\n').count() as u32);
            prelude.push(COMPUTED);
            index = (end + 1).min(bytes.len());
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
            // `font.svg#name`, `font.eot?#iefix`
            let raw = raw.split(['?', '#']).next().unwrap_or_default();
            if is_served_path(raw) {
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
                    } else if nested && selector.starts_with("@mixin") {
                        let head = selector.split('(').next().unwrap_or_default();
                        push_at_name(&mut facts, head, line_start, &mut rule);
                    } else if nested {
                        statement_uses(&mut facts, selector, line_start);
                    }
                    if let Some(outer) = frames.last() {
                        rule.names.clone_from(&outer.names);
                    }
                } else if !selector.is_empty() {
                    let written = match frames.last() {
                        Some(outer) if nested => outer.expand(selector),
                        _ => selector.to_owned(),
                    };
                    push_selectors(&mut facts, &written, line_start, &mut rule);
                }
                frames.push(rule);
                prelude.clear();
                index += 1;
            }
            b'}' => {
                // The last statement of a rule needs no semicolon.
                if nested && prelude.starts_with('@') {
                    statement_uses(&mut facts, prelude.trim(), prelude_line);
                }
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
                if nested && statement.starts_with('@') {
                    statement_uses(&mut facts, statement, prelude_line);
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
    /// The last class or id of each selector, which `&` stands for.
    names: Vec<String>,
}

impl RuleFrame {
    /// `&__title` inside `.card` is `.card__title`; `&:hover` and `&.open` name nothing of the
    /// rule around again.
    fn expand(&self, selector: &str) -> String {
        if !selector.contains('&') {
            return selector.to_owned();
        }
        let mut written = String::new();
        for name in self.names.iter().map(String::as_str).chain([""]) {
            let mut rest = selector;
            while let Some((before, behind)) = rest.split_once('&') {
                written.push_str(before);
                if behind.starts_with(['-', '_']) || behind.starts_with(char::is_alphanumeric) {
                    // Outside a named rule the name stays unknown.
                    written.push_str(if name.is_empty() { "&" } else { name });
                }
                rest = behind;
            }
            written.push_str(rest);
            written.push(',');
        }
        written
    }
}

/// Stands for an interpolated part of a name.
const COMPUTED: char = '\u{1}';

/// `@include button(red)`, `@extend .card` and `@use "../variables"`.
fn statement_uses(facts: &mut Facts, statement: &str, line: u32) {
    let (word, rest) = statement
        .split_once(char::is_whitespace)
        .unwrap_or((statement, ""));
    let rest = rest.trim();
    match word {
        "@include" => {
            let name = rest.split(['(', ' ', '{']).next().unwrap_or_default();
            let name = name.rsplit('.').next().unwrap_or_default();
            if valid_ident(name) {
                push_mention(facts, format!("@{name}"), None, line);
            }
        }
        "@extend" => {
            for token in selector_tokens(rest) {
                push_mention(facts, token, None, line);
            }
        }
        "@import" | "@use" | "@forward" => {
            for part in rest.split(',') {
                let quoted = part.trim().split(['"', '\'']).nth(1).unwrap_or_default();
                let file = quoted.rsplit('/').next().unwrap_or_default();
                if !quoted.contains(':') && !file.is_empty() && !file.contains('.') {
                    push_path(facts, &format!("{quoted}.scss"), line);
                }
            }
        }
        _ => {}
    }
}

fn push_selectors(facts: &mut Facts, selector: &str, line: u32, rule: &mut RuleFrame) {
    let mut seen = Vec::new();
    for part in split_selectors(selector) {
        let tokens = selector_tokens(part);
        rule.names.extend(tokens.last().cloned());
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
                let computed = selector[end..].starts_with(COMPUTED);
                if end > start && !computed && valid_ident(&selector[start..end]) {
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

/// A file path that may start at the root of the web server: `/img/a.png`, `~/img/a.png`.
fn is_served_path(literal: &str) -> bool {
    let rest = literal.strip_prefix('~').unwrap_or(literal);
    is_path_literal(rest.strip_prefix('/').unwrap_or(rest))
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

/// Classes, ids and files that the attributes of markup name: `class="card"`,
/// `className={cn("card", open && "open")}`, `src="/logo.svg"`. A name in a value that is put
/// together at run time (`col-{n}`) stays out. HTML reads its files itself.
pub fn class_usages(path: &str, text: &str, facts: &mut Facts) {
    let lower = path.to_ascii_lowercase();
    let template = [
        ".cshtml",
        ".razor",
        ".blade.php",
        ".ejs",
        ".jinja",
        ".jinja2",
        ".j2",
    ]
    .iter()
    .any(|extension| lower.ends_with(extension));
    let component = [".tsx", ".jsx", ".vue", ".svelte", ".astro"]
        .iter()
        .any(|extension| lower.ends_with(extension));
    let html = lower.ends_with(".html") || lower.ends_with(".htm");
    if !template && !component && !html {
        return;
    }
    let bytes = text.as_bytes();
    let mut seen: FastSet<(u32, String)> = FastSet::default();
    let mut line = 1u32;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            line += 1;
            index += 1;
            continue;
        }
        // Nothing else opens a comment or an attribute read here.
        if !matches!(bytes[index], b'<' | b'@' | b'{' | b'c' | b'i' | b's' | b'h') {
            index += 1;
            continue;
        }
        let comment = [("<!--", "-->"), ("@*", "*@"), ("{{--", "--}}")]
            .iter()
            .find(|(open, _)| bytes[index..].starts_with(open.as_bytes()));
        if let Some((open, close)) = comment.filter(|(open, _)| template || *open == "<!--") {
            let start = index + open.len();
            let end = text[start..]
                .find(close)
                .map_or(bytes.len(), |offset| start + offset + close.len());
            line = line.saturating_add(text[index..end].matches('\n').count() as u32);
            index = end;
            continue;
        }
        let Some((name, value)) = attribute(bytes, index) else {
            index += 1;
            continue;
        };
        let (words, end) = attribute_words(text, value);
        match name {
            "class" | "className" => {
                for word in words.iter().flat_map(|part| part.split_ascii_whitespace()) {
                    let word = word.trim_matches(['.', '#']);
                    if valid_ident(word) && seen.insert((line, format!(".{word}"))) {
                        push_mention(facts, format!(".{word}"), scope_at(facts, line), line);
                    }
                }
            }
            "id" if template => {
                if let [word] = words.as_slice()
                    && valid_ident(word)
                    && seen.insert((line, format!("#{word}")))
                {
                    push_mention(facts, format!("#{word}"), scope_at(facts, line), line);
                }
            }
            "src" | "href" if !html => {
                if let [file] = words.as_slice() {
                    let file = file.split(['?', '#']).next().unwrap_or_default();
                    if file.contains('/')
                        && is_served_path(file)
                        && seen.insert((line, file.to_owned()))
                    {
                        push_path(facts, file, line);
                    }
                }
            }
            _ => {}
        }
        line = line.saturating_add(text[index..end].matches('\n').count() as u32);
        index = end;
    }
}

/// The attribute that starts at a byte and the place of its value.
fn attribute(bytes: &[u8], index: usize) -> Option<(&'static str, usize)> {
    let before = index == 0 || matches!(bytes[index - 1], b' ' | b'\t' | b'\n' | b'\r' | b'<');
    if !before || !matches!(bytes[index], b'c' | b'i' | b's' | b'h') {
        return None;
    }
    let name = ["className", "class", "id", "src", "href"]
        .into_iter()
        .find(|name| {
            bytes[index..].starts_with(name.as_bytes())
                && bytes
                    .get(index + name.len())
                    .is_some_and(|next| next.is_ascii_whitespace() || *next == b'=')
        })?;
    let skip = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    let equals = skip(index + name.len());
    (bytes.get(equals) == Some(&b'=')).then(|| (name, skip(equals + 1)))
}

/// The written words of a value and the byte behind it: a quoted string, or the strings of an
/// expression in braces.
fn attribute_words(text: &str, start: usize) -> (Vec<String>, usize) {
    let bytes = text.as_bytes();
    match bytes.get(start) {
        Some(&quote @ (b'"' | b'\'')) => {
            let end = string_end(bytes, start, quote);
            let inner = &text[start + 1..end.saturating_sub(1).max(start + 1)];
            (vec![without_expressions(inner)], end)
        }
        Some(b'{') => {
            let mut words = Vec::new();
            let mut depth = 0_usize;
            let mut at = start;
            while at < bytes.len() {
                match bytes[at] {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return (words, at + 1);
                        }
                    }
                    quote @ (b'"' | b'\'' | b'`') => {
                        let end = string_end(bytes, at, quote);
                        let inner = &text[at + 1..end.saturating_sub(1).max(at + 1)];
                        words.push(without_expressions(&inner.replace("${", "{")));
                        at = end;
                        continue;
                    }
                    _ => {}
                }
                at += 1;
            }
            // Never closed: no attribute of this file.
            (Vec::new(), start + 1)
        }
        _ => (Vec::new(), start.max(1)),
    }
}

/// `nav-link {active} col-{n}`: an expression leaves a mark that makes the word around it
/// invalid.
fn without_expressions(value: &str) -> String {
    const EXPRESSIONS: [(&str, &str); 5] = [
        ("{{", "}}"),
        ("{", "}"),
        ("<%", "%>"),
        ("<?", "?>"),
        ("@(", ")"),
    ];
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    'text: while let Some(first) = rest.chars().next() {
        for (open, close) in EXPRESSIONS {
            if let Some(behind) = rest.strip_prefix(open) {
                out.push(COMPUTED);
                rest = behind
                    .find(close)
                    .map_or("", |end| &behind[end + close.len()..]);
                continue 'text;
            }
        }
        out.push(first);
        rest = &rest[first.len_utf8()..];
    }
    out
}

fn scope_at(facts: &Facts, line: u32) -> Option<u32> {
    facts
        .symbols
        .iter()
        .rposition(|symbol| symbol.line <= line && line <= symbol.end_line)
        .and_then(|position| u32::try_from(position).ok())
}

fn push_mention(facts: &mut Facts, name: String, scope: Option<u32>, line: u32) {
    facts.refs.push(Ref {
        kind: RefKind::Mention,
        name: name.into(),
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
        let facts = extract(text, false);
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
        let text = "export function Page() {\n  return <div className=\"card featured\" className={cn(\"open\", { wide }, `col-${n} fixed`)} />;\n}\n";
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
        let names = [".card", ".featured", ".open", ".fixed"];
        assert_eq!(refs, names.map(|name| (name, 2, Some(0))));
    }

    #[test]
    fn only_the_written_part_of_a_value_names_classes() {
        let text = "<div class=\"{{ dynamic }} real\" data-class=\".fake\"></div><div class={foo}></div><div class={`template ${x}`}></div>\n";
        let mut facts = Facts::default();
        class_usages("index.html", text, &mut facts);
        let names: Vec<&str> = facts
            .refs
            .iter()
            .map(|reference| reference.name.as_str())
            .collect();
        assert_eq!(names, [".real", ".template"]);
    }

    #[test]
    fn templates_name_the_files_they_serve() {
        let text = "@* <img src=\"~/old.png\" /> *@\n<div class=\"hero @(open ? \"a\" : \"b\")\">\n  <img src=\"~/images/arrow.svg\" />\n  <link href=\"~/css/app.css?v=1\" />\n  <a href=\"/about\" id=\"top\">x</a>\n</div>\n";
        let mut facts = Facts::default();
        class_usages("Pages/Index.cshtml", text, &mut facts);
        let refs: Vec<(&str, u32)> = facts
            .refs
            .iter()
            .map(|reference| (reference.name.as_str(), reference.line))
            .collect();
        assert_eq!(
            refs,
            [
                (".hero", 2),
                ("~/images/arrow.svg", 3),
                ("~/css/app.css", 4),
                ("#top", 5),
            ]
        );
    }

    #[test]
    fn nested_rules_name_what_they_compile_to() {
        let text = "@use \"../variables\";\n// .comment {}\n@mixin round($size) { border: $size }\n.card {\n  &__title, &-foot { color: red }\n  &:hover &.open { @include round(2px) }\n  .col-#{$n} { .inner { @extend .base; } }\n  @media print { &--flat { x: y } }\n}\n";
        let facts = extract(text, true);
        let names: Vec<(&str, u32)> = facts
            .symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.line))
            .collect();
        assert_eq!(
            names,
            [
                ("@round", 3),
                (".card", 4),
                (".card__title", 5),
                (".card-foot", 5),
                (".open", 6),
                (".inner", 7),
                (".card--flat", 8),
            ]
        );
        let refs: Vec<&str> = facts.refs.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(refs, ["../variables.scss", "@round", ".base"]);
    }
}
