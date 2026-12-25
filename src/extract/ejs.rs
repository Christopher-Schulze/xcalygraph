//! EJS templates and the code that renders them. A template holds two programs: scriptlets and
//! shown values run on the server, inline scripts and event attributes in the browser. Each is
//! kept at its place while the rest is blanked, and the JavaScript reader reads it with the right
//! lines. Includes, layouts, rendered views and functions of `app.locals`, which EJS and Express
//! look up, become references of their own form (`facts::EJS_NAME`), resolved in
//! `src/resolve/ejs.rs`.

use super::constant_reads::Scopes;
use super::engine::{Parsed, Spans};
use super::fast::lexer::{Lexer, Tok};
use super::html;
use super::markup::markup_tag;
use super::paired::Paired;
use crate::domain::corpus::FileRecord;
use crate::domain::facts::{
    EJS_NAME, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind,
    Symbol,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;
use std::ops::Range;

/// Bytes that the end of an event attribute is looked for.
const LONGEST_EVENT: usize = 1 << 12;
/// Calls of one chain and brackets around a place that are followed.
const LONGEST_CHAIN: usize = 64;

pub(super) fn extract(record: &FileRecord, content: &[u8], identities: bool) -> Parsed {
    let text = String::from_utf8_lossy(content);
    let Split {
        server,
        page,
        legacy,
    } = split(&text);
    let source = FileRecord {
        file_type: Some(FileType::JavaScript),
        ..record.clone()
    };
    let read = |code: &str| {
        let mut parsed = super::extract_inner(&source, code.as_bytes(), identities);
        // A script of a page renders no view.
        let facts = &mut parsed.facts;
        facts.refs.retain(|it| {
            let form = it.qualifier.as_deref().unwrap_or("");
            !form.starts_with(EJS_NAME)
        });
        parsed
    };
    let mut parsed = read(&server);
    let mut stated = Vec::new();
    names(&server, legacy, &mut parsed.facts, &mut stated);
    let own = parsed.facts.symbols.len();
    let mut ranges = Vec::new();
    for range in html::script_blocks(&page) {
        let code = nested_events(&page[range.clone()]);
        let line = html::line_offset(&page, range.start);
        html::merge_script(
            &mut parsed,
            read(&code),
            line,
            u32::try_from(range.start).unwrap_or(NO_BYTE),
            identities,
        );
        ranges.push(format!("{}-{}", range.start, range.end));
    }
    let (events, scripts) = attributes(&page, &mut ranges);
    if let Some(events) = events {
        html::merge_script(&mut parsed, read(&events), 0, 0, identities);
    }
    stated.extend(scripts.iter().map(|path| format!("script\t{path}")));
    stated.push(format!("browser\t{own}\t{}", ranges.join(",")));
    store(&mut parsed.facts, stated);
    parsed
}

/// Includes, layouts and partials of the server program.
fn names(server: &str, legacy: Vec<(String, u32)>, facts: &mut Facts, stated: &mut Vec<String>) {
    for (name, line) in legacy {
        push(facts, "include", &name, line, None);
        stated.push(format!("include\t{name}"));
    }
    push(facts, "around", "", 1, None);
    let bound: FastSet<String> = facts
        .symbols
        .iter()
        .map(|it| it.name.to_string())
        .chain(facts.bindings.iter().map(|it| it.name.to_string()))
        .collect();
    let words = Script::new(server);
    for at in 0..words.count() {
        // `partial` is the include of Hexo.
        let form = words.at(at);
        if !matches!(form, "include" | "layout" | "partial")
            || words.at(at + 1) != "("
            || matches!(words.before(at, 1), "." | "function")
            || bound.contains(form)
        {
            continue;
        }
        let parts = words.arguments(at + 1);
        let Some(first) = parts.first() else { continue };
        for (name, line) in words.texts(first.clone()) {
            push(facts, form, name, line, None);
            stated.push(format!("{form}\t{name}"));
            for key in parts
                .get(1)
                .map_or_else(Vec::new, |data| words.keys(data.start))
            {
                stated.push(format!("given\t{name}\t{key}"));
            }
        }
    }
}

/// Stores what other files have to know as one fact of the file.
fn store(facts: &mut Facts, mut lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    lines.dedup();
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.retain(|identity| identity.kind != SourceIdentityKind::EjsViews);
    identities.push(SourceIdentity {
        kind: SourceIdentityKind::EjsViews,
        index: 0,
        identity: lines.join("\n"),
    });
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

fn push(facts: &mut Facts, form: &str, name: &str, line: u32, scope: Option<u32>) {
    facts.refs.push(Ref {
        kind: RefKind::Path,
        name: name.into(),
        qualifier: Some(format!("{EJS_NAME}{form}").into()),
        scope,
        line,
        arity: NO_ARITY,
        byte: NO_BYTE,
    });
}

/// The two halves of a template, both as long as the text.
struct Split {
    /// Scriptlets as statements, shown values as `;(value);`.
    server: String,
    /// The page: a shown value stands as a word, everything else of a tag is blank.
    page: String,
    /// Includes of the old form `<% include header %>`.
    legacy: Vec<(String, u32)>,
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if !matches!(byte, b'\n' | b'\r') {
            *byte = b' ';
        }
    }
}

fn split(text: &str) -> Split {
    let bytes = text.as_bytes();
    let mut server = bytes.to_vec();
    let mut page = bytes.to_vec();
    let mut legacy = Vec::new();
    let (mut at, mut line, mut counted) = (0, 1_u32, 0);
    while let Some(next) = memchr::memmem::find(&bytes[at..], b"<%") {
        blank(&mut server[at..at + next]);
        let start = at + next;
        line += memchr::memchr_iter(b'\n', &bytes[counted..start]).count() as u32;
        counted = start;
        let mark = bytes.get(start + 2).copied().unwrap_or(0);
        let from = start + 2 + usize::from(matches!(mark, b'=' | b'-' | b'_' | b'#' | b'%'));
        // `<%%` is the text `<%`.
        if mark == b'%' {
            blank(&mut server[start..from]);
            blank(&mut page[start..from]);
            at = from;
            continue;
        }
        let from = from.min(bytes.len());
        let close =
            memchr::memmem::find(&bytes[from..], b"%>").map_or(bytes.len(), |end| from + end);
        let end = (close + 2).min(bytes.len());
        let trimmed = close > from && matches!(bytes[close - 1], b'-' | b'_');
        let code = from..close - usize::from(trimmed);
        blank(&mut server[start..end]);
        blank(&mut page[start..end]);
        at = end;
        let shown = matches!(mark, b'=' | b'-');
        if shown {
            // On its first line alone: a word on two lines would be two.
            for byte in page[start..end]
                .iter_mut()
                .take_while(|byte| **byte == b' ')
            {
                *byte = b'_';
            }
        }
        let written = text.get(code.clone()).unwrap_or("");
        if mark == b'#' || written.trim().is_empty() {
            continue;
        }
        let old = written.trim().strip_prefix("include ").map(str::trim);
        if let Some(name) = old.filter(|name| !name.starts_with('(')) {
            legacy.push((name.trim_matches(['\'', '"']).to_owned(), line));
            continue;
        }
        let length = code_length(written, shown);
        server[code.start..code.start + length].copy_from_slice(&written.as_bytes()[..length]);
        if shown && end >= code.end + 2 {
            server[start + 1..start + 3].copy_from_slice(b";(");
            server[end - 2..end].copy_from_slice(b");");
        }
    }
    blank(&mut server[at..]);
    Split {
        server: String::from_utf8(server).unwrap_or_default(),
        page: String::from_utf8(page).unwrap_or_default(),
        legacy,
    }
}

/// How much of a tag is code: a line comment at its end is none, and a shown value ends in front
/// of its `;`.
fn code_length(code: &str, shown: bool) -> usize {
    let mut length = code.len();
    if code.contains("//")
        && let Some(last) = Lexer::new_ts(code.as_bytes()).last()
        && last.kind == Tok::LineComment
    {
        length = last.start as usize;
    }
    if shown {
        length = code[..length]
            .trim_end_matches(|ch: char| ch == ';' || ch.is_whitespace())
            .len();
    }
    length
}

/// The event attributes of a page as one program at their places, if there are any, and the
/// scripts that it loads from its own site.
fn attributes(page: &str, ranges: &mut Vec<String>) -> (Option<String>, Vec<String>) {
    let bytes = page.as_bytes();
    let mut code: Option<Vec<u8>> = None;
    let mut scripts = Vec::new();
    let mut at = 0;
    while let Some(next) = memchr::memchr(b'<', &bytes[at..]) {
        at += next;
        if page[at..].starts_with("<!--") {
            at = page[at..]
                .find("-->")
                .map_or(page.len(), |end| at + end + 3);
            continue;
        }
        // A tag that nothing ends is text.
        let head = &page[..page.floor_char_boundary(at + LONGEST_EVENT)];
        let Some(tag) = markup_tag(head, at).filter(|tag| tag.terminated && !tag.closing) else {
            at += 1;
            continue;
        };
        if tag.name.eq_ignore_ascii_case("script") {
            scripts.extend(loaded(&page[tag.start..tag.end]));
        }
        let mut from = tag.start + 1 + tag.name.len();
        while let Some(sign) = memchr::memchr(b'=', &bytes[from..tag.end]) {
            let sign = from + sign;
            from = sign + 1;
            let quote = bytes[from];
            if !matches!(quote, b'"' | b'\'') {
                continue;
            }
            let Some(end) = memchr::memchr(quote, &bytes[from + 1..tag.end]) else {
                break;
            };
            let value = from + 1..from + 1 + end;
            from = value.end + 1;
            let script = decoded(&page[value.clone()]);
            if is_event(page, sign) && is_closed(&script) {
                let code = code.get_or_insert_with(|| {
                    let mut empty = bytes.to_vec();
                    blank(&mut empty);
                    empty
                });
                code[value.start - 1] = b';';
                code[value.clone()].copy_from_slice(script.as_bytes());
                code[value.end] = b';';
                ranges.push(format!("{}-{}", value.start, value.end));
            }
        }
        at = tag.end;
    }
    let code = code.and_then(|code| String::from_utf8(code).ok());
    (code, scripts)
}

/// `&quot;` and its likes as what they stand for, with blanks behind it.
fn decoded(value: &str) -> String {
    let mut decoded = value.to_owned();
    if value.contains('&') {
        for (entity, sign) in [
            ("&quot;", "\"     "),
            ("&#39;", "'    "),
            ("&#x27;", "'     "),
            ("&apos;", "'     "),
            ("&lt;", "<   "),
            ("&gt;", ">   "),
            ("&amp;", "&    "),
        ] {
            decoded = decoded.replace(entity, sign);
        }
    }
    decoded
}

/// Whether every bracket of a script has its partner, so it cannot break what follows.
fn is_closed(script: &str) -> bool {
    let words = Script::new(script);
    (0..words.count()).all(|at| {
        let bracket = matches!(words.at(at), "(" | "[" | "{" | ")" | "]" | "}");
        let partner = words.partner[at] as usize;
        !bracket || partner != at && partner < words.count()
    })
}

/// `js/page.js` of `<script src="<%= base %>/js/page.js?v=1">`; the shown value is a word here.
fn loaded(tag: &str) -> Option<String> {
    let at = tag
        .match_indices("src=")
        .find(|(at, _)| tag.as_bytes()[at - 1].is_ascii_whitespace())?
        .0;
    let value = &tag[at + 4..];
    let quote = value.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
    let path = value[1..].split([quote, '?', '#']).next()?;
    let path = path
        .trim_start_matches("___")
        .trim_start_matches(['_', '.', '/']);
    let own = path.ends_with(".js") && !path.contains("//") && !path.contains("___");
    own.then(|| path.to_owned())
}

/// Whether the attribute in front of the `=` at `at` is one of an event.
fn is_event(text: &str, at: usize) -> bool {
    let name = &text.as_bytes()[..at];
    let start = name
        .iter()
        .rposition(|byte| !byte.is_ascii_alphanumeric())
        .map_or(0, |start| start + 1);
    let apart = start > 0 && matches!(name[start - 1], b' ' | b'\t' | b'\n' | b'\r' | b'[');
    at - start > 3 && apart && name[start..].starts_with(b"on")
}

/// A script whose template strings hold tags with events: `<b onclick="stop('${id}')">` calls
/// `stop`, written as `${stop('${id}')}` at the same place.
fn nested_events(script: &str) -> String {
    let mut code = script.as_bytes().to_vec();
    if !script.contains('`') {
        return script.to_owned();
    }
    let mut behind = 0;
    for token in Lexer::new_ts(script.as_bytes()).filter(|token| token.kind == Tok::RawStr) {
        let segment = token.start as usize..token.end as usize;
        let mut from = segment.start.max(behind);
        while from < segment.end
            && let Some(sign) = memchr::memchr(b'=', &script.as_bytes()[from..segment.end])
        {
            let sign = from + sign;
            from = sign + 1;
            let Some(end) = nested_event(script, sign) else {
                continue;
            };
            code[sign..sign + 2].copy_from_slice(b"${");
            code[end] = b'}';
            from = end + 1;
            behind = from;
        }
    }
    String::from_utf8(code).unwrap_or_default()
}

/// The closing quote of an event attribute, if it holds one plain call.
fn nested_event(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(at + 1)?;
    if !is_event(text, at) || !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let last = bytes.len().min(at + LONGEST_EVENT);
    let end = at + 2 + memchr::memchr(quote, &bytes[at + 2..last])?;
    let call = text.get(at + 2..end)?;
    let words = Script::new(call);
    let single = words.is_word(0)
        && words.at(1) == "("
        && words.behind(1) == words.count()
        && words.at(words.count() - 1) == ")";
    (single && !call.contains(['\n', '`'])).then_some(end)
}

/// The tokens of a script with the partner of every bracket.
pub(super) struct Script<'t>(Paired<'t>);

