//! Razor views, pages and Blazor components. The C# of a file is written out as one class on the
//! same lines, as the Razor compiler does, and read by the C# reader; the markup stands in
//! destructors, whose uses belong to the class itself. Views, layouts, sections, pages, handlers,
//! actions and view components, which ASP.NET Core looks up by name, become references of their
//! own form (`facts::RAZOR_NAME`), resolved in `src/resolve/razor.rs`.

use super::engine::Parsed;
use super::fast::lexer::{Lexer, Tok, Token};
use super::lang::csharp::using_import;
use super::sfc::pascal_case;
use crate::domain::corpus::FileRecord;
use crate::domain::facts::{
    Coverage, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, RAZOR_NAME, Ref, RefKind,
    SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};
use crate::domain::filetype::FileType;

/// Stated layout of a view that has none or computes it.
const NO_LAYOUT: &str = "-";

/// Nested blocks and elements that are followed; deeper ones are skipped.
const DEPTH: usize = 200;

/// Elements without an end tag.
const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Words that start a statement with a body.
const STATEMENTS: [&str; 9] = [
    "do", "for", "foreach", "if", "lock", "switch", "try", "using", "while",
];

/// Where a stretch of markup ends.
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    File,
    /// The end tag of its first element.
    Element,
    /// The end of the line, after `@:`.
    Line,
    /// The `}` of a section.
    Brace,
}

struct Attribute<'t> {
    name: &'t str,
    value: &'t str,
    at: usize,
}

struct Reader<'t> {
    path: &'t str,
    text: &'t str,
    bytes: &'t [u8],
    /// Start of each line.
    lines: Vec<usize>,
    /// The C# class; its lines are those of the file.
    code: String,
    code_line: usize,
    /// Whether the class is inside the destructor that holds the markup.
    rendering: bool,
    /// A Blazor component, no page or view.
    component: bool,
    facts: Facts,
    /// `method` of the form around the current tag.
    form: &'t str,
    /// The type and line of `@model`.
    model: Option<(String, u32)>,
    /// The components around the current tag.
    parents: Vec<&'t str>,
    depth: usize,
}

fn is_component(path: &str) -> bool {
    path.ends_with(".razor")
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_ident(byte: u8) -> bool {
    is_ident_start(byte) || byte.is_ascii_digit()
}

pub(super) fn extract(record: &FileRecord, content: &[u8], identities: bool) -> Parsed {
    let text = String::from_utf8_lossy(content);
    let stem = stem(&record.path);
    let component = is_component(&record.path);
    let (code, named) = class_of(&record.path, &text);
    let source = FileRecord {
        file_type: Some(FileType::CSharp),
        ..record.clone()
    };
    let mut parsed = super::extract_inner(&source, code.as_bytes(), identities);
    let facts = &mut parsed.facts;
    let kind = if component { "component" } else { "view" };
    let signature = format!("{kind} {stem}");
    // The class is the first symbol, unless the C# could not be read.
    if facts
        .symbols
        .first()
        .is_none_or(|class| *class.name != *"Page_")
    {
        *facts = Facts {
            symbols: vec![Symbol::default()],
            coverage: facts.coverage.max(Coverage::Failed),
            ..Facts::default()
        };
        parsed.identities = vec![None];
        parsed.spans.clear();
    }
    let class = &mut facts.symbols[0];
    class.kind = Some(SymKind::Class);
    class.name = stem.into();
    class.line = 1;
    class.end_line = text.lines().count().max(1) as u32;
    class.signature = signature.as_str().into();
    class.exported = true;
    if let Some(identity) = parsed.identities.first_mut().filter(|_| identities) {
        *identity = Some(signature);
    }
    for symbol in &mut facts.symbols[1..] {
        if *symbol.owner == *"Page_" {
            symbol.owner = stem.into();
        }
    }
    if identities {
        parsed.identities.extend(
            named
                .symbols
                .iter()
                .map(|symbol| Some(symbol.signature.to_string())),
        );
    }
    // An address shows the file.
    for symbol in named.symbols {
        if symbol.kind() == SymKind::Op {
            facts.refs.push(Ref {
                kind: RefKind::Call,
                name: stem.into(),
                qualifier: Some(format!("{RAZOR_NAME}self").into()),
                scope: Some(facts.symbols.len() as u32),
                line: symbol.line,
                arity: NO_ARITY,
                byte: NO_BYTE,
            });
        }
        facts.symbols.push(symbol);
    }
    facts.refs.extend(named.refs);
    facts.imports.extend(named.imports);
    // One group per type.
    for model in named.fields {
        match facts.fields.iter_mut().find(|group| group.owner == 0) {
            Some(group) => {
                group.names.extend(model.names);
                group.types.extend(model.types);
            }
            None => facts.fields.insert(0, model),
        }
    }
    facts.package = named.package;
    if let Some(layout) = named.source_identities {
        let mut identities = facts
            .source_identities
            .take()
            .unwrap_or_default()
            .into_vec();
        identities.extend(layout);
        identities.sort_by_key(|identity| (identity.kind, identity.index));
        facts.source_identities = Some(identities.into_boxed_slice());
    }
    parsed
}

/// The C# of a file on its own lines, for readers of the whole text.
pub fn code_of(path: &str, text: &str) -> String {
    class_of(path, text).0
}

/// The C# class of a file and the names that its markup looks up.
fn class_of(path: &str, text: &str) -> (String, Facts) {
    let component = is_component(path);
    let mut reader = Reader {
        path,
        text,
        bytes: text.as_bytes(),
        lines: std::iter::once(0)
            .chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at + 1))
            .collect(),
        code: String::with_capacity(text.len()),
        code_line: 0,
        rendering: false,
        component,
        facts: Facts::default(),
        form: "",
        model: None,
        parents: Vec::new(),
        depth: 0,
    };
    reader.code.push_str("partial class Page_ {");
    let start = usize::from(text.starts_with('\u{feff}')) * 3;
    reader.markup(start, Stop::File);
    reader.close();
    reader.code.push('}');
    if !component {
        reader.layout(stem(path));
        reader.called();
    }
    if let Some((written, line)) = reader.model.take() {
        reader.typed(RefKind::Type, &written, line);
        reader.facts.fields.push(Fields {
            owner: 0,
            names: vec![FieldName::Text("Model".into())],
            types: vec![super::engine::field_type(path, &written)],
        });
    }
    (reader.code, reader.facts)
}

