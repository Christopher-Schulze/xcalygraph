//! Blade templates. The PHP of a file (`{{ }}`, `@php`, arguments of directives, bound attributes)
//! is written out as statements on the same lines and read by the PHP reader. Views, sections,
//! stacks, components, Livewire classes, custom directives and route names, which Laravel looks
//! up by name, become references of their own form (`facts::BLADE_NAME`), resolved in
//! `src/resolve/blade.rs`. PHP files state the other side: what they render with which data, the
//! names of routes, directives and component aliases.

use super::engine::Parsed;
use super::engine::Spans;
use super::fast::lexer::{Tok, Token};
use super::php_values::lex;
use super::token_text::TokenText;
use crate::domain::corpus::FileRecord;
use crate::domain::facts::{
    BLADE_NAME, Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind,
    SymKind, Symbol,
};
use crate::domain::filetype::FileType;

/// Directives that show a view and the position of its name.
const VIEWS: [(&str, usize); 11] = [
    ("extends", 0),
    ("extendsFirst", 0),
    ("include", 0),
    ("includeIf", 0),
    ("includeWhen", 1),
    ("includeUnless", 1),
    ("includeFirst", 0),
    ("includeIsolated", 0),
    ("component", 0),
    ("componentFirst", 0),
    ("each", 0),
];
/// Directives that open a block with a name and the ones that end it.
const OPENS: [&str; 6] = [
    "section",
    "push",
    "prepend",
    "pushOnce",
    "prependOnce",
    "slot",
];
const ENDS: [&str; 10] = [
    "endsection",
    "stop",
    "show",
    "append",
    "overwrite",
    "endpush",
    "endprepend",
    "endPushOnce",
    "endPrependOnce",
    "endslot",
];
/// Directives of Laravel and Livewire that stand for no declaration of the project.
const KNOWN: &str = " if elseif else endif unless endunless isset endisset empty endempty auth endauth \
    guest endguest elseguest elseauth can cannot canany elsecan elsecanany elsecannot endcan \
    endcannot endcanany foreach endforeach forelse endforelse for endfor while endwhile switch \
    case default endswitch break continue php endphp verbatim endverbatim section endsection stop \
    show append overwrite yield parent stack push endpush pushOnce endPushOnce pushIf elsePushIf \
    endPushIf prepend endprepend slot endslot component endcomponent endcomponentClass \
    componentFirst endComponentFirst props aware csrf method error enderror json js class style \
    checked selected disabled readonly required lang endlang choice env endenv production \
    endproduction dd dump inject once endonce use vite viteReactRefresh livewire livewireStyles \
    livewireScripts script endscript assets endassets persist endpersist teleport endteleport \
    entangle this session endsession hasSection sectionMissing hasStack fragment endfragment \
    context endcontext prependOnce endPrependOnce unset bool extends extendsFirst include \
    includeIf includeWhen includeUnless includeFirst includeIsolated each ";

/// Rules of a stylesheet, which start like a directive.
const STYLES: [&str; 14] = [
    "apply",
    "charset",
    "container",
    "font",
    "import",
    "keyframes",
    "layer",
    "media",
    "namespace",
    "page",
    "property",
    "screen",
    "supports",
    "tailwind",
];

/// The methods that a resource route calls.
const ACTIONS: [&str; 7] = [
    "index", "create", "store", "show", "edit", "update", "destroy",
];

/// Bytes that the arguments of a directive are followed for.
const LONGEST_ARGUMENTS: usize = 1 << 15;

struct Reader<'t> {
    text: &'t str,
    bytes: &'t [u8],
    lines: Vec<usize>,
    /// The PHP statements; their lines are those of the file.
    code: String,
    code_line: usize,
    facts: Facts,
    /// Blocks that are open: index of their symbol, if they have a name, and whether it is a slot.
    open: Vec<(Option<u32>, bool)>,
    /// Where the part that is read ends: the file or the attribute.
    limit: usize,
    /// Brackets that nothing closes.
    unclosed: usize,
    /// What other views get: view, variable and value per line, separated by tabs.
    data: Vec<String>,
}

pub(super) fn extract(record: &FileRecord, content: &[u8], identities: bool) -> Parsed {
    let text = String::from_utf8_lossy(content);
    let mut reader = Reader {
        text: &text,
        bytes: text.as_bytes(),
        lines: std::iter::once(0)
            .chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at + 1))
            .collect(),
        code: String::with_capacity(text.len()),
        code_line: 0,
        facts: Facts::default(),
        open: Vec::new(),
        limit: text.len(),
        unclosed: 0,
        data: Vec::new(),
    };
    reader.code.push_str("<?php ");
    reader.read();
    let Reader {
        code,
        facts: named,
        data,
        ..
    } = reader;
    let source = FileRecord {
        file_type: Some(FileType::Php),
        ..record.clone()
    };
    let mut parsed = super::extract_inner(&source, code.as_bytes(), identities);
    let facts = &mut parsed.facts;
    let first = facts.symbols.len() as u32;
    if identities {
        let signatures = named
            .symbols
            .iter()
            .map(|it| Some(it.signature.to_string()));
        parsed.identities.extend(signatures);
    }
    facts
        .symbols
        .extend(named.symbols.into_iter().map(|symbol| Symbol {
            parent: symbol.parent.map(|parent| first + parent),
            ..symbol
        }));
    // The block around a line holds what the PHP there uses.
    let around = |line: u32, facts: &Facts| {
        facts.symbols[first as usize..]
            .iter()
            .enumerate()
            .filter(|(_, it)| it.line <= line && line <= it.end_line && it.end_line > it.line)
            .max_by_key(|(_, it)| it.line)
            .map(|(at, _)| first + at as u32)
    };
    let mut refs = std::mem::take(&mut facts.refs);
    refs.extend(named.refs);
    for reference in &mut refs {
        if reference.scope.is_none() {
            reference.scope = around(reference.line, facts);
        }
    }
    facts.refs = refs;
    add_data(facts, data);
    parsed
}