impl<'t> std::ops::Deref for Script<'t> {
    type Target = Paired<'t>;

    fn deref(&self) -> &Paired<'t> {
        &self.0
    }
}

impl<'t> Script<'t> {
    pub(super) fn new(text: &'t str) -> Self {
        Self(Paired::new(text, Lexer::new_ts(text.as_bytes())))
    }

    fn string(&self, index: usize) -> Option<&'t str> {
        let (_, text) = self.quoted(index)?;
        (!text.contains("${")).then_some(text)
    }

    /// The names that an argument can be: a string or `wide ? 'a' : 'b'`.
    fn texts(&self, part: Range<usize>) -> Vec<(&'t str, u32)> {
        let mut found = Vec::new();
        let mut at = part.start;
        while at < part.end {
            if self.opens(at) {
                at = self.behind(at);
                continue;
            }
            let before = if at == part.start {
                ""
            } else {
                self.before(at, 1)
            };
            let after = if at + 1 == part.end {
                ""
            } else {
                self.at(at + 1)
            };
            if matches!(before, "" | "?" | ":" | "|")
                && matches!(after, "" | ":" | "|")
                && let Some(text) = self.string(at)
            {
                found.push((text, self.line(at)));
            }
            at += 1;
        }
        found
    }

    /// The keys of the object that starts at `open`; `...` for one that is spread.
    fn keys(&self, open: usize) -> Vec<&'t str> {
        if self.at(open) != "{" {
            return if self.at(open).is_empty() {
                Vec::new()
            } else {
                vec!["..."]
            };
        }
        self.arguments(open)
            .into_iter()
            // `helpers: app.locals.helpers` hands over what every template has.
            .filter(|entry| {
                let last = entry.end - 1;
                self.at(last) != self.at(entry.start)
                    || self.before(last, 2) != "locals"
                    || entry.len() < 3
            })
            .map(|entry| {
                if self.at(entry.start) == "." {
                    "..."
                } else {
                    self.string(entry.start).unwrap_or(self.at(entry.start))
                }
            })
            .collect()
    }

    /// The value of a key of the object at `open`: its first token, none for `{ layout }`.
    fn value(&self, open: usize, key: &str) -> Option<Option<usize>> {
        if self.at(open) != "{" {
            return None;
        }
        self.arguments(open).into_iter().find_map(|entry| {
            let own = self.string(entry.start).unwrap_or(self.at(entry.start));
            (own == key).then(|| (self.at(entry.start + 1) == ":").then_some(entry.start + 2))
        })
    }

    /// The end of the expression that starts at `at`.
    fn end(&self, mut at: usize) -> usize {
        while at < self.count() {
            if self.opens(at) {
                at = self.behind(at);
            } else if matches!(self.at(at), "," | ";" | ")" | "]" | "}") {
                return at;
            } else {
                at += 1;
            }
        }
        at
    }

    /// The folder that an expression names: `//` and what follows start at the folder of the
    /// file, everything else at the root of the project.
    fn folder(&self, range: Range<usize>, depth: usize) -> Option<String> {
        let (start, end) = (range.start, range.end);
        if depth > 4 || start >= end {
            return None;
        }
        // `__dirname + '/views'`
        let mut at = start;
        while at < end {
            if self.opens(at) {
                at = self.behind(at);
                continue;
            }
            if self.at(at) == "+" {
                let first = self.folder(start..at, depth + 1)?;
                let rest = self.string(at + 1).filter(|_| at + 2 == end)?;
                return Some(format!("{first}{rest}"));
            }
            at += 1;
        }
        if self.at(start) == "`${" && self.at(start + 1) == "__dirname" && end == start + 4 {
            // `${__dirname}/views`
            return Some(format!("//{}", self.at(start + 3).strip_suffix('`')?));
        }
        if end == start + 1 {
            if let Some(text) = self.string(start) {
                return Some(text.trim_start_matches("./").to_owned());
            }
            if self.at(start) == "__dirname" {
                return Some("//".to_owned());
            }
            // `const views = path.join(..)`
            let name = self.at(start);
            let stated = (3..self.count()).find(|&at| {
                self.before(at, 2) == name
                    && self.before(at, 1) == "="
                    && matches!(self.before(at, 3), "const" | "let" | "var")
            })?;
            let line = self.line(stated);
            let end = (stated..self.end(stated))
                .find(|&at| self.line(at) > line + 3)
                .unwrap_or(self.end(stated));
            return self.folder(stated..end, depth + 1);
        }
        // `import.meta.dirname`
        if self.at(end - 1) == "dirname" && self.before(end - 1, 2) == "meta" {
            return Some("//".to_owned());
        }
        let open = (start..end).find(|&at| self.at(at) == "(")?;
        if self.behind(open) != end {
            return None;
        }
        let parts = self.arguments(open);
        match self.before(open, 1) {
            "cwd" => Some(String::new()),
            "join" | "resolve" => {
                let mut folder = String::new();
                for part in parts {
                    let part = self.folder(part, depth + 1)?;
                    if part.starts_with("//") {
                        folder = part;
                    } else {
                        if !folder.is_empty() && !folder.ends_with('/') {
                            folder.push('/');
                        }
                        folder.push_str(part.trim_start_matches('/'));
                    }
                }
                Some(folder)
            }
            "dirname" => {
                // `path.dirname(fileURLToPath(import.meta.url))` is the folder of the file.
                let inner = parts.first()?.clone();
                let own = inner
                    .clone()
                    .any(|at| matches!(self.at(at), "url" | "__filename"));
                if own {
                    return Some("//".to_owned());
                }
                let folder = self.folder(inner, depth + 1)?;
                Some(format!("{}/..", folder.trim_end_matches('/')).replacen(
                    "/..",
                    "//..",
                    usize::from(folder == "//"),
                ))
            }
            _ => None,
        }
    }

    /// What the chain in front of the method at `at` starts with: `res` of
    /// `res.status(404).render(`; nothing for a call `$(x).render(`.
    fn chain_start(&self, at: usize) -> &'t str {
        let Some(mut link) = at.checked_sub(2) else {
            return "";
        };
        for _ in 0..LONGEST_CHAIN {
            let called = self.at(link) == ")";
            if called {
                let open = self.partner[link] as usize;
                if open >= link || open == 0 {
                    return "";
                }
                link = open - 1;
            }
            if self.before(link, 1) == "." && link > 1 {
                link -= 2;
                continue;
            }
            return if called { "" } else { self.at(link) };
        }
        ""
    }
}