/// The name of a component: `Row` of `Row.razor`, `Index` of `Pages/Index.cshtml`.
fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split('.').next().unwrap_or(name)
}

impl<'t> Reader<'t> {
    fn line(&self, at: usize) -> usize {
        self.lines.partition_point(|&start| start <= at) - 1
    }

    fn byte(&self, at: usize) -> u8 {
        self.bytes.get(at).copied().unwrap_or(0)
    }

    fn rest(&self, at: usize) -> &'t str {
        self.text.get(at..).unwrap_or("")
    }

    /// Writes C# at the line of its source.
    fn write(&mut self, at: usize, piece: &str) {
        let line = self.line(at);
        while self.code_line < line {
            self.code.push('\n');
            self.code_line += 1;
        }
        self.code.push_str(piece);
        self.code_line += memchr::memchr_iter(b'\n', piece.as_bytes()).count();
    }

    fn copy(&mut self, from: usize, to: usize) {
        if let Some(piece) = self.text.get(from..to) {
            self.write(from, piece);
        }
    }

    /// The layouts that a view states, else the one that a `_ViewStart` above it gives.
    fn layout(&mut self, stem: &str) {
        let code = std::mem::take(&mut self.code);
        let (stated, names) = layouts(&code);
        let form = if names.len() == 1 {
            "layout"
        } else {
            "layouts"
        };
        for &(name, line) in &names {
            self.name(RefKind::Path, form, name, self.lines[line as usize - 1]);
        }
        if !stated && !stem.starts_with('_') {
            // Without `@page` the view may be shown inside another one.
            let routed = self.facts.symbols.iter().any(|it| it.kind() == SymKind::Op);
            let form = if routed { "above" } else { "around" };
            self.name(RefKind::Path, form, "", 0);
        }
        if stated {
            let names: Vec<&str> = names.iter().map(|&(name, _)| name).collect();
            let identity = if names.is_empty() {
                NO_LAYOUT.to_owned()
            } else {
                names.join("\t")
            };
            self.facts.source_identities = Some(Box::new([SourceIdentity {
                kind: SourceIdentityKind::RazorLayout,
                index: 0,
                identity,
            }]));
        }
        self.code = code;
    }

    /// Opens the destructor for a statement of the markup.
    fn open(&mut self, at: usize) {
        if !self.rendering {
            self.write(at, " ~Page_() {");
            self.rendering = true;
        }
    }

    fn close(&mut self) {
        if self.rendering {
            self.code.push('}');
            self.rendering = false;
        }
    }

    /// An expression whose value the markup shows.
    fn shown(&mut self, from: usize, to: usize) {
        let Some(piece) = self.text.get(from..to) else {
            return;
        };
        let from = from + (piece.len() - piece.trim_start().len());
        if piece.trim().is_empty() {
            return;
        }
        self.open(from);
        self.write(from, " return ");
        match model_lambda(&self.text[from..to]) {
            Some(written) => self.write(from, &written),
            None => self.copy(from, to),
        }
        self.code.push(';');
    }

    fn name(&mut self, kind: RefKind, form: &str, name: &str, at: usize) {
        let line = self.line(at) as u32 + 1;
        self.facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: Some(format!("{RAZOR_NAME}{form}").into()),
            scope: Some(0),
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }

    fn spaces(&self, mut at: usize) -> usize {
        while self.byte(at).is_ascii_whitespace() {
            at += 1;
        }
        at
    }

    fn word(&self, at: usize) -> usize {
        let mut end = at;
        if is_ident_start(self.byte(end)) {
            while is_ident(self.byte(end)) {
                end += 1;
            }
        }
        end
    }

    /// Behind a string, character or comment that starts at `at`; `at` for anything else.
    fn quoted(&self, at: usize) -> usize {
        self.quoted_in(at, 0)
    }

    fn quoted_in(&self, at: usize, depth: usize) -> usize {
        let rest = &self.bytes[at..];
        if rest.starts_with(b"//") {
            return memchr::memchr(b'\n', rest).map_or(self.bytes.len(), |end| at + end);
        }
        if rest.starts_with(b"/*") {
            return memchr::memmem::find(rest, b"*/").map_or(self.bytes.len(), |end| at + end + 2);
        }
        if rest.starts_with(b"'") {
            // `'"'`, `'\''`; anything longer is an apostrophe.
            let end = at + if self.byte(at + 1) == b'\\' { 3 } else { 2 };
            let near = (end..end + 9).find(|&end| self.byte(end) == b'\'');
            return near.map_or(at + 1, |end| end + 1);
        }
        let marks = rest
            .iter()
            .take_while(|byte| matches!(byte, b'@' | b'$'))
            .count();
        if rest.get(marks) != Some(&b'"') {
            return at;
        }
        let verbatim = rest[..marks].contains(&b'@');
        let inserted = rest[..marks].contains(&b'$');
        let quotes = rest[marks..]
            .iter()
            .take_while(|&&byte| byte == b'"')
            .count();
        let mut end = at + marks;
        if quotes >= 3 {
            let mark = &rest[marks..marks + quotes];
            return memchr::memmem::find(&rest[marks + quotes..], mark)
                .map_or(self.bytes.len(), |found| end + 2 * quotes + found);
        }
        end += 1;
        while end < self.bytes.len() {
            match self.byte(end) {
                b'"' if verbatim && self.byte(end + 1) == b'"' => end += 2,
                b'"' => return end + 1,
                b'\\' if !verbatim => end += 2,
                b'{' if inserted && self.byte(end + 1) == b'{' => end += 2,
                // C# puts strings into strings; deeper ones than any real file are its end.
                b'{' if inserted && depth > DEPTH => return self.bytes.len(),
                b'{' if inserted => end = self.balanced_in(end, depth + 1).max(end + 1),
                b'\n' if !verbatim => return end,
                _ => end += 1,
            }
        }
        end
    }

    /// Behind the bracket that closes the one at `at`.
    fn balanced(&self, at: usize) -> usize {
        self.balanced_in(at, 0)
    }

    fn balanced_in(&self, at: usize, depth: usize) -> usize {
        let mut open = 0_usize;
        let mut end = at;
        while end < self.bytes.len() {
            match self.byte(end) {
                b'(' | b'[' | b'{' => open += 1,
                b')' | b']' | b'}' => {
                    open = open.saturating_sub(1);
                    if open == 0 {
                        return end + 1;
                    }
                }
                _ => {
                    let behind = self.quoted_in(end, depth);
                    if behind > end {
                        end = behind;
                        continue;
                    }
                }
            }
            end += 1;
        }
        end
    }

    /// Behind `item.Name(1)[2]?.Text`, the way Razor ends an expression without parentheses.
    fn implicit(&self, at: usize) -> usize {
        let mut end = self.word(at);
        loop {
            let next = self.byte(end);
            let after = self.byte(end + 1);
            end = match next {
                b'(' | b'[' => self.balanced(end),
                b'.' if is_ident_start(after) => self.word(end + 1),
                b'?' if after == b'.' && is_ident_start(self.byte(end + 2)) => self.word(end + 2),
                b'?' if after == b'[' => self.balanced(end + 1),
                b'!' if matches!(after, b'.' | b'[' | b'(') => end + 1,
                _ => return end,
            };
        }
    }

    /// Behind a comment `@* *@` at `at`.
    fn comment(&self, at: usize) -> usize {
        memchr::memmem::find(&self.bytes[at..], b"*@").map_or(self.bytes.len(), |end| at + end + 2)
    }

    /// Reads markup from `at` to its end and returns the position behind it.
    fn markup(&mut self, at: usize, stop: Stop) -> usize {
        self.depth += 1;
        let end = if self.depth > DEPTH {
            self.bytes.len()
        } else {
            self.markup_inside(at, stop)
        };
        self.depth -= 1;
        end
    }

    fn markup_inside(&mut self, mut at: usize, stop: Stop) -> usize {
        let mut open = 0_usize;
        let mut braces = 0_usize;
        // `script` or `style` while its text is read.
        let mut raw: Option<&'t str> = None;
        while at < self.bytes.len() {
            let Some(next) = self.bytes[at..]
                .iter()
                .position(|byte| matches!(byte, b'@' | b'<' | b'{' | b'}' | b'\n'))
            else {
                return self.bytes.len();
            };
            at += next;
            match self.byte(at) {
                b'\n' if stop == Stop::Line => return at,
                b'{' if stop == Stop::Brace => braces += 1,
                b'}' if stop == Stop::Brace => {
                    if braces == 0 {
                        return at + 1;
                    }
                    braces -= 1;
                }
                b'@' => {
                    at = self.transition(at, stop == Stop::File && raw.is_none());
                    continue;
                }
                b'<' => {
                    let rest = self.rest(at + 1);
                    if let Some(name) = raw {
                        let ends = rest.strip_prefix('/').is_some_and(|rest| {
                            rest.get(..name.len())
                                .is_some_and(|word| word.eq_ignore_ascii_case(name))
                        });
                        if !ends {
                            at += 1;
                            continue;
                        }
                        raw = None;
                    }
                    if rest.starts_with("!--") {
                        // Razor runs the C# inside; the tags are text.
                        let end = memchr::memmem::find(rest.as_bytes(), b"-->")
                            .map_or(self.bytes.len(), |end| at + end + 4);
                        at = self.text_until(at + 4, end);
                        if stop == Stop::Element && open == 0 {
                            return at;
                        }
                        continue;
                    }
                    if let Some(name) = rest.strip_prefix('/') {
                        at += 2 + name.find('>').map_or(name.len(), |end| end + 1);
                        open = open.saturating_sub(1);
                        if name.starts_with("form") {
                            self.form = "";
                        }
                        let ends = |tag: &&'t str| {
                            let tag: &str = tag;
                            let rest = name.strip_prefix(tag);
                            rest.is_some_and(|rest| rest.trim_start().starts_with('>'))
                        };
                        if self.parents.last().is_some_and(ends) {
                            self.parents.pop();
                        }
                        if stop == Stop::Element && open == 0 {
                            return at;
                        }
                        continue;
                    }
                    if !rest.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '>') {
                        at += 1;
                        continue;
                    }
                    let (name, end, closed) = self.tag(at);
                    at = end;
                    if !closed && !VOID.contains(&name) {
                        open += 1;
                        if self.component && is_component_tag(name) {
                            self.parents.push(name);
                        }
                        if name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style")
                        {
                            raw = Some(name);
                        }
                    } else if stop == Stop::Element && open == 0 {
                        return at;
                    }
                    continue;
                }
                _ => {}
            }
            at += 1;
        }
        at
    }

    /// The C# in plain text up to `end`.
    fn text_until(&mut self, mut at: usize, end: usize) -> usize {
        while at < end {
            match memchr::memchr(b'@', &self.bytes[at..end]) {
                Some(next) => at = self.transition(at + next, false),
                None => return end,
            }
        }
        at
    }

    /// Whether an expression starts at `at`, no statement.
    fn shows(&self, at: usize) -> bool {
        let word = self.text.get(at..self.word(at)).unwrap_or("");
        !word.is_empty() && !STATEMENTS.contains(&word)
    }

    /// What follows an `@` in markup; `top` allows directives.
    fn transition(&mut self, at: usize, top: bool) -> usize {
        let next = self.byte(at + 1);
        match next {
            b'@' => return at + 2,
            b'*' => return self.comment(at + 2),
            b'(' => {
                let end = self.balanced(at + 1);
                self.shown(at + 2, end.saturating_sub(1));
                return end;
            }
            b'{' => {
                self.open(at + 1);
                self.write(at + 1, "{");
                return self.code(at + 2);
            }
            _ if !is_ident_start(next) => return at + 1,
            // `name@example.com`
            _ if at > 0 && self.byte(at - 1).is_ascii_alphanumeric() => return at + 1,
            _ => {}
        }
        let end = self.word(at + 1);
        let word = self.rest(at + 1).get(..end - at - 1).unwrap_or("");
        let behind = self.spaces(end);
        let header = self.byte(behind) == b'(' || matches!(word, "do" | "try");
        if header && STATEMENTS.contains(&word) {
            self.open(at + 1);
            return self.statement(at + 1);
        }
        let apart = matches!(self.byte(end), b' ' | b'\t' | b'\r' | b'\n' | b'{' | 0);
        if top
            && apart
            && let Some(end) = self.directive(word, end)
        {
            return end;
        }
        if word == "await" {
            let end = self.implicit(behind);
            self.shown(at + 1, end);
            return end;
        }
        let end = self.implicit(at + 1);
        self.shown(at + 1, end);
        end
    }

    /// `if (..) { .. } else { .. }` from its first word on.
    fn statement(&mut self, at: usize) -> usize {
        let mut from = at;
        loop {
            let mut end = self.word(from);
            // The header ends at the brace of the body.
            while end < self.bytes.len() && !matches!(self.byte(end), b'{' | b';' | b'<') {
                let quoted = self.quoted(end);
                end = match self.byte(end) {
                    b'(' | b'[' => self.balanced(end),
                    _ if quoted > end => quoted,
                    _ => end + 1,
                };
            }
            self.copy(from, end);
            if self.byte(end) != b'{' {
                // `do { } while (x);`
                if self.byte(end) == b';' {
                    end += 1;
                }
                self.code.push(';');
                return end;
            }
            self.write(end, "{");
            end = self.code(end + 1);
            let next = self.spaces(end);
            let word = self.rest(next).get(..self.word(next) - next).unwrap_or("");
            let doing = self.rest(at).starts_with("do");
            if !matches!(word, "else" | "catch" | "finally") && !(doing && word == "while") {
                return end;
            }
            from = next;
        }
    }

    /// Copies C# with markup inside, from behind a `{` to behind its `}`.
    fn code(&mut self, at: usize) -> usize {
        self.depth += 1;
        let end = if self.depth > DEPTH {
            self.code.push('}');
            self.bytes.len()
        } else {
            self.code_inside(at)
        };
        self.depth -= 1;
        end
    }

    fn code_inside(&mut self, mut at: usize) -> usize {
        let mut from = at;
        let mut open = 0_usize;
        // Whether a statement can start here, where `<` begins markup.
        let mut start = true;
        while at < self.bytes.len() {
            let byte = self.byte(at);
            if byte.is_ascii_whitespace() {
                at += 1;
                continue;
            }
            if byte == b'@' {
                let next = self.byte(at + 1);
                let end = match next {
                    b'*' => self.comment(at + 2),
                    b':' if start => {
                        self.copy(from, at);
                        from = at;
                        self.markup(at + 2, Stop::Line)
                    }
                    // `@<b>text</b>` as a value.
                    b'<' => {
                        self.copy(from, at);
                        self.write(at, "null");
                        from = at;
                        self.element_end(at + 1)
                    }
                    // `@{ ViewData["Title"] = "Edit"; @model EditModel }`
                    _ if self.rest(at).starts_with("@model ") => {
                        let end = memchr::memchr(b'\n', &self.bytes[at..])
                            .map_or(self.bytes.len(), |end| at + end);
                        self.directive("model", at + 6);
                        end
                    }
                    // `<i></i> @name` inside a block shows a value.
                    _ if start && (next == b'(' || self.shows(at + 1)) => {
                        self.copy(from, at);
                        from = at;
                        self.transition(at, false)
                    }
                    // `@if` inside code, `@class` as a name
                    _ if is_ident_start(next) || matches!(next, b'(' | b'{') => at + 1,
                    _ => at,
                };
                if end > at {
                    if from < at {
                        self.copy(from, at);
                    }
                    from = end;
                    at = end;
                    continue;
                }
            }
            let behind = self.quoted(at);
            if behind > at {
                start &= byte == b'/';
                at = behind;
                continue;
            }
            if start && byte == b'<' {
                let next = self.byte(at + 1);
                if next.is_ascii_alphabetic() || matches!(next, b'!' | b'>') {
                    self.copy(from, at);
                    at = self.markup(at, Stop::Element);
                    from = at;
                    continue;
                }
            }
            match byte {
                b'{' => open += 1,
                b'}' if open == 0 => {
                    self.copy(from, at + 1);
                    return at + 1;
                }
                b'}' => open -= 1,
                _ => {}
            }
            start = matches!(byte, b'{' | b'}' | b';' | b':');
            at += 1;
        }
        self.copy(from, at);
        self.code.push('}');
        at
    }

    /// Behind the element at `at`, whose content is left out.
    fn element_end(&mut self, at: usize) -> usize {
        let written = self.code.len();
        let (line, rendering, refs) = (self.code_line, self.rendering, self.facts.refs.len());
        self.rendering = true;
        let end = self.markup(at, Stop::Element);
        self.code.truncate(written);
        self.code_line = line;
        self.rendering = rendering;
        self.facts.refs.truncate(refs);
        end
    }

    /// Reads a directive and returns the position behind it.
    fn directive(&mut self, word: &str, at: usize) -> Option<usize> {
        let newline =
            memchr::memchr(b'\n', &self.bytes[at..]).map_or(self.bytes.len(), |end| at + end);
        let value = self
            .text
            .get(at..newline)?
            .trim()
            .trim_end_matches(';')
            .trim();
        let first = self.spaces(at);
        let line = self.line(at) as u32 + 1;
        match word {
            "using" => {
                self.facts
                    .imports
                    .extend(using_import(&format!("using {value};"), line, false))
            }
            "namespace" => self.facts.package = Some(value.to_owned()),
            "model" if !self.component => self.model = Some((value.to_owned(), line)),
            "inject" => {
                self.close();
                let written = value.rsplit_once(' ').map_or("", |(written, _)| written);
                if written.contains('.') {
                    self.typed(RefKind::Type, written, line);
                }
                self.write(first, &format!(" public {value} {{ get; set; }}"));
            }
            "inherits" | "implements" | "layout" => {
                let kind = match word {
                    "inherits" => RefKind::Inherit,
                    "implements" => RefKind::Implement,
                    _ => RefKind::Type,
                };
                self.typed(kind, value, line);
            }
            "attribute" => {
                // `@attribute [Authorize(Roles = Roles.Admin)]`
                self.close();
                self.write(first, &format!(" {value} ~Page_() {{ }}"));
            }
            "typeparam" | "addTagHelper" | "removeTagHelper" | "tagHelperPrefix"
            | "preservewhitespace" => {}
            "page" => self.route(value.split('"').nth(1).unwrap_or(""), line),
            "rendermode" => self.shown(first + usize::from(self.byte(first) == b'@'), newline),
            "code" | "functions" if self.byte(first) == b'{' => {
                self.close();
                let end = self.code(first + 1);
                // The last brace closes the block, not the class.
                if self.code.ends_with('}') {
                    self.code.pop();
                }
                return Some(end);
            }
            "section" => {
                let end = self.word(first);
                let name = self.text.get(first..end)?;
                let brace = self.spaces(end);
                if name.is_empty() || self.byte(brace) != b'{' {
                    return None;
                }
                self.name(RefKind::Value, "section", name, first);
                return Some(self.markup(brace + 1, Stop::Brace));
            }
            _ => return None,
        }
        Some(newline)
    }

    /// `@page "/orders/{id}"`: the address that shows this file. Razor Pages lead with the path
    /// below `Pages`.
    fn route(&mut self, template: &str, line: u32) {
        let mut address = template.to_owned();
        if !template.starts_with('/') && !self.component {
            let (area, page) = match self.path.rsplit_once("Pages/") {
                Some((before, page)) => {
                    let area = before.trim_end_matches('/').rsplit_once("Areas/");
                    (area.map(|(_, area)| area), page)
                }
                None => (None, self.path),
            };
            let page = page.strip_suffix(".cshtml").unwrap_or(page);
            let page = page.strip_suffix("Index").unwrap_or(page);
            address = area.map_or_else(String::new, |area| format!("/{area}"));
            for part in [page.trim_end_matches('/'), template] {
                if !part.is_empty() {
                    address.push('/');
                    address.push_str(part);
                }
            }
            if address.is_empty() {
                address.push('/');
            }
        }
        let name = format!("page {address}");
        self.facts.symbols.push(Symbol {
            kind: Some(SymKind::Op),
            name: name.as_str().into(),
            line,
            end_line: line,
            signature: name.as_str().into(),
            exported: true,
            ..Symbol::default()
        });
    }

    /// A type that a directive names, with its type arguments.
    fn typed(&mut self, kind: RefKind, value: &str, line: u32) {
        let mut kind = kind;
        for part in value
            .split(['<', '>', ',', ' '])
            .filter(|part| !part.is_empty())
        {
            let name = part.trim_end_matches('?');
            let (qualifier, name) = match name.rsplit_once('.') {
                Some((qualifier, name)) => (Some(qualifier), name),
                None => (None, name),
            };
            self.facts.refs.push(Ref {
                kind,
                name: name.into(),
                qualifier: qualifier.map(Into::into),
                scope: Some(0),
                line,
                arity: NO_ARITY,
                byte: NO_BYTE,
            });
            kind = RefKind::Type;
        }
    }

    /// The names that calls look up: `Html.PartialAsync("_Card")`, `RenderSection("Scripts")`.
    fn called(&mut self) {
        let code = std::mem::take(&mut self.code);
        let tokens = tokens(&code);
        for (at, token) in tokens.iter().enumerate() {
            let word = |at: usize| text_of(&code, &tokens, at);
            if token.kind != Tok::Word || word(at + 1) != "(" {
                continue;
            }
            let form = match word(at).trim_end_matches("Async") {
                "Partial" | "RenderPartial" => "view",
                "RenderSection" => "section",
                "Invoke" if at > 1 && word(at - 2) == "Component" => "component",
                _ => continue,
            };
            let Argument::Name(name) = argument(&code[tokens[at + 1].end as usize..]).0 else {
                continue;
            };
            let at = self.lines[token.line as usize - 1];
            match form {
                "section" => self.section(name, at),
                "component" => self.name(RefKind::Call, form, name, at),
                _ => self.name(RefKind::Path, form, name, at),
            }
        }
        self.code = code;
    }

    /// `@RenderSection("Scripts")`: the place that pages fill.
    fn section(&mut self, name: &str, at: usize) {
        let line = self.line(at) as u32 + 1;
        self.facts.symbols.push(Symbol {
            kind: Some(SymKind::Const),
            name: name.into(),
            parent: Some(0),
            line,
            end_line: line,
            signature: format!("section {name}").into(),
            exported: true,
            ..Symbol::default()
        });
    }

    /// A tag from its `<`: name, position behind it and whether it closes itself.
    fn tag(&mut self, at: usize) -> (&'t str, usize, bool) {
        let mut end = at + 1;
        while matches!(self.byte(end), b'-' | b'.' | b':') || is_ident(self.byte(end)) {
            end += 1;
        }
        let name = self.text.get(at + 1..end).unwrap_or("");
        let component = self.component && is_component_tag(name);
        if component {
            // Inside another component the tag can name one of its parameters.
            let parent = self.parents.last().copied().unwrap_or("");
            self.name(RefKind::Call, &format!("tag:{parent}"), name, at);
        }
        let mut attributes: Vec<Attribute<'t>> = Vec::new();
        let mut closed = false;
        while end < self.bytes.len() {
            end = self.spaces(end);
            match self.byte(end) {
                b'>' => {
                    end += 1;
                    break;
                }
                b'/' => {
                    closed = self.byte(end + 1) == b'>';
                    end += 1;
                }
                b'@' if !self.component || !is_ident_start(self.byte(end + 1)) => {
                    end = self.transition(end, false);
                }
                b'"' | b'\'' | b'=' => end += 1,
                _ => {
                    let from = end;
                    while !matches!(self.byte(end), b'=' | b'>' | b'/' | b'"' | b'\'' | 0)
                        && !self.byte(end).is_ascii_whitespace()
                    {
                        end += 1;
                    }
                    if end == from {
                        end += 1;
                        continue;
                    }
                    let written = self.text.get(from..end).unwrap_or("");
                    let equals = self.spaces(end);
                    if self.byte(equals) != b'=' {
                        attributes.push(Attribute {
                            name: written,
                            value: "",
                            at: from,
                        });
                        continue;
                    }
                    let (value, behind) = self.value(self.spaces(equals + 1), written, name);
                    attributes.push(Attribute {
                        name: written,
                        value,
                        at: from,
                    });
                    end = behind;
                }
            }
        }
        if !self.component {
            self.helpers(name, at, &attributes);
        }
        (name, end, closed)
    }

    /// The value of an attribute: its C# is written out, its text returned.
    fn value(&mut self, at: usize, attribute: &str, tag: &str) -> (&'t str, usize) {
        let quote = self.byte(at);
        let marked = matches!(quote, b'"' | b'\'');
        let from = at + usize::from(marked);
        let mut end = from;
        while end < self.bytes.len() {
            let byte = self.byte(end);
            let ends = if marked {
                byte == quote
            } else {
                byte.is_ascii_whitespace() || byte == b'>'
            };
            if ends {
                break;
            }
            end = match (byte, self.byte(end + 1)) {
                (b'@', b'(') => self.balanced(end + 1),
                (b'@', b'@') => end + 2,
                (b'@', next) if is_ident_start(next) => {
                    let word = self.word(end + 1);
                    let awaits = self.text.get(end + 1..word) == Some("await");
                    self.implicit(if awaits { self.spaces(word) } else { end + 1 })
                }
                _ => end + 1,
            };
        }
        let end = end.min(self.bytes.len());
        let value = self.text.get(from..end).unwrap_or("");
        let behind = end + usize::from(marked);
        if matches!(
            attribute,
            "src" | "href" | "asp-src-include" | "asp-href-include"
        ) {
            // `@Assets["css/app.css"]` adds the version of the file.
            let served = value
                .strip_prefix("@Assets[\"")
                .and_then(|rest| rest.split('"').next())
                .unwrap_or(value);
            let path = served.split(['?', '#']).next().unwrap_or(served);
            let file = path.rsplit('/').next().unwrap_or(path);
            if file.contains('.') && !path.contains(['@', ':', ' ']) {
                self.name(RefKind::Path, "asset", path, at);
            }
        }
        if attribute.starts_with("on") || value.is_empty() {
            self.text_until(from, end);
            return (value, behind);
        }
        let parameter = self.component && is_component_tag(tag);
        let directive = self.component && attribute.starts_with('@');
        let stated = value.starts_with('@') && !value.starts_with("@@");
        let whole = stated && {
            let inner = from + 1;
            let last = if self.byte(inner) == b'(' {
                self.balanced(inner)
            } else {
                let word = self.word(inner);
                let awaits = self.text.get(inner..word) == Some("await");
                self.implicit(if awaits { self.spaces(word) } else { inner })
            };
            last == end
        };
        if directive || parameter {
            let name = attribute.trim_start_matches('@');
            let mut name = name.strip_prefix("bind-").unwrap_or(name);
            name = name.split(':').next().unwrap_or(name);
            let named = parameter && name.starts_with(|ch: char| ch.is_uppercase());
            if named && is_type_parameter(name) {
                // `<Grid TItem="Order">`
                self.typed(RefKind::Type, value, self.line(at) as u32 + 1);
                return (value, behind);
            }
            let expression = directive || whole || named && is_expression(value);
            if named {
                self.open(at);
                self.write(at, &format!(" (({tag})null).{name} = "));
                if !expression {
                    self.code.push_str("0;");
                    self.text_until(from, end);
                    return (value, behind);
                }
            } else if expression {
                self.open(at);
                self.write(at, " return ");
            }
            if expression {
                let mut from = from + usize::from(stated);
                let mut to = end;
                if whole && self.byte(from) == b'(' {
                    (from, to) = (from + 1, end - 1);
                }
                let alone = self.bytes[from..to].iter().all(|&byte| is_ident(byte));
                if named && alone {
                    // `OnSave="Reload"`: a method, or the text of a string parameter.
                    let form = format!("member:{tag}:{name}");
                    self.name(RefKind::Value, &form, &self.text[from..to], at);
                    if !stated {
                        self.code.push_str("this.");
                    }
                }
                self.copy(from, to);
                self.code.push(';');
                return (value, behind);
            }
        }
        // `<partial name="_Card" model="Model.First" />`
        // or `<component type="typeof(App)" />`
        let code = matches!(
            (tag, attribute),
            ("partial", "model") | ("component", "type")
        );
        if code && !stated {
            self.shown(from, end);
            return (value, behind);
        }
        let bound = matches!(attribute, "asp-for" | "asp-items" | "asp-validation-for")
            || (tag == "partial" && attribute == "for");
        if !self.component && bound && !stated {
            // `asp-for="Email"` is a property of the model.
            let model = if attribute == "asp-items" {
                ""
            } else {
                "Model."
            };
            self.open(from);
            self.write(from, &format!(" return {model}"));
            self.copy(from, end);
            self.code.push(';');
            return (value, behind);
        }
        self.text_until(from, end);
        (value, behind)
    }

    /// Names that the tag helpers of ASP.NET Core look up.
    fn helpers(&mut self, tag: &str, at: usize, attributes: &[Attribute<'t>]) {
        let find = |name: &str| {
            attributes
                .iter()
                .find(|one| one.name.eq_ignore_ascii_case(name))
        };
        let fixed = |name: &str| find(name).filter(|one| !one.value.contains('@'));
        let any = attributes.iter().any(|one| one.name.starts_with("asp-"));
        if tag == "form" {
            self.form = match find("method") {
                Some(method) if method.value.eq_ignore_ascii_case("get") => "get",
                Some(_) => "post",
                None if any => "post",
                None => "get",
            };
        }
        if let Some(name) = tag.strip_prefix("vc:") {
            let name = pascal_case(name);
            self.name(RefKind::Call, "component", &name, at);
        }
        // `<user-card>` is the class `UserCardTagHelper`; other names stand in its attribute.
        if tag.contains('-') {
            self.name(RefKind::Call, "helper", &pascal_case(tag), at);
        }
        if tag == "partial"
            && let Some(view) = fixed("name")
        {
            self.name(RefKind::Path, "view", view.value, view.at);
        }
        if !any || find("asp-area").is_some_and(|area| area.value.contains('@')) {
            return;
        }
        let area = find("asp-area").map_or("-", |area| area.value);
        let form = self.form;
        let page = find("asp-page");
        if let Some(page) = page.filter(|page| !page.value.contains('@') && !page.value.is_empty())
        {
            self.name(RefKind::Path, &format!("page:{area}"), page.value, page.at);
        }
        if let Some(handler) = fixed("asp-page-handler") {
            let sent = find("formmethod").map_or(form, |method| method.value);
            let verb = if tag == "a" || sent.eq_ignore_ascii_case("get") {
                "Get"
            } else {
                "Post"
            };
            let page = page.map_or("", |page| page.value);
            if !page.contains('@') {
                self.name(
                    RefKind::Call,
                    &format!("handler:{area}:{page}"),
                    &format!("On{verb}{}", handler.value),
                    handler.at,
                );
            }
        }
        if let Some(action) = fixed("asp-action")
            && find("asp-controller").is_none_or(|one| !one.value.contains('@'))
        {
            let verb = if tag == "a" || (tag == "form" || !form.is_empty()) && form == "get" {
                "get"
            } else {
                "post"
            };
            let controller = find("asp-controller").map_or("", |one| one.value);
            self.name(
                RefKind::Call,
                &format!("action:{area}:{verb}:{controller}"),
                action.value,
                action.at,
            );
        }
    }
}

