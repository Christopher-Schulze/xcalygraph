//! Markdown and other prose documents: headings as symbols, relative links as path references,
//! backticked identifiers and paths as mentions (`docs/documentation.md`, Facts and Resolution).

use crate::domain::facts::{self, Facts, Ref, RefKind, SymKind, Symbol};

pub fn extract(text: &str) -> Facts {
    let mut facts = Facts::default();
    let mut fence: Option<&str> = None;
    // Open headings by level, as symbol indices.
    let mut open: Vec<(usize, u32)> = Vec::new();
    let mut first_paragraph: Vec<&str> = Vec::new();
    let mut paragraph_done = false;
    let line_count = text.lines().count() as u32;
    // YAML (`---`) or TOML (`+++`) front matter: metadata, not prose; `title:` describes the file.
    let mut front_matter: Option<&str> = text
        .lines()
        .next()
        .map(str::trim_end)
        .filter(|first| matches!(*first, "---" | "+++"));
    let mut title: Option<String> = None;
    for (index, line) in text.lines().enumerate() {
        let number = index as u32 + 1;
        let trimmed = line.trim_start();
        if let Some(marker) = front_matter {
            if index > 0 && line.trim_end() == marker {
                front_matter = None;
            } else if let Some(value) = line
                .strip_prefix("title:")
                .or_else(|| line.strip_prefix("title ="))
            {
                title = Some(value.trim().trim_matches(['"', '\'']).to_owned());
            }
            continue;
        }
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            } else if !trimmed.is_empty() {
                for name in uppercase_mentions(line) {
                    facts.refs.push(Ref {
                        kind: RefKind::EnvMention,
                        name: name.into(),
                        qualifier: None,
                        scope: open.last().map(|&(_, symbol)| symbol),
                        line: number,
                        arity: facts::NO_ARITY,
                        byte: facts::NO_BYTE,
                    });
                }
            }
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = Some(&trimmed[..3]);
            continue;
        }
        if let Some(level) = heading_level(trimmed) {
            let title = trimmed[level..].trim().trim_end_matches('#').trim();
            if title.is_empty() {
                continue;
            }
            while open
                .last()
                .is_some_and(|&(open_level, _)| open_level >= level)
            {
                if let Some((_, closed)) = open.pop() {
                    facts.symbols[closed as usize].end_line = number - 1;
                }
            }
            let parent = open.last().map(|&(_, symbol)| symbol);
            let id = facts.symbols.len() as u32;
            facts.symbols.push(Symbol {
                kind: Some(SymKind::Heading),
                name: title.into(),
                parent,
                line: number,
                end_line: line_count,
                exported: true,
                ..Symbol::default()
            });
            open.push((level, id));
            push_links(&mut facts, line, Some(id), number);
            paragraph_done |= !first_paragraph.is_empty();
            continue;
        }
        if !paragraph_done {
            if trimmed.is_empty() {
                paragraph_done = !first_paragraph.is_empty();
            } else if !trimmed.starts_with(['<', '!', '[', '|', '-', '*', '>']) {
                first_paragraph.push(trimmed);
            }
        }
        let scope = open.last().map(|&(_, symbol)| symbol);
        push_links(&mut facts, line, scope, number);
        for mention in mentions(line) {
            facts.refs.push(Ref {
                kind: RefKind::Mention,
                name: mention.into(),
                qualifier: None,
                scope,
                line: number,
                arity: facts::NO_ARITY,
                byte: crate::domain::facts::NO_BYTE,
            });
        }
    }
    let doc = match title.filter(|title| !title.is_empty()) {
        Some(title) if first_paragraph.is_empty() => title,
        Some(title) => format!("{title}: {}", first_paragraph.join(" ")),
        None => first_paragraph.join(" "),
    };
    facts.doc = facts::clip_space(&doc, 400);
    facts
}

fn push_links(facts: &mut Facts, line: &str, scope: Option<u32>, number: u32) {
    for target in links(line) {
        facts.refs.push(Ref {
            kind: RefKind::Path,
            name: target.into(),
            qualifier: None,
            scope,
            line: number,
            arity: facts::NO_ARITY,
            byte: facts::NO_BYTE,
        });
    }
}

/// Lines after YAML/TOML front matter, keeping original line numbers for section indexing.
/// A file that opens with `---`/`+++` and never closes it is all metadata (as [`extract`] does).
pub fn body_lines(text: &str) -> impl Iterator<Item = (u32, &str)> {
    let mut skip = 0usize;
    if let Some(marker) = text
        .lines()
        .next()
        .map(str::trim_end)
        .filter(|first| matches!(*first, "---" | "+++"))
    {
        let mut closed = false;
        for (index, line) in text.lines().enumerate().skip(1) {
            if line.trim_end() == marker {
                skip = index + 1;
                closed = true;
                break;
            }
        }
        if !closed {
            skip = text.lines().count();
        }
    }
    text.lines()
        .enumerate()
        .skip(skip)
        .map(|(index, line)| (index as u32 + 1, line))
}

fn heading_level(line: &str) -> Option<usize> {
    let level = line.bytes().take_while(|&byte| byte == b'#').count();
    ((1..=6).contains(&level) && line.as_bytes().get(level) == Some(&b' ')).then_some(level)
}