/// Stores what views get as one fact of the file.
fn add_data(facts: &mut Facts, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.push(SourceIdentity {
        kind: SourceIdentityKind::BladeData,
        index: 0,
        identity: lines.join("\n"),
    });
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

impl<'t> Reader<'t> {
    fn line(&self, at: usize) -> usize {
        self.lines.partition_point(|&start| start <= at) - 1
    }

    fn byte(&self, at: usize) -> u8 {
        self.bytes.get(at).copied().unwrap_or(0)
    }

    fn find(&self, from: usize, mark: &str) -> usize {
        memchr::memmem::find(
            &self.bytes[from.min(self.limit)..self.limit],
            mark.as_bytes(),
        )
        .map_or(self.limit, |end| from + end)
    }

    /// Writes PHP at the line of its source.
    fn write(&mut self, at: usize, piece: &str) {
        let line = self.line(at);
        while self.code_line < line {
            self.code.push('\n');
            self.code_line += 1;
        }
        self.code.push_str(piece);
        self.code_line += memchr::memchr_iter(b'\n', piece.as_bytes()).count();
    }

    fn copy(&mut self, before: &str, from: usize, to: usize, behind: &str) {
        let Some(piece) = self.text.get(from..to) else {
            return;
        };
        if piece.trim().is_empty() {
            return;
        }
        self.write(from, before);
        // A comment at the end must not swallow what follows.
        let end = piece.rfind('\n').map_or(0, |end| end + 1);
        let shown = if piece[end..].contains("//") || piece[end..].contains('#') {
            lex(piece).last().map_or(0, |token| match token.kind {
                Tok::LineComment => token.start as usize,
                _ => token.end as usize,
            })
        } else {
            piece.len()
        };
        self.write(from, &piece[..shown]);
        self.code.push_str(behind);
    }

    fn word(&self, at: usize) -> usize {
        let mut end = at;
        while self.byte(end).is_ascii_alphanumeric() || self.byte(end) == b'_' {
            end += 1;
        }
        end
    }

    /// Behind the `)` of the `(` at `at`, strings and comments aside.
    fn balanced(&mut self, at: usize) -> Option<usize> {
        let mut open = 0_usize;
        let mut end = at;
        // Text full of brackets that nothing closes is no template.
        let longest = if self.unclosed > 64 {
            LONGEST_ARGUMENTS >> 6
        } else {
            LONGEST_ARGUMENTS
        };
        let last = self.limit.min(at + longest);
        let bytes = self.bytes;
        let until = |from: usize, mark: &str| {
            memchr::memmem::find(&bytes[from..last], mark.as_bytes()).map_or(last, |end| from + end)
        };
        while end < last {
            match self.byte(end) {
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    if open == 0 {
                        return Some(end + 1);
                    }
                }
                quote @ (b'\'' | b'"') => {
                    end += 1;
                    while end < last && self.byte(end) != quote {
                        end += 1 + usize::from(self.byte(end) == b'\\');
                    }
                }
                b'/' if self.byte(end + 1) == b'*' => end = until(end, "*/") + 1,
                byte if byte == b'/' && self.byte(end + 1) == b'/'
                    || byte == b'#' && self.byte(end + 1) != b'[' =>
                {
                    end = until(end, "\n");
                }
                _ => {}
            }
            end += 1;
        }
        self.unclosed += 1;
        None
    }

    fn read(&mut self) {
        let mut at = 0;
        while let Some(next) =
            memchr::memchr3(b'@', b'{', b'<', &self.bytes[at.min(self.bytes.len())..])
        {
            at += next;
            at = match self.byte(at) {
                b'{' => self.echo(at),
                b'<' => self.tag(at),
                _ => self.directive(at),
            };
        }
        let last = self.lines.len() as u32;
        for symbol in std::mem::take(&mut self.open)
            .into_iter()
            .filter_map(|(symbol, _)| symbol)
        {
            self.facts.symbols[symbol as usize].end_line = last;
        }
    }

    /// `{{ $row }}`, `{!! $row !!}`, `{{-- a note --}}`
    fn echo(&mut self, at: usize) -> usize {
        let rest = &self.bytes[at..];
        let (from, mark) = if rest.starts_with(b"{{--") {
            return self.find(at, "--}}") + 4;
        } else if rest.starts_with(b"{{{") {
            (at + 3, "}}}")
        } else if rest.starts_with(b"{{") {
            (at + 2, "}}")
        } else if rest.starts_with(b"{!!") {
            (at + 3, "!!}")
        } else {
            return at + 1;
        };
        let end = self.find(from, mark);
        if end < self.limit {
            self.copy(" echo ", from, end, ";");
        }
        end + mark.len()
    }

    /// PHP tags, components and Livewire components; other tags are text.
    fn tag(&mut self, at: usize) -> usize {
        let rest = &self.text[at..];
        if let Some(inner) = rest.strip_prefix("<?") {
            let (skipped, before) = if inner.starts_with("php") {
                (5, " ")
            } else if inner.starts_with('=') {
                (3, " echo ")
            } else {
                return at + 2;
            };
            let end = self.find(at + skipped, "?>");
            self.copy(before, at + skipped, end, ";");
            return end + 2;
        }
        if rest.starts_with("</x-slot") {
            self.close(at, true);
            return at + 8;
        }
        let kind = ["<x-", "<x:", "<livewire:"]
            .into_iter()
            .find(|kind| rest.starts_with(kind));
        let Some(kind) = kind else {
            return at + 1;
        };
        let from = at + kind.len();
        let mut end = from;
        while matches!(self.byte(end), b'-' | b'.' | b':' | b'_')
            || self.byte(end).is_ascii_alphanumeric()
        {
            end += 1;
        }
        let name = &self.text[from..end];
        let livewire = kind == "<livewire:";
        let form = if livewire { "livewire" } else { "component" };
        let slot = !livewire && (name == "slot" || name.starts_with("slot:"));
        let mut slot_name = name.strip_prefix("slot:").unwrap_or("");
        if !slot && !name.is_empty() && name != "dynamic-component" {
            self.name(RefKind::Value, form, name, at);
            self.data.push(format!("{form}:{name}\t\t"));
        }
        let mut closed = false;
        while end < self.bytes.len() {
            match self.byte(end) {
                b'>' => {
                    end += 1;
                    break;
                }
                b'/' => {
                    closed = true;
                    end += 1;
                }
                b'{' => end = self.echo(end),
                b'@' => end = self.directive(end),
                byte if byte.is_ascii_whitespace() => end += 1,
                _ => {
                    closed = false;
                    let start = end;
                    while !matches!(self.byte(end), b'=' | b'>' | b'/' | 0)
                        && !self.byte(end).is_ascii_whitespace()
                    {
                        end += 1;
                    }
                    let attribute = &self.text[start..end];
                    if self.byte(end) != b'=' {
                        // `:$row` is `:row="$row"`.
                        if let Some(variable) = attribute.strip_prefix(":$") {
                            self.write(start, &format!(" ${variable};"));
                            self.given(form, name, variable, &format!("${variable}"));
                        }
                        if end == start {
                            end += 1;
                        }
                        continue;
                    }
                    let quote = self.byte(end + 1);
                    if !matches!(quote, b'"' | b'\'') {
                        end += 1;
                        continue;
                    }
                    let from = end + 2;
                    let to = memchr::memchr(quote, &self.bytes[from..])
                        .map_or(self.bytes.len(), |at| from + at);
                    let value = &self.text[from..to];
                    if attribute.starts_with(':') && !attribute.starts_with("::") {
                        self.value(from, to);
                        self.given(form, name, &attribute[1..], value.trim());
                    } else {
                        if slot && attribute == "name" {
                            slot_name = value;
                        }
                        self.echoes(from, to);
                    }
                    end = to + 1;
                }
            }
        }
        if slot && !closed {
            if slot_name.is_empty() {
                self.open.push((None, true));
            } else {
                self.block("slot", slot_name, at);
            }
        }
        end
    }

    /// The values that an attribute shows.
    fn echoes(&mut self, mut at: usize, end: usize) {
        let limit = std::mem::replace(&mut self.limit, end);
        while at < end
            && let Some(next) = memchr::memchr2(b'{', b'@', &self.bytes[at..end])
        {
            at += next;
            at = if self.byte(at) == b'{' {
                self.echo(at)
            } else {
                self.directive(at)
            };
        }
        self.limit = limit;
    }

    /// Arguments or a bound attribute, as far as they are PHP.
    fn value(&mut self, from: usize, to: usize) {
        let code = Code::new(self.text.get(from..to).unwrap_or(""));
        if Arguments::new(&code, 0..code.words.tokens.len()).is_php() {
            self.copy(" [", from, to, "];");
        }
    }

    /// What a component gets: `name`, its value `$row` as far as one variable is handed over.
    fn given(&mut self, form: &str, component: &str, name: &str, value: &str) {
        let name = camel_case(name);
        let plain = value.strip_prefix('$').is_some_and(|rest| {
            rest.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        });
        if plain {
            self.data
                .push(format!("{form}:{component}\t{name}\t{value}"));
        }
    }

    fn name(&mut self, kind: RefKind, form: &str, name: &str, at: usize) {
        let line = self.line(at) as u32 + 1;
        self.facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: Some(format!("{BLADE_NAME}{form}").into()),
            scope: None,
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }

    fn declare(&mut self, kind: SymKind, name: &str, signature: String, at: usize) -> u32 {
        let line = self.line(at) as u32 + 1;
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            parent: self
                .open
                .iter()
                .take(DEEPEST_GROUP)
                .rev()
                .find_map(|(symbol, _)| *symbol),
            line,
            end_line: line,
            signature: signature.into(),
            exported: true,
            ..Symbol::default()
        });
        self.facts.symbols.len() as u32 - 1
    }

    /// Opens a section, a push or a slot, which ends at its own directive.
    fn block(&mut self, directive: &str, name: &str, at: usize) {
        let symbol = self.declare(SymKind::Const, name, format!("@{directive}('{name}')"), at);
        self.open.push((Some(symbol), directive == "slot"));
    }

    /// Ends the innermost slot or the innermost other block, with what is open inside.
    fn close(&mut self, at: usize, slot: bool) -> Option<u32> {
        let from = self.open.iter().rposition(|(_, kind)| *kind == slot)?;
        let line = self.line(at) as u32 + 1;
        let own = self.open[from].0;
        for symbol in self.open.drain(from..).filter_map(|(symbol, _)| symbol) {
            self.facts.symbols[symbol as usize].end_line = line;
        }
        own
    }

    /// What starts with an `@`.
    fn directive(&mut self, at: usize) -> usize {
        let next = self.byte(at + 1);
        if next == b'@' {
            return self.word(at + 2);
        }
        // `@{{ name }}` is text for a script.
        if self.bytes[at + 1..].starts_with(b"{{") {
            return self.find(at, "}}") + 2;
        }
        if self.bytes[at + 1..].starts_with(b"{!!") {
            return self.find(at, "!!}") + 3;
        }
        // `name@example.com`
        if at > 0 && (self.byte(at - 1).is_ascii_alphanumeric() || self.byte(at - 1) == b'_') {
            return at + 1;
        }
        let end = self.word(at + 1);
        let name = &self.text[at + 1..end];
        // `@click="save"` and `@keyup.enter="save"` belong to a script, `@media` to a stylesheet.
        let mut event = end;
        while matches!(self.byte(event), b'.' | b':' | b'-')
            || self.byte(event).is_ascii_alphanumeric()
        {
            event += 1;
        }
        if self.byte(event) == b'=' || STYLES.contains(&name) {
            return event;
        }
        match name {
            "" => return at + 1,
            "verbatim" => return self.find(end, "@endverbatim") + 12,
            _ => {}
        }
        let mut open = end;
        while matches!(self.byte(open), b' ' | b'\t') {
            open += 1;
        }
        let behind = (self.byte(open) == b'(')
            .then(|| self.balanced(open))
            .flatten();
        let Some(behind) = behind else {
            if name == "php" {
                let close = self.find(end, "@endphp");
                self.copy(" ", end, close, ";");
                return close + 7;
            }
            self.bare(name, at);
            return end;
        };
        let (from, to) = (open + 1, behind - 1);
        self.called(name, at, from, to);
        match name {
            "foreach" | "forelse" | "for" => {
                let name = if name == "for" { "for" } else { "foreach" };
                self.copy(&format!(" {name}("), from, to, "){}");
            }
            "php" => self.copy(" ", from, to, ";"),
            "use" | "inject" => {}
            _ => self.value(from, to),
        }
        behind
    }

    /// A directive without arguments.
    fn bare(&mut self, name: &str, at: usize) {
        if ENDS.contains(&name) {
            if let Some(symbol) = self.close(at, name == "endslot")
                && name == "show"
            {
                // The section is shown where it stands, so a child can fill it.
                let symbol = &mut self.facts.symbols[symbol as usize];
                symbol.signature = format!("{} @show", symbol.signature).into();
            }
        } else if !KNOWN.contains(&format!(" {name} ")) {
            self.name(RefKind::Call, "directive", name, at);
        }
    }

    /// The names that the arguments of a directive state.
    fn called(&mut self, name: &str, at: usize, from: usize, to: usize) {
        let text = &self.text[from..to];
        let code = Code::new(text);
        let arguments = Arguments::new(&code, 0..code.words.tokens.len());
        let first = arguments.text(0);
        let line = |start: usize| from + start;
        // `Blade::directive('include', ..)` can replace one of Laravel.
        if name == "error" || VIEWS.iter().any(|(directive, _)| *directive == name) {
            self.name(RefKind::Call, "directive", name, at);
        }
        if let Some(&(_, position)) = VIEWS.iter().find(|(directive, _)| *directive == name) {
            let data = arguments.data(position + 1);
            for (view, start) in arguments.texts(position) {
                self.name(RefKind::Path, "view", view, line(start));
                if name.starts_with("extends") {
                    self.data.push(format!("extends\t{view}\t"));
                }
                if name.starts_with("include") {
                    self.data.push(format!("view:{view}\t*\t*"));
                } else if !name.starts_with("extends") {
                    self.data.push(format!("view:{view}\t\t"));
                }
                for (key, value) in &data {
                    self.data.push(format!("view:{view}\t{key}\t{value}"));
                }
            }
            if name == "each"
                && let Some((view, start)) = arguments.texts(3).into_iter().next()
                && !view.starts_with("raw|")
            {
                self.name(RefKind::Path, "view", view, line(start));
            }
            return;
        }
        match (name, first) {
            ("yield" | "stack", Some(first)) => {
                self.declare(SymKind::Const, first, format!("@{name}('{first}')"), at);
            }
            (_, Some(first)) if OPENS.contains(&name) => {
                let form = match name {
                    "section" => "section",
                    "slot" => "",
                    _ => "stack",
                };
                self.block(name, first, at);
                if !form.is_empty() {
                    let symbol = self.open.last().and_then(|(symbol, _)| *symbol);
                    self.name(RefKind::Value, form, first, at);
                    if let Some(reference) = self.facts.refs.last_mut() {
                        reference.scope = symbol;
                    }
                }
                if arguments.parts.len() > 1 && !name.ends_with("Once") {
                    self.close(to, name == "slot");
                }
            }
            ("livewire", Some(first)) => self.name(RefKind::Value, "livewire", first, at),
            ("use", Some(class)) => {
                let alias = arguments
                    .text(1)
                    .map_or(String::new(), |alias| format!(" as {alias}"));
                self.write(
                    at,
                    &format!(" use {}{alias};", class.trim_start_matches('\\')),
                );
            }
            ("inject", Some(variable)) => {
                if let Some(class) = arguments.text(1).or_else(|| arguments.class(1)) {
                    let class = class.replace("\\\\", "\\");
                    let class = class.trim_start_matches('\\');
                    self.write(
                        at,
                        &format!(
                            " /** @var \\{class} ${variable} */ ${variable}; \\{class}::class;"
                        ),
                    );
                }
            }
            _ if !KNOWN.contains(&format!(" {name} ")) => {
                self.name(RefKind::Call, "directive", name, at);
            }
            _ => {}
        }
    }
}