/// `<Row>` and `<Shop.Web.Row>`, unlike elements of HTML.
fn is_component_tag(name: &str) -> bool {
    name.contains('.') || name.starts_with(|ch: char| ch.is_uppercase())
}

/// `Html.LabelFor(m => m.Name)` with the model in place of `m`.
fn model_lambda(expression: &str) -> Option<String> {
    let arguments = expression.strip_prefix("Html.")?;
    let arrow = arguments.find("=>")?;
    let head = arguments[..arrow].trim_end();
    let name = head
        .rsplit(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .next()?;
    if name.is_empty()
        || !head[..head.len() - name.len()]
            .trim_end()
            .ends_with(['(', ','])
    {
        return None;
    }
    let body = &arguments[arrow..];
    let mut written = format!("Html.{}", &arguments[..arrow]);
    let mut from = 0;
    for (at, _) in body.match_indices(&format!("{name}.")) {
        let whole =
            !body[..at].ends_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '.'));
        if whole {
            written.push_str(&body[from..at]);
            written.push_str("Model.");
            from = at + name.len() + 1;
        }
    }
    written.push_str(&body[from..]);
    Some(written)
}

/// `T` and `TItem`, by the custom of .NET.
fn is_type_parameter(name: &str) -> bool {
    let rest = name.strip_prefix('T');
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(|ch: char| ch.is_uppercase()))
}

