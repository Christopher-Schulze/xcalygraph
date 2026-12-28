//! PowerShell: functions, classes with their members, commands with what they are given, and the
//! scopes that decide which function, alias and variable a name means. An expression is written down
//! as text; the resolver follows it through other files (`crate::resolve::powershell`). Names ignore
//! case.

use std::borrow::Cow;

use super::found_refs::{self, Found};
use crate::domain::facts::{
    self, EnvAccess, EnvRead, FLAG_DECLARATION, Facts, FieldName, Fields, NO_ARITY, Ref, RefKind,
    SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};

/// Longer expressions hold data; their value stays open.
const EXPRESSION_BYTES: usize = 800;
/// Statements and expressions inside each other.
const DEPTH: usize = 150;

/// What stands in front of a value or behind it.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// `$a + 1, 2`
    Expression,
    /// `= 1` of a parameter, an argument in brackets: a comma ends it.
    Single,
}

pub(super) fn extract(path: &str, text: &str) -> super::engine::Parsed {
    let text = &*straight(text);
    let mut reader = Reader {
        text,
        bytes: text.as_bytes(),
        line_starts: std::iter::once(0)
            .chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at + 1))
            .collect(),
        at: 0,
        depth: 0,
        facts: Facts::default(),
        spans: Vec::new(),
        lines: Vec::new(),
        uses: Vec::new(),
        found: Vec::new(),
        values: Vec::new(),
        reads: Vec::new(),
        envs: Vec::new(),
        scopes: vec![Scope {
            parent: 0,
            kind: "file",
        }],
        scope: 0,
        class: None,
        owner: None,
        comment: None,
        aliases: Vec::new(),
        strings: None,
        branch: 0,
        variables: FastSet::default(),
        rows: None,
        literal: (0, 0),
        manifest: path.to_ascii_lowercase().ends_with(".psd1"),
    };
    if text.starts_with('\u{feff}') {
        reader.at = 3;
    }
    reader.blank(true);
    if let Some((first, end)) = reader.comment {
        let lines: Vec<&str> = comment_lines(&text[first..end])
            .filter(|line| !line.starts_with('!'))
            .collect();
        reader.facts.doc = facts::clip_space(&lines.join(" "), 400);
    }
    reader.statements(None);
    reader.finish()
}

/// Typographic quotes and dashes mean the plain ones; blanks keep every byte in its place.
fn straight(text: &str) -> Cow<'_, str> {
    if !text.contains(|ch: char| ('\u{2013}'..='\u{201e}').contains(&ch)) {
        return Cow::Borrowed(text);
    }
    let mut plain = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\u{2018}'..='\u{201b}' => plain.push_str("'  "),
            '\u{201c}'..='\u{201e}' => plain.push_str("\"  "),
            '\u{2013}'..='\u{2015}' if plain.ends_with([' ', '\t', '\n']) => plain.push_str("  -"),
            ch => plain.push(ch),
        }
    }
    Cow::Owned(plain)
}

#[derive(Clone, Copy)]
struct Scope {
    parent: u32,
    kind: &'static str,
}

struct Value {
    scope: u32,
    name: String,
    /// `type`, `value` or `element`.
    form: &'static str,
    text: String,
}

struct Read<'t> {
    byte: usize,
    name: &'t str,
    /// The name is written with `script:` or `global:`.
    stated: bool,
    scope: u32,
}