/// `backgroundColor` of `background-color`.
fn camel_case(name: &str) -> String {
    let mut parts = name.split('-');
    let first = parts.next().unwrap_or("").to_owned();
    parts.fold(first, |mut name, part| {
        let mut letters = part.chars();
        name.extend(letters.next().map(|ch| ch.to_ascii_uppercase()));
        name.push_str(letters.as_str());
        name
    })
}

/// PHP code with the partner of every bracket.
struct Code<'t> {
    words: TokenText<'t>,
    /// Index of the other bracket of a pair; the end for one that nothing closes.
    partner: Vec<u32>,
}

impl<'t> Code<'t> {
    fn new(text: &'t str) -> Self {
        let tokens: Vec<Token> = lex(text)
            .into_iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect();
        let mut partner = vec![tokens.len() as u32; tokens.len()];
        let mut open: Vec<usize> = Vec::new();
        for (at, token) in tokens.iter().enumerate() {
            match text.as_bytes()[token.start as usize] {
                _ if token.kind != Tok::Punct => {}
                b'(' | b'[' | b'{' => open.push(at),
                b')' | b']' | b'}' => {
                    if let Some(open) = open.pop() {
                        partner[open] = at as u32;
                        partner[at] = open as u32;
                    }
                }
                _ => {}
            }
        }
        Self {
            words: TokenText { text, tokens },
            partner,
        }
    }