/// Whether a script says anything about views: a glance that spares most scripts the reading.
fn is_host(source: &str) -> bool {
    let bytes = source.as_bytes();
    let any = |words: &[&str]| {
        words
            .iter()
            .any(|word| memchr::memmem::find(bytes, word.as_bytes()).is_some())
    };
    // `res.render('page')`, `res.status(404).render(page)`; `this.render()` renders no view.
    let renders = memchr::memmem::find_iter(bytes, b".render(").any(|at| {
        let before = &source[..at];
        let given = bytes.get(at + 8).is_some_and(|byte| *byte != b')');
        given
            && (before.ends_with(')')
                || ["res", "response", "reply", "app"]
                    .iter()
                    .any(|word| before.ends_with(word)))
    });
    // `app.locals.format = ..`
    let locals = memchr::memmem::find_iter(bytes, b".locals.").any(|at| {
        let rest = &source[at + 8..];
        let end = rest
            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let value = rest[end..]
            .trim_start()
            .strip_prefix('=')
            .map(str::trim_start);
        value.is_some_and(|value| {
            // A plain value declares nothing.
            value.starts_with(['{', '(']) || value.starts_with("function") || {
                let line = value.lines().next().unwrap_or("");
                line.contains("=>") || value.starts_with("async")
            }
        })
    });
    renders
        || locals
        || any(&[
            "'views'",
            "\"views\"",
            "view engine",
            "helper.register(",
            "express-ejs-layouts",
            "ejs-mate",
        ])
}