struct Reader<'t> {
    text: &'t str,
    bytes: &'t [u8],
    line_starts: Vec<usize>,
    at: usize,
    depth: usize,
    facts: Facts,
    spans: Vec<(usize, usize)>,
    lines: Vec<String>,
    uses: Vec<String>,
    found: Vec<Found>,
    values: Vec<Value>,
    reads: Vec<Read<'t>>,
    envs: Vec<(usize, &'t str)>,
    scopes: Vec<Scope>,
    scope: u32,
    /// The class around with its symbol.
    class: Option<(String, u32)>,
    /// The function around.
    owner: Option<u32>,
    /// The last comment and its end.
    comment: Option<(usize, usize)>,
    /// Aliases of an attribute in front of `param`.
    aliases: Vec<String>,
    /// Texts of the entry of a manifest that is read.
    strings: Option<Vec<(usize, &'t str)>>,
    /// Blocks around that run under a condition, within the function around.
    branch: usize,
    /// Variables of the file that have a symbol.
    variables: FastSet<String>,
    /// The rows that the next script block handles one by one.
    rows: Option<String>,
    /// Place of the type in the last brackets.
    literal: (usize, usize),
    manifest: bool,
}

fn low(text: &str) -> String {
    text.to_lowercase()
}

/// A constant text as one word of an expression.
fn constant(text: &str) -> String {
    let mut word = String::from("'");
    for ch in text.chars() {
        if ch.is_ascii_whitespace() || matches!(ch, '(' | ')' | '%') {
            word.push_str(&format!("%{:02x}", ch as u32));
        } else {
            word.push(ch);
        }
    }
    word
}

fn short(text: String) -> String {
    if text.len() > EXPRESSION_BYTES {
        "?".to_owned()
    } else {
        text
    }
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Commands whose script block runs in the scope around it.
const INLINE: [&str; 10] = [
    "beforeall",
    "beforeeach",
    "beforediscovery",
    "foreach-object",
    "where-object",
    "foreach",
    "where",
    "%",
    "?",
    "measure-command",
];

/// Commands that hand on what they are given.
const FILTERS: [&str; 11] = [
    "where-object",
    "sort-object",
    "select-object",
    "where",
    "sort",
    "select",
    "?",
    "resolve-path",
    "convert-path",
    "get-item",
    "get-unique",
];

/// Commands whose script block handles the rows of the pipeline one by one.
const ROWS: [&str; 13] = [
    "foreach-object",
    "foreach",
    "%",
    "where-object",
    "where",
    "?",
    "sort-object",
    "sort",
    "select-object",
    "select",
    "group-object",
    "group",
    "measure-object",
];

/// Parameters that take no value.
const SWITCHES: [&str; 24] = [
    "invoke",
    "verifiable",
    "exactly",
    "not",
    "force",
    "passthru",
    "recurse",
    "parent",
    "leaf",
    "global",
    "disablenamechecking",
    "verbose",
    "resolve",
    "file",
    "directory",
    "noelement",
    "asstring",
    "all",
    "raw",
    "leafbase",
    "usewindowspowershell",
    "asjob",
    "wait",
    "nonewwindow",
];

#[derive(Default)]
struct Arguments {
    named: Vec<(String, Given)>,
    positional: Vec<Given>,
    /// The value of the last script block.
    block: Option<String>,
}

#[derive(Clone, Default)]
struct Given {
    byte: usize,
    text: String,
}

impl Arguments {
    /// The value of a parameter, by its name or the beginning of it.
    fn named(&self, names: &[&str]) -> Option<&Given> {
        self.named
            .iter()
            .find(|(given, value)| {
                !value.text.is_empty() && names.iter().any(|name| name.starts_with(given.as_str()))
            })
            .map(|(_, value)| value)
    }

    fn switch(&self, name: &str) -> bool {
        self.named
            .iter()
            .any(|(given, _)| given.len() > 1 && name.starts_with(given.as_str()))
    }

    fn first(&self, names: &[&str]) -> Option<&Given> {
        self.named(names).or_else(|| self.positional.first())
    }
}

/// The words of an expression that is a constant text or a list of them.
pub(crate) fn words(text: &str) -> Vec<String> {
    if let Some(word) = text.strip_prefix('\'') {
        return vec![plain(word)];
    }
    let Some(inside) = text
        .strip_prefix("(, ")
        .and_then(|text| text.strip_suffix(')'))
    else {
        return Vec::new();
    };
    parts(inside).into_iter().flat_map(words).collect()
}

/// A constant text as it was written.
pub(crate) fn plain(word: &str) -> String {
    let mut text = String::with_capacity(word.len());
    let mut rest = word;
    while let Some(at) = rest.find('%') {
        text.push_str(&rest[..at]);
        let code = rest.get(at + 1..at + 3);
        match code.and_then(|code| u8::from_str_radix(code, 16).ok()) {
            Some(code) => text.push(char::from(code)),
            None => text.push('%'),
        }
        rest = rest.get(at + 3..).unwrap_or_default();
    }
    text.push_str(rest);
    text
}

/// The parts of an expression at its blanks.
pub(crate) fn parts(text: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b' ' if depth == 0 => {
                parts.push(&text[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

impl<'t> Reader<'t> {
    fn byte(&self, ahead: usize) -> u8 {
        self.bytes.get(self.at + ahead).copied().unwrap_or(0)
    }

    fn rest(&self) -> &'t [u8] {
        self.bytes.get(self.at..).unwrap_or_default()
    }

    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn line(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    /// Passes one letter, however many bytes it has.
    fn step(&mut self) {
        self.at += 1;
        while self.at < self.bytes.len() && !self.text.is_char_boundary(self.at) {
            self.at += 1;
        }
    }

    /// Blanks, comments and line ends behind a backtick; other line ends only if asked for.
    fn blank(&mut self, lines: bool) {
        loop {
            match self.byte(0) {
                b' ' | b'\t' | b'\r' | 0x0c => self.at += 1,
                b'\n' if lines => self.at += 1,
                b'`' if self.byte(1) == b'\n' => self.at += 2,
                b'`' if self.byte(1) == b'\r' && self.byte(2) == b'\n' => self.at += 3,
                b'#' => {
                    let start = self.at;
                    let rest = self.rest();
                    self.at += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
                    self.remember(start);
                }
                b'<' if self.byte(1) == b'#' => {
                    let start = self.at;
                    let rest = self.rest();
                    self.at += memchr::memmem::find(rest, b"#>").map_or(rest.len(), |end| end + 2);
                    self.remember(start);
                }
                0xc2 if self.byte(1) == 0xa0 => self.at += 2,
                _ => return,
            }
        }
    }

    /// Keeps a comment; lines of `#` below each other are one.
    fn remember(&mut self, start: usize) {
        // Behind code on its line it belongs to that code.
        let line = self.line_starts[self.line(start) as usize - 1];
        let head = self.text[line..start].trim_start_matches('\u{feff}');
        if !head.trim().is_empty() {
            return;
        }
        let first = match self.comment {
            Some((first, end))
                if end <= start
                    && self.text[end..start].trim().is_empty()
                    && self.line(end) + 1 >= self.line(start)
                    && self.bytes[first] == self.bytes[start] =>
            {
                first
            }
            _ => start,
        };
        self.comment = Some((first, self.at));
    }

    /// The word at the place: letters, digits, `-` and `_`.
    fn word(&self) -> &'t str {
        let rest = self.rest();
        let end = rest
            .iter()
            .position(|&byte| !(is_name(byte) || byte == b'-'))
            .unwrap_or(rest.len());
        &self.text[self.at..self.at + end]
    }

    fn deeper(&mut self, read: impl FnOnce(&mut Self) -> String) -> String {
        if self.depth >= DEPTH {
            self.step();
            return "?".to_owned();
        }
        self.depth += 1;
        let text = read(self);
        self.depth -= 1;
        text
    }

    // Statements

    /// Statements up to a closing sign, which is passed.
    fn statements(&mut self, close: Option<u8>) -> String {
        let mut value = String::new();
        let mut count = 0;
        loop {
            self.blank(true);
            let byte = self.byte(0);
            if self.done() {
                break;
            }
            if Some(byte) == close {
                self.at += 1;
                break;
            }
            if matches!(byte, b';' | b',') {
                self.at += 1;
                continue;
            }
            let before = self.at;
            let text = self.deeper(Self::statement);
            count += 1;
            value = if count == 1 { text } else { "?".to_owned() };
            if self.at <= before {
                self.at = before;
                self.step();
            }
        }
        value
    }

    /// A block that runs under a condition.
    fn branch(&mut self) {
        self.branch += 1;
        self.block();
        self.branch -= 1;
    }

    /// `{ .. }` in the scope around.
    fn block(&mut self) {
        self.blank(true);
        if self.byte(0) == b'{' {
            self.at += 1;
            self.deeper(|reader| reader.statements(Some(b'}')));
        }
    }

    /// `( .. )`
    fn brackets(&mut self) -> String {
        self.blank(true);
        if self.byte(0) != b'(' {
            return "?".to_owned();
        }
        self.at += 1;
        self.deeper(|reader| reader.statements(Some(b')')))
    }

    fn statement(&mut self) -> String {
        const OPEN: &str = "?";
        let word = self.word();
        let lower = low(word);
        let behind = self.at + word.len();
        // The first sign behind the word, over blanks.
        let next = {
            let at = std::mem::replace(&mut self.at, behind);
            let comment = self.comment;
            self.blank(true);
            let next = self.byte(0);
            self.at = at;
            self.comment = comment;
            next
        };
        match lower.as_str() {
            "function" | "filter" | "workflow" | "configuration" if is_name(next) => {
                self.function(lower == "configuration");
            }
            "class" | "enum" | "interface" if is_name(next) => self.type_declaration(&lower),
            "param" if next == b'(' => {
                self.at = behind;
                self.blank(true);
                self.parameters();
            }
            "else" if next == b'{' => {
                self.at = behind;
                self.branch();
            }
            "begin" | "process" | "end" | "clean" | "dynamicparam" | "do" | "try" | "finally"
            | "sequence" | "parallel" | "inlinescript"
                if next == b'{' =>
            {
                self.at = behind;
                self.block();
            }
            "if" | "elseif" | "while" | "until" | "for" if next == b'(' => {
                self.at = behind;
                self.brackets();
                self.branch();
            }
            "foreach" if matches!(next, b'(' | b'-') => {
                self.at = behind;
                self.loops();
            }
            "switch" if matches!(next, b'(' | b'-') => {
                self.at = behind;
                self.switch();
            }
            "catch" | "trap" if matches!(next, b'{' | b'[') => {
                self.at = behind;
                loop {
                    self.blank(true);
                    match self.byte(0) {
                        b'[' => drop(self.type_literal()),
                        b',' => self.at += 1,
                        _ => break,
                    }
                }
                // `$_` is the error here.
                let around = self.each("?");
                self.branch();
                self.scope = around;
            }
            "data" if next == b'{' || is_name(next) => {
                self.at = behind;
                while !self.done() && !matches!(self.byte(0), b'{' | b'\n') {
                    self.step();
                }
                self.block();
            }
            "return" | "throw" | "exit" => {
                self.at = behind;
                self.blank(false);
                if !matches!(self.byte(0), b'\n' | b';' | b'}' | b')' | 0) {
                    return self.pipeline();
                }
            }
            "break" | "continue" => {
                self.at = behind;
                self.blank(false);
                self.at += self.word().len();
            }
            "using" if is_name(next) => {
                self.at = behind;
                self.blank(false);
                let kind = low(self.word());
                self.at += kind.len();
                self.blank(false);
                let place = self.at;
                let given = self.argument();
                if kind == "module" {
                    self.import("using", place, &given);
                }
            }
            _ if self.byte(0) == b':' && is_name(self.byte(1)) => {
                // The label of a loop.
                self.at += 1;
                self.at += self.word().len();
            }
            _ => {
                if self.byte(0) == b'[' && self.attributes() {
                    return OPEN.to_owned();
                }
                return self.pipeline();
            }
        }
        OPEN.to_owned()
    }

    /// `[CmdletBinding()] [Alias('so')]` in front of `param` or a class.
    fn attributes(&mut self) -> bool {
        let mut behind = self.at;
        while self.bytes.get(behind) == Some(&b'[') {
            behind = self.closing(behind);
            let at = std::mem::replace(&mut self.at, behind);
            let comment = self.comment;
            self.blank(true);
            behind = std::mem::replace(&mut self.at, at);
            self.comment = comment;
        }
        let at = std::mem::replace(&mut self.at, behind);
        let word = low(self.word());
        self.at = at;
        if !matches!(word.as_str(), "param" | "class" | "enum") {
            return false;
        }
        while self.byte(0) == b'[' {
            self.type_literal();
            self.blank(true);
        }
        true
    }

    /// The place behind the bracket that closes the one at a place; texts can hold others.
    fn closing(&self, from: usize) -> usize {
        let (mut depth, mut quote, mut at) = (0usize, None, from);
        while let Some(&byte) = self.bytes.get(at) {
            at += 1;
            match (quote, byte) {
                (Some(open), _) if open == byte => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(byte),
                (None, b'[' | b'(' | b'{') => depth += 1,
                (None, b']' | b')' | b'}') => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        at
    }

    fn enter(&mut self, kind: &'static str, given: &str) -> u32 {
        let around = self.scope;
        self.scopes.push(Scope {
            parent: around,
            kind,
        });
        self.scope = (self.scopes.len() - 1) as u32;
        self.lines
            .push(format!("S\t{}\t{around}\t{kind}\t{given}", self.scope));
        around
    }

    /// A part of the scope around where `$_` is one of the rows.
    fn each(&mut self, rows: &str) -> u32 {
        let around = self.enter("inline", "");
        self.values.push(Value {
            scope: self.scope,
            name: "_".to_owned(),
            form: "element",
            text: rows.to_owned(),
        });
        around
    }

    /// A block that runs elsewhere: what `$_` is there is not known.
    fn elsewhere(&mut self, given: &str) -> u32 {
        let around = self.enter("block", given);
        self.values.push(Value {
            scope: self.scope,
            name: "_".to_owned(),
            form: "value",
            text: "?".to_owned(),
        });
        around
    }

    /// The scope that keeps what is declared: the block of `ForEach-Object` only adds `$_`.
    fn holder(&self) -> u32 {
        let mut scope = self.scope;
        while self.scopes[scope as usize].kind == "inline" {
            scope = self.scopes[scope as usize].parent;
        }
        scope
    }

    fn symbol(&mut self, kind: SymKind, name: &str, start: usize, byte: usize) -> u32 {
        let parent = match (&self.class, self.owner) {
            (_, Some(owner)) => Some(owner),
            (Some((_, class)), None) => Some(*class),
            _ => None,
        };
        let owner = parent
            .filter(|_| kind == SymKind::Method)
            .map(|parent| self.facts.symbols[parent as usize].name)
            .unwrap_or_default();
        let doc = self.documentation(start);
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            parent,
            owner,
            line: self.line(byte),
            end_line: self.line(byte),
            doc,
            exported: true,
            ..Symbol::default()
        });
        self.spans.push((start, byte + name.len()));
        (self.facts.symbols.len() - 1) as u32
    }

    /// The first sentence of the comment that ends in front of a place.
    fn documentation(&self, start: usize) -> Box<str> {
        match self.comment {
            Some((first, end))
                if end <= start
                    && self.text[end..start].trim().is_empty()
                    && self.line(end) + 1 >= self.line(start) =>
            {
                sentence(&self.text[first..end])
            }
            _ => Box::default(),
        }
    }

    fn close(&mut self, symbol: u32, start: usize, head: usize) {
        let end = self.at.min(self.bytes.len());
        let last = self.line(end.max(1) - 1);
        let signature = self.text[start..head.clamp(start, end)]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let stored = &mut self.facts.symbols[symbol as usize];
        stored.end_line = last.max(stored.line);
        stored.signature = facts::clip(&signature, 160).into();
        self.spans[symbol as usize].1 = end;
    }

    fn function(&mut self, configuration: bool) {
        let start = self.at;
        self.at += self.word().len();
        self.blank(true);
        let rest = self.rest();
        let length = rest
            .iter()
            .position(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'(' | b'{' | b';'))
            .unwrap_or(rest.len());
        let written = &self.text[self.at..self.at + length];
        // `function script:Read-Store` belongs to the file, whatever stands around it.
        let (space, name) = written
            .rsplit_once(':')
            .map_or(("", written), |(space, name)| (space, name));
        let byte = self.at + length - name.len();
        self.at += length;
        if name.is_empty() {
            return;
        }
        let holder = if matches!(low(space).as_str(), "script" | "global") {
            0
        } else {
            self.holder()
        };
        let symbol = self.symbol(SymKind::Fn, name, start, byte);
        if configuration {
            self.facts.symbols[symbol as usize].flags |= facts::FLAG_ENTRY;
        }
        let place = if self.branch > 0 { "?" } else { "" };
        self.lines.push(format!(
            "F\t{holder}\t{}\t{}\t{place}",
            low(name),
            self.line(byte)
        ));
        let branch = std::mem::take(&mut self.branch);
        let aliases = std::mem::take(&mut self.aliases);
        let around = self.enter("function", "");
        let owner = self.owner.replace(symbol);
        let class = self.class.take();
        self.blank(true);
        if self.byte(0) == b'(' {
            self.parameters();
            self.blank(true);
        }
        let head = self.at;
        if self.byte(0) == b'{' {
            self.at += 1;
            let before = self.comment.take();
            self.blank(true);
            if self.facts.symbols[symbol as usize].doc.is_empty()
                && let Some((first, end)) = self.comment
                && self.text[first..end].starts_with("<#")
            {
                self.facts.symbols[symbol as usize].doc = sentence(&self.text[first..end]);
            }
            self.comment = self.comment.or(before);
            self.deeper(|reader| reader.statements(Some(b'}')));
        }
        self.scope = around;
        self.owner = owner;
        self.class = class;
        self.close(symbol, start, head);
        self.branch = branch;
        for alias in std::mem::replace(&mut self.aliases, aliases) {
            self.lines
                .push(format!("L\t{holder}\t{alias}\t{}", low(name)));
        }
    }

    /// `([Cart]$cart, [int]$count = 1)`; returns the stated types.
    fn parameters(&mut self) -> Vec<String> {
        let mut types = Vec::new();
        self.at += 1;
        let kept = std::mem::take(&mut self.aliases);
        let mut stated = String::new();
        loop {
            self.blank(true);
            match self.byte(0) {
                b')' => {
                    self.at += 1;
                    break;
                }
                b'[' => {
                    if let Some(name) = self.type_literal() {
                        stated = name;
                    }
                }
                b'$' => {
                    let name = low(self.variable_name());
                    let scope = self.holder();
                    self.blank(true);
                    let given = if self.byte(0) == b'=' {
                        self.at += 1;
                        self.blank(true);
                        self.expression(Place::Single)
                    } else {
                        "?".to_owned()
                    };
                    let stated = std::mem::take(&mut stated);
                    self.value(scope, &name, &stated, given);
                    types.push(stated);
                }
                _ if self.done() => break,
                _ => self.step(),
            }
        }
        self.aliases = kept;
        types
    }

    fn loops(&mut self) {
        self.blank(true);
        while self.byte(0) == b'-' {
            self.step();
            self.at += self.word().len();
            self.blank(true);
        }
        if self.byte(0) != b'(' {
            return;
        }
        self.at += 1;
        self.blank(true);
        while self.byte(0) == b'[' {
            self.type_literal();
            self.blank(true);
        }
        if self.byte(0) == b'$' {
            let name = low(self.variable_name());
            self.blank(true);
            if self.word().eq_ignore_ascii_case("in") {
                self.at += 2;
            }
            let text = self.statements(Some(b')'));
            let scope = self.holder();
            self.values.push(Value {
                scope,
                name,
                form: "element",
                text,
            });
        }
        self.branch();
    }

    fn switch(&mut self) {
        let mut value = "?".to_owned();
        loop {
            self.blank(true);
            match self.byte(0) {
                b'-' => {
                    self.step();
                    self.at += self.word().len();
                    self.blank(false);
                    if !matches!(self.byte(0), b'(' | b'-' | b'{') {
                        self.argument();
                    }
                }
                b'(' => value = self.brackets(),
                _ => break,
            }
        }
        if self.byte(0) != b'{' {
            return;
        }
        self.at += 1;
        let around = self.each(&value);
        self.cases();
        self.scope = around;
    }

    fn cases(&mut self) {
        loop {
            self.blank(true);
            match self.byte(0) {
                b'}' => {
                    self.at += 1;
                    return;
                }
                b';' => self.at += 1,
                b'{' => self.branch(),
                _ if self.done() => return,
                _ => {
                    let before = self.at;
                    self.argument();
                    if self.at <= before {
                        self.step();
                    }
                    self.blank(true);
                }
            }
        }
    }

    // Classes

    fn type_declaration(&mut self, kind: &str) {
        let start = self.at;
        self.at += kind.len();
        self.blank(true);
        let (byte, name) = (self.at, self.word());
        self.at += name.len();
        let symbol_kind = match kind {
            "enum" => SymKind::Enum,
            "interface" => SymKind::Iface,
            _ => SymKind::Class,
        };
        let (owner, class) = (self.owner.take(), self.class.take());
        let symbol = self.symbol(symbol_kind, name, start, byte);
        let mut bases = Vec::new();
        self.blank(true);
        if self.byte(0) == b':' {
            self.at += 1;
            loop {
                self.blank(true);
                let (place, end) = (self.at, self.type_end());
                let written = &self.text[place..end];
                if written.is_empty() {
                    break;
                }
                self.at = end;
                self.inherit(symbol, place, written);
                bases.push(low(written));
                self.blank(true);
                if self.byte(0) != b',' {
                    break;
                }
                self.at += 1;
            }
        }
        let head = self.at;
        self.lines.push(format!(
            "C\t{}\t{}\t{kind}\t{}",
            low(name),
            self.line(byte),
            bases.join(";")
        ));
        self.class = Some((low(name), symbol));
        let around = self.enter("class", &low(name));
        self.blank(true);
        if self.byte(0) == b'{' {
            self.at += 1;
            if kind == "enum" {
                self.values_of(symbol);
            } else {
                self.deeper(|reader| {
                    reader.members(symbol);
                    String::new()
                });
            }
        }
        self.scope = around;
        self.class = class;
        self.owner = owner;
        self.close(symbol, start, head);
    }

    /// The end of a type without brackets around it: `System.Collections.Generic.List[Cart]`.
    fn type_end(&self) -> usize {
        let mut depth = 0usize;
        let mut at = self.at;
        while let Some(&byte) = self.bytes.get(at) {
            match byte {
                b'[' => depth += 1,
                b']' if depth > 0 => depth -= 1,
                _ if is_name(byte) || byte == b'.' => {}
                b',' | b' ' if depth > 0 => {}
                _ => break,
            }
            at += 1;
        }
        at
    }

    fn inherit(&mut self, symbol: u32, place: usize, written: &str) {
        let name = written.split('[').next().unwrap_or(written);
        self.uses
            .push(format!("{place}\t{}\tt\t{}", self.scope, low(name)));
        self.facts.refs.push(Ref {
            kind: RefKind::Inherit,
            name: name.rsplit('.').next().unwrap_or(name).into(),
            qualifier: None,
            scope: Some(symbol),
            line: self.line(place),
            byte: place as u32,
            arity: NO_ARITY,
        });
        if let Some(inside) = written.find('[') {
            self.type_names(place + inside, &written[inside..]);
        }
    }

    fn values_of(&mut self, enumeration: u32) {
        let owner = self
            .class
            .as_ref()
            .map_or(String::new(), |(name, _)| name.clone());
        loop {
            self.blank(true);
            match self.byte(0) {
                b'}' => {
                    self.at += 1;
                    return;
                }
                byte if is_name(byte) => {
                    let (start, name) = (self.at, self.word());
                    self.at += name.len();
                    let symbol = self.symbol(SymKind::Const, name, start, start);
                    self.facts.symbols[symbol as usize].parent = Some(enumeration);
                    self.lines
                        .push(format!("P\t{owner}\t{}\t{}\t", low(name), self.line(start)));
                    self.blank(false);
                    if self.byte(0) == b'=' {
                        self.at += 1;
                        self.blank(false);
                        self.expression(Place::Single);
                    }
                    self.close(symbol, start, self.at);
                }
                _ if self.done() => return,
                _ => self.step(),
            }
        }
    }

    fn members(&mut self, class: u32) {
        let owner = self
            .class
            .as_ref()
            .map_or(String::new(), |(name, _)| name.clone());
        let (mut stated, mut start, mut shared) = (String::new(), None, false);
        loop {
            self.blank(true);
            let place = self.at;
            let first = *start.get_or_insert(place);
            match self.byte(0) {
                b'}' => {
                    self.at += 1;
                    return;
                }
                b'[' => {
                    if let Some(name) = self.type_literal() {
                        stated = name;
                    }
                    continue;
                }
                b'$' => {
                    let name = self.variable_name();
                    let symbol = self.symbol(SymKind::Var, name, first, place + 1);
                    self.lines.push(format!(
                        "P\t{owner}\t{}\t{}\t{stated}",
                        low(name),
                        self.line(place)
                    ));
                    let known = self
                        .facts
                        .fields
                        .iter()
                        .position(|fields| fields.owner == class);
                    let at = known.unwrap_or_else(|| {
                        self.facts.fields.push(Fields {
                            owner: class,
                            names: Vec::new(),
                            types: Vec::new(),
                        });
                        self.facts.fields.len() - 1
                    });
                    let fields = &mut self.facts.fields[at];
                    fields.names.push(FieldName::Text(name.to_owned()));
                    fields.types.push(stated.clone());
                    let head = self.at;
                    self.blank(false);
                    if self.byte(0) == b'=' {
                        self.at += 1;
                        self.blank(true);
                        self.pipeline();
                    }
                    self.close(symbol, first, head);
                }
                byte if is_name(byte) => {
                    let name = self.word();
                    self.at += name.len();
                    let lower = low(name);
                    if matches!(lower.as_str(), "static" | "hidden") {
                        shared |= lower == "static";
                        continue;
                    }
                    self.blank(true);
                    if self.byte(0) != b'(' {
                        continue;
                    }
                    self.method(&owner, name, place, first, &stated, shared);
                }
                _ if self.done() => return,
                _ => self.step(),
            }
            (stated, start, shared) = (String::new(), None, false);
        }
    }

    fn method(
        &mut self,
        class: &str,
        name: &'t str,
        byte: usize,
        start: usize,
        result: &str,
        shared: bool,
    ) {
        let symbol = self.symbol(SymKind::Method, name, start, byte);
        let around = self.enter("method", class);
        self.owner = Some(symbol);
        let types = self.parameters();
        // A constructor states no result.
        let mark = match (low(name) == class, shared) {
            (true, _) => "new",
            (_, true) => "static",
            _ => "",
        };
        self.lines.push(format!(
            "M\t{class}\t{}\t{}\t{}\t{mark}\t{result}",
            low(name),
            self.line(byte),
            types
                .iter()
                .map(|name| if name.is_empty() { "object" } else { name })
                .collect::<Vec<_>>()
                .join(";")
                + if types.is_empty() { "" } else { ";" },
        ));
        self.blank(true);
        let head = self.at;
        if self.byte(0) == b':' {
            self.at += 1;
            self.blank(true);
            let (place, target) = (self.at, self.word());
            self.at += target.len();
            self.blank(true);
            if self.byte(0) == b'(' {
                self.at += 1;
                let given = self.given();
                self.note(place, target, "f", &low(target), &given, RefKind::Call);
            }
            self.blank(true);
        }
        if self.byte(0) == b'{' {
            self.block();
        } else {
            self.facts.symbols[symbol as usize].flags |= FLAG_DECLARATION;
        }
        self.scope = around;
        self.owner = None;
        self.close(symbol, start, head);
    }

    // Uses

    fn note(
        &mut self,
        byte: usize,
        name: &str,
        mode: &str,
        callee: &str,
        given: &[String],
        kind: RefKind,
    ) {
        let mut line = format!("{byte}\t{}\t{mode}\t{callee}", self.scope);
        for argument in given {
            line.push('\t');
            line.push_str(argument);
        }
        self.uses.push(line);
        self.found.push(Found {
            byte: byte as u32,
            name: name.to_owned(),
            qualifier: None,
            kind,
        });
    }

    fn import(&mut self, form: &str, place: usize, given: &str) {
        self.lines.push(format!(
            "I\t{}/{}\t{form}\t{}\t{given}",
            self.holder(),
            self.scope,
            self.line(place)
        ));
    }

    /// `[Cart]`, `[Parameter(Mandatory)]`: passes the brackets and returns the type; an attribute
    /// with arguments has none.
    fn type_literal(&mut self) -> Option<String> {
        self.at += 1;
        self.blank(true);
        let place = self.at;
        let end = self.type_end();
        let written = &self.text[place..end];
        self.at = end;
        self.blank(true);
        if self.byte(0) == b'(' && !written.is_empty() {
            self.at += 1;
            let given = self.given();
            if written.eq_ignore_ascii_case("alias") {
                let names = given.iter().flat_map(|text| words(text));
                let names: Vec<String> = names.map(|name| low(&name)).collect();
                self.aliases.extend(names);
            }
            self.blank(true);
            if self.byte(0) == b']' {
                self.at += 1;
            }
            return None;
        }
        // `[Parameter]`-like texts and broken ones end at the next bracket.
        if self.byte(0) == b']' {
            self.at += 1;
        }
        self.type_names(place, written);
        self.literal = (place, end);
        Some(spelled(written))
    }

    /// Each name in `List[Cart]`.
    fn type_names(&mut self, place: usize, written: &str) {
        let mut from = 0;
        for (at, ch) in written.char_indices().chain([(written.len(), ']')]) {
            if !matches!(ch, '[' | ']' | ',' | ' ') {
                continue;
            }
            let name = &written[from..at];
            let start = place + from;
            from = at + ch.len_utf8();
            let last = name.rsplit('.').next().unwrap_or(name);
            if !last.is_empty() && !PLAIN.contains(&low(name).as_str()) {
                self.note(start, last, "t", &low(name), &[], RefKind::Type);
            }
        }
    }

    // Pipelines and commands

    fn pipeline(&mut self) -> String {
        let mut value = self.element("");
        loop {
            self.blank(false);
            match (self.byte(0), self.byte(1)) {
                (b'|', b'|') | (b'&', b'&') => {
                    self.at += 2;
                    self.blank(true);
                    self.element("");
                    value = "?".to_owned();
                }
                (b'|', _) => {
                    self.at += 1;
                    self.blank(true);
                    value = self.element(&value);
                }
                (b'&', _) => self.at += 1,
                (b'\n', _) => {
                    // A line can start with `|`.
                    let (at, comment) = (self.at, self.comment);
                    self.blank(true);
                    if self.byte(0) != b'|' {
                        self.at = at;
                        self.comment = comment;
                        return value;
                    }
                }
                _ => return value,
            }
        }
    }

    fn element(&mut self, before: &str) -> String {
        let byte = self.byte(0);
        let next = self.byte(1);
        let operator = match byte {
            b'&' => true,
            b'.' => next.is_ascii_whitespace() || matches!(next, b'$' | b'"' | b'\'' | b'(' | b'{'),
            _ => false,
        };
        if operator {
            self.at += 1;
            self.blank(false);
            return self.command(Some(byte), before);
        }
        let signed = matches!(byte, b'-' | b'+')
            && (next.is_ascii_digit() || matches!(next, b'$' | b'(' | b'.' | b'-' | b'+'));
        let named = byte == b'-' && next.is_ascii_alphabetic();
        let number = byte.is_ascii_digit() && {
            // `7z` is a command, `1kb` a number.
            let word = self.word();
            let digits = word.bytes().take_while(u8::is_ascii_digit).count();
            let suffix = low(&word[digits..]);
            matches!(
                suffix.as_str(),
                "" | "kb" | "mb" | "gb" | "tb" | "l" | "d" | "u" | "ul"
            ) || suffix.starts_with(['x', 'e', '-'])
        };
        if signed
            || named
            || number
            || matches!(
                byte,
                b'$' | b'(' | b'@' | b'\'' | b'"' | b'[' | b'{' | b'!' | b','
            )
        {
            return self.expression(Place::Expression);
        }
        self.command(None, before)
    }

    /// The end of an argument without quotes.
    fn bare_end(&self) -> usize {
        let mut at = self.at;
        while let Some(&byte) = self.bytes.get(at) {
            match byte {
                b'`' => at += 1,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'(' | b')' | b'{' | b'}' | b','
                | b'&' | b'"' | b'\'' | b'$' | b'<' | b'>' => break,
                _ => {}
            }
            at += 1;
        }
        while !self.text.is_char_boundary(at.min(self.bytes.len())) {
            at += 1;
        }
        at.min(self.bytes.len())
    }

    /// One argument of a command: words, texts and values without a blank between them.
    fn argument(&mut self) -> String {
        let mut items: Vec<String> = Vec::new();
        loop {
            let start = self.at;
            let mut pieces: Vec<String> = Vec::new();
            loop {
                let before = self.at;
                match self.byte(0) {
                    b'"' | b'\'' | b'$' | b'(' | b'@' | b'{' | b'[' => {
                        if self.byte(0) == b'(' && !pieces.is_empty() {
                            // `New-Object Size(1, 2)`: the brackets are the next argument.
                            break;
                        }
                        if self.byte(0) == b'[' && !pieces.is_empty()
                            || self.byte(0) == b'@'
                                && !matches!(self.byte(1), b'(' | b'{' | b'"' | b'\'')
                        {
                            self.at += 1;
                            let end = self.bare_end();
                            pieces.push(constant(&self.text[before..end]));
                            self.at = end;
                        } else if self.byte(0) == b'[' {
                            // `[Cart]` alone is a text here, `[Cart]::Max` as well.
                            let end = self.bare_end();
                            pieces.push(constant(&self.text[before..end]));
                            self.at = end;
                        } else {
                            pieces.push(self.deeper(|reader| reader.operand(false)));
                        }
                    }
                    _ => {
                        let end = self.bare_end();
                        if end > self.at {
                            let text = &self.text[self.at..end];
                            self.at = end;
                            if let Some(strings) = &mut self.strings {
                                strings.push((before, text));
                            }
                            pieces.push(constant(&text.replace('`', "")));
                        }
                    }
                }
                if self.at <= before {
                    break;
                }
            }
            if self.at == start {
                break;
            }
            items.push(match pieces.len() {
                1 => pieces.remove(0),
                _ => format!("(s {})", pieces.join(" ")),
            });
            let (at, comment) = (self.at, self.comment);
            self.blank(false);
            if self.byte(0) != b',' {
                self.at = at;
                self.comment = comment;
                break;
            }
            self.at += 1;
            self.blank(true);
        }
        match items.len() {
            0 => String::new(),
            1 => short(items.remove(0)),
            _ => short(format!("(, {})", items.join(" "))),
        }
    }

    fn command(&mut self, operator: Option<u8>, before: &str) -> String {
        let place = self.at;
        let quoted = matches!(self.byte(0), b'"' | b'\'' | b'$' | b'(' | b'{');
        if self.byte(0) == b'{' {
            // `& { .. }` runs in a scope of its own, `. { .. }` in this one.
            self.at += 1;
            let around = if operator == Some(b'&') {
                self.elsewhere("")
            } else {
                self.scope
            };
            self.deeper(|reader| reader.statements(Some(b'}')));
            self.scope = around;
            self.arguments("", "");
            return "?".to_owned();
        }
        let callee = if quoted {
            self.argument_text()
        } else {
            let end = self.bare_end();
            self.at = end;
            let first = constant(&self.text[place..end]);
            // `$kind` can stand inside of the word.
            if matches!(self.byte(0), b'$' | b'"' | b'\'') && self.at > place {
                let rest = self.argument_text();
                format!("(s {first} {rest})")
            } else {
                first
            }
        };
        if self.at == place {
            return "?".to_owned();
        }
        // `. Set-Paths` runs a function in this scope.
        let function = callee
            .strip_prefix('\'')
            .is_some_and(|name| !name.contains(['/', '\\', '.', '*']));
        if operator == Some(b'.') && !function {
            self.import("dot", place, &callee);
            self.arguments("", "");
            return "?".to_owned();
        }
        let Some(name) = callee.strip_prefix('\'').map(plain) else {
            if operator == Some(b'&') {
                self.import("run", place, &callee);
            }
            self.arguments("", "");
            return "?".to_owned();
        };
        let lower = low(&name);
        let command = lower.rsplit('\\').next().unwrap_or(&lower).to_owned();
        let command = command.as_str();
        if lower.ends_with(".ps1") {
            self.import("run", place, &callee);
            self.arguments("", "");
            return "?".to_owned();
        }
        let last = name.rsplit('\\').next().unwrap_or(&name).to_owned();
        self.note(place, &last, "c", &constant(&lower), &[], RefKind::Call);
        let given = self.arguments(command, before);
        self.known_command(command, place, &given, before)
    }

    /// An argument as one piece without a list.
    fn argument_text(&mut self) -> String {
        let mut pieces = Vec::new();
        loop {
            let before = self.at;
            match self.byte(0) {
                b'"' | b'\'' | b'$' | b'(' => {
                    if self.byte(0) == b'(' && !pieces.is_empty() {
                        break;
                    }
                    pieces.push(self.deeper(|reader| reader.operand(false)));
                }
                _ => {
                    let end = self.bare_end();
                    if end > self.at {
                        pieces.push(constant(&self.text[self.at..end]));
                        self.at = end;
                    }
                }
            }
            if self.at <= before {
                break;
            }
        }
        match pieces.len() {
            1 => pieces.remove(0),
            _ => format!("(s {})", pieces.join(" ")),
        }
    }

    /// The arguments up to the end of the command.
    fn arguments(&mut self, command: &str, before: &str) -> Arguments {
        let mut given = Arguments::default();
        let mut pending: Option<String> = None;
        loop {
            self.blank(false);
            let byte = self.byte(0);
            if self.done() || matches!(byte, b'\n' | b';' | b'|' | b')' | b'}' | b'&') {
                break;
            }
            let start = self.at;
            if byte == b'-' && self.byte(1).is_ascii_alphabetic() {
                self.at += 1;
                let name = low(self.word());
                self.at += name.len();
                let value = if self.byte(0) == b':' {
                    self.at += 1;
                    self.blank(false);
                    Some(Given {
                        byte: self.at,
                        text: self.argument(),
                    })
                } else {
                    None
                };
                if value.is_none() && !SWITCHES.contains(&name.as_str()) {
                    pending = Some(name.clone());
                }
                given.named.push((name, value.unwrap_or_default()));
                continue;
            }
            if self.rest().starts_with(b"--%") {
                let rest = self.rest();
                self.at += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
                break;
            }
            let redirect = matches!(byte, b'>' | b'<')
                || (byte.is_ascii_digit() || byte == b'*') && self.byte(1) == b'>';
            if redirect {
                while matches!(self.byte(0), b'>' | b'<' | b'0'..=b'9' | b'*' | b'&') {
                    self.at += 1;
                }
                self.blank(false);
                self.argument();
                continue;
            }
            let text = if byte == b'{' {
                given.block = Some(self.script_block(command, before, &given));
                "{}".to_owned()
            } else {
                self.argument()
            };
            if self.at <= start {
                self.step();
                continue;
            }
            let value = Given { byte: start, text };
            match pending.take() {
                Some(name) => {
                    if let Some(entry) = given.named.iter_mut().rev().find(|(own, _)| *own == name)
                    {
                        entry.1 = value;
                    }
                }
                None => given.positional.push(value),
            }
        }
        given
    }

    /// The block that a command is given: some run it in the scope around.
    fn script_block(&mut self, command: &str, before: &str, given: &Arguments) -> String {
        self.at += 1;
        let around = if ROWS.contains(&command) {
            self.each(if before.is_empty() { "?" } else { before })
        } else if INLINE.contains(&command) {
            self.scope
        } else {
            let module = (command == "inmodulescope")
                .then(|| given.first(&["modulename"]))
                .flatten()
                .map_or(String::new(), |module| module.text.clone());
            self.elsewhere(&module)
        };
        let value = self.deeper(|reader| reader.statements(Some(b'}')));
        self.scope = around;
        value
    }

    /// Commands that declare or name something; returns the value as far as it is known.
    fn known_command(
        &mut self,
        command: &str,
        place: usize,
        given: &Arguments,
        before: &str,
    ) -> String {
        let text =
            |value: Option<&Given>| value.map_or("?", |value| value.text.as_str()).to_owned();
        match command {
            "import-module" | "ipmo" => {
                let module = given.first(&["name"]).map(|value| value.text.clone());
                let module = module.unwrap_or_else(|| before.to_owned());
                if !module.is_empty() {
                    let prefix = given.named(&["prefix"]).map(|value| words(&value.text));
                    let prefix = prefix.unwrap_or_default().pop().unwrap_or_default();
                    let listed = given.named(&["function"]).map(|value| words(&value.text));
                    let listed = listed.unwrap_or_default().join(";");
                    let module = format!("{module}\t{}\t{}", low(&prefix), low(&listed));
                    self.import("import", place, &module);
                }
            }
            "set-alias" | "new-alias" | "sal" | "nal" => {
                let mut rest = given.positional.iter();
                let alias = given.named(&["name"]).or_else(|| rest.next());
                let target = given.named(&["value"]).or_else(|| rest.next());
                if let (Some(alias), Some(target)) = (alias, target)
                    && let ([alias], [name]) = (
                        words(&alias.text).as_slice(),
                        words(&target.text).as_slice(),
                    )
                {
                    self.lines.push(format!(
                        "L\t{}\t{}\t{}",
                        self.holder(),
                        low(alias),
                        low(name)
                    ));
                    self.name_command(target.byte, name);
                }
            }
            "inmodulescope" => {
                if let Some(module) = given.first(&["modulename"]) {
                    self.import("scope", place, &module.text.clone());
                }
            }
            "export-modulemember" => {
                let names = match given.first(&["function"]) {
                    Some(listed) => words(&listed.text),
                    // Only variables or aliases: no function leaves the module.
                    None => vec![String::new()],
                };
                if names.is_empty() {
                    self.lines.push("X\t?".to_owned());
                }
                for name in names {
                    self.lines.push(format!("X\t{}", low(&name)));
                }
            }
            "mock" | "assert-mockcalled" | "should" | "get-command" | "gcm" => {
                let named = match command {
                    "should" if given.switch("invoke") || given.switch("havecalled") => {
                        given.first(&["commandname"])
                    }
                    "should" => None,
                    "get-command" | "gcm" => given.first(&["name"]),
                    _ => given.first(&["commandname"]),
                };
                if let Some(named) = named {
                    // `Mock One, Two { }`: each name counts at a place of its own.
                    for (number, name) in words(&named.text).iter().enumerate() {
                        self.name_command(named.byte + number, name);
                    }
                }
            }
            "new-object" => {
                if let Some(made) = given.first(&["typename"])
                    && let [name] = words(&made.text).as_slice()
                {
                    let last = name.rsplit('.').next().unwrap_or(name).to_owned();
                    let arguments: Vec<String> = given
                        .named(&["argumentlist"])
                        .or_else(|| given.positional.get(1))
                        .map(|list| list_items(&list.text))
                        .unwrap_or_default();
                    self.note(made.byte, &last, "n", &low(name), &arguments, RefKind::Call);
                    return format!(":{}", low(name));
                }
            }
            "join-path" => {
                let mut pieces = Vec::new();
                let mut rest = given.positional.iter();
                let first = given
                    .named(&["path"])
                    .or_else(|| if before.is_empty() { rest.next() } else { None });
                pieces.push(first.map_or(before.to_owned(), |value| value.text.clone()));
                pieces.extend(given.named(&["childpath"]).map(|value| value.text.clone()));
                pieces.extend(rest.map(|value| value.text.clone()));
                return short(format!("(j {})", pieces.join(" ")));
            }
            "split-path" => {
                let of = given.first(&["path", "literalpath"]);
                let of = of.map_or(before.to_owned(), |value| value.text.clone());
                let part = if given.switch("leaf") { "b" } else { "d" };
                return short(format!("({part} {of})"));
            }
            "get-childitem" | "gci" | "ls" | "dir" => {
                let of = text(given.first(&["path", "literalpath"]));
                let positional = given
                    .positional
                    .get(usize::from(given.named(&["path", "literalpath"]).is_none()));
                let filter = given
                    .named(&["filter", "include"])
                    .or(positional)
                    .map_or("'*".to_owned(), |value| value.text.clone());
                let deep = if given.switch("recurse") { "'r" } else { "'" };
                return short(format!("(g {of} {filter} {deep})"));
            }
            "resolve-path" | "convert-path" | "get-item" | "rvpa" | "gi" if before.is_empty() => {
                return text(given.first(&["path", "literalpath"]));
            }
            // `% { $_.FullName }`, `% FullName`, `select -ExpandProperty FullName`
            "foreach-object" | "foreach" | "%" | "select-object" | "select"
                if !before.is_empty() =>
            {
                let selects = command.starts_with("select");
                let property = given.named(&["expandproperty"]).or_else(|| {
                    let first = given.positional.first();
                    first.filter(|value| !selects && value.text != "{}")
                });
                if let Some(property) = property {
                    return match words(&property.text).as_slice() {
                        [name] => short(format!("(. {before} {})", low(name))),
                        _ => "?".to_owned(),
                    };
                }
                if selects {
                    let some = given.named(&["property"]).is_some() || !given.positional.is_empty();
                    return if some { "?" } else { before }.to_owned();
                }
                let row = format!("([ {before})");
                return match &given.block {
                    Some(value) if value == "$_" => before.to_owned(),
                    Some(value) => short(
                        value
                            .replace("$_ ", &format!("{row} "))
                            .replace("$_)", &format!("{row})")),
                    ),
                    None => "?".to_owned(),
                };
            }
            _ if FILTERS.contains(&command) && !before.is_empty() => return before.to_owned(),
            _ => {}
        }
        "?".to_owned()
    }

    fn name_command(&mut self, byte: usize, name: &str) {
        self.note(byte, name, "c", &constant(&low(name)), &[], RefKind::Value);
    }

    // Expressions: each returns the text of its value.

    fn expression(&mut self, place: Place) -> String {
        self.deeper(|reader| reader.operators(place))
    }

    fn operators(&mut self, place: Place) -> String {
        let start = self.at;
        let target = self.assigned();
        let mut value = self.operand(true);
        let mut list: Option<Vec<String>> = None;
        loop {
            let before = self.at;
            self.blank(false);
            let (byte, next) = (self.byte(0), self.byte(1));
            match byte {
                b'=' if next != b'=' => {
                    self.at += 1;
                    return self.assignment(start, target, "=");
                }
                b'+' | b'-' | b'*' | b'/' | b'%' if next == b'=' => {
                    self.at += 2;
                    return self.assignment(start, target, "+=");
                }
                b'?' if next == b'?' && self.byte(2) == b'=' => {
                    self.at += 3;
                    return self.assignment(start, target, "+=");
                }
                b'?' if next == b'?' => {
                    self.at += 2;
                    self.blank(true);
                    self.operand(true);
                }
                b'?' if place == Place::Expression || next.is_ascii_whitespace() => {
                    self.at += 1;
                    self.blank(true);
                    let one = self.expression(Place::Single);
                    self.blank(true);
                    if self.byte(0) == b':' {
                        self.at += 1;
                        self.blank(true);
                        let two = self.expression(Place::Single);
                        value = if one == two { one } else { "?".to_owned() };
                    }
                }
                b',' if place == Place::Expression => {
                    self.at += 1;
                    self.blank(true);
                    let item = self.operand(true);
                    list.get_or_insert_with(|| vec![std::mem::take(&mut value)])
                        .push(item);
                }
                b'+' if next == b'+' => self.at += 2,
                b'-' if next == b'-' => self.at += 2,
                b'-' if next.is_ascii_alphabetic() => {
                    self.at += 1;
                    let word = low(self.word());
                    self.at += word.len();
                    self.blank(true);
                    let other = self.operand(true);
                    value = match word.as_str() {
                        "replace" | "ireplace" | "creplace" => {
                            self.blank(false);
                            // In an argument of a method a comma starts the next one.
                            let with = if self.byte(0) == b',' && place == Place::Expression {
                                self.at += 1;
                                self.blank(true);
                                self.operand(true)
                            } else {
                                "'".to_owned()
                            };
                            format!("(r {value} {other} {with})")
                        }
                        "as" => match other.strip_prefix('=') {
                            Some(name) => format!(":{name}"),
                            None => "?".to_owned(),
                        },
                        "join" | "f" => ":string".to_owned(),
                        "split" | "isplit" | "csplit" => ":string[]".to_owned(),
                        "is" | "isnot" | "eq" | "ne" | "gt" | "lt" | "ge" | "le" | "match"
                        | "like" | "in" | "contains" | "and" | "or" => ":bool".to_owned(),
                        _ => "?".to_owned(),
                    };
                    if let Some(items) = &mut list
                        && word != "f"
                    {
                        // `$a, $b -join ','` joins the whole list.
                        items.clear();
                        list = None;
                    }
                }
                b'.' if next == b'.' => {
                    self.at += 2;
                    self.blank(true);
                    self.operand(true);
                    value = ":int[]".to_owned();
                }
                b'+' | b'-' | b'*' | b'/' | b'%' => {
                    self.at += 1;
                    self.blank(true);
                    let other = self.operand(true);
                    let left = match &mut list {
                        Some(items) => format!("(, {})", std::mem::take(items).join(" ")),
                        None => std::mem::take(&mut value),
                    };
                    list = None;
                    value = if byte == b'+' {
                        format!("(+ {left} {other})")
                    } else {
                        "?".to_owned()
                    };
                }
                b'>' => {
                    while matches!(self.byte(0), b'>' | b'&' | b'0'..=b'9') {
                        self.at += 1;
                    }
                    self.blank(false);
                    self.argument();
                }
                _ => {
                    self.at = before;
                    break;
                }
            }
            if value.len() > EXPRESSION_BYTES {
                value = "?".to_owned();
            }
        }
        match list {
            Some(items) => short(format!("(, {})", items.join(" "))),
            None => short(value),
        }
    }

    /// The variable that an assignment at this place sets, with the type in front of it.
    fn assigned(&mut self) -> Option<(usize, Option<String>)> {
        let mut at = self.at;
        let mut stated = None;
        while self.bytes.get(at) == Some(&b'[') {
            let mut depth = 0usize;
            let start = at + 1;
            while let Some(&byte) = self.bytes.get(at) {
                match byte {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    b'\n' => return None,
                    _ => {}
                }
                at += 1;
                if depth == 0 {
                    break;
                }
            }
            let name = self.text.get(start..at.saturating_sub(1))?;
            if !name.contains('(') {
                stated = stated.or_else(|| Some(spelled(name)));
            }
            while matches!(self.bytes.get(at), Some(b' ' | b'\t')) {
                at += 1;
            }
        }
        (self.bytes.get(at) == Some(&b'$')).then_some((at, stated))
    }

    fn assignment(
        &mut self,
        start: usize,
        target: Option<(usize, Option<String>)>,
        operator: &str,
    ) -> String {
        let end = self.at - operator.len();
        // The assigned variables are no reads; `$script:cache = 1` in a function changes the file's.
        let assigned: Vec<Read> = if operator == "=" {
            let from = self.reads.partition_point(|read| read.byte < start);
            self.reads.split_off(from)
        } else {
            Vec::new()
        };
        self.blank(true);
        let value = self.statement();
        let byte = target.as_ref().map_or(end, |(byte, _)| *byte);
        let changes = self.scope != 0;
        for read in assigned {
            let written = &self.text[read.byte..end];
            // `$rows[$at].name = 1` reads all of them.
            let whole = byte < end
                && self.text[byte..end]
                    .split(',')
                    .all(|item| variable_of(item.trim()).is_some());
            if !whole
                || changes
                    && variable_of(written.split(',').next().unwrap_or_default().trim())
                        .is_some_and(|(script, _)| script)
            {
                self.reads.push(read);
            }
        }
        let Some((byte, stated)) = target else {
            return value;
        };
        let several: Vec<&str> = self.text[byte..end].split(',').collect();
        if several.len() > 1 {
            self.several(start, byte, &several, end);
            return value;
        }
        // `$a.b = 1` sets no variable.
        let written = self.text[byte..end].trim_end();
        let (script, name) = match variable_of(written) {
            Some(found) => found,
            None => return value,
        };
        let scope = if script { 0 } else { self.holder() };
        let stated = stated.unwrap_or_default();
        self.value(scope, &low(name), &stated, value.clone());
        let literal = self.literal(end);
        if self.scope == 0 && (script || literal) && self.variables.insert(low(name)) {
            let symbol = self.symbol(SymKind::Var, name, start, self.at_name(byte, name));
            self.close(symbol, start, self.at);
        }
        value
    }

    /// Keeps the stated type and the value of a variable: the value can be a path.
    fn value(&mut self, scope: u32, name: &str, stated: &str, value: String) {
        let stated = (!stated.is_empty()).then(|| ("type", stated.to_owned()));
        for (form, text) in stated.into_iter().chain([("value", value)]) {
            self.values.push(Value {
                scope,
                name: name.to_owned(),
                form,
                text,
            });
        }
    }

    /// Whether a literal is assigned behind a place: variables of a script or module are those, or
    /// the ones with their scope written out.
    fn literal(&self, end: usize) -> bool {
        let right = self.text[end..self.at.min(self.bytes.len())]
            .trim_start_matches([' ', '+', '=', '\t', '\r', '\n', '`']);
        right.starts_with(['"', '\'', '@'])
            || right.starts_with(|ch: char| ch.is_ascii_digit())
            || right.starts_with('-') && right[1..].starts_with(|ch: char| ch.is_ascii_digit())
            || matches!(low(right).as_str(), "$true" | "$false")
    }

    /// `$low, $high = 1, 9`
    fn several(&mut self, start: usize, first: usize, written: &[&str], end: usize) {
        let mut byte = first;
        let literal = self.literal(end);
        for item in written {
            let place = byte + (item.len() - item.trim_start().len());
            byte += item.len() + 1;
            let Some((script, name)) = variable_of(item.trim()) else {
                continue;
            };
            let scope = if script { 0 } else { self.holder() };
            self.values.push(Value {
                scope,
                name: low(name),
                form: "value",
                text: "?".to_owned(),
            });
            if self.scope == 0 && (script || literal) && self.variables.insert(low(name)) {
                let symbol = self.symbol(SymKind::Var, name, start, self.at_name(place, name));
                self.close(symbol, start, self.at);
            }
        }
    }

    fn at_name(&self, byte: usize, name: &str) -> usize {
        byte + self.text[byte..].find(name).unwrap_or(0)
    }

    /// The name of a variable at `$`, with its scope: `script:cache`; passes it.
    fn variable_name(&mut self) -> &'t str {
        self.at += 1;
        if self.byte(0) == b'{' {
            let rest = &self.rest()[1..];
            let end = memchr::memchr2(b'}', b'\n', rest).unwrap_or(rest.len());
            let name = &self.text[self.at + 1..self.at + 1 + end];
            self.at += end + 2;
            self.at = self.at.min(self.bytes.len());
            return name;
        }
        let start = self.at;
        if matches!(self.byte(0), b'$' | b'^') {
            self.at += 1;
        } else {
            while is_name(self.byte(0))
                || self.byte(0) == b'?' && self.at == start
                || self.byte(0) == b':'
                    && is_name(self.byte(1))
                    && !self.text[start..self.at].contains(':')
            {
                self.at += 1;
            }
        }
        &self.text[start..self.at]
    }

    fn variable(&mut self) -> String {
        let byte = self.at;
        let name = self.variable_name();
        let (space, last) = name.split_once(':').unwrap_or(("", name));
        let space = low(space);
        match space.as_str() {
            "env" => {
                self.envs.push((byte, last));
                return ":string".to_owned();
            }
            "function" => {
                self.name_command(byte, last);
                return "?".to_owned();
            }
            "" | "script" | "global" | "local" | "private" => {}
            _ => return "?".to_owned(),
        }
        let lower = low(last);
        match lower.as_str() {
            "true" | "false" => return ":bool".to_owned(),
            "null" => return "#null".to_owned(),
            _ => {}
        }
        let stated = matches!(space.as_str(), "script" | "global");
        self.reads.push(Read {
            byte,
            name: last,
            stated,
            scope: self.scope,
        });
        if stated {
            format!("$script:{lower}")
        } else {
            format!("${lower}")
        }
    }

    /// A value with its members; in an argument of a command no cast.
    fn operand(&mut self, full: bool) -> String {
        self.deeper(|reader| {
            let value = reader.primary(full);
            reader.members_of(value, full)
        })
    }

    fn primary(&mut self, full: bool) -> String {
        let byte = self.byte(0);
        match byte {
            b'$' if self.byte(1) == b'(' => {
                self.at += 2;
                self.statements(Some(b')'))
            }
            b'$' => self.variable(),
            b'(' => {
                self.at += 1;
                self.statements(Some(b')'))
            }
            b'@' if self.byte(1) == b'(' => {
                self.at += 2;
                let value = self.statements(Some(b')'));
                if value.starts_with("(, ") || value.is_empty() {
                    value
                } else {
                    format!("(, {value})")
                }
            }
            b'@' if self.byte(1) == b'{' => {
                self.at += 2;
                self.table();
                ":hashtable".to_owned()
            }
            b'@' if matches!(self.byte(1), b'"' | b'\'') => self.here_string(),
            b'@' if is_name(self.byte(1)) => {
                // `@parameters` hands on a table.
                self.variable();
                "?".to_owned()
            }
            b'"' => self.text_value(),
            b'\'' => {
                let start = self.at;
                self.at += 1;
                while !self.done() {
                    if self.byte(0) == b'\'' {
                        if self.byte(1) != b'\'' {
                            break;
                        }
                        self.at += 1;
                    }
                    self.at += 1;
                }
                let text =
                    &self.text[(start + 1).min(self.bytes.len())..self.at.min(self.bytes.len())];
                self.at = (self.at + 1).min(self.bytes.len());
                if let Some(strings) = &mut self.strings {
                    strings.push((start, text));
                }
                constant(&text.replace("''", "'"))
            }
            b'{' => {
                self.at += 1;
                // `$rows.Where({ $_.Open })`
                let around = match self.rows.take() {
                    Some(rows) => self.each(&rows),
                    None => self.elsewhere(""),
                };
                self.statements(Some(b'}'));
                self.scope = around;
                ":scriptblock".to_owned()
            }
            b'[' => self.type_value(full),
            b'!' => {
                self.at += 1;
                self.blank(true);
                self.operand(true);
                ":bool".to_owned()
            }
            b',' => {
                self.at += 1;
                self.blank(true);
                let value = self.operand(true);
                format!("(, {value})")
            }
            b'+' | b'-' if self.byte(1) == byte => {
                self.at += 2;
                self.operand(true)
            }
            b'-' if self.byte(1).is_ascii_alphabetic() => {
                self.at += 1;
                let word = low(self.word());
                self.at += word.len();
                self.blank(true);
                self.operand(true);
                match word.as_str() {
                    "not" => ":bool",
                    "join" => ":string",
                    "split" => ":string[]",
                    _ => "?",
                }
                .to_owned()
            }
            b'+' | b'-' => {
                self.at += 1;
                self.operand(true)
            }
            _ if byte.is_ascii_digit() || byte == b'.' && self.byte(1).is_ascii_digit() => {
                let (start, mut real) = (self.at, false);
                while is_name(self.byte(0))
                    || self.byte(0) == b'.' && self.byte(1).is_ascii_digit() && !real
                {
                    real |= self.byte(0) == b'.';
                    self.at += 1;
                }
                let number = low(&self.text[start..self.at]);
                let hex = number.starts_with("0x");
                if real || number.contains('e') && !hex {
                    return ":double".to_owned();
                }
                match number.as_bytes().last() {
                    Some(b'l') => ":long",
                    Some(b'd') if !hex => ":decimal",
                    // `3gb`, `5u`, `0xffffffff`: the size decides.
                    _ if hex || !number.bytes().all(|byte| byte.is_ascii_digit()) => "?",
                    _ if number.parse::<i32>().is_ok() => ":int",
                    _ if number.parse::<i64>().is_ok() => ":long",
                    _ => "?",
                }
                .to_owned()
            }
            _ => "?".to_owned(),
        }
    }

    /// `[Cart]::new()`, `[Cart]$cart` or the type itself.
    fn type_value(&mut self, full: bool) -> String {
        let (found, uses) = (self.found.len(), self.uses.len());
        let Some(name) = self.type_literal() else {
            // An attribute in front of a variable: `[ValidateNotNull()]$x = 1`
            self.blank(false);
            return self.operand(full);
        };
        let (place, end) = self.literal;
        if self.rest().starts_with(b"::") {
            self.at += 2;
            let byte = self.at;
            if low(self.word()) == "new" && self.byte(3) == b'(' {
                self.at += 4;
                // The type is named by the call.
                self.found.truncate(found);
                self.uses.truncate(uses);
                let given = self.given();
                let written = &self.text[place..end];
                if written.contains('[') {
                    self.type_names(place, written);
                } else {
                    let last = written.rsplit('.').next().unwrap_or(written);
                    self.note(place, last, "n", &name, &given, RefKind::Call);
                }
                return format!(":{name}");
            }
            self.at = byte - 2;
            return format!("={name}");
        }
        let here = self.at;
        self.blank(false);
        let value = matches!(
            self.byte(0),
            b'$' | b'(' | b'@' | b'"' | b'\'' | b'[' | b'{' | b'0'..=b'9'
        ) || self.byte(0) == b'-' && self.byte(1).is_ascii_digit()
            || self.byte(0) == b'.' && self.byte(1).is_ascii_digit();
        if value {
            // Members bind stronger than the cast: `[int]$row.count`.
            self.operand(full);
            return format!(":{name}");
        }
        self.at = here;
        format!("={name}")
    }

    fn members_of(&mut self, value: String, full: bool) -> String {
        let mut value = value;
        loop {
            let (byte, next) = (self.byte(0), self.byte(1));
            let fixed = byte == b':' && next == b':';
            if full && byte == b'.' && matches!(next, b'\r' | b'\n') {
                // `$row.` and the member on the next line
                let (at, comment) = (self.at, self.comment);
                self.at += 1;
                self.blank(true);
                if is_name(self.byte(0)) && !self.byte(0).is_ascii_digit() {
                    self.at -= 1;
                    value = self.member(value, 1, false);
                    continue;
                }
                self.at = at;
                self.comment = comment;
                return value;
            }
            let member = match byte {
                b':' if fixed => 2,
                b'.' if is_name(next) || matches!(next, b'"' | b'\'' | b'$' | b'(') => 1,
                b'?' if next == b'.' && is_name(self.byte(2)) => 2,
                b'[' => {
                    self.at += 1;
                    self.statements(Some(b']'));
                    value = format!("([ {value})");
                    continue;
                }
                b'?' if next == b'[' => {
                    self.at += 1;
                    continue;
                }
                _ => return value,
            };
            value = self.member(value, member, fixed);
        }
    }

    /// The member behind a sign of some length.
    fn member(&mut self, value: String, sign: usize, fixed: bool) -> String {
        self.at += sign;
        let place = self.at;
        let name = if is_name(self.byte(0)) {
            // `-` ends the name of a member: `$a.b-1`
            let rest = self.rest();
            let length = rest
                .iter()
                .position(|&byte| !is_name(byte))
                .unwrap_or(rest.len());
            self.at += length;
            Some(&self.text[place..place + length])
        } else {
            self.primary(false);
            None
        };
        let each = name.is_some_and(|name| {
            name.eq_ignore_ascii_case("where") || name.eq_ignore_ascii_case("foreach")
        });
        let given = match self.byte(0) {
            b'(' => {
                self.at += 1;
                let rows = each.then(|| value.clone());
                let outer = std::mem::replace(&mut self.rows, rows);
                let given = self.given();
                self.rows = outer;
                Some(given)
            }
            b'{' => {
                self.at += 1;
                let around = self.each(&value);
                self.statements(Some(b'}'));
                self.scope = around;
                Some(Vec::new())
            }
            _ => None,
        };
        let Some(name) = name else {
            return "?".to_owned();
        };
        let callee = format!("({} {value} {})", if fixed { ':' } else { '.' }, low(name));
        let known = value != "?" && !(value.starts_with(':') && PLAIN.contains(&&value[1..]));
        let value = match given {
            Some(given) => {
                if known {
                    self.note(place, name, "m", &callee, &given, RefKind::Call);
                }
                let mut text = format!("(c {callee}");
                for argument in &given {
                    text.push(' ');
                    text.push_str(argument);
                }
                text.push(')');
                text
            }
            None => {
                if known {
                    self.note(place, name, "p", &callee, &[], RefKind::Value);
                }
                callee
            }
        };
        if known { short(value) } else { "?".to_owned() }
    }

    /// Arguments of a method up to `)`.
    fn given(&mut self) -> Vec<String> {
        let mut given = Vec::new();
        loop {
            self.blank(true);
            match self.byte(0) {
                b')' => {
                    self.at += 1;
                    return given;
                }
                b',' => self.at += 1,
                _ if self.done() => return given,
                byte => {
                    let before = self.at;
                    let value = if is_name(byte) && !byte.is_ascii_digit() {
                        // `[Parameter(Mandatory = $true)]`
                        self.at += self.word().len();
                        self.blank(true);
                        if self.byte(0) == b'=' {
                            self.at += 1;
                            self.blank(true);
                            self.expression(Place::Single);
                        }
                        "?".to_owned()
                    } else {
                        self.expression(Place::Single)
                    };
                    given.push(if value.is_empty() {
                        "?".to_owned()
                    } else {
                        value
                    });
                    if self.at <= before {
                        self.step();
                    }
                }
            }
        }
    }

    /// `@{ a = 1; 'b' = 2 }` behind its first bracket.
    fn table(&mut self) {
        let manifest = std::mem::take(&mut self.manifest);
        loop {
            self.blank(true);
            match self.byte(0) {
                b'}' => {
                    self.at += 1;
                    return;
                }
                b';' | b',' => {
                    self.at += 1;
                    continue;
                }
                _ if self.done() => return,
                _ => {}
            }
            let before = self.at;
            let key = if is_name(self.byte(0)) {
                let word = self.word();
                self.at += word.len();
                low(word)
            } else {
                let text = self.operand(true);
                words(&text).pop().map_or(String::new(), |key| low(&key))
            };
            self.blank(true);
            if self.byte(0) == b'=' {
                self.at += 1;
                self.blank(true);
                if manifest {
                    self.strings = Some(Vec::new());
                }
                self.statement();
                if manifest {
                    let strings = self.strings.take().unwrap_or_default();
                    self.manifest_entry(&key, &strings);
                }
            }
            if self.at <= before {
                self.step();
            }
        }
    }

    fn manifest_entry(&mut self, key: &str, strings: &[(usize, &str)]) {
        match key {
            "moduleversion" | "guid" => self.lines.push("K".to_owned()),
            "rootmodule" | "moduletoprocess" | "nestedmodules" | "scriptstoprocess"
            | "requiredmodules" => {
                if key == "rootmodule" {
                    self.lines.push("K".to_owned());
                }
                let form = if key == "requiredmodules" {
                    "import"
                } else {
                    "part"
                };
                for (byte, text) in strings {
                    self.import(form, *byte, &constant(text));
                }
            }
            "functionstoexport" | "aliasestoexport" => {
                if key == "functionstoexport" && strings.is_empty() {
                    self.lines.push("X\t".to_owned());
                }
                for (byte, text) in strings {
                    if key == "functionstoexport" {
                        self.lines.push(format!("X\t{}", low(text)));
                    }
                    if !text.is_empty() && !text.contains('*') {
                        self.note(*byte, text, "e", &constant(&low(text)), &[], RefKind::Value);
                    }
                }
            }
            _ => {}
        }
    }

    /// `"$here\$name.ps1"` from its first quote on.
    fn text_value(&mut self) -> String {
        let start = self.at;
        self.at += 1;
        let text = self.expanded(|reader| {
            if reader.byte(0) != b'"' {
                return None;
            }
            Some(if reader.byte(1) == b'"' { 0 } else { 1 })
        });
        if let Some(strings) = &mut self.strings
            && text.starts_with('\'')
        {
            let end = self.at.saturating_sub(1).max(start + 1);
            strings.push((start, &self.text[start + 1..end]));
        }
        text
    }

    /// Pieces of a text up to its end; `ends` tells the length of the sign that ends it, 0 for
    /// one that stands for itself.
    fn expanded(&mut self, ends: impl Fn(&Self) -> Option<usize>) -> String {
        let mut pieces: Vec<String> = Vec::new();
        let mut plain = String::new();
        let mut from = self.at;
        loop {
            if self.done() {
                plain.push_str(&self.text[from.min(self.bytes.len())..]);
                break;
            }
            match ends(self) {
                Some(0) => {
                    self.at += 1;
                    plain.push_str(&self.text[from..self.at]);
                    self.at += 1;
                    from = self.at;
                    continue;
                }
                Some(length) => {
                    plain.push_str(&self.text[from..self.at]);
                    self.at += length;
                    break;
                }
                None => {}
            }
            match (self.byte(0), self.byte(1)) {
                (b'`', _) => {
                    plain.push_str(&self.text[from..self.at]);
                    self.at += 1;
                    from = self.at;
                    if !self.done() {
                        self.step();
                    }
                }
                (b'$', next) if next == b'(' || next == b'{' || is_name(next) || next == b'?' => {
                    plain.push_str(&self.text[from..self.at]);
                    if !plain.is_empty() {
                        pieces.push(constant(&std::mem::take(&mut plain)));
                    }
                    let piece = if next == b'(' {
                        self.at += 2;
                        self.deeper(|reader| reader.statements(Some(b')')))
                    } else {
                        self.variable()
                    };
                    pieces.push(piece);
                    from = self.at;
                }
                _ => self.at += 1,
            }
        }
        if pieces.is_empty() {
            return short(constant(&plain));
        }
        if !plain.is_empty() {
            pieces.push(constant(&plain));
        }
        short(format!("(s {})", pieces.join(" ")))
    }

    fn here_string(&mut self) -> String {
        let quote = self.byte(1);
        self.at += 2;
        if quote == b'\'' {
            let rest = self.rest();
            self.at += memchr::memmem::find(rest, b"\n'@").map_or(rest.len(), |end| end + 3);
        } else {
            self.expanded(|reader| {
                let ends = reader.byte(0) == b'\n' && reader.rest()[1..].starts_with(b"\"@");
                ends.then_some(3)
            });
        }
        ":string".to_owned()
    }

    // Result

    fn finish(mut self) -> super::engine::Parsed {
        self.variable_reads();
        self.variables();
        let Self {
            text,
            mut facts,
            spans,
            lines,
            uses,
            found,
            envs,
            line_starts,
            ..
        } = self;
        for (byte, name) in envs {
            let around = spans
                .iter()
                .enumerate()
                .filter(|(_, span)| span.0 <= byte && byte < span.1)
                .min_by_key(|(_, span)| span.1 - span.0);
            facts.envs.push(EnvRead {
                name: name.to_owned(),
                scope: around.map(|(at, _)| at as u32),
                line: line_starts.partition_point(|&start| start <= byte) as u32,
                access: EnvAccess::Read,
            });
        }
        let mut parsed = super::engine::Parsed {
            identities: vec![None; facts.symbols.len()],
            facts,
            spans,
            incomplete: false,
        };
        found_refs::add(text, found, &mut parsed);
        let mut identities = Vec::new();
        for (kind, lines) in [
            (SourceIdentityKind::PowerShellDeclarations, lines),
            (SourceIdentityKind::CallArguments, uses),
        ] {
            if !lines.is_empty() {
                identities.push(SourceIdentity {
                    kind,
                    index: 0,
                    identity: lines.join("\n"),
                });
            }
        }
        identities.sort_by_key(|identity| (identity.kind, identity.index));
        if !identities.is_empty() {
            parsed.facts.source_identities = Some(identities.into_boxed_slice());
        }
        parsed
    }

    /// Reads of the variables of the file: written with their scope, or not hidden by one of the
    /// function around.
    fn variable_reads(&mut self) {
        let own: FastSet<(u32, &str)> = self
            .values
            .iter()
            .map(|value| (value.scope, value.name.as_str()))
            .collect();
        let mut kept = Vec::new();
        for read in std::mem::take(&mut self.reads) {
            let name = low(read.name);
            let mut scope = read.scope;
            let mut hidden = false;
            while !read.stated && scope != 0 && !hidden {
                hidden = own.contains(&(scope, name.as_str()));
                scope = self.scopes[scope as usize].parent;
            }
            if read.stated || !hidden && self.variables.contains(&name) {
                kept.push((read, name));
            }
        }
        for (read, name) in kept {
            self.scope = read.scope;
            self.note(read.byte, read.name, "v", &name, &[], RefKind::Value);
        }
    }

    /// Writes down the values of the variables that a use or an import needs.
    fn variables(&mut self) {
        let mut needed: FastSet<String> = FastSet::default();
        let mut open: Vec<String> = Vec::new();
        let mut by_name: FastMap<&str, Vec<&str>> = FastMap::default();
        for value in &self.values {
            by_name.entry(&value.name).or_default().push(&value.text);
        }
        let names = |text: &str, open: &mut Vec<String>| {
            for (at, _) in text.match_indices('$') {
                let rest = &text[at + 1..];
                let end = rest.find([' ', ')', '\t', '\n']).unwrap_or(rest.len());
                let name = rest[..end].trim_start_matches("script:");
                open.push(name.to_owned());
            }
        };
        for line in self.uses.iter().chain(&self.lines) {
            names(line, &mut open);
        }
        while let Some(name) = open.pop() {
            for text in by_name.get(name.as_str()).into_iter().flatten() {
                if !needed.contains(&name) {
                    names(text, &mut open);
                }
            }
            needed.insert(name);
        }
        for value in &self.values {
            if needed.contains(&value.name) {
                let line = format!(
                    "V\t{}\t{}\t{}\t{}",
                    value.scope, value.name, value.form, value.text
                );
                if self.lines.last() != Some(&line) {
                    self.lines.push(line);
                }
            }
        }
    }
}

/// A type in one spelling: `System.Int32` is `int`.
fn spelled(written: &str) -> String {
    let name: String = low(written)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    let name = name
        .replace("system.collections.generic.", "")
        .replace("collections.generic.", "");
    let short = name.strip_prefix("system.").unwrap_or(&name);
    match short {
        "int32" => "int",
        "int64" => "long",
        "boolean" => "bool",
        "single" => "float",
        short => short,
    }
    .to_owned()
}

/// Whether the variable of the file is meant, and its name: `$cart`, `$script:cart`, `${cart}`.
fn variable_of(written: &str) -> Option<(bool, &str)> {
    let name = written.strip_prefix('$')?;
    let name = name
        .strip_prefix('{')
        .and_then(|name| name.strip_suffix('}'))
        .unwrap_or(name);
    let (space, name) = name.split_once(':').unwrap_or(("", name));
    let script = match low(space).as_str() {
        "script" | "global" => true,
        "" | "local" | "private" => false,
        _ => return None,
    };
    (!name.is_empty() && name.bytes().all(is_name)).then_some((script, name))
}

fn list_items(text: &str) -> Vec<String> {
    match text
        .strip_prefix("(, ")
        .and_then(|text| text.strip_suffix(')'))
    {
        Some(inside) => parts(inside).into_iter().map(str::to_owned).collect(),
        None => vec![text.to_owned()],
    }
}

/// The first sentence of a comment, of its `.SYNOPSIS` if it has one.
fn sentence(comment: &str) -> Box<str> {
    let lower = comment.to_ascii_lowercase();
    let text = match lower.find(".synopsis") {
        Some(at) => {
            let rest = &comment[at + ".synopsis".len()..];
            let end = rest.find("\n.").or_else(|| {
                rest.match_indices('\n')
                    .map(|(at, _)| at)
                    .find(|&at| rest[at..].trim_start().starts_with('.'))
            });
            &rest[..end.unwrap_or(rest.len())]
        }
        None => comment,
    };
    let lines: Vec<&str> = comment_lines(text).collect();
    facts::first_sentence(&lines.join(" ")).into()
}

/// The lines of a comment without its signs.
fn comment_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| {
            line.trim()
                .trim_start_matches("<#")
                .trim_end_matches("#>")
                .trim_start_matches('#')
                .trim()
        })
        .filter(|line| !line.is_empty())
}

/// Types that no source declares.
const PLAIN: [&str; 28] = [
    "string",
    "int",
    "int32",
    "int64",
    "long",
    "double",
    "decimal",
    "float",
    "bool",
    "boolean",
    "switch",
    "object",
    "psobject",
    "pscustomobject",
    "hashtable",
    "array",
    "datetime",
    "void",
    "scriptblock",
    "char",
    "byte",
    "guid",
    "xml",
    "regex",
    "type",
    "timespan",
    "parameter",
    "validatenotnull",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_carry_lines_and_comments() {
        let parsed = extract(
            "a.ps1",
            "# Größe of a shop. More.\nfunction script:Get-Größe { 1 }\n\n# Not this.\n\nfunction Open {\n  <#\n    .SYNOPSIS\n    Opens it. Now.\n    .EXAMPLE\n    Open\n  #>\n  param()\n  function Inner { }\n}\n$a = 1 # behind\n$b = @{ x = 1 }\nclass C { [int]$N; [void]Go() { } }\nenum E { On; Off = 2 }\n",
        );
        let found: Vec<String> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| {
                format!(
                    "{:?} {} {}-{} {}",
                    symbol.kind(),
                    symbol.name,
                    symbol.line,
                    symbol.end_line,
                    symbol.doc
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                "Fn Get-Größe 2-2 Größe of a shop.",
                "Fn Open 6-15 Opens it.",
                "Fn Inner 14-14 ",
                "Var a 16-16 ",
                "Var b 17-17 ",
                "Class C 18-18 ",
                "Var N 18-18 ",
                "Method Go 18-18 ",
                "Enum E 19-19 ",
                "Const On 19-19 ",
                "Const Off 19-19 ",
            ]
        );
        assert_eq!(parsed.facts.doc, "Größe of a shop. More.");
    }

    #[test]
    fn broken_text_ends() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        let text = include_str!("../../tests/fixtures/resolve/powershell-names/tools/Cache.ps1");
        let suffix = "(".repeat(300);
        let mut damaged = String::with_capacity(text.len() + suffix.len());
        for (at, _) in text.char_indices() {
            damaged.clear();
            damaged.push_str(&text[..at]);
            damaged.push_str(&suffix);
            extract("a.ps1", &text[..at]);
            extract("a.psd1", &text[at..]);
            extract("a.ps1", &damaged);
        }
        for sign in [
            "(",
            "[",
            "{",
            "$(",
            "@(",
            "@{a=",
            "\"$(",
            "-",
            "!",
            "a.",
            "if (",
            "[A[",
            "[int]",
            "$a.b(",
            "& ",
            "| ",
            "class A { ",
            ",",
            "1..",
            "$a = ",
            "function a { ",
            "ö`",
            "@\"\n",
        ] {
            extract("a.ps1", &sign.repeat(30_000));
        }
        proof.keep();
    }
}