    fn at(&self, index: usize) -> &'t str {
        self.words.at(index)
    }

    fn before(&self, index: usize, steps: usize) -> &'t str {
        index.checked_sub(steps).map_or("", |index| self.at(index))
    }

    fn start(&self, index: usize) -> usize {
        self.words.tokens[index].start as usize
    }

    /// Behind the bracket that closes the one at `open`.
    fn behind(&self, open: usize) -> usize {
        self.partner
            .get(open)
            .map_or(self.words.tokens.len(), |&close| close as usize + 1)
            .min(self.words.tokens.len())
    }

    /// The arguments of the call with its `(` at `open`.
    fn arguments(&self, open: usize) -> Arguments<'_, 't> {
        let close = self.partner.get(open).map_or(open, |&at| at as usize);
        Arguments::new(self, open + 1..close)
    }

    /// The text of a plain string token.
    fn string(&self, index: usize) -> Option<&'t str> {
        let word = self.at(index);
        let quoted = |mark: char| {
            word.strip_prefix(mark)
                .and_then(|rest| rest.strip_suffix(mark))
        };
        quoted('\'').or_else(|| quoted('"').filter(|text| !text.contains(['$', '{'])))
    }
}

/// The arguments of a call in PHP.
struct Arguments<'c, 't> {
    code: &'c Code<'t>,
    /// Tokens of each argument.
    parts: Vec<std::ops::Range<usize>>,
}

impl<'c, 't> Arguments<'c, 't> {
    fn new(code: &'c Code<'t>, range: std::ops::Range<usize>) -> Self {
        let mut parts = Vec::new();
        let (mut start, mut at) = (range.start, range.start);
        while at < range.end {
            match code.at(at) {
                "(" | "[" | "{" => at = code.behind(at),
                "," => {
                    parts.push(start..at);
                    at += 1;
                    start = at;
                }
                _ => at += 1,
            }
        }
        if start < range.end {
            parts.push(start..range.end);
        }
        Self { code, parts }
    }