/// Relative targets of `[text](target)`, `![alt](target)` and reference definitions
/// `[name]: target`; URLs and mail links are skipped, query parts are cut, a `#fragment` stays
/// (`setup.md#install`, `#usage`) so it can name a heading.
fn links(line: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let trimmed = line.trim_start();
    if trimmed.starts_with('[')
        && let Some((label, rest)) = trimmed[1..].split_once("]:")
        && !label.is_empty()
        && !label.contains(']')
    {
        let raw = rest.split_whitespace().next().unwrap_or_default();
        let target = raw
            .trim_matches(['<', '>'])
            .split('?')
            .next()
            .unwrap_or_default();
        let external =
            target.contains("://") || target.starts_with("mailto:") || target.starts_with("tel:");
        if !target.is_empty() && !external {
            targets.push(target.to_owned());
        }
        return targets;
    }
    let mut rest = line;
    while let Some(start) = rest.find("](") {
        rest = &rest[start + 2..];
        let Some(end) = rest.find(')') else { break };
        let raw = rest[..end].split_whitespace().next().unwrap_or_default();
        rest = &rest[end..];
        let target = raw
            .trim_matches(['<', '>'])
            .split('?')
            .next()
            .unwrap_or_default();
        let external =
            target.contains("://") || target.starts_with("mailto:") || target.starts_with("tel:");
        if !target.is_empty() && !external {
            targets.push(target.to_owned());
        }
    }
    targets
}

/// Backticked identifiers (`Store`, `store.Get`, `crate::x`) and relative paths (`src/a.rs`).
fn mentions(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut parts = line.split('`');
    parts.next();
    while let (Some(inside), _) = (parts.next(), parts.next()) {
        let inside = inside.trim().trim_end_matches("()");
        let identifier_like = !inside.is_empty()
            && inside.len() <= 120
            && inside
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':' | '/' | '-'))
            && inside.chars().any(char::is_alphabetic)
            && !inside.starts_with('-');
        if identifier_like && !found.iter().any(|existing| existing == inside) {
            found.push(inside.to_owned());
        }
    }
    found
}

/// Whole uppercase environment-like tokens inside a fenced example, not paths or mixed-case code.
fn uppercase_mentions(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut found = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let is_alphanumeric = bytes[start].is_ascii_alphanumeric() || bytes[start] == b'_';
        if !is_alphanumeric {
            start += 1;
            continue;
        }
        let end = (start..bytes.len())
            .find(|&at| !(bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_'))
            .unwrap_or(bytes.len());
        let candidate = &line[start..end];
        let path_boundary = |byte: u8| matches!(byte, b'.' | b'/' | b'\\' | b'-');
        if candidate.len() >= 3
            && !candidate.ends_with('_')
            && start
                .checked_sub(1)
                .is_none_or(|at| !path_boundary(bytes[at]))
            && (end == bytes.len() || !path_boundary(bytes[end]))
            && candidate.bytes().any(|byte| byte.is_ascii_uppercase())
            && candidate
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            found.push(candidate);
        }
        start = end;
    }
    found
}

#[cfg(test)]
mod tests {
    #[test]
    fn front_matter_anchors_and_reference_definitions() {
        let facts =
            extract("---\ntitle: Guide\n---\n\n# Guide\n\nSee [a](b.md#c).\n\n[ref]: ./d.md\n");
        assert_eq!(facts.doc, "Guide: See [a](b.md#c).");
        let paths: Vec<&str> = facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Path)
            .map(|reference| reference.name.as_str())
            .collect();
        assert_eq!(paths, ["b.md#c", "./d.md"]);
        assert_eq!(facts.symbols.len(), 1);
        let body: Vec<(u32, &str)> = body_lines("---\ntitle: Guide\n---\n\n# Guide\n").collect();
        assert_eq!(body, [(4, ""), (5, "# Guide")]);
    }

    use super::*;

    #[test]
    fn headings_links_and_mentions() {
        let text = "# Guide\n\nIntro text about `Store`.\nSee [api](docs/api.md#x) and [site](https://x.io).\n\n## Usage\n\nCall `store.Get()` from `src/store.go`, not `-v` or `a b`.\n\n```go\n# not a heading [x](y.md)\nexport BASH_COMP_DEBUG_FILE=/tmp/debug\nexport LOWER_case=/tmp/debug\nexport LOWER_=/tmp/debug\n/path/FENCED_PATH\nOTHER.FENCED_DOT\n```\n### Deep\n![logo](assets/logo.png)\n# Next\n";
        let facts = extract(text);
        let headings: Vec<(&str, u32, u32, Option<u32>)> = facts
            .symbols
            .iter()
            .map(|symbol| {
                (
                    symbol.name.as_ref(),
                    symbol.line,
                    symbol.end_line,
                    symbol.parent,
                )
            })
            .collect();
        assert_eq!(
            headings,
            [
                ("Guide", 1, 19, None),
                ("Usage", 6, 19, Some(0)),
                ("Deep", 18, 19, Some(1)),
                ("Next", 20, 20, None),
            ]
        );
        let refs: Vec<(RefKind, &str, Option<u32>)> = facts
            .refs
            .iter()
            .map(|r| (r.kind, r.name.as_str(), r.scope))
            .collect();
        assert_eq!(
            refs,
            [
                (RefKind::Mention, "Store", Some(0)),
                (RefKind::Path, "docs/api.md#x", Some(0)),
                (RefKind::Mention, "store.Get", Some(1)),
                (RefKind::Mention, "src/store.go", Some(1)),
                (RefKind::EnvMention, "BASH_COMP_DEBUG_FILE", Some(1)),
                (RefKind::Path, "assets/logo.png", Some(2)),
            ]
        );
        assert_eq!(facts.refs[4].line, 12);
        assert_eq!(
            facts.doc,
            "Intro text about `Store`. See [api](docs/api.md#x) and [site](https://x.io)."
        );
    }
}