/// Whether the value of a component parameter without `@` reads as C#, not as text.
fn is_expression(value: &str) -> bool {
    let starts = ["new ", "new[", "typeof("];
    if value.contains("=>") || starts.iter().any(|word| value.starts_with(word)) {
        return true;
    }
    let mut rest = value;
    loop {
        let end = rest
            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        if end == 0 || rest.starts_with(|ch: char| ch.is_ascii_digit()) {
            return false;
        }
        match rest[end..].strip_prefix('.') {
            Some(next) => rest = next,
            None => {
                let call = rest[end..].starts_with('(') && rest.ends_with(')');
                return rest.len() == end || call;
            }
        }
    }
}

/// Views and pages that an action or a page model answers with: `return View("Done")`.
pub(super) fn results(source: &str, facts: &mut Facts) {
    let mut found = Vec::new();
    for reference in &facts.refs {
        let form = match reference.name.as_str() {
            "View" | "PartialView" => "result",
            "RedirectToPage" => "page:-",
            "Page" => "own",
            _ => continue,
        };
        if reference.kind != RefKind::Call
            || reference.qualifier.is_some()
            || reference.byte == NO_BYTE
        {
            continue;
        }
        let Some(rest) = source
            .get(reference.byte as usize..)
            .and_then(|rest| rest.strip_prefix(reference.name.as_str()))
            .and_then(|rest| rest.trim_start().strip_prefix('('))
        else {
            continue;
        };
        let name = match argument(rest) {
            (Argument::Name(name), _) => name,
            (Argument::None, _) => "",
            // One argument is the model, unless a text was put into the variable.
            (Argument::Value(value), true)
                if form == "result" && !source.contains(&format!("{value} = \"")) =>
            {
                ""
            }
            _ => continue,
        };
        if form == "page:-" && name.is_empty() {
            continue;
        }
        found.push(Ref {
            kind: RefKind::Path,
            name: name.into(),
            qualifier: Some(format!("{RAZOR_NAME}{form}").into()),
            byte: NO_BYTE,
            ..reference.clone()
        });
    }
    facts.refs.extend(found);
}