    fn at(&self, index: usize) -> &'t str {
        self.code.at(index)
    }

    fn string(&self, index: usize) -> Option<&'t str> {
        self.code.string(index)
    }

    /// The argument at `index` if it is one string.
    fn text(&self, index: usize) -> Option<&'t str> {
        let part = self.parts.get(index)?;
        (part.len() == 1).then(|| self.string(part.start))?
    }

    /// The strings that an argument can be, with their places: `$x ? 'a' : 'b'`, `['a', 'b']`.
    fn texts(&self, index: usize) -> Vec<(&'t str, usize)> {
        let Some(part) = self.parts.get(index) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut at = part.start;
        while at < part.end {
            let before = if at > part.start { self.at(at - 1) } else { "" };
            match self.at(at) {
                "(" | "[" | "{" => {
                    // `f('a')`, `$rows['a']`, `'a.' . ($x ? 'b' : 'c')`
                    let word = at > part.start
                        && self.code.words.is_word(at - 1)
                        && !matches!(before, "match" | "return");
                    let behind = self.code.behind(at);
                    let value = word
                        || matches!(before, ")" | "]" | ".")
                        || behind < part.end && self.at(behind) == ".";
                    if value {
                        at = behind;
                        continue;
                    }
                }
                _ => {
                    let joined = matches!(before, "." | "=" | "<" | "!")
                        || before == ">" && self.at(at.wrapping_sub(2)) != "="
                        || matches!(self.at(at + 1), "." | "=") && at + 1 < part.end;
                    if !joined && let Some(text) = self.string(at).filter(|text| !text.is_empty()) {
                        found.push((text, self.code.start(at)));
                    }
                }
            }
            at += 1;
        }
        found
    }

    /// Names and values that `['row' => $row]` or `compact('row')` hands over from argument
    /// `index` on; the value is a variable or `new Row`.
    fn data(&self, index: usize) -> Vec<(&'t str, String)> {
        let Some(part) = self.parts.get(index) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut at = part.start;
        // `compact('row') + ['tag' => $first]`, `array_merge(compact('row'), [..])`
        while at < part.end {
            let word = self.at(at);
            let open = at + usize::from(matches!(word, "compact" | "array"));
            if matches!(word, "array_merge") {
                at += 2;
                continue;
            }
            if !matches!(self.at(open), "(" | "[") {
                at += 1;
                continue;
            }
            let list = open > at
                || word == "[" && (at == part.start || matches!(self.at(at - 1), "+" | "," | "("));
            if list {
                self.entries(open, word == "compact", &mut found);
            }
            at = self.code.behind(open);
        }
        found
    }

    /// The entries of the list that starts at `open`.
    fn entries(&self, open: usize, compact: bool, found: &mut Vec<(&'t str, String)>) {
        for part in self.code.arguments(open).parts {
            let at = part.start;
            let Some(key) = self.string(at) else { continue };
            if self.at(at + 1) == "=" && self.at(at + 2) == ">" {
                if self.at(at + 3) == "$" && part.end == at + 5 {
                    found.push((key, format!("${}", self.at(at + 4))));
                } else if self.at(at + 3) == "new" {
                    let class: String = (at + 4..part.end)
                        .map(|at| self.at(at))
                        .take_while(|word| *word != "(")
                        .collect();
                    found.push((key, class));
                }
            } else if compact && part.len() == 1 {
                found.push((key, format!("${key}")));
            }
        }
    }

    /// Names that an array gives to the actions of a resource, with their places.
    fn actions(&self) -> Vec<(&'static str, String, usize)> {
        self.parts
            .iter()
            .flat_map(Clone::clone)
            .filter(|&at| self.at(at + 1) == "=" && self.at(at + 2) == ">")
            .filter_map(|at| {
                let key = self.string(at)?;
                let action = ACTIONS.into_iter().find(|action| *action == key)?;
                let name = self.string(at + 3)?;
                Some((action, name.to_owned(), self.code.start(at + 3)))
            })
            .collect()
    }

    /// Where the value behind `'as' =>` of the array at `index` starts.
    fn value(&self, index: usize, key: &str) -> Option<usize> {
        let part = self.parts.get(index)?.clone();
        let mut at = part.start + usize::from(self.at(part.start) == "[");
        while at < part.end {
            match self.at(at) {
                "(" | "[" | "{" => at = self.code.behind(at),
                "=" if self.at(at + 1) == ">" && self.string(at - 1) == Some(key) => {
                    return Some(at + 2);
                }
                _ => at += 1,
            }
        }
        None
    }

    /// `\App\Clock` of an argument `\App\Clock::class`.
    fn class(&self, index: usize) -> Option<&'t str> {
        let part = self.parts.get(index)?;
        (part.len() > 3 && self.at(part.end - 1) == "class" && self.at(part.end - 2) == ":").then(
            || {
                let text = self.code.words.text;
                text[self.code.start(part.start)..self.code.start(part.end - 3)].trim()
            },
        )
    }

    /// `ArticleController` and `show` of `[ArticleController::class, 'show']`, `'show'` alone in a
    /// group of one controller.
    fn handler(&self, index: usize, controller: &'t str) -> Option<(&'t str, &'t str)> {
        if let Some(class) = self.class(index) {
            return Some((class, ""));
        }
        if let Some(method) = self.text(index) {
            return (!controller.is_empty()).then_some((controller, method));
        }
        let part = self.parts.get(index)?;
        if self.at(part.start) != "[" {
            return None;
        }
        let pair = self.code.arguments(part.start);
        Some((pair.class(0)?, pair.text(1)?))
    }

    /// Whether PHP can read them: `(display: grid)` and `(bar baz)` belong to something else.
    fn is_php(&self) -> bool {
        const KEYWORDS: [&str; 16] = [
            "new",
            "fn",
            "function",
            "static",
            "instanceof",
            "and",
            "or",
            "xor",
            "clone",
            "as",
            "return",
            "use",
            "match",
            "throw",
            "class",
            "print",
        ];
        self.parts.iter().all(|part| {
            let mut at = part.start;
            while at < part.end {
                let word = |at: usize| at < part.end && self.code.words.is_word(at);
                let known = |at: usize| KEYWORDS.contains(&self.at(at));
                match self.at(at) {
                    "{" if at == part.start => return false,
                    "(" | "[" | "{" => {
                        at = self.code.behind(at);
                        continue;
                    }
                    ":" if self.at(at + 1) == ":" => at += 1,
                    ":" => return part.clone().any(|at| self.at(at) == "?"),
                    _ if word(at) && word(at + 1) && !known(at) && !known(at + 1) => return false,
                    _ => {}
                }
                at += 1;
            }
            true
        })
    }
}

/// What PHP code states for the templates: views that it renders with their data, names of
/// routes, directives and aliases of components, and the route names that it asks for.
pub(super) fn php(path: &str, source: &str, spans: &Spans, facts: &mut Facts) {
    let mentions = [
        "view", "Route", "route", "Blade", "Livewire", "Content", "markdown",
    ];
    if !mentions
        .iter()
        .any(|word| memchr::memmem::find(source.as_bytes(), word.as_bytes()).is_some())
    {
        return;
    }
    let code = Php {
        code: Code::new(source),
        spans,
        declares: path.starts_with("routes/") || path.contains("/routes/"),
    };
    let mut data = Vec::new();
    let count = code.words.tokens.len();
    for at in 0..count {
        if code.at(at + 1) == "(" {
            code.call(at, facts, &mut data);
        }
    }
    code.routes(0..count, &Group::default(), facts, &mut data);
    livewire(facts);
    add_data(facts, data);
}

struct Php<'t> {
    code: Code<'t>,
    spans: &'t Spans,
    /// A file below `routes/`, whose routes get symbols.
    declares: bool,
}

impl<'t> std::ops::Deref for Php<'t> {
    type Target = Code<'t>;