/// What a script states for templates: its applications with their view folders, engines and
/// layouts, the views that it renders, and functions of `locals`.
pub(super) fn host<'t>(
    source: &str,
    lexed: &dyn Fn() -> &'t Script<'t>,
    spans: &Spans,
    facts: &mut Facts,
) {
    if !is_host(source) {
        return;
    }
    let words = lexed();
    // `const admin = express()`
    let mut applications: Vec<&str> = (3..words.count())
        .filter(|&at| {
            words.at(at) == "express" && words.at(at + 1) == "(" && words.before(at, 1) == "="
        })
        .map(|at| words.before(at, 2))
        .collect();
    let mut stated: Vec<String> = applications.iter().map(|it| format!("app\t{it}")).collect();
    if !applications.contains(&"app") {
        applications.push("app");
    }
    let mut host = Host {
        scopes: Scopes::new(spans),
        words,
        applications: &applications,
        facts,
        stated: &mut stated,
    };
    for at in 0..words.count() {
        host.read(at);
    }
    store(facts, stated);
}

struct Host<'h, 't> {
    words: &'h Script<'t>,
    scopes: Scopes<'h>,
    applications: &'h [&'t str],
    facts: &'h mut Facts,
    stated: &'h mut Vec<String>,
}

impl<'t> Host<'_, 't> {
    fn read(&mut self, at: usize) {
        let words = self.words;
        if words.tokens[at].kind == Tok::Punct {
            return;
        }
        let called = || words.at(at + 1) == "(" && words.before(at, 1) == ".";
        match words.at(at) {
            "set" if called() => self.setting(at),
            "render" if called() => self.render(at),
            // `hexo.extend.helper.register('tags', function () {})`
            "register"
                if called()
                    && words.before(at, 2) == "helper"
                    && words.before(at, 4) == "extend" =>
            {
                let parts = words.arguments(at + 1);
                if let [name, value] = parts.as_slice()
                    && let Some(name) = words.string(name.start)
                {
                    self.helper(at + 2, value.clone(), name);
                }
            }
            "locals" if words.before(at, 1) == "." && words.at(at + 1) == "." => {
                if words.at(at + 3) == "=" && words.at(at + 4) != "=" {
                    let value = at + 4..words.end(at + 4);
                    self.helper(at + 2, value, words.at(at + 2));
                }
            }
            module => {
                let layouts = module.trim_matches(['\'', '"', '`']);
                if matches!(layouts, "express-ejs-layouts" | "ejs-mate") && layouts != module {
                    self.stated.push(format!("kind\t{layouts}"));
                }
            }
        }
    }

    /// `app.set('views', path.join(__dirname, 'views'))`
    fn setting(&mut self, at: usize) {
        let words = self.words;
        let receiver = words.before(at, 2);
        if !self.applications.contains(&receiver) || words.before(at, 3) == "." {
            return;
        }
        let parts = words.arguments(at + 1);
        let [name, value] = parts.as_slice() else {
            return;
        };
        let name = words.string(name.start);
        let mut state = |form: &str, value: &str| {
            self.stated.push(format!("{form}\t{receiver}\t{value}"));
        };
        match name {
            Some("views") if words.at(value.start) == "[" => {
                for folder in words.arguments(value.start) {
                    state("list", words.folder(folder, 0).as_deref().unwrap_or("?"));
                }
            }
            Some("views") => {
                state(
                    "views",
                    words.folder(value.clone(), 0).as_deref().unwrap_or("?"),
                );
            }
            Some("view engine") => {
                let engine = words.string(value.start).unwrap_or("?");
                state("engine", engine.trim_start_matches('.'));
            }
            Some("layout") => state("layout", words.string(value.start).unwrap_or("-")),
            _ => {}
        }
    }

    /// `res.render('page', { layout: 'wide', title })`
    fn render(&mut self, at: usize) {
        let words = self.words;
        let start = words.chain_start(at);
        let direct = words.before(at, 2) == start;
        let application = direct && self.applications.contains(&start);
        if !(application || matches!(start, "res" | "response" | "reply")) {
            return;
        }
        let parts = words.arguments(at + 1);
        let Some(first) = parts.first() else { return };
        let receiver = if application { start } else { self.around(at) };
        let data = parts.get(1).map(|part| part.start);
        let layout = match data.and_then(|data| words.value(data, "layout")) {
            None => "",
            Some(Some(value)) if words.at(value) == "false" => "-",
            Some(value) => value.and_then(|value| words.string(value)).unwrap_or("?"),
        };
        let keys = data.map_or_else(Vec::new, |data| words.keys(data));
        let scope = self.scopes.at(words.start(at));
        for (name, line) in words.texts(first.clone()) {
            // Another extension is another engine.
            let last = name.rsplit('/').next().unwrap_or(name);
            if last.contains('.') && !last.ends_with(".ejs") {
                continue;
            }
            push(self.facts, &format!("view:{receiver}"), name, line, scope);
            self.stated
                .push(format!("render\t{receiver}\t{name}\t{layout}"));
            for key in &keys {
                self.stated.push(format!("hand\t{receiver}\t{name}\t{key}"));
            }
        }
    }

    /// The application whose `app.get('/', ..)` stands around a place.
    fn around(&self, at: usize) -> &'t str {
        let words = self.words;
        if self.applications.len() < 2 {
            return "";
        }
        let mut place = at;
        for _ in 0..LONGEST_CHAIN {
            // The bracket around: back over whole groups.
            let mut open = place;
            loop {
                let Some(before) = open.checked_sub(1) else {
                    return "";
                };
                open = before;
                if words.opens(open) {
                    break;
                }
                let partner = words.partner[open] as usize;
                if partner < open {
                    open = partner;
                }
            }
            if words.at(open) == "(" && words.before(open, 2) == "." {
                let receiver = words.before(open, 3);
                if let Some(known) = self.applications.iter().find(|it| **it == receiver) {
                    return known;
                }
            }
            place = open;
        }
        ""
    }

    /// `app.locals.shout = function ..` and the functions of
    /// `app.locals.format = { price() {} }`: templates call them as `shout` and `format.price`.
    fn helper(&mut self, at: usize, value: Range<usize>, name: &str) {
        let words = self.words;
        let function = |part: Range<usize>| {
            matches!(words.at(part.start), "function" | "async")
                || part
                    .clone()
                    .any(|at| words.at(at) == "=" && words.at(at + 1) == ">")
                    && (words.at(part.start) == "(" || words.at(part.start + 1) == "=")
        };
        let mut declare = |name: String, from: usize, end: usize| {
            let line = words.line(from);
            let own = name.rsplit('.').next().unwrap_or(&name).to_owned();
            self.stated.push(format!("local\t{name}\t{line}"));
            // The JavaScript reader knows `price() {}` of an object.
            let known = &self.facts.symbols;
            if !known.iter().any(|it| it.line == line && *it.name == *own) {
                self.facts.symbols.push(Symbol {
                    kind: Some(SymKind::Fn),
                    name: own.as_str().into(),
                    line,
                    end_line: words.line(end.max(from + 1) - 1),
                    signature: format!("locals.{name}").into(),
                    exported: true,
                    ..Symbol::default()
                });
            }
        };
        if words.at(value.start) != "{" {
            if function(value.clone()) {
                declare(name.to_owned(), at, value.end);
            }
            return;
        }
        for entry in words.arguments(value.start) {
            let key = words.string(entry.start).unwrap_or(words.at(entry.start));
            let next = words.at(entry.start + 1);
            if next == "(" || next == ":" && function(entry.start + 2..entry.end) {
                declare(format!("{name}.{key}"), entry.start, entry.end);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stated(source: &str) -> (Vec<String>, String) {
        let mut facts = Facts::default();
        let script = Script::new(source);
        host(source, &|| &script, &Spans::default(), &mut facts);
        let symbols = facts
            .symbols
            .iter()
            .map(|it| format!("{} {}-{}", it.signature, it.line, it.end_line))
            .collect();
        let lines = facts.source_identities.unwrap_or_default();
        (
            symbols,
            lines
                .first()
                .map_or(String::new(), |it| it.identity.clone()),
        )
    }

    #[test]
    fn helpers_and_folders_of_a_script() {
        let (symbols, lines) = stated(
            "app.locals.helpers = {\n  one: function (req) {\n    return `<img alt=\"${req.name || 'User'}'s\">`;\n  },\n  two(x) { return x; },\n  size: 3,\n};\nconst views = path.join(__dirname, '../views');\napp.set('views', views);\nres.render(wide ? 'a' : `b`, { layout: 'c' });\nres.locals.big = (a + 1) === 2;\n",
        );
        assert_eq!(
            symbols,
            ["locals.helpers.one 2-4", "locals.helpers.two 5-5"]
        );
        assert_eq!(
            lines,
            "local\thelpers.one\t2\nlocal\thelpers.two\t5\nviews\tapp\t//../views\nrender\t\ta\tc\nhand\t\ta\tlayout\nrender\t\tb\tc\nhand\t\tb\tlayout"
        );
    }

    #[test]
    fn folders_and_receivers() {
        for (code, expected) in [
            ("app.set('views', __dirname + '/v')", "views\tapp\t///v"),
            ("app.set('views', `${__dirname}/v`)", "views\tapp\t///v"),
            (
                "app.set('views', path.join(path.dirname(__dirname), 'v'))",
                "views\tapp\t//../v",
            ),
            ("app.set('views', find())", "views\tapp\t?"),
            ("app.set('view engine', '.ejs')", "engine\tapp\tejs"),
            ("prefs.set('views', 'v'); prefs.render('a')", ""),
            (
                "$(x).render('a'); chart(x).render('a'); this.render('a')",
                "",
            ),
            (
                "res.status(1).render('a', { data: { layout: 'b' } })",
                "render\t\ta\t\nhand\t\ta\tdata",
            ),
            (
                "res.render('a', { layout })",
                "render\t\ta\t?\nhand\t\ta\tlayout",
            ),
            ("res.render('a.pug')", ""),
            (
                "const one = express(), two = express();\ntwo.get('/', (q, res) => { res.render('a'); })",
                "app\tone\napp\ttwo\nrender\ttwo\ta\t",
            ),
        ] {
            assert_eq!(stated(code).1, expected, "{code}");
        }
    }

    #[test]
    fn programs_of_a_template() {
        let text = "ä <%# a() %><%% b() %>\n<%- include('c') %> <% if (d) { // e %>f<% } -%>\n<script>const h = '<%= i %>'; j(<%= k; %>);</script>";
        let Split { server, page, .. } = split(text);
        let lines = |code: &str| -> Vec<String> {
            code.lines()
                .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect()
        };
        assert_eq!(
            lines(&server),
            ["", ";( include('c') ); if (d) { }", ";( i ); ;( k );"]
        );
        assert_eq!(
            lines(&page),
            [
                "ä b() %>",
                "___________________ f",
                "<script>const h = '________'; j(_________);</script>"
            ]
        );
        assert_eq!((server.len(), page.len()), (text.len(), text.len()));
        let (events, scripts) = attributes(
            "<b onclick=\"go(&quot;x&quot;)\" data-once=\"no()\"></b><!-- <i onclick=\"no()\"> --><script src=\"____/js/a.js?v=1\"></script><i onclick=\"no(\">",
            &mut Vec::new(),
        );
        assert_eq!(
            events
                .as_deref()
                .map(str::split_whitespace)
                .map(|it| it.collect::<String>()),
            Some(";go(\"x\");".to_owned())
        );
        assert_eq!(scripts, ["js/a.js"]);
        assert_eq!(
            nested_events("a(`<b onclick=\"stop('${id}')\" class=\"x\">`)"),
            "a(`<b onclick${stop('${id}')} class=\"x\">`)"
        );
    }

    #[test]
    fn cut_templates_end() {
        let record = FileRecord {
            path: "a.ejs".to_owned(),
            size: 0,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: crate::domain::role::Role::Src,
            file_type: Some(FileType::Ejs),
        };
        let text = "<% include a %><%- b(`${c}`) -%><a onclick='d(\"e\")'><script src=\"/f.js\">g(`<b onclick=\"h('${i}')\">`, '<%= j %>') // k\n</script><%_ l(";
        for end in (0..=text.len()).step_by(3) {
            for part in [&text[..end], &text[end..]] {
                extract(&record, part.as_bytes(), false);
                stated(part);
            }
        }
        extract(&record, b"<a onclick=\"add(`<b onfoo=\">x</a>", false);
        for part in [
            "<%",
            "<script>",
            "<a onb=\"",
            "`<b onclick=\"c(\"",
            "res.render(",
            "a.locals.b = {",
            "a.locals.b=()=>1;",
            "function f(){res.render('a');}",
        ] {
            let text = part.repeat(10_000);
            split(&text);
            attributes(&text, &mut Vec::new());
            nested_events(&text);
            stated(&text);
        }
    }
}