/// The first argument of a call.
enum Argument<'t> {
    None,
    /// `"Done"`, `nameof(Done)`, `viewName: "Done"`
    Name(&'t str),
    /// Anything else that holds no text.
    Value(&'t str),
    /// A name put together from parts.
    Computed,
}

/// The first of the arguments behind a `(`, and whether it is the only one.
fn argument(rest: &str) -> (Argument<'_>, bool) {
    let mut depth = 0_usize;
    let mut text = false;
    let mut end = rest.len();
    let mut alone = true;
    for token in Lexer::new(rest.as_bytes()) {
        let word = &rest[token.start as usize..token.end as usize];
        match word {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" if depth == 0 => {
                end = token.start as usize;
                break;
            }
            ")" | "]" | "}" => depth -= 1,
            "," if depth == 0 => {
                end = token.start as usize;
                alone = false;
                break;
            }
            _ => text |= matches!(token.kind, Tok::Str | Tok::RawStr),
        }
    }
    let written = rest[..end].trim();
    let written = written.strip_prefix("viewName:").unwrap_or(written).trim();
    let quoted = written
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .filter(|inner| !inner.contains(['"', '\\']));
    let named = written
        .strip_prefix("nameof(")
        .and_then(|inner| inner.strip_suffix(')'))
        .and_then(|inner| inner.rsplit('.').next());
    let argument = match quoted.or(named) {
        Some(name) => Argument::Name(name),
        None if written.is_empty() => Argument::None,
        None if text => Argument::Computed,
        None => Argument::Value(written),
    };
    (argument, alone)
}