    fn deref(&self) -> &Code<'t> {
        &self.code
    }
}

/// What the route groups around a route give it.
#[derive(Clone, Default)]
struct Group<'t> {
    name: String,
    controller: &'t str,
    depth: usize,
}

/// Groups of routes and blocks of a template inside of each other that are read.
const DEEPEST_GROUP: usize = 32;

/// Calls of one chain that are followed.
const LONGEST_CHAIN: usize = 64;

impl<'t> Php<'t> {
    /// `X` of `X::name(`, without its namespace.
    fn class_before(&self, at: usize) -> &'t str {
        if self.before(at, 1) == ":" && self.before(at, 2) == ":" {
            self.before(at, 3)
        } else {
            ""
        }
    }

    /// What the chain in front of the method at `at` starts with: `response` of
    /// `response()->view(`, `MailMessage` of `(new MailMessage)->line('x')->view(`.
    fn chain_start(&self, at: usize) -> &'t str {
        let Some(mut link) = at.checked_sub(3) else {
            return "";
        };
        for _ in 0..LONGEST_CHAIN {
            if self.at(link) == ")" {
                let open = self.partner[link] as usize;
                if open >= link {
                    return "";
                }
                if self.at(open + 1) == "new" {
                    let end = (open + 2..link)
                        .find(|&at| self.at(at) == "(")
                        .unwrap_or(link);
                    return self.at(end - 1);
                }
                let Some(name) = open.checked_sub(1) else {
                    return "";
                };
                link = name;
            }
            if self.before(link, 1) == ">" && self.before(link, 2) == "-" && link > 2 {
                link -= 3;
                continue;
            }
            let class = self.class_before(link);
            return if class.is_empty() {
                self.at(link)
            } else {
                class
            };
        }
        ""
    }

    fn line(&self, byte: usize) -> u32 {
        let tokens = &self.words.tokens;
        let known = &tokens[tokens
            .partition_point(|token| (token.start as usize) <= byte)
            .saturating_sub(1)];
        known.line
    }

    /// The innermost symbol around a byte.
    fn scope(&self, facts: &Facts, byte: usize) -> Option<u32> {
        self.spans
            .iter()
            .take(facts.symbols.len())
            .enumerate()
            .filter(|(_, (start, end))| (*start..*end).contains(&byte))
            .min_by_key(|(_, (start, end))| end - start)
            .map(|(at, _)| at as u32)
    }

    fn name(&self, facts: &mut Facts, kind: RefKind, form: &str, name: &str, byte: usize) {
        let scope = self.scope(facts, byte);
        facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: Some(format!("{BLADE_NAME}{form}").into()),
            scope,
            line: self.line(byte),
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }

    fn call(&self, at: usize, facts: &mut Facts, data: &mut Vec<String>) {
        let word = self.at(at);
        if !matches!(
            word,
            "view"
                | "make"
                | "first"
                | "composer"
                | "creator"
                | "markdown"
                | "layout"
                | "route"
                | "to_route"
                | "directive"
                | "if"
                | "component"
                | "Content"
        ) {
            return;
        }
        let class = self.class_before(at);
        let method = self.before(at, 1) == ">" && self.before(at, 2) == "-";
        let bare = class.is_empty() && !method && !matches!(self.before(at, 1), "function" | "$");
        let start = if method { self.chain_start(at) } else { "" };
        // Position of the view and of its data.
        let view = match word {
            "view" if bare => Some((0, 1)),
            "view" if class == "Route" => Some((1, 2)),
            "view" if class == "Response" => Some((0, 1)),
            "make" | "first" | "composer" | "creator" if class == "View" => Some((0, 1)),
            "view" | "markdown" | "layout"
                if matches!(start, "response" | "view" | "View" | "MailMessage")
                    || start == "this" && self.is_mail(facts, at) =>
            {
                Some((0, 1))
            }
            _ => None,
        };
        let arguments = self.arguments(at + 1);
        if let Some((view, given)) = view {
            let mut handed = arguments.data(given);
            // `view('x')->with('row', $row)`
            let mut next = self.behind(at + 1);
            for _ in 0..LONGEST_CHAIN {
                if !(self.at(next) == "-" && self.at(next + 1) == ">" && self.at(next + 3) == "(") {
                    break;
                }
                if self.at(next + 2) == "with" {
                    let with = self.arguments(next + 3);
                    handed.extend(with.data(0));
                    let value = with.parts.get(1).filter(|part| part.len() == 2);
                    if let (Some(key), Some(value)) = (with.text(0), value)
                        && with.at(value.start) == "$"
                    {
                        handed.push((key, format!("${}", with.at(value.start + 1))));
                    }
                }
                next = self.behind(next + 3);
            }
            for (name, start) in arguments.texts(view) {
                self.name(facts, RefKind::Path, "view", name, start);
                self.hand(facts, data, name, &handed, start);
            }
            return;
        }
        match word {
            "route" | "to_route"
                if bare
                    || matches!(class, "Redirect" | "URL")
                    || matches!(start, "redirect" | "url" | "Redirect" | "URL") =>
            {
                for (name, start) in arguments.texts(0) {
                    self.name(facts, RefKind::Value, "route", name, start);
                }
            }
            "directive" | "if" if class == "Blade" => {
                if let Some(name) = arguments.text(0) {
                    let name = format!("@{name}");
                    self.declare(facts, SymKind::Fn, &name, &name, self.start(at));
                }
            }
            "component" if matches!(class, "Blade" | "Livewire") => {
                if let (Some(name), Some(target)) = (arguments.text(0), arguments.class(1)) {
                    let form = if class == "Blade" {
                        "component"
                    } else {
                        "livewire"
                    };
                    data.push(format!("alias\t{form}:{name}\t{target}"));
                }
            }
            // `new Content(view: 'mail.order', with: ['order' => $order])`
            "Content" if self.before(at, 1) == "new" => {
                let named = |name: &str| {
                    arguments.parts.iter().position(|part| {
                        arguments.at(part.start) == name && arguments.at(part.start + 1) == ":"
                    })
                };
                let handed = named("with").map_or_else(Vec::new, |with| arguments.data(with));
                for form in ["view", "markdown", "text", "html"] {
                    let Some(index) = named(form) else { continue };
                    for (name, start) in arguments.texts(index) {
                        self.name(facts, RefKind::Path, "view", name, start);
                        self.hand(facts, data, name, &handed, start);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether the class around a call is a mail, which renders by `$this->view('x')`.
    fn is_mail(&self, facts: &Facts, at: usize) -> bool {
        let method = self.scope(facts, self.start(at));
        let class = method.and_then(|method| facts.symbols[method as usize].parent);
        class.is_some()
            && facts.refs.iter().any(|it| {
                it.kind == RefKind::Inherit && it.scope == class && it.name == *"Mailable"
            })
    }

    /// The data of a view with the types that the code states for its variables.
    fn hand(
        &self,
        facts: &Facts,
        data: &mut Vec<String>,
        view: &str,
        handed: &[(&str, String)],
        byte: usize,
    ) {
        let line = self.line(byte);
        let scope = self.scope(facts, byte);
        for (key, value) in handed {
            let class = if value.starts_with('$') {
                facts
                    .bindings
                    .iter()
                    .filter(|it| *it.name == **value && it.scope == scope && it.line <= line)
                    .max_by_key(|it| it.line)
                    .map(|it| {
                        found_model(&it.type_name)
                            .unwrap_or(&it.type_name)
                            .to_owned()
                    })
            } else {
                Some(value.clone())
            };
            // Types of calls belong to this file: only a class can be told to another one.
            let class = class.filter(|class| {
                !class.is_empty()
                    && class
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'\\'))
            });
            if let Some(class) = class {
                data.push(format!("view:{view}\t{key}\t{class}"));
            }
        }
        // A component shows its own public properties.
        let holder = scope.and_then(|scope| facts.symbols[scope as usize].parent);
        if let Some(holder) = holder.filter(|_| {
            facts.refs.iter().any(|it| {
                it.kind == RefKind::Inherit && it.scope == holder && it.name == *"Component"
            })
        }) {
            data.push(format!(
                "view:{view}\t*\t{}",
                facts.symbols[holder as usize].name
            ));
        }
    }

    fn declare(
        &self,
        facts: &mut Facts,
        kind: SymKind,
        name: &str,
        signature: &str,
        byte: usize,
    ) -> u32 {
        let line = self.line(byte);
        facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            line,
            end_line: line,
            signature: signature.into(),
            exported: true,
            ..Symbol::default()
        });
        facts.symbols.len() as u32 - 1
    }

    /// Named routes with the prefixes of the groups around them, and the files that a group loads.
    fn routes(
        &self,
        range: std::ops::Range<usize>,
        group: &Group<'t>,
        facts: &mut Facts,
        data: &mut Vec<String>,
    ) {
        let mut at = range.start;
        while at < range.end {
            if self.at(at) == "Route" && self.at(at + 1) == ":" && self.at(at + 2) == ":" {
                at = self.route(at + 3, group, facts, data).max(at + 1);
                continue;
            }
            // `__DIR__.'/admin.php'`, `base_path('routes/admin.php')`
            if !group.name.is_empty()
                && let Some(file) = self.string(at).filter(|file| file.ends_with(".php"))
            {
                let own = self.before(at, 1) == "." && self.before(at, 2) == "__DIR__";
                let root = self.before(at, 1) == "(" && self.before(at, 2) == "base_path";
                if own || root {
                    let place = if own { "." } else { "" };
                    let file = file.trim_start_matches('/');
                    data.push(format!("load\t{}\t{place}/{file}", group.name));
                }
            }
            at += 1;
        }
    }

    /// The strings of the list or the text at `at`.
    fn list(&self, at: usize) -> Vec<&'t str> {
        let end = if self.at(at) == "[" {
            self.behind(at)
        } else {
            at + 1
        };
        (at..end).filter_map(|at| self.string(at)).collect()
    }

    /// One chain `Route::prefix('a')->name('b.')->group(..)` from its first method on; returns
    /// the index behind it.
    fn route(
        &self,
        first: usize,
        group: &Group<'t>,
        facts: &mut Facts,
        data: &mut Vec<String>,
    ) -> usize {
        let mut name = String::new();
        let mut named = None;
        let mut known = true;
        let mut controller = group.controller;
        let mut handler = None;
        let mut resource: Option<(String, usize)> = None;
        let mut methods: Vec<&'static str> = Vec::new();
        // Names of single actions of a resource: `'names' => ['index' => 'rows.all']`.
        let mut actions: Vec<(&'static str, String, usize)> = Vec::new();
        let mut call = first;
        while self.at(call + 1) == "(" {
            let arguments = self.arguments(call + 1);
            let word = self.at(call);
            match word {
                "name" | "as" if resource.is_some() && arguments.parts.len() == 2 => {
                    if let (Some(action), Some(text)) = (arguments.text(0), arguments.text(1))
                        && let Some(action) = ACTIONS.into_iter().find(|it| *it == action)
                    {
                        actions.push((action, text.to_owned(), self.start(call)));
                    }
                }
                "name" | "as" => match arguments.text(0) {
                    Some(text) => {
                        name.push_str(text);
                        named = Some(self.start(call));
                    }
                    None => known = false,
                },
                "controller" => controller = arguments.class(0).unwrap_or(""),
                "get" | "post" | "put" | "patch" | "delete" | "options" | "any" => {
                    handler = arguments.handler(1, controller);
                }
                "match" => handler = arguments.handler(2, controller),
                "group" => {
                    if let Some(prefix) = arguments.value(0, "as") {
                        match self.string(prefix) {
                            Some(text) => name.push_str(text),
                            None => known = false,
                        }
                    }
                    if let Some(body) = arguments.parts.last()
                        && known
                        && group.depth < DEEPEST_GROUP
                    {
                        let inner = Group {
                            name: format!("{}{name}", group.name),
                            controller,
                            depth: group.depth + 1,
                        };
                        self.routes(body.clone(), &inner, facts, data);
                    }
                }
                "resource" | "apiResource" | "singleton" | "apiSingleton" => {
                    // The route of `admin/films` is named `films`.
                    resource = arguments.text(0).map(|text| {
                        let last = text.rsplit('/').next().unwrap_or(text);
                        (last.to_owned(), self.start(call))
                    });
                    handler = arguments.handler(1, "");
                    methods = ACTIONS
                        .into_iter()
                        .filter(|action| match word {
                            "apiResource" => !matches!(*action, "create" | "edit"),
                            "singleton" => matches!(*action, "show" | "edit" | "update"),
                            "apiSingleton" => matches!(*action, "show" | "update"),
                            _ => true,
                        })
                        .collect();
                    for (key, keeps) in [("only", true), ("except", false)] {
                        if let Some(list) = arguments.value(2, key).map(|at| self.list(at)) {
                            methods.retain(|action| list.contains(action) == keeps);
                        }
                    }
                    actions.extend(arguments.actions());
                }
                "only" | "except" if resource.is_some() => {
                    let list: Vec<&str> = arguments
                        .parts
                        .iter()
                        .flat_map(|part| self.list(part.start))
                        .collect();
                    methods.retain(|action| list.contains(action) == (word == "only"));
                }
                "names" => {
                    actions.extend(arguments.actions());
                    if let Some(text) = arguments.text(0) {
                        resource = Some((text.to_owned(), self.start(call)));
                    }
                }
                _ => {}
            }
            call = self.behind(call + 1);
            if self.at(call) != "-" || self.at(call + 1) != ">" {
                break;
            }
            call += 2;
        }
        if !known || !self.declares {
            return call;
        }
        let before = format!("{}{name}", group.name);
        let class = handler.map_or("", |(class, _)| class);
        // `App\C` of a file without a namespace is `\App\C`.
        let root = if class.contains('\\') && !class.starts_with('\\') && facts.package.is_none() {
            "\\"
        } else {
            ""
        };
        let mut declare = |name: &str, methods: &[&str], whole: bool, byte: usize| {
            let signature = if whole {
                format!("route {name}({})", methods.join(","))
            } else {
                format!("route {name}")
            };
            let name = format!("route {name}");
            let route = self.declare(facts, SymKind::Op, &name, &signature, byte);
            let line = self.line(byte);
            facts.refs.extend(
                methods
                    .iter()
                    .filter(|_| !class.is_empty())
                    .map(|&method| Ref {
                        kind: RefKind::Call,
                        name: method.into(),
                        qualifier: Some(format!("{BLADE_NAME}action:{root}{class}").into()),
                        scope: Some(route),
                        line,
                        arity: NO_ARITY,
                        byte: NO_BYTE,
                    }),
            );
        };
        if let Some((resource, byte)) = resource {
            actions.retain(|(action, ..)| methods.contains(action));
            methods.retain(|action| actions.iter().all(|(named, ..)| named != action));
            // Names of single actions stand below those of the groups, not of the resource.
            for (action, name, byte) in &actions {
                declare(&format!("{before}{name}"), &[*action], false, *byte);
            }
            if !methods.is_empty() {
                declare(&format!("{before}{resource}"), &methods, true, byte);
            }
        } else if let (Some(byte), Some((_, method))) = (named, handler) {
            declare(&before, &[method], false, byte);
        } else if let Some(byte) = named
            && !(first..call).any(|at| self.at(at) == "group" && self.at(at + 1) == "(")
        {
            declare(&before, &[], false, byte);
        }
        call
    }
}

/// `Order` of `Order.query().find()`: a query of a model ends with that model.
fn found_model(type_name: &str) -> Option<&str> {
    let (class, calls) = type_name.split_once('.')?;
    let last = calls.rsplit('.').next()?.strip_suffix("()")?;
    let one = matches!(
        last,
        "create"
            | "find"
            | "findOrFail"
            | "findOrNew"
            | "first"
            | "firstOrCreate"
            | "firstOrFail"
            | "firstOrNew"
            | "firstWhere"
            | "sole"
            | "updateOrCreate"
    );
    let plain = calls.split('.').all(|call| call.ends_with("()"));
    (one && plain && class.starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '\\'))
        .then_some(class)
}

/// A Livewire component without `render` shows the view of its name.
fn livewire(facts: &mut Facts) {
    let Some(space) = facts.package.clone() else {
        return;
    };
    let Some(inside) = space
        .split_once("Livewire")
        .map(|(_, inside)| inside.trim_start_matches('\\'))
    else {
        return;
    };
    let classes: Vec<(u32, String, u32)> = facts
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, it)| it.kind() == SymKind::Class)
        .map(|(at, it)| (at as u32, it.name.to_string(), it.line))
        .collect();
    for (class, name, line) in classes {
        let renders = facts
            .symbols
            .iter()
            .any(|it| it.parent == Some(class) && *it.name == *"render");
        if renders {
            continue;
        }
        let path: Vec<String> = inside
            .split('\\')
            .filter(|part| !part.is_empty())
            .chain([name.as_str()])
            .map(kebab_case)
            .collect();
        facts.refs.push(Ref {
            kind: RefKind::Path,
            name: format!("livewire.{}", path.join(".")).into(),
            qualifier: Some(format!("{BLADE_NAME}view").into()),
            scope: Some(class),
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }
}

/// `like-button` of `LikeButton`.
fn kebab_case(name: &str) -> String {
    let mut kebab = String::new();
    for ch in name.chars() {
        if ch.is_ascii_uppercase() && !kebab.is_empty() {
            kebab.push('-');
        }
        kebab.push(ch.to_ascii_lowercase());
    }
    kebab
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::role::Role;

    fn facts(text: &str) -> Facts {
        let record = FileRecord {
            path: "resources/views/a.blade.php".to_owned(),
            size: text.len() as u64,
            mtime_ns: 0,
            identity: None,
            hash: 0,
            role: Role::Src,
            file_type: Some(FileType::Blade),
        };
        extract(&record, text.as_bytes(), false).facts
    }

    #[test]
    fn names_of_a_template() {
        let facts = facts(
            "@extends($wide ? 'layouts.wide' : 'layouts.app')\n@section('main', 'x')\n@push('foot')\n@include('a.' . $b)\n@includeFirst(['c', 'd'], ['row' => $row])\n@endpush\n@if ($x == 'no') @endif\n@money(1)\n@yield('end')",
        );
        let names: Vec<String> = facts
            .refs
            .iter()
            .filter_map(|it| {
                let form = it.qualifier.as_deref()?.strip_prefix(BLADE_NAME)?;
                (form != "directive" || *it.name == *"money")
                    .then(|| format!("{} {form} {}", it.line, it.name))
            })
            .collect();
        assert_eq!(
            names,
            [
                "1 view layouts.wide",
                "1 view layouts.app",
                "2 section main",
                "3 stack foot",
                "5 view c",
                "5 view d",
                "8 directive money",
            ]
        );
        let symbols: Vec<String> = facts
            .symbols
            .iter()
            .map(|it| format!("{} {}-{}", it.signature, it.line, it.end_line))
            .collect();
        assert_eq!(
            symbols,
            [
                "@section('main') 2-2",
                "@push('foot') 3-6",
                "@yield('end') 9-9"
            ]
        );
    }

    #[test]
    fn cut_templates_end() {
        let text = "{{-- a --}}@section('a')<x-b :c=\"$d['e']\" f='{{ $g }}'>@foreach($h as $i) {!! $j !!} @endforeach</x-b>@php $k = 'l'; @endphp @m(\"n\", ['o' => $p]) <?php echo 1; ?>@verbatim {{ q }}";
        for end in (0..=text.len()).step_by(3) {
            if text.is_char_boundary(end) {
                facts(&text[..end]);
                facts(&text[end..]);
                facts(&format!("{}{}", &text[end..], &text[..end]));
            }
        }
        facts(&"@if((".repeat(20_000));
        facts(&"{{ $a ".repeat(20_000));
    }
}