/// The tokens of C# without comments.
fn tokens(code: &str) -> Vec<Token> {
    Lexer::new(code.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect()
}

fn text_of<'t>(code: &'t str, tokens: &[Token], at: usize) -> &'t str {
    tokens
        .get(at)
        .map_or("", |token| &code[token.start as usize..token.end as usize])
}

/// Whether a view sets `Layout`, and the names with their lines that it can get.
fn layouts(code: &str) -> (bool, Vec<(&str, u32)>) {
    let tokens = tokens(code);
    let word = |at: usize| text_of(code, &tokens, at);
    let mut stated = false;
    let mut names = Vec::new();
    for at in 0..tokens.len() {
        let assigned = word(at) == "Layout" && word(at + 1) == "=" && word(at + 2) != "=";
        if !assigned || at > 0 && word(at - 1) == "." {
            continue;
        }
        stated = true;
        for token in tokens[at + 2..]
            .iter()
            .take_while(|token| code.as_bytes()[token.start as usize] != b';')
        {
            let text = &code[token.start as usize..token.end as usize];
            let name = text
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'));
            if let Some(name) = name.filter(|name| !name.is_empty())
                && token.kind == Tok::Str
                && !names.iter().any(|&(known, _)| known == name)
            {
                names.push((name, tokens[at].line));
            }
        }
    }
    (stated, names)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The class without its frame and with one space for any white space.
    fn code(path: &str, text: &str) -> String {
        let code = code_of(path, text);
        assert_eq!(code.lines().count(), text.lines().count().max(1), "{code}");
        code.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn markup_becomes_a_class_on_the_same_lines() {
        for (path, text, expected) in [
            (
                "Row.razor",
                "@inject Store Rows\n<p>@Rows.Count me@shop.org @@Hidden @* @Gone *@</p>\n@code {\n  int Size { get; }\n}",
                "partial class Page_ { public Store Rows { get; set; } ~Page_() { return Rows.Count;} int Size { get; } }",
            ),
            (
                "Row.razor",
                "@foreach (var row in rows)\n{\n  <Cell Item=\"row\" OnPick=\"() => Pick(row)\" />\n  <i></i> @row.Name\n}",
                "partial class Page_ { ~Page_() {foreach (var row in rows) { ((Cell)null).Item = this.row; \
                 ((Cell)null).OnPick = () => Pick(row); return row.Name; }}}",
            ),
            (
                "Row.razor",
                "@if (a)\n{\n  <br>\n}\nelse if (b)\n{\n  @:text @c\n}\n<button @onclick=\"Save\" />",
                "partial class Page_ { ~Page_() {if (a) { } else if (b) { return c; } return Save;}}",
            ),
            (
                "Views/A.cshtml",
                "@Html.LabelFor(m => m.Name + him.X, 1)\n<input asp-for=\"Name\" value=\"@(x ? \"a\" : \"b\")\" />\n<!-- @Shown -->\n<script>if (a < b) { run('@Id'); }</script>",
                "partial class Page_ { ~Page_() { return Html.LabelFor(m => Model.Name + him.X, 1); return Model.Name; return x ? \"a\" : \"b\"; return Shown; return Id;}}",
            ),
        ] {
            assert_eq!(code(path, text), expected, "{text}");
        }
    }

    #[test]
    fn cut_and_mixed_input_ends() {
        let text = "@page \"/a\"\n@model A<B>\n@{ var x = $\"{a}\"; <p class='@x[\"k\"]'>@await F(1)</p> }\n@section S { <b>}</b> }\n@switch (a) { case 1: <i/> break; }\n<vc:cart-row id=\"@(1)\"></vc:cart-row>@functions { char c = '\"'; }";
        for end in 0..=text.len() {
            for path in ["a.cshtml", "a.razor"] {
                code_of(path, &text[..end]);
                code_of(path, &text[end..]);
                code_of(path, &format!("{}{}", &text[end..], &text[..end]));
            }
        }
        code_of("a.razor", &"@{<a>".repeat(3000));
        code_of("a.razor", &"@(".repeat(20_000));
    }
}
