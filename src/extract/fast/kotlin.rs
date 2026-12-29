//! Kotlin fast skim: hand-written token scan producing the same facts as
//! the tree-sitter engine (`queries/kotlin.scm`), or bail to the engine.
//! Test-only while the differential oracle in this file proves parity.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE, Ref,
    RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

type Bail<T> = Result<T, ()>;

/// Extracts Kotlin facts without a syntax tree, or returns `None` (bail) for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    if capture_identities {
        return None;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return None;
    };
    if text.starts_with('\u{feff}') {
        return None;
    }
    super::reader_starts();
    let toks: Vec<Token> = Lexer::new_kt(source).collect();
    if let Some(bad) = toks.iter().find(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|(index, _)| index)
        .collect();
    if !valid_tokens(text, &toks, &sig) {
        return None;
    }
    let mut line_starts: Vec<usize> = vec![0];
    for (index, &byte) in text.as_bytes().iter().enumerate() {
        if byte == b'\n' {
            line_starts.push(index + 1);
        }
    }
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks: &toks,
        sig,
        pos: 0,
        line_starts,
        defs: Vec::new(),
        refs: HashMap::default(),
        bindings: Vec::new(),
        fields: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        package: None,
        emitted: Vec::new(),
        entry: false,
        free: false,
        no_lambda: false,
        depth: 0,
    };
    if skim.parse_file().is_err() {
        super::given_up(
            skim.sig
                .get(skim.pos)
                .map_or(u32::MAX, |&token| toks[token].start),
        );
        return None;
    }
    let total = skim.defs.len()
        + skim.refs.len()
        + skim.bindings.len()
        + skim.fields.len()
        + skim.imports.len()
        + skim.envs.len();
    if total > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    crate::extract::lang::kotlin::receiver_lambda_bindings(source, &mut parsed.facts);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

/// Token-level validity: balance, Kotlin number and identifier shapes, and the
/// newline placements the grammar rejects (a call `(` or a float dot on the
/// next line, a plain integer directly dotted). Anything else is left to the
/// parser, which bails on shapes it cannot prove.
fn valid_tokens(text: &str, toks: &[Token], sig: &[usize]) -> bool {
    let slice = |token: &Token| {
        text.get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    };
    let mut stack: Vec<u8> = Vec::new();
    for &index in sig {
        let token = &toks[index];
        super::given_up(token.start);
        match token.kind {
            Tok::Number => {
                if !kotlin_number_valid(slice(token)) {
                    return false;
                }
            }
            Tok::Word => {
                if !word_valid(slice(token)) {
                    return false;
                }
            }
            Tok::Punct => {
                let byte = text.as_bytes().get(token.start as usize).copied();
                match byte {
                    Some(b'(' | b'[' | b'{') => stack.push(byte.unwrap_or_default()),
                    Some(b')') => {
                        if stack.pop() != Some(b'(') {
                            return false;
                        }
                    }
                    Some(b']') => {
                        if stack.pop() != Some(b'[') {
                            return false;
                        }
                    }
                    Some(b'}') => {
                        if stack.pop() != Some(b'{') {
                            return false;
                        }
                    }
                    Some(b'$') => return false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    stack.is_empty()
}

/// `1_000L`, `0xFFu`, `2.5e3f`; the sign and digits of `1e-3` can be the next tokens.
fn kotlin_number_valid(text: &str) -> bool {
    let digits = |part: &str, radix: u32| {
        part.starts_with(|ch: char| ch.is_digit(radix))
            && part.ends_with(|ch: char| ch.is_digit(radix))
            && part.chars().all(|ch| ch == '_' || ch.is_digit(radix))
    };
    let whole = text
        .trim_end_matches(['l', 'L'])
        .trim_end_matches(['u', 'U']);
    match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => return digits(&whole[2..], 16),
        [b'0', b'b' | b'B', ..] => return digits(&whole[2..], 2),
        _ if digits(whole, 10) => return true,
        _ => {}
    }
    let real = text.trim_end_matches(['f', 'F']);
    let (mantissa, exponent) = match real.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent),
        None => (real, "0"),
    };
    (exponent.is_empty() || digits(exponent, 10))
        && mantissa.split('.').count() <= 2
        && mantissa.split('.').all(|part| digits(part, 10))
}

/// A Kotlin identifier token: backtick-quoted (non-empty inside), or a Unicode
/// letter/underscore start followed by letters, digits and underscores.
fn word_valid(text: &str) -> bool {
    if let Some(inner) = text.strip_prefix('`') {
        return inner.len() > 1 && inner.ends_with('`') && !inner[..inner.len() - 1].contains('`');
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

#[derive(Clone)]
struct RawDef {
    start: usize,
    end: usize,
    name: String,
    kind: SymKind,
    name_byte: usize,
    body_start: Option<usize>,
    doc: String,
}

struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    arity: u8,
}

struct RawBinding {
    position: usize,
    name: String,
    type_name: String,
    declared: bool,
    call: bool,
    ret: bool,
}

struct RawField {
    position: usize,
    name: String,
    type_name: String,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    sig: Vec<usize>,
    pos: usize,
    line_starts: Vec<usize>,
    defs: Vec<RawDef>,
    refs: HashMap<usize, RawRef>,
    bindings: Vec<RawBinding>,
    fields: Vec<RawField>,
    imports: Vec<Import>,
    envs: Vec<RawEnv>,
    package: Option<String>,
    /// References in reading order; `fold` keeps the best one of each place.
    emitted: Vec<(usize, RawRef)>,
    /// The value of a `when` entry is read.
    entry: bool,
    /// Line breaks end nothing here: the reader is in parentheses.
    free: bool,
    /// A `{` opens the body of a class and no lambda.
    no_lambda: bool,
    depth: usize,
}

struct RawEnv {
    byte: usize,
    name: String,
}

/// Hard keywords: never identifier tokens in expression position.
fn is_keyword(text: &str) -> bool {
    matches!(
        text,
        "as" | "break"
            | "class"
            | "continue"
            | "do"
            | "else"
            | "false"
            | "for"
            | "fun"
            | "if"
            | "in"
            | "interface"
            | "is"
            | "null"
            | "object"
            | "package"
            | "return"
            | "super"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typealias"
            | "typeof"
            | "val"
            | "var"
            | "when"
            | "while"
    )
}

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> &'a Token {
        &self.toks[self.sig[index]]
    }

    fn text_of(&self, index: usize) -> &'a str {
        let token = self.tok(index);
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index).start as usize
    }

    fn end_of(&self, index: usize) -> usize {
        self.tok(index).end as usize
    }

    fn line_at(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    fn gap_before(&self, index: usize) -> bool {
        index > 0
            && index < self.sig.len()
            && self.tok(index).line
                > self.line_at(
                    self.end_of(index - 1)
                        .saturating_sub(1)
                        .max(self.byte_of(index - 1)),
                )
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        index < self.sig.len() && self.tok(index).kind == Tok::Word && self.text_of(index) == word
    }

    fn punct_is(&self, index: usize, byte: u8) -> bool {
        index < self.sig.len()
            && self.tok(index).kind == Tok::Punct
            && self.text.as_bytes().get(self.byte_of(index)) == Some(&byte)
    }

    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    /// Engine `doc_comment` over tokens: comments directly above the
    /// definition, after the previous significant token, on contiguous lines.
    fn doc_for(&self, start: usize, sig_index: usize) -> String {
        let mut expected = self.line_at(start);
        let lo = if sig_index == 0 {
            0
        } else {
            self.sig[sig_index - 1] + 1
        };
        let hi = self.sig[sig_index.min(self.sig.len() - 1)];
        let mut comments: Vec<String> = Vec::new();
        for token in self.toks[lo..hi].iter().rev() {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            let cstart = token.start as usize;
            let cend = token.end as usize;
            let end_line = self.line_at(cend.saturating_sub(1).max(cstart));
            if end_line + 1 < expected {
                break;
            }
            let text = self.text.get(cstart..cend).unwrap_or_default();
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            if !crate::extract::engine::trails_code(
                self.text.as_bytes(),
                cstart,
                end_line,
                expected,
            ) {
                comments.push(super::strip_comment(text));
            }
            expected = self.line_at(cstart);
        }
        comments.reverse();
        facts::first_sentence(&comments.join(" "))
    }

    /// Engine `file_doc`: leading comments before the first significant token.
    fn file_doc(&self) -> String {
        let hi = self.sig.first().copied().unwrap_or(self.toks.len());
        let mut lines: Vec<String> = Vec::new();
        for token in &self.toks[..hi] {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            let text = self
                .text
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if text.starts_with("#!") {
                continue;
            }
            lines.push(super::strip_comment(
                text.trim_start_matches("//!").trim_start_matches("/*!"),
            ));
        }
        facts::clip_space(&lines.join(" "), 400)
    }
}

/// The span of a type and what a binding needs to know about it.
struct TypeSeg {
    start: usize,
    end: usize,
    /// `Row`, `a.b.Row<T>?`: a plain type, no function or intersection. The `?` lies behind `end`.
    plain: bool,
}

/// Where a declaration stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    File,
    /// The body of a class, or of an object whose properties exist once.
    Member {
        object: bool,
    },
    Local,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Name(usize),
    /// `-name`, `!name`
    Signed(usize),
    /// `object.name`, the object when it is a plain name, and the last token of the object.
    Part(Option<usize>, usize, usize),
    /// `make(..)` or `make { .. }` of a plain name.
    Call(usize),
    Other,
}

const MAX_DEPTH: usize = 200;

/// Levels of the operators; a prefix binds tighter than a call for the grammar.
const EQUALITY: u8 = 4;
const COMPARISON: u8 = 5;
const MEMBERSHIP: u8 = 6;
const ELVIS: u8 = 7;
const INFIX: u8 = 8;
const RANGE: u8 = 9;
const SUM: u8 = 10;
const PRODUCT: u8 = 11;
const CAST: u8 = 12;

const BINARY: [(&str, u8); 16] = [
    ("===", EQUALITY),
    ("!==", EQUALITY),
    ("||", 2),
    ("&&", 3),
    ("==", EQUALITY),
    ("!=", EQUALITY),
    ("<=", COMPARISON),
    (">=", COMPARISON),
    ("?:", ELVIS),
    ("<", COMPARISON),
    (">", COMPARISON),
    ("+", SUM),
    ("-", SUM),
    ("*", PRODUCT),
    ("/", PRODUCT),
    ("%", PRODUCT),
];

const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "internal",
    "open",
    "final",
    "abstract",
    "override",
    "sealed",
    "data",
    "annotation",
    "enum",
    "value",
    "inner",
    "const",
    "lateinit",
    "external",
    "operator",
    "infix",
    "tailrec",
    "suspend",
    "inline",
    "vararg",
    "noinline",
    "crossinline",
    "expect",
    "actual",
];

/// Modifiers that the language also takes for names.
const NAMES: &[&str] = &[
    "actual",
    "annotation",
    "const",
    "data",
    "enum",
    "expect",
    "inner",
    "operator",
    "value",
];

/// Everything after an attempt that did not fit is taken back.
struct Mark {
    pos: usize,
    bindings: usize,
    emitted: usize,
}

#[derive(Default, Clone, Copy)]
struct Modified {
    constant: bool,
    enumeration: bool,
}

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        // Only `@file:` annotations belong to the file itself; others open a declaration.
        while self.at(b'@')
            && self.word_is(self.pos + 1, "file")
            && self.punct_is(self.pos + 2, b':')
        {
            self.annotation()?;
            if self.at(b'@') {
                super::beyond_grammar();
            } else if !self.broken() {
                return Err(());
            }
        }
        if self.eat_word("package") {
            let first = self.pos;
            loop {
                if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                    return Err(());
                }
                self.pos += 1;
                if !self.eat(b'.') {
                    break;
                }
            }
            self.package =
                Some(self.text[self.byte_of(first)..self.end_of(self.pos - 1)].to_owned());
            self.eat(b';');
        }
        while self.at_word("import") {
            self.parse_import()?;
            self.eat(b';');
        }
        while self.pos < self.sig.len() {
            self.statement(Place::File)?;
            if !self.eat(b';') && !self.broken() {
                return Err(());
            }
        }
        self.fold();
        Ok(())
    }

    fn parse_import(&mut self) -> Bail<()> {
        let start = self.pos;
        let line = self.line_at(self.byte_of(start));
        self.pos += 1;
        let first = self.pos;
        let mut prev_dot = false;
        while self.pos < self.sig.len() {
            match self.tok(self.pos).kind {
                Tok::Word => {
                    let word = self.text_of(self.pos);
                    if word == "as" && !prev_dot && self.pos > first {
                        self.pos += 1;
                        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                            return Err(());
                        }
                        self.pos += 1;
                    } else if !prev_dot && (self.pos > first || word == "import") {
                        return Err(());
                    } else {
                        self.pos += 1;
                    }
                    prev_dot = false;
                }
                Tok::Punct if self.punct_is(self.pos, b'.') && !self.glued(self.pos, "..") => {
                    if prev_dot || self.pos == first {
                        return Err(());
                    }
                    prev_dot = true;
                    self.pos += 1;
                }
                Tok::Punct if self.punct_is(self.pos, b'*') => {
                    if !prev_dot {
                        return Err(());
                    }
                    prev_dot = false;
                    self.pos += 1;
                }
                _ => break,
            }
            if self.pos >= self.sig.len()
                || (self.gap_before(self.pos) && !self.punct_is(self.pos - 1, b'.'))
            {
                break;
            }
        }
        if self.pos == first || prev_dot {
            return Err(());
        }
        let text = &self.text[self.byte_of(start)..self.end_of(self.pos - 1)];
        self.imports.extend(jvm_import(text, line));
        Ok(())
    }

    /// Index just past the bracket matching the opener at `index`
    /// (`(`/`<`/`[` nesting, other openers counted too).
    fn balance_end(&self, index: usize) -> Option<usize> {
        let open = self.text.as_bytes().get(self.byte_of(index)).copied()?;
        let close = match open {
            b'(' => b')',
            b'[' => b']',
            b'<' => b'>',
            _ => return None,
        };
        let mut depth = 0usize;
        let mut i = index;
        while i < self.sig.len() {
            if self.tok(i).kind == Tok::Punct {
                match self.text.as_bytes().get(self.byte_of(i)).copied() {
                    Some(b) if b == open => depth += 1,
                    Some(b) if b == close => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        None
    }

    /// The `System.getenv("NAME")` literal at the argument token `index`
    /// (a named argument `name = "NAME"` counts as well).
    fn env_arg(&self, index: usize) -> Option<String> {
        let mut index = index;
        if self.is_name(index) && self.punct_is(index + 1, b'=') && !self.glued(index + 1, "==") {
            index += 2;
        }
        if index >= self.sig.len() || self.tok(index).kind != Tok::Str {
            return None;
        }
        if !(self.punct_is(index + 1, b',') || self.punct_is(index + 1, b')')) {
            return None;
        }
        let text = self.text_of(index);
        if text.contains("${") {
            return None;
        }
        Some(engine::unquote(text).to_owned())
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            bindings: self.bindings.len(),
            emitted: self.emitted.len(),
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.bindings.truncate(mark.bindings);
        self.emitted.truncate(mark.emitted);
    }

    fn at(&self, byte: u8) -> bool {
        self.punct_is(self.pos, byte)
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.at(byte);
        self.pos += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Bail<()> {
        self.eat(byte).then_some(()).ok_or(())
    }

    /// The operator of these bytes stands at `index` without a gap.
    fn glued(&self, index: usize, operator: &str) -> bool {
        operator.bytes().enumerate().all(|(offset, byte)| {
            self.punct_is(index + offset, byte)
                && (offset == 0 || self.end_of(index + offset - 1) == self.byte_of(index + offset))
        })
    }

    fn eat_glued(&mut self, operator: &str) -> bool {
        let found = self.glued(self.pos, operator);
        self.pos += if found { operator.len() } else { 0 };
        found
    }

    /// `:` in front of a type.
    fn eat_colon(&mut self) -> bool {
        !self.glued(self.pos, "::") && self.eat(b':')
    }

    /// `=` in front of a value.
    fn eat_equals(&mut self) -> bool {
        !self.glued(self.pos, "==") && self.eat(b'=')
    }

    fn is_name(&self, index: usize) -> bool {
        index < self.sig.len()
            && self.tok(index).kind == Tok::Word
            && !is_keyword(self.text_of(index))
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(());
        }
        let result = read(self);
        self.depth -= 1;
        result
    }

    /// Reads with line breaks that mean nothing (in parentheses), or that end a statement.
    fn lines<T>(&mut self, free: bool, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let outer = std::mem::replace(&mut self.free, free);
        let entry = std::mem::replace(&mut self.entry, false);
        let result = read(self);
        self.free = outer;
        self.entry = entry;
        result
    }

    fn emit_ref(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
        self.emitted.push((
            self.byte_of(index),
            RawRef {
                kind,
                name: self.text_of(index).to_owned(),
                qualifier,
                arity,
            },
        ));
    }

    /// The best reference of each place, as the engine folds them.
    fn fold(&mut self) {
        for (byte, reference) in std::mem::take(&mut self.emitted) {
            match self.refs.entry(byte) {
                std::collections::hash_map::Entry::Occupied(mut known) => {
                    if Self::priority(reference.kind) >= Self::priority(known.get().kind) {
                        known.insert(reference);
                    }
                }
                std::collections::hash_map::Entry::Vacant(place) => {
                    place.insert(reference);
                }
            }
        }
    }

    /// Whether a statement can end in front of the current token: a line break that the next
    /// token does not continue. `;` is no line break.
    fn broken(&self) -> bool {
        let index = self.pos;
        if index >= self.sig.len() {
            return true;
        }
        if !self.gap_before(index) {
            return false;
        }
        let digit = |index: usize| {
            index < self.sig.len()
                && self.tok(index).kind == Tok::Number
                && self.byte_of(index) == self.end_of(index - 1)
        };
        match self.tok(index).kind {
            Tok::Punct => match self.text.as_bytes()[self.byte_of(index)] {
                // A reference (`::load`) starts a statement of its own.
                b':' => self.glued(index, "::"),
                b',' | b'.' | b'*' | b'%' | b'>' | b'<' | b'=' | b'{' | b'[' | b'|' | b'&'
                | b'/' | b'?' => false,
                b'+' => self.glued(index, "++") || digit(index + 1),
                b'-' => self.glued(index, "--") || digit(index + 1),
                b'!' => !self.glued(index, "!="),
                _ => true,
            },
            Tok::Word => match self.text_of(index) {
                "else" => self.glued(index + 1, "->"),
                // The next line of a `when` can start with `in 1..3 ->`.
                "in" => self.entry,
                // `by.close()` is about something named so.
                "by" | "as" | "where" => b".(=".iter().any(|&byte| self.punct_is(index + 1, byte)),
                _ => true,
            },
            _ => true,
        }
    }

    /// The expression goes on at the current token.
    fn goes_on(&self) -> bool {
        self.pos < self.sig.len() && (self.free || !self.broken())
    }

    /// The end of a statement: `;`, a line break or the closing brace.
    fn end_statement(&mut self) -> Bail<()> {
        if self.eat(b';') || self.at(b'}') || self.broken() {
            return Ok(());
        }
        Err(())
    }

    // ---- types ----

    /// `suspend (Row) -> Unit`, `a.b.Row<out T>?`, `(Row & Any)`
    fn a_type(&mut self) -> Bail<TypeSeg> {
        self.deeper(Self::one_type)
    }

    fn one_type(&mut self) -> Bail<TypeSeg> {
        if self.pos >= self.sig.len() {
            return Err(());
        }
        let start = self.byte_of(self.pos);
        let mut plain = true;
        // Where the `?` of a plain type stands.
        let mut nullable = None;
        while self.at(b'@') || self.at_word("suspend") {
            if self.at(b'@') {
                self.annotation()?;
            } else {
                self.pos += 1;
            }
        }
        if self.at_word("context") && self.punct_is(self.pos + 1, b'(') {
            // `context(Scope) (Row) -> Unit`
            plain = false;
            self.pos += 2;
            while !self.eat(b')') {
                self.a_type()?;
                if !self.eat(b',') {
                    self.expect(b')')?;
                    break;
                }
            }
        }
        if self.at(b'(') {
            plain = false;
            let close = self.balance_end(self.pos).ok_or(())?;
            if self.glued(close, "->") {
                self.type_parameters_of_function()?;
            } else {
                self.pos += 1;
                self.a_type()?;
                self.expect(b')')?;
            }
        } else {
            let first = self.name()?;
            if self.text_of(first) == "dynamic" {
                plain = false;
            } else {
                self.emit_ref(RefKind::Type, first, None, NO_ARITY);
            }
            loop {
                if self.at(b'<') {
                    self.type_arguments()?;
                }
                if self.at(b'.') && self.is_name(self.pos + 1) {
                    self.pos += 2;
                    continue;
                }
                break;
            }
        }
        loop {
            // `Row?`, but not the start of `?.` or `?:`.
            if self.at(b'?') && !self.glued(self.pos, "?.") && !self.glued(self.pos, "?:")
                || self.glued(self.pos, "?.(")
                || self.glued(self.pos, "??")
            {
                plain &= nullable.is_none();
                nullable = nullable.or(Some(self.pos));
                self.pos += 1;
            } else if self.at(b'&') && !self.glued(self.pos, "&&") {
                plain = false;
                self.pos += 1;
                self.a_type()?;
            } else if self.at(b'.') && self.punct_is(self.pos + 1, b'(') {
                // `Row.(Int) -> Unit`
                plain = false;
                self.pos += 1;
                self.type_parameters_of_function()?;
            } else {
                break;
            }
        }
        Ok(TypeSeg {
            start,
            end: self.end_of(nullable.filter(|_| plain).unwrap_or(self.pos) - 1),
            plain,
        })
    }

    /// `(name: Row, Int) -> Unit`; a named parameter states the type of its name.
    fn type_parameters_of_function(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        while !self.eat(b')') {
            let named = self.is_name(self.pos)
                && self.punct_is(self.pos + 1, b':')
                && !self.glued(self.pos + 1, "::");
            let name = self.pos;
            if named {
                self.pos += 2;
            }
            let seg = self.a_type()?;
            if named {
                self.bind(self.byte_of(name), name, &seg);
            }
            if !self.eat(b',') {
                self.expect(b')')?;
                break;
            }
        }
        self.eat_glued("->").then_some(()).ok_or(())?;
        self.a_type().map(|_| ())
    }

    fn type_arguments(&mut self) -> Bail<usize> {
        self.expect(b'<')?;
        let mut count = 0;
        loop {
            if !self.eat(b'*') {
                while self.at_word("in") || self.at_word("out") && !self.type_ends(self.pos + 1) {
                    self.pos += 1;
                }
                self.a_type()?;
            }
            count += 1;
            if self.eat(b',') {
                continue;
            }
            self.expect(b'>')?;
            return Ok(count);
        }
    }

    fn type_ends(&self, index: usize) -> bool {
        self.punct_is(index, b'>') || self.punct_is(index, b',')
    }

    /// `<reified T : Any, in R>` of a declaration.
    fn type_names(&mut self) -> Bail<()> {
        self.expect(b'<')?;
        loop {
            loop {
                if self.at(b'@') {
                    self.annotation()?;
                } else if self.at_word("in")
                    || (self.at_word("out") || self.at_word("reified"))
                        && self.is_name(self.pos + 1)
                {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            self.name()?;
            if self.eat_colon() {
                self.a_type()?;
            }
            if self.eat(b',') {
                continue;
            }
            return self.expect(b'>');
        }
    }

    /// `where T : Any, R : Row`
    fn constraints(&mut self) -> Bail<()> {
        if !self.eat_word("where") {
            return Ok(());
        }
        loop {
            self.name()?;
            self.eat_colon().then_some(()).ok_or(())?;
            self.a_type()?;
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }

    fn bind(&mut self, position: usize, name: usize, seg: &TypeSeg) {
        if seg.plain {
            self.bindings.push(RawBinding {
                position,
                name: self.text_of(name).to_owned(),
                type_name: self.declared_or_pattern(seg),
                declared: true,
                call: false,
                ret: false,
            });
        }
    }

    fn declared_or_pattern(&self, seg: &TypeSeg) -> String {
        let text = self.text.get(seg.start..seg.end).unwrap_or_default();
        engine::declared_type(self.path, text).unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    // ---- annotations and modifiers ----

    /// `@Name`, `@field:Name(value)`, `@[A B(1)]`
    fn annotation(&mut self) -> Bail<()> {
        self.expect(b'@')?;
        if self.pos >= self.sig.len() || self.end_of(self.pos - 1) != self.byte_of(self.pos) {
            return Err(());
        }
        const TARGETS: [&str; 9] = [
            "field", "property", "get", "set", "receiver", "param", "setparam", "delegate", "file",
        ];
        if self.punct_is(self.pos + 1, b':')
            && !self.glued(self.pos + 1, "::")
            && TARGETS.contains(&self.text_of(self.pos))
        {
            self.pos += 2;
        }
        if self.eat(b'[') {
            while !self.eat(b']') {
                self.annotation_name()?;
            }
            return Ok(());
        }
        self.annotation_name()
    }

    fn annotation_name(&mut self) -> Bail<()> {
        let first = self.name()?;
        let word = self.text_of(first);
        if MODIFIERS.contains(&word) && !NAMES.contains(&word) {
            return Err(());
        }
        self.emit_ref(RefKind::Type, first, None, NO_ARITY);
        while self.at(b'.') && self.is_name(self.pos + 1) {
            self.pos += 2;
        }
        if self.at(b'<') {
            self.type_arguments()?;
        }
        // `@Mark (Row) -> Unit` marks a type.
        if self.at(b'(') && self.end_of(self.pos - 1) == self.byte_of(self.pos) {
            self.arguments()?;
        }
        Ok(())
    }

    /// Annotations and modifiers in front of a declaration. A modifier word is a name when no
    /// declaration follows.
    fn modifiers(&mut self) -> Bail<Modified> {
        let mut modified = Modified::default();
        loop {
            if self.at(b'@') {
                self.annotation()?;
                continue;
            }
            if self.at_word("context") && self.punct_is(self.pos + 1, b'(') {
                self.context()?;
                continue;
            }
            if self.modifies(self.pos) {
                modified.constant |= self.at_word("const");
                modified.enumeration |= self.at_word("enum");
                self.pos += 1;
                continue;
            }
            return Ok(modified);
        }
    }

    /// `context(logger: Logger, Scope)` in front of a declaration.
    fn context(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expect(b'(')?;
        while !self.eat(b')') {
            if self.is_name(self.pos)
                && self.punct_is(self.pos + 1, b':')
                && !self.glued(self.pos + 1, "::")
            {
                let name = self.pos;
                self.pos += 2;
                let seg = self.a_type()?;
                self.bind(self.byte_of(name), name, &seg);
            } else {
                self.a_type()?;
            }
            if !self.eat(b',') {
                return self.expect(b')');
            }
        }
        Ok(())
    }

    /// A modifier in front of more words; `annotation: Row` and `value = 1` are names.
    fn modifies(&self, index: usize) -> bool {
        index + 1 < self.sig.len()
            && self.tok(index).kind == Tok::Word
            && MODIFIERS.contains(&self.text_of(index))
            && (self.tok(index + 1).kind == Tok::Word && !self.word_is(index + 1, "in")
                || self.punct_is(index + 1, b'@'))
    }

    /// Index of the word that says what is declared behind the modifiers at `index`.
    fn declared_word(&self, mut index: usize) -> Option<usize> {
        loop {
            if self.punct_is(index, b'@') {
                index += 1;
                if self.punct_is(index + 1, b':') && !self.glued(index + 1, "::") {
                    index += 2;
                }
                if self.punct_is(index, b'[') {
                    index = self.balance_end(index)?;
                    continue;
                }
                if !self.is_name(index) {
                    return None;
                }
                index += 1;
                while self.punct_is(index, b'.') && self.is_name(index + 1) {
                    index += 2;
                }
                if self.punct_is(index, b'<') {
                    index = self.balance_end(index)?;
                }
                if self.punct_is(index, b'(') && self.end_of(index - 1) == self.byte_of(index) {
                    index = self.balance_end(index)?;
                }
                continue;
            }
            if index >= self.sig.len() || self.tok(index).kind != Tok::Word {
                return None;
            }
            if self.word_is(index, "context") && self.punct_is(index + 1, b'(') {
                index = self.balance_end(index + 1)?;
                continue;
            }
            if self.modifies(index) {
                index += 1;
                continue;
            }
            return Some(index);
        }
    }

    /// A declaration starts at the current token.
    fn declares(&self) -> bool {
        let Some(word) = self.declared_word(self.pos) else {
            return false;
        };
        match self.text_of(word) {
            "class" | "interface" | "val" | "var" | "typealias" => true,
            "object" => self.is_name(word + 1),
            "fun" => self.names_function(word),
            _ => false,
        }
    }

    /// `fun name(`, `fun <T> Row<T>.name(` or `fun interface`; `fun(` and `fun Row.(` have no name.
    fn names_function(&self, word: usize) -> bool {
        if self.word_is(word + 1, "interface") || self.punct_is(word + 1, b'<') {
            return true;
        }
        let mut index = word + 1;
        while index < self.sig.len() && !self.punct_is(index, b'{') && !self.punct_is(index, b'=') {
            if self.punct_is(index, b'(') {
                if self.tok(index - 1).kind == Tok::Word && index - 1 > word {
                    return true;
                }
                // `fun (Row?).name()`
                match self.balance_end(index) {
                    Some(end) if self.punct_is(end, b'.') => index = end,
                    _ => return false,
                }
            } else if self.punct_is(index, b'<') {
                match self.balance_end(index) {
                    Some(end) => index = end,
                    None => return false,
                }
            } else {
                index += 1;
            }
        }
        false
    }

    // ---- declarations ----

    fn declaration(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        let modified = self.modifiers()?;
        if self.at_word("fun") && self.word_is(self.pos + 1, "interface") {
            self.pos += 1;
        }
        match self.text_of(self.pos) {
            "class" | "interface" => self.class(start, modified),
            "object" => self.object(start),
            "fun" => self.function(start),
            "val" | "var" => self.property(start, modified, place),
            "typealias" => {
                self.pos += 1;
                let name = self.name()?;
                if self.at(b'<') {
                    self.type_names()?;
                }
                self.eat_equals().then_some(()).ok_or(())?;
                self.a_type()?;
                self.define(start, name, SymKind::Alias, None);
                Ok(())
            }
            _ => Err(()),
        }
    }

    /// Adds the definition that ends in front of the current token.
    fn define(&mut self, start: usize, name: usize, kind: SymKind, body: Option<usize>) {
        let from = self.byte_of(start);
        self.defs.push(RawDef {
            start: from,
            end: self.end_of(self.pos - 1),
            name: self.text_of(name).to_owned(),
            kind,
            name_byte: self.byte_of(name),
            body_start: body.map(|body| self.byte_of(body)),
            doc: self.doc_for(from, start),
        });
    }

    fn class(&mut self, start: usize, modified: Modified) -> Bail<()> {
        let interface = self.at_word("interface");
        self.pos += 1;
        let name = self.name()?;
        if self.at(b'<') {
            self.type_names()?;
        }
        let mark = self.mark();
        if !self.broken_header() {
            self.modifiers()?;
            if self.eat_word("constructor") {
                self.class_parameters()?;
            } else {
                self.back(&mark);
                if self.at(b'(') {
                    self.class_parameters()?;
                }
            }
        }
        if self.eat_colon() {
            self.supertypes()?;
        }
        self.constraints()?;
        let mut body = None;
        if self.at(b'{') {
            body = Some(self.pos);
            if modified.enumeration {
                self.enum_body()?;
            } else {
                self.members(false)?;
            }
        }
        let kind = if modified.enumeration && !interface {
            SymKind::Enum
        } else if interface {
            SymKind::Iface
        } else {
            SymKind::Class
        };
        self.define(start, name, kind, body);
        Ok(())
    }

    /// The next line starts something else and no `private constructor(..)` of this class.
    fn broken_header(&self) -> bool {
        self.broken()
            && !self
                .declared_word(self.pos)
                .is_some_and(|word| self.word_is(word, "constructor"))
    }

    fn class_parameters(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        self.lines(true, |skim| {
            while !skim.eat(b')') {
                let start = skim.pos;
                skim.modifiers()?;
                if !skim.eat_word("val") {
                    skim.eat_word("var");
                }
                let name = skim.name()?;
                skim.eat_colon().then_some(()).ok_or(())?;
                let seg = skim.a_type()?;
                skim.bind(skim.byte_of(start), name, &seg);
                skim.field(start, name, &seg);
                if skim.eat_equals() {
                    skim.expression()?;
                }
                if !skim.eat(b',') {
                    return skim.expect(b')');
                }
            }
            Ok(())
        })
    }

    fn field(&mut self, start: usize, name: usize, seg: &TypeSeg) {
        if seg.plain {
            let text = self.text.get(seg.start..seg.end).unwrap_or_default();
            self.fields.push(RawField {
                position: self.byte_of(start),
                name: self.text_of(name).to_owned(),
                type_name: engine::declared_type(self.path, text).unwrap_or_default(),
            });
        }
    }

    /// `Base<T>(1), Face, Other by delegate`
    fn supertypes(&mut self) -> Bail<()> {
        loop {
            while self.at(b'@') {
                self.annotation()?;
            }
            if self.at(b'(') {
                // `(Row) -> Unit` as a supertype.
                self.a_type()?;
            } else {
                let mark = self.mark();
                let first = self.pos;
                let seg = self.a_type()?;
                if !seg.plain {
                    if self.at(b'(') || self.at_word("by") {
                        return Err(());
                    }
                } else {
                    self.back(&mark);
                    self.supertype(first)?;
                }
            }
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }

    fn supertype(&mut self, first: usize) -> Bail<()> {
        if self.at_word("suspend") {
            return Err(());
        }
        self.name()?;
        self.emit_ref(RefKind::Type, first, None, NO_ARITY);
        let mut whole = true;
        let mut base = first;
        let mut arguments = 0;
        loop {
            if self.at(b'<') {
                arguments = self.type_arguments()?;
            }
            if !self.at(b'.') || !self.is_name(self.pos + 1) {
                break;
            }
            // `Outer<T>.Inner` has arguments in the middle, which the query does not take.
            whole &= arguments == 0;
            base = self.pos + 1;
            self.pos += 2;
        }
        let qualifier = (base > first)
            .then(|| self.text[self.byte_of(first)..self.end_of(base - 2)].to_owned());
        let kind = if self.at(b'(') {
            self.arguments()?;
            RefKind::Inherit
        } else {
            if self.eat_word("by") {
                self.no_lambda = true;
                let read = self.lines(false, |skim| skim.operand(0));
                self.no_lambda = false;
                read?;
                if self.at(b'{') {
                    // The grammar takes the body of the class for a lambda of the delegate.
                    super::beyond_grammar();
                }
            }
            RefKind::Implement
        };
        if whole || base == first {
            let arity = u8::try_from(arguments).unwrap_or(NO_ARITY - 1);
            self.emit_ref(kind, base, qualifier, arity);
        }
        Ok(())
    }

    fn object(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        let name = self.name()?;
        if self.eat_colon() {
            self.supertypes()?;
        }
        let body = self.at(b'{').then_some(self.pos);
        if body.is_some() {
            self.members(true)?;
        }
        self.define(start, name, SymKind::Class, body);
        Ok(())
    }

    /// The body of a class or object.
    fn members(&mut self, object: bool) -> Bail<()> {
        self.deeper(|skim| {
            skim.lines(false, |skim| {
                skim.expect(b'{')?;
                skim.members_until_end(object)
            })
        })
    }

    fn members_until_end(&mut self, object: bool) -> Bail<()> {
        while !self.eat(b'}') {
            if self.eat(b';') {
                super::beyond_grammar();
                continue;
            }
            self.member(object)?;
            if self.at(b'}') && !self.gap_before(self.pos) {
                // `class Row { fun size() = 1 }`: the grammar wants a line break here.
                super::beyond_grammar();
            }
            self.end_statement()?;
        }
        Ok(())
    }

    fn member(&mut self, object: bool) -> Bail<()> {
        if self.at_word("init") && self.punct_is(self.pos + 1, b'{') {
            self.pos += 1;
            return self.block();
        }
        let word = self.declared_word(self.pos).ok_or(())?;
        match self.text_of(word) {
            "companion" => {
                self.modifiers()?;
                self.pos += 1;
                self.eat_word("object").then_some(()).ok_or(())?;
                if self.is_name(self.pos) && !self.gap_before(self.pos) {
                    self.pos += 1;
                }
                if self.eat_colon() {
                    self.supertypes()?;
                }
                if self.at(b'{') {
                    self.members(true)?;
                }
                Ok(())
            }
            "constructor" => {
                self.modifiers()?;
                self.pos += 1;
                self.parameters()?;
                if self.eat_colon() {
                    if !self.eat_word("this") {
                        self.eat_word("super").then_some(()).ok_or(())?;
                    }
                    self.arguments()?;
                }
                if self.at(b'{') {
                    self.block()?;
                }
                Ok(())
            }
            _ => self.declaration(Place::Member { object }),
        }
    }

    fn enum_body(&mut self) -> Bail<()> {
        self.lines(false, |skim| {
            skim.expect(b'{')?;
            loop {
                if skim.eat(b'}') {
                    return Ok(());
                }
                if skim.eat(b';') {
                    return skim.members_until_end(false);
                }
                let start = skim.pos;
                skim.modifiers()?;
                let name = skim.name()?;
                if skim.at(b'(') {
                    skim.arguments()?;
                }
                let body = skim.at(b'{').then_some(skim.pos);
                if body.is_some() {
                    // What an entry overrides is no further field of the enum.
                    let fields = skim.fields.len();
                    skim.members(false)?;
                    skim.fields.truncate(fields);
                }
                skim.define(start, name, SymKind::Const, body);
                if !skim.eat(b',') && !skim.at(b';') && !skim.at(b'}') {
                    return Err(());
                }
            }
        })
    }

    /// `Row<T>.` in front of the name of a function or property.
    fn receiver(&mut self) -> Bail<()> {
        let mark = self.mark();
        // The type takes every name; its last one is the declared name.
        if self.at(b'(') || self.at(b'@') {
            if self.at(b'(')
                && self
                    .balance_end(self.pos)
                    .is_none_or(|end| !self.punct_is(end, b'.'))
            {
                return Ok(());
            }
            self.a_type()?;
            self.eat(b'.');
            return Ok(());
        }
        let first = self.pos;
        let mut last_dot = None;
        if !self.is_name(self.pos) {
            return Ok(());
        }
        self.pos += 1;
        loop {
            if self.at(b'<') {
                self.type_arguments()?;
            }
            if self.at(b'?') {
                self.pos += 1;
            }
            if !self.at(b'.') || !self.is_name(self.pos + 1) {
                break;
            }
            last_dot = Some(self.pos);
            self.pos += 2;
        }
        match last_dot {
            Some(dot) => {
                // Read again up to the name, so arguments behind it are no part of the type.
                self.back(&mark);
                self.emit_ref(RefKind::Type, first, None, NO_ARITY);
                self.pos += 1;
                while self.pos < dot {
                    if self.at(b'<') {
                        self.type_arguments()?;
                    } else {
                        self.pos += 1;
                    }
                }
                self.pos = dot + 1;
            }
            None => self.back(&mark),
        }
        Ok(())
    }

    fn function(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        if self.at(b'<') {
            self.type_names()?;
        }
        self.receiver()?;
        let name = self.name()?;
        self.parameters()?;
        if self.eat_colon() {
            let seg = self.a_type()?;
            if seg.plain {
                let text = self.text.get(seg.start..seg.end).unwrap_or_default();
                self.bindings.push(RawBinding {
                    position: self.byte_of(start),
                    name: String::new(),
                    type_name: engine::result_type(self.path, text),
                    declared: true,
                    call: false,
                    ret: true,
                });
            }
        }
        self.constraints()?;
        let body = self.function_body()?;
        self.define(start, name, SymKind::Fn, body);
        Ok(())
    }

    fn function_body(&mut self) -> Bail<Option<usize>> {
        let start = self.pos;
        if self.at(b'{') {
            self.block()?;
        } else if self.eat_equals() {
            self.lines(false, Self::expression)?;
        } else {
            return Ok(None);
        }
        Ok(Some(start))
    }

    /// `(vararg rows: Row, size: Int = 1)`
    fn parameters(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        self.lines(true, |skim| {
            while !skim.eat(b')') {
                skim.modifiers()?;
                let name = skim.name()?;
                skim.eat_colon().then_some(()).ok_or(())?;
                let seg = skim.a_type()?;
                skim.bind(skim.byte_of(name), name, &seg);
                if skim.eat_equals() {
                    skim.expression()?;
                }
                if !skim.eat(b',') {
                    return skim.expect(b')');
                }
            }
            Ok(())
        })
    }

    /// `(a, _: Int)` of a destructuring declaration.
    fn several_names(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        while !self.eat(b')') {
            while self.at(b'@') {
                self.annotation()?;
            }
            self.name()?;
            if self.eat_colon() {
                self.a_type()?;
            }
            if !self.eat(b',') {
                return self.expect(b')');
            }
        }
        Ok(())
    }

    fn property(&mut self, start: usize, modified: Modified, place: Place) -> Bail<()> {
        self.pos += 1;
        if self.at(b'<') {
            self.type_names()?;
        }
        let several = self.at(b'(')
            && self
                .balance_end(self.pos)
                .is_some_and(|end| !self.punct_is(end, b'.'));
        let mut name = None;
        let mut typed = None;
        // `val row: Base = Row()` holds a `Row`.
        let mut made = false;
        // The class whose constructor gives the value.
        let mut built = None;
        if several {
            self.several_names()?;
        } else {
            self.receiver()?;
            while self.at(b'@') {
                self.annotation()?;
            }
            name = Some(self.name()?);
            if self.eat_colon() {
                typed = Some(self.a_type()?);
            }
        }
        self.constraints()?;
        if self.eat_equals() {
            let shape = self.lines(false, Self::expression)?;
            if let (Shape::Name(value), false) = (shape, several) {
                self.emit_ref(RefKind::Value, value, None, NO_ARITY);
            }
            if let (Shape::Call(callee), Some(name)) = (shape, name) {
                let plain = typed.as_ref().is_some_and(|seg| seg.plain);
                if self.bind_call(start, name, callee, plain) {
                    made = true;
                    built = Some(callee);
                }
            }
        } else if self.eat_word("by") {
            self.lines(false, Self::expression)?;
        }
        self.accessors(place)?;
        let Some(name) = name else { return Ok(()) };
        if let Some(callee) = built
            && typed.is_none()
            && matches!(place, Place::Member { .. })
        {
            self.fields.push(RawField {
                position: self.byte_of(start),
                name: self.text_of(name).to_owned(),
                type_name: engine::type_name(self.text_of(callee)),
            });
        }
        if let Some(seg) = &typed {
            if !made {
                self.bind(self.byte_of(start), name, seg);
            }
            if matches!(place, Place::Member { .. }) {
                self.field(start, name, seg);
            }
        }
        let once = matches!(place, Place::File | Place::Member { object: true });
        if modified.constant {
            self.define(start, name, SymKind::Const, None);
        } else if once {
            self.define(start, name, SymKind::Var, None);
        }
        Ok(())
    }

    /// `val row = Row()` or `val row = load()`: what the name holds.
    fn bind_call(&mut self, start: usize, name: usize, callee: usize, typed: bool) -> bool {
        let callee = self.text_of(callee);
        let first = callee.as_bytes().first().copied().unwrap_or_default();
        let class = first.is_ascii_uppercase();
        if !class && (typed || !first.is_ascii_lowercase() && first != b'_') {
            return false;
        }
        self.bindings.push(RawBinding {
            position: self.byte_of(start),
            name: self.text_of(name).to_owned(),
            type_name: if class {
                engine::type_name(callee)
            } else {
                callee.to_owned()
            },
            declared: class,
            call: !class,
            ret: false,
        });
        class
    }

    /// `private set`, `get() = ..`, `set(value) { .. }`
    fn accessors(&mut self, place: Place) -> Bail<()> {
        if place == Place::Local {
            return Ok(());
        }
        for _ in 0..2 {
            let Some(word) = self.declared_word(self.pos) else {
                break;
            };
            let getter = self.word_is(word, "get");
            if !getter && !self.word_is(word, "set") {
                break;
            }
            let bare = !self.punct_is(word + 1, b'(');
            // `get` alone on a line, or in front of the end of the body.
            if bare
                && !(word + 1 >= self.sig.len()
                    || self.gap_before(word + 1)
                    || self.punct_is(word + 1, b'}')
                    || self.punct_is(word + 1, b';'))
            {
                break;
            }
            self.modifiers()?;
            self.pos += 1;
            if bare {
                continue;
            }
            self.expect(b'(')?;
            if !getter {
                self.modifiers()?;
                self.name()?;
                if self.eat_colon() {
                    self.a_type()?;
                }
            }
            self.expect(b')')?;
            if self.eat_colon() {
                self.a_type()?;
            }
            self.function_body()?.ok_or(())?;
        }
        Ok(())
    }

    // ---- statements ----

    fn block(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.lines(false, |skim| {
                skim.expect(b'{')?;
                skim.statements()
            })
        })
    }

    /// Statements up to the closing brace, which is taken.
    fn statements(&mut self) -> Bail<()> {
        let lambdas = std::mem::replace(&mut self.no_lambda, false);
        while !self.eat(b'}') {
            self.statement(Place::Local)?;
            self.end_statement()?;
        }
        self.no_lambda = lambdas;
        Ok(())
    }

    fn statement(&mut self, place: Place) -> Bail<()> {
        if self.pos >= self.sig.len() {
            return Err(());
        }
        if self.declares() {
            return self.declaration(place);
        }
        // `@Suppress("x") for (..)`
        if self.at(b'@') {
            let mark = self.mark();
            while self.at(b'@') {
                self.annotation()?;
            }
            if ["for", "while", "do"].iter().any(|word| self.at_word(word)) {
                super::beyond_grammar();
            } else {
                self.back(&mark);
            }
        }
        // `outer@ for (..)`
        let mut word = self.pos;
        if self.is_name(word)
            && self.punct_is(word + 1, b'@')
            && self.end_of(word) == self.byte_of(word + 1)
        {
            word += 2;
        }
        if word < self.sig.len() && self.tok(word).kind == Tok::Word {
            match self.text_of(word) {
                "for" => {
                    self.pos = word;
                    return self.for_loop();
                }
                "while" => {
                    self.pos = word + 1;
                    self.condition()?;
                    return self.loop_body();
                }
                "do" => {
                    self.pos = word + 1;
                    if !self.at_word("while") {
                        self.loop_body()?;
                    }
                    self.eat_word("while").then_some(()).ok_or(())?;
                    return self.condition();
                }
                _ => {}
            }
        }
        // Only a script has statements outside of functions.
        if place == Place::File && !self.path.ends_with(".kts") {
            return Err(());
        }
        self.expression_or_assignment()
    }

    fn expression_or_assignment(&mut self) -> Bail<()> {
        let shape = self.expression()?;
        const OPERATORS: [&str; 5] = ["+=", "-=", "*=", "/=", "%="];
        let compound = OPERATORS
            .iter()
            .any(|operator| self.glued(self.pos, operator));
        if compound {
            self.pos += 2;
        } else if !self.eat_equals() {
            // `sealed` alone is a declaration that never comes.
            let unfinished = matches!(shape, Shape::Name(name)
                if MODIFIERS.contains(&self.text_of(name)) && !NAMES.contains(&self.text_of(name)));
            return (!unfinished).then_some(()).ok_or(());
        }
        self.expression().map(|_| ())
    }

    fn condition(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        self.lines(true, Self::expression)?;
        self.expect(b')')
    }

    fn loop_body(&mut self) -> Bail<()> {
        if self.at(b'{') {
            return self.block();
        }
        if self.at(b';') {
            return Ok(());
        }
        self.deeper(|skim| skim.statement(Place::Local))
    }

    fn for_loop(&mut self) -> Bail<()> {
        let start = self.byte_of(self.pos);
        self.pos += 1;
        self.expect(b'(')?;
        while self.at(b'@') {
            self.annotation()?;
        }
        if self.at(b'(') {
            self.several_names()?;
        } else {
            let name = self.name()?;
            if self.eat_colon() {
                let seg = self.a_type()?;
                self.bind(start, name, &seg);
            }
        }
        self.eat_word("in").then_some(()).ok_or(())?;
        self.lines(true, Self::expression)?;
        self.expect(b')')?;
        self.loop_body()
    }

    // ---- expressions ----

    fn expression(&mut self) -> Bail<Shape> {
        self.deeper(|skim| skim.operand(0))
    }

    /// An expression whose operators bind at least as tight as `level`.
    fn operand(&mut self, level: u8) -> Bail<Shape> {
        let start = self.pos;
        let mut left = self.prefixed()?;
        loop {
            left = self.suffixes(start, left)?;
            if !self.goes_on() || level > CAST {
                return Ok(left);
            }
            if self.at_word("as") {
                self.pos += 1;
                if self.at(b'?') {
                    self.pos += 1;
                }
                self.a_type()?;
                left = Shape::Other;
                continue;
            }
            let negated = self.at(b'!')
                && self.pos + 1 < self.sig.len()
                && self.end_of(self.pos) == self.byte_of(self.pos + 1);
            let word = self.pos + usize::from(negated);
            if self.word_is(word, "in") || self.word_is(word, "is") {
                if level > MEMBERSHIP {
                    return Ok(left);
                }
                self.pos = word + 1;
                if self.word_is(word, "is") {
                    self.a_type()?;
                } else {
                    self.operand(MEMBERSHIP + 1)?;
                }
                left = Shape::Other;
                continue;
            }
            if self.glued(self.pos, "..") {
                if level > RANGE {
                    return Ok(left);
                }
                self.pos += 2;
                if self.at(b'<') && self.end_of(self.pos - 1) == self.byte_of(self.pos) {
                    self.pos += 1;
                }
                self.operand(RANGE + 1)?;
                left = Shape::Other;
                continue;
            }
            if self.is_infix() {
                if level > INFIX {
                    return Ok(left);
                }
                self.pos += 1;
                self.operand(INFIX + 1)?;
                left = Shape::Other;
                continue;
            }
            let Some((length, power)) = self.operator() else {
                return Ok(left);
            };
            if level > power {
                return Ok(left);
            }
            self.pos += length;
            self.read_value(left);
            let right = self.deeper(|skim| skim.operand(power + 1))?;
            self.read_value(right);
            left = Shape::Other;
        }
    }

    fn read_value(&mut self, shape: Shape) {
        if let Shape::Name(name) = shape {
            self.emit_ref(RefKind::Value, name, None, NO_ARITY);
        }
    }

    fn operator(&self) -> Option<(usize, u8)> {
        const ASSIGNED: [&str; 5] = ["+=", "-=", "*=", "/=", "%="];
        if self.pos >= self.sig.len()
            || self.tok(self.pos).kind != Tok::Punct
            || self.glued(self.pos, "->")
            || ASSIGNED.iter().any(|mark| self.glued(self.pos, mark))
        {
            return None;
        }
        BINARY
            .iter()
            .find(|(mark, _)| self.glued(self.pos, mark))
            .map(|(mark, level)| (mark.len(), *level))
    }

    /// `a to b`: a name between two operands.
    fn is_infix(&self) -> bool {
        self.is_name(self.pos)
            && !(self.punct_is(self.pos + 1, b'@')
                && self.end_of(self.pos) == self.byte_of(self.pos + 1))
            && !matches!(
                self.text_of(self.pos),
                "by" | "where" | "catch" | "finally" | "get" | "set" | "constructor"
            )
            && self.pos + 1 < self.sig.len()
            && self.starts_operand(self.pos + 1)
    }

    fn starts_operand(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Word => !matches!(
                self.text_of(index),
                "else" | "in" | "is" | "as" | "while" | "class" | "val" | "var" | "interface"
            ),
            Tok::Str => !self.text_of(index).starts_with('}'),
            Tok::Number | Tok::Rune => true,
            Tok::Punct => {
                b"({[!@".iter().any(|&byte| self.punct_is(index, byte))
                    || self.punct_is(index, b'-') && !self.glued(index, "->")
                    || self.punct_is(index, b'+')
                    || self.glued(index, "::")
            }
            _ => false,
        }
    }

    /// Signs in front of an operand; they bind tighter than calls and parts.
    fn prefixed(&mut self) -> Bail<Shape> {
        let double = self.glued(self.pos, "++") || self.glued(self.pos, "--");
        if double || self.at(b'!') || self.at(b'+') || self.at(b'-') {
            self.pos += if double { 2 } else { 1 };
            return Ok(match self.deeper(Self::prefixed)? {
                Shape::Name(name) => Shape::Signed(name),
                _ => Shape::Other,
            });
        }
        self.primary()
    }

    /// Calls, parts, indexes and `!!` behind an operand that starts at `start`.
    fn suffixes(&mut self, start: usize, shape: Shape) -> Bail<Shape> {
        let mut shape = shape;
        loop {
            if !self.goes_on() {
                return Ok(shape);
            }
            let end = self.pos - 1;
            if self.glued(self.pos, "?.") || self.at(b'?') && self.punct_is(self.pos + 1, b'.') {
                self.pos += 2;
                shape = self.part(shape, end)?;
            } else if self.at(b'.') && !self.glued(self.pos, "..") {
                self.pos += 1;
                shape = self.part(shape, end)?;
            } else if self.glued(self.pos, "::")
                || self.glued(self.pos, "?::") && self.end_of(end) == self.byte_of(self.pos)
            {
                // `String?::plus`
                self.pos += if self.at(b'?') { 3 } else { 2 };
                shape = self.part(shape, end)?;
            } else if ["!!", "++", "--"]
                .iter()
                .any(|mark| self.glued(self.pos, mark))
            {
                self.pos += 2;
                shape = match shape {
                    // `handler!!(event)` calls it.
                    Shape::Name(name) => Shape::Signed(name),
                    _ => Shape::Other,
                };
            } else if self.at(b'(') {
                shape = self.call(start, shape)?;
            } else if self.at(b'[') {
                self.pos += 1;
                self.lines(true, |skim| {
                    while !skim.eat(b']') {
                        skim.expression()?;
                        if !skim.eat(b',') {
                            return skim.expect(b']');
                        }
                        if skim.at(b']') {
                            super::beyond_grammar();
                        }
                    }
                    Ok(())
                })?;
                shape = Shape::Other;
            } else if self.trailing_lambda() {
                shape = self.call(start, shape)?;
            } else if self.at(b'<') {
                let mark = self.mark();
                let read = self.type_arguments().is_ok();
                // `Array<Row>::class`
                if read
                    && self.glued(self.pos, "::")
                    && let Shape::Name(name) = shape
                {
                    self.emit_ref(RefKind::Type, name, None, NO_ARITY);
                    self.pos += 2;
                    if !self.eat_word("class") {
                        let name = self.name()?;
                        self.emit_ref(RefKind::Call, name, None, NO_ARITY);
                    }
                    shape = Shape::Other;
                    continue;
                }
                let typed = read
                    && self.pos < self.sig.len()
                    && !self.gap_before(self.pos)
                    && (self.at(b'(') || self.trailing_lambda());
                if !typed {
                    self.back(&mark);
                    return Ok(shape);
                }
                shape = self.call(start, shape)?;
            } else {
                return Ok(shape);
            }
        }
    }

    /// `{ .. }`, `label@ { .. }` or `@Mark { .. }` as the last argument.
    fn trailing_lambda(&self) -> bool {
        if self.no_lambda {
            return false;
        }
        let mut index = self.pos;
        if self.is_name(index)
            && self.punct_is(index + 1, b'@')
            && self.end_of(index) == self.byte_of(index + 1)
        {
            index += 2;
        }
        self.punct_is(index, b'{')
    }

    /// The name behind `.`, `?.` or `::`.
    fn part(&mut self, object: Shape, end: usize) -> Bail<Shape> {
        let name = self.pos;
        let class = self.glued(self.pos.saturating_sub(2), "::") && self.at_word("class");
        if class {
            self.pos += 1;
        } else {
            self.name()?;
        }
        let holder = match object {
            Shape::Name(holder) => Some(holder),
            _ => None,
        };
        if let Some(holder) = holder
            && self
                .text_of(holder)
                .starts_with(|first: char| first.is_ascii_uppercase())
        {
            let qualifier = Some(self.text_of(holder).to_owned());
            self.emit_ref(RefKind::Value, name, qualifier, NO_ARITY);
        }
        Ok(Shape::Part(holder, name, end))
    }

    /// The arguments behind a callee, in parentheses, as a lambda or both.
    fn call(&mut self, start: usize, callee: Shape) -> Bail<Shape> {
        if self.at(b'(') {
            let environment = matches!(callee, Shape::Part(Some(system), name, _)
                if self.text_of(system) == "System" && self.text_of(name) == "getenv");
            let open = self.pos;
            if environment && let Some(name) = self.env_arg(open + 1) {
                self.envs.push(RawEnv {
                    byte: self.byte_of(open + 1),
                    name,
                });
            }
            let count = self.arguments()?;
            self.emit_call(start, callee, count, true);
            return Ok(match callee {
                Shape::Name(name) => Shape::Call(name),
                _ => Shape::Other,
            });
        }
        if self.is_name(self.pos) {
            self.pos += 2;
        }
        self.lambda()?;
        self.emit_call(start, callee, 1, false);
        Ok(match callee {
            Shape::Name(name) => Shape::Call(name),
            _ => Shape::Other,
        })
    }

    fn emit_call(&mut self, start: usize, callee: Shape, arity: u8, listed: bool) {
        match callee {
            Shape::Name(name) => self.emit_ref(RefKind::Call, name, None, arity),
            Shape::Signed(name) if listed => self.emit_ref(RefKind::Call, name, None, arity),
            Shape::Part(_, name, end) => {
                let text = self.text.get(self.byte_of(start)..self.end_of(end));
                let qualifier =
                    facts::clip_receiver(text.unwrap_or_default(), facts::QUALIFIER_TEXT_BUDGET);
                self.emit_ref(RefKind::Call, name, Some(qualifier), arity);
            }
            _ => {}
        }
    }

    /// `(1, name = value, *rest)` and the number of values.
    fn arguments(&mut self) -> Bail<u8> {
        self.expect(b'(')?;
        let lambdas = std::mem::replace(&mut self.no_lambda, false);
        let count = self.lines(true, |skim| {
            let mut count = 0u8;
            while !skim.eat(b')') {
                if skim.is_name(skim.pos)
                    && skim.punct_is(skim.pos + 1, b'=')
                    && !skim.glued(skim.pos + 1, "==")
                {
                    skim.pos += 2;
                }
                // `*rows` passes the elements.
                let spread = skim.eat(b'*');
                match skim.expression()? {
                    _ if spread => {}
                    Shape::Name(name) => skim.emit_ref(RefKind::Value, name, None, NO_ARITY),
                    Shape::Part(Some(holder), name, _) => {
                        let qualifier = Some(skim.text_of(holder).to_owned());
                        skim.emit_ref(RefKind::Value, name, qualifier, NO_ARITY);
                    }
                    _ => {}
                }
                count = count.saturating_add(1).min(NO_ARITY - 1);
                if !skim.eat(b',') {
                    skim.expect(b')')?;
                    break;
                }
            }
            Ok(count)
        });
        self.no_lambda = lambdas;
        count
    }

    /// `{ a, (b, c): Pair -> .. }`
    fn lambda(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        let mark = self.mark();
        if !self.lambda_names() {
            self.back(&mark);
        }
        self.deeper(|skim| skim.lines(false, Self::statements))
    }

    fn lambda_names(&mut self) -> bool {
        loop {
            if self.eat_glued("->") {
                return true;
            }
            while self.at(b'@') {
                if self.annotation().is_err() {
                    return false;
                }
            }
            let read = if self.at(b'(') {
                self.several_names().is_ok()
            } else {
                self.name().is_ok() && (!self.eat_colon() || self.a_type().is_ok())
            };
            if !read || !self.eat(b',') && !self.glued(self.pos, "->") {
                return false;
            }
        }
    }

    /// Text with its `${..}` parts.
    fn text_parts(&mut self) -> Bail<()> {
        loop {
            let part = self.text_of(self.pos);
            self.pos += 1;
            if !part.ends_with("${") {
                return Ok(());
            }
            self.lines(true, Self::expression)?;
            if self.pos >= self.sig.len()
                || self.tok(self.pos).kind != Tok::Str
                || !self.text_of(self.pos).starts_with('}')
            {
                return Err(());
            }
        }
    }

    /// `return@label`, `this@Row`: the label sticks to its word.
    fn label(&mut self) -> Bail<()> {
        if self.at(b'@') && self.end_of(self.pos - 1) == self.byte_of(self.pos) {
            self.pos += 1;
            self.name()?;
        }
        Ok(())
    }

    fn primary(&mut self) -> Bail<Shape> {
        if self.pos >= self.sig.len() {
            return Err(());
        }
        let index = self.pos;
        match self.tok(index).kind {
            Tok::Number | Tok::Rune => {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            Tok::Str => {
                self.text_parts()?;
                return Ok(Shape::Other);
            }
            Tok::Punct => return self.bracketed(),
            Tok::Word => {}
            _ => return Err(()),
        }
        // `label@ expression`
        if self.is_name(index)
            && self.punct_is(index + 1, b'@')
            && self.end_of(index) == self.byte_of(index + 1)
        {
            self.pos += 2;
            self.expression()?;
            return Ok(Shape::Other);
        }
        match self.text_of(index) {
            "true" | "false" | "null" => {
                self.pos += 1;
                return Ok(Shape::Name(index));
            }
            "break" | "continue" => {
                self.pos += 1;
                self.label()?;
                if !self.gap_before(self.pos) && (self.at(b'<') || self.at(b'.') || self.at(b'(')) {
                    return Err(());
                }
                return Ok(Shape::Other);
            }
            "this" => {
                self.pos += 1;
                self.label()?;
                return Ok(Shape::Other);
            }
            "super" => {
                self.pos += 1;
                if self.eat(b'<') {
                    self.a_type()?;
                    self.expect(b'>')?;
                }
                self.label()?;
                return Ok(Shape::Other);
            }
            "return" => {
                self.pos += 1;
                self.label()?;
                if self.pos < self.sig.len()
                    && !(self.gap_before(self.pos) && !self.free)
                    && self.starts_operand(self.pos)
                {
                    self.expression()?;
                }
                return Ok(Shape::Other);
            }
            "throw" => {
                self.pos += 1;
                self.expression()?;
                return Ok(Shape::Other);
            }
            "if" => {
                self.pos += 1;
                self.condition()?;
                if !self.at_word("else") {
                    self.arm()?;
                }
                let mark = self.pos;
                let ended = self.eat(b';');
                if self.at_word("else") && !self.glued(self.pos + 1, "->") {
                    if ended {
                        super::beyond_grammar();
                    }
                    self.pos += 1;
                    self.arm()?;
                } else {
                    self.pos = mark;
                }
                return Ok(Shape::Other);
            }
            "when" => {
                self.when()?;
                return Ok(Shape::Other);
            }
            "try" => {
                self.pos += 1;
                self.block()?;
                let mut handled = false;
                while self.eat_word("catch") {
                    handled = true;
                    self.expect(b'(')?;
                    while self.at(b'@') {
                        self.annotation()?;
                    }
                    self.name()?;
                    self.eat_colon().then_some(()).ok_or(())?;
                    self.a_type()?;
                    self.expect(b')')?;
                    self.block()?;
                }
                if self.eat_word("finally") {
                    handled = true;
                    self.block()?;
                }
                handled.then_some(()).ok_or(())?;
                return Ok(Shape::Other);
            }
            "object" => {
                self.pos += 1;
                if self.eat_colon() {
                    self.supertypes()?;
                }
                self.members(false)?;
                return Ok(Shape::Other);
            }
            "fun" => {
                self.pos += 1;
                while !self.at(b'(') {
                    // `fun Row<T>.(size: Int) { .. }`
                    let name = self.name()?;
                    if name == index + 1 {
                        self.emit_ref(RefKind::Type, name, None, NO_ARITY);
                    }
                    if self.at(b'<') {
                        self.type_arguments()?;
                    }
                    self.eat(b'?');
                    self.expect(b'.')?;
                }
                self.parameters()?;
                if self.eat_colon() {
                    self.a_type()?;
                }
                self.constraints()?;
                self.function_body()?;
                return Ok(Shape::Other);
            }
            _ => {}
        }
        Ok(Shape::Name(self.name()?))
    }

    /// One side of `if`: a block, a statement of its own or nothing.
    fn arm(&mut self) -> Bail<()> {
        if self.at(b'{') {
            let free = self.free;
            let result = self.block();
            self.free = free;
            return result;
        }
        if self.at(b';') {
            super::beyond_grammar();
            return Ok(());
        }
        if ["for", "while", "do"].iter().any(|word| self.at_word(word)) {
            super::beyond_grammar();
            return self.deeper(|skim| skim.statement(Place::Local));
        }
        self.deeper(Self::expression_or_assignment)
    }

    /// An operand that starts with a sign: `(..)`, `[..]`, `{..}`, `::name`, `@Mark value`.
    fn bracketed(&mut self) -> Bail<Shape> {
        if self.eat(b'(') {
            let lambdas = std::mem::replace(&mut self.no_lambda, false);
            self.lines(true, Self::expression)?;
            self.no_lambda = lambdas;
            self.expect(b')')?;
        } else if self.eat(b'[') {
            self.lines(true, |skim| {
                while !skim.eat(b']') {
                    skim.expression()?;
                    if !skim.eat(b',') {
                        return skim.expect(b']');
                    }
                }
                Ok(())
            })?;
        } else if self.at(b'{') {
            self.lambda()?;
        } else if self.at(b'@') {
            super::beyond_grammar();
            self.annotation()?;
            self.expression()?;
        } else if self.eat_glued("::") {
            if !self.eat_word("class") {
                let name = self.name()?;
                self.emit_ref(RefKind::Call, name, None, NO_ARITY);
            }
        } else {
            return Err(());
        }
        Ok(Shape::Other)
    }

    fn when(&mut self) -> Bail<()> {
        self.pos += 1;
        if self.eat(b'(') {
            while self.at(b'@') {
                self.annotation()?;
            }
            if self.eat_word("val") {
                self.name()?;
                if self.eat_colon() {
                    self.a_type()?;
                }
                self.eat_equals().then_some(()).ok_or(())?;
            }
            self.lines(true, Self::expression)?;
            self.expect(b')')?;
        }
        self.expect(b'{')?;
        let lambdas = std::mem::replace(&mut self.no_lambda, false);
        self.lines(false, |skim| {
            while !skim.eat(b'}') {
                skim.entry()?;
            }
            Ok(())
        })?;
        self.no_lambda = lambdas;
        Ok(())
    }

    /// `is Row, in 1..3, null -> value`
    fn entry(&mut self) -> Bail<()> {
        if !self.at_word("else") {
            loop {
                let word = self.pos + usize::from(self.at(b'!'));
                if self.word_is(word, "is") {
                    self.pos = word + 1;
                    self.a_type()?;
                } else if self.word_is(word, "in") {
                    self.pos = word + 1;
                    self.lines(true, Self::expression)?;
                } else {
                    self.lines(true, Self::expression)?;
                }
                if !self.eat(b',') || self.glued(self.pos, "->") {
                    break;
                }
            }
        } else {
            self.pos += 1;
        }
        // `is Row if row.big ->`
        if self.eat_word("if") {
            self.lines(true, Self::expression)?;
        }
        self.eat_glued("->").then_some(()).ok_or(())?;
        if self.at(b'{') {
            self.block()?;
        } else {
            let entry = std::mem::replace(&mut self.entry, true);
            let read = self.deeper(|skim| skim.statement(Place::Local));
            self.entry = entry;
            read?;
        }
        self.eat(b';');
        Ok(())
    }
}

impl<'a> Skim<'a> {
    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> =
            self.defs.iter().map(|def| (def.start, def.end)).collect();
        let mut parents: Vec<Option<usize>> = vec![None; self.defs.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if ranges[top].1 <= def.start {
                    stack.pop();
                } else {
                    break;
                }
            }
            parents[index] = stack.last().copied();
            stack.push(index);
        }
        let scope_of = |position: usize| -> Option<u32> {
            let after = ranges.partition_point(|&(start, _)| start <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                    return u32::try_from(candidate).ok();
                }
                candidate = parents[candidate]? as usize;
            }
        };
        let context = FileContext {
            path: self.path,
            package: self.package.as_deref(),
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut kinds: Vec<SymKind> = Vec::with_capacity(self.defs.len());
        for (index, def) in self.defs.iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            kinds.push(kind);
            let owner = match (kind == SymKind::Method && parent_is_type, parent) {
                (true, Some(p)) => self.defs[p].name.clone(),
                _ => String::new(),
            };
            let node_text = self.text.get(def.start..def.end).unwrap_or_default();
            let inherited = parent.map_or(0, |p| symbols[p].flags & facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name: &def.name,
                text: node_text,
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|p| (kinds[p], symbols[p].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            let prefix = (self.hooks.signature_prefix)(kind, node_text);
            let raw: &str = match def.body_start {
                Some(body) => self.text.get(def.start..body).unwrap_or_default(),
                None => engine::first_header(self.text.get(def.start..def.end).unwrap_or_default()),
            };
            let trimmed = engine::tidy_brackets(&facts::normalize_space(raw))
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .to_owned();
            let signature = facts::clip(
                &engine::compact_parameters(&format!("{prefix}{trimmed}"), &def.name, 160),
                160,
            );
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: if def.kind == SymKind::Alias {
                    self.line_at(def.name_byte)
                } else {
                    self.line_at(def.start)
                },
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: signature.into(),
                doc: def.doc.clone().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let def_name_bytes: HashSet<usize> = self.defs.iter().map(|def| def.name_byte).collect();
        let local_fns: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut refs: Vec<Ref> = Vec::new();
        for (byte, raw) in &self.refs {
            if def_name_bytes.contains(byte) {
                continue;
            }
            if raw.qualifier.is_none()
                && (self.hooks.builtin)(&raw.name)
                && !local_fns.contains(raw.name.as_str())
            {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: raw.name.clone().into(),
                qualifier: raw.qualifier.clone().map(Name::from),
                scope: scope_of(*byte),
                line: self.line_at(*byte),
                byte: u32::try_from(*byte).unwrap_or(NO_BYTE),
                arity: raw.arity,
            });
        }
        refs.sort_by(|a, b| {
            (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
                b.line,
                &b.name,
                b.kind,
                &b.qualifier,
                b.scope,
                b.byte,
            ))
        });
        let mut bindings: Vec<crate::domain::facts::Binding> = Vec::new();
        for raw in &self.bindings {
            if raw.type_name.is_empty() {
                continue;
            }
            let scope = scope_of(raw.position);
            if raw.ret && scope.is_none() {
                continue;
            }
            bindings.push(crate::domain::facts::Binding {
                scope,
                name: raw.name.clone().into(),
                type_name: if raw.call {
                    format!("{}()", raw.type_name).into()
                } else {
                    raw.type_name.clone().into()
                },
                line: if raw.ret {
                    scope.map_or(0, |s| symbols[s as usize].line)
                } else {
                    self.line_at(raw.position)
                },
                visibility: None,
                value_byte: if raw.ret {
                    NO_BYTE
                } else {
                    u32::try_from(raw.position).unwrap_or(NO_BYTE)
                },
                declared: raw.declared,
            });
        }
        bindings.sort_by(|a, b| {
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
        bindings.dedup();
        let mut raw_fields: Vec<&RawField> = self.fields.iter().collect();
        raw_fields.sort_by_key(|field| field.position);
        let mut grouped: Vec<Fields> = Vec::new();
        for field in raw_fields {
            let Some(mut owner) = scope_of(field.position) else {
                continue;
            };
            while !kinds[owner as usize].is_type() {
                match parents[owner as usize] {
                    Some(parent) => owner = u32::try_from(parent).unwrap_or(u32::MAX),
                    None => break,
                }
            }
            if !kinds[owner as usize].is_type() {
                continue;
            }
            match grouped.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(FieldName::Text(field.name.clone()));
                    group.types.push(field.type_name.clone());
                }
                None => grouped.push(Fields {
                    owner,
                    names: vec![FieldName::Text(field.name.clone())],
                    types: vec![field.type_name.clone()],
                }),
            }
        }
        let mut imports = std::mem::take(&mut self.imports);
        imports.sort_by(|a, b| {
            (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
                b.line,
                &b.spec,
                &b.names,
                &b.alias,
                b.reexport,
                b.type_only,
            ))
        });
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .map(|env| EnvRead {
                name: env.name.clone(),
                scope: scope_of(env.byte),
                line: self.line_at(env.byte),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                package: self.package,
                symbols,
                imports,
                refs,
                bindings,
                fields: grouped,
                envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

/// JVM import statements (Java, Kotlin, Scala, Groovy), mirroring the Java pack.
fn jvm_import(statement: &str, line: u32) -> Vec<Import> {
    let text = statement
        .trim()
        .trim_start_matches("import")
        .trim()
        .trim_end_matches(';')
        .trim();
    let mut depth = 0;
    let mut start = 0;
    let mut parts = Vec::new();
    for (index, ch) in text.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
        .into_iter()
        .flat_map(|part| jvm_import_path(part.trim(), line))
        .collect()
}

fn jvm_import_path(text: &str, line: u32) -> Vec<Import> {
    let (is_static, text) = match text.strip_prefix("static ") {
        Some(rest) => (true, rest.trim()),
        None => (false, text),
    };
    let one = |path: &str, alias: Option<&str>| -> Option<Import> {
        let path: String = path.split_whitespace().collect();
        let (spec, name) = path.rsplit_once('.')?;
        let name = if name == "_" { "*" } else { name };
        Some(Import {
            spec: if is_static {
                format!("static:{spec}").into()
            } else {
                spec.into()
            },
            alias: alias
                .map(str::to_owned)
                .filter(|alias| alias != "_")
                .map(Name::from),
            names: vec![name.into()],
            line,
            reexport: false,
            type_only: false,
        })
    };
    if let Some((base, selectors)) = text.split_once('{') {
        let base = base.trim().trim_end_matches('.');
        return selectors
            .trim_end_matches('}')
            .split(',')
            .filter_map(|selector| {
                let (name, alias) = match selector
                    .split_once("=>")
                    .or_else(|| selector.split_once(" as "))
                {
                    Some((name, alias)) => (name.trim(), Some(alias.trim())),
                    None => (selector.trim(), None),
                };
                one(&format!("{base}.{name}"), alias)
            })
            .collect();
    }
    let (path, alias) = match text.split_once(" as ") {
        Some((path, alias)) => (path, Some(alias.trim())),
        None => (text, None),
    };
    one(path, alias).into_iter().collect()
}

#[cfg(all(test, feature = "lang-kotlin"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Kotlin file:
    /// grammar pack plus the SQL post-parse, before the shared tails both
    /// paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Kotlin, path, Some(source))
                .expect("Kotlin pack");
        let post_parse = [crate::extract::sql::post_parse as engine::PostParse];
        let mut parsed = engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        );
        crate::extract::lang::kotlin::receiver_lambda_bindings(source, &mut parsed.facts);
        parsed
    }

    /// The grammar reads `load<Row>(id)` as the comparison `load < Row > (id)`. Facts of such lines
    /// are left out on both sides; `generic_calls_are_calls` checks them.
    fn without_generic_calls(source: &[u8], parsed: &mut Parsed) {
        let text = String::from_utf8_lossy(source);
        let generic: Vec<bool> = text
            .lines()
            .map(|line| {
                line.match_indices('>').any(|(at, _)| {
                    if !line[at + 1..].trim_start().starts_with(['(', '{']) {
                        return false;
                    }
                    line[..at].rfind('<').is_some_and(|open| {
                        line[..open].ends_with(|last: char| last.is_alphanumeric() || last == '_')
                    })
                })
            })
            .collect();
        let kept = |line: u32| {
            !generic
                .get((line as usize).wrapping_sub(1))
                .copied()
                .unwrap_or(false)
        };
        parsed.facts.refs.retain(|reference| kept(reference.line));
        parsed.facts.bindings.retain(|binding| kept(binding.line));
    }

    /// The grammar takes `@Mark(1)` in front of a declaration for an expression of its own, so the
    /// declaration starts later there and loses its comment;
    /// `annotations_belong_to_their_declaration` checks that.
    fn with_annotations(source: &[u8], fast: &Parsed, engine: &mut Parsed) {
        let marked = |byte: u32| source.get(byte as usize) == Some(&b'@');
        // What the declaration states starts at its annotation, too.
        if fast.facts.bindings.len() == engine.facts.bindings.len() {
            for (known, binding) in fast.facts.bindings.iter().zip(&mut engine.facts.bindings) {
                let moved = known.line < binding.line
                    && (&known.name, &known.type_name, known.scope)
                        == (&binding.name, &binding.type_name, binding.scope);
                let result = known.value_byte == binding.value_byte
                    && known
                        .scope
                        .is_some_and(|scope| fast.facts.symbols[scope as usize].line == known.line);
                if moved && (result || marked(known.value_byte)) {
                    *binding = known.clone();
                }
            }
        }
        for known in &fast.facts.refs {
            let annotated = known.scope.is_some_and(|scope| {
                let start = fast.spans[scope as usize].0;
                start <= known.byte as usize && marked(start as u32)
            });
            if !annotated {
                continue;
            }
            for reference in &mut engine.facts.refs {
                if (known.byte, known.kind, &known.name)
                    == (reference.byte, reference.kind, &reference.name)
                {
                    reference.scope = known.scope;
                }
            }
        }
        let (known, symbols) = (&fast.facts.symbols, &mut engine.facts.symbols);
        if known.len() != symbols.len() {
            return;
        }
        for (index, (fast_symbol, symbol)) in known.iter().zip(symbols.iter_mut()).enumerate() {
            if fast_symbol.line < symbol.line
                && fast_symbol.name == symbol.name
                && fast_symbol.end_line == symbol.end_line
            {
                *symbol = fast_symbol.clone();
                if let (Some(span), Some(whole)) =
                    (engine.spans.get_mut(index), fast.spans.get(index))
                {
                    *span = *whole;
                }
            }
        }
    }

    #[test]
    fn annotations_belong_to_their_declaration() {
        let (pack, _, _) = crate::extract::lang::lookup_for_source(FileType::Kotlin, "a.kt", None)
            .expect("Kotlin pack");
        let source = "/** Reads. */\n@OptIn(Inner::class)\npublic fun read(): Row = row\n";
        let parsed = super::extract("a.kt", source.as_bytes(), false, true, &pack.hooks)
            .expect("a parsed file");
        let symbol = &parsed.facts.symbols[0];
        assert_eq!((symbol.line, symbol.doc.as_ref()), (2, "Reads."));
    }

    #[test]
    fn generic_calls_are_calls() {
        let (pack, _, _) = crate::extract::lang::lookup_for_source(FileType::Kotlin, "a.kt", None)
            .expect("Kotlin pack");
        let source =
            "fun f() { val row = load<Row>(id); store.get<Row>(key); if (a < b && c > (d)) { } }";
        let parsed = super::extract("a.kt", source.as_bytes(), false, true, &pack.hooks)
            .expect("a parsed file");
        let calls: Vec<(&str, Option<&str>)> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == crate::domain::facts::RefKind::Call)
            .map(|reference| (reference.name.as_ref(), reference.qualifier.as_deref()))
            .collect();
        assert_eq!(calls, [("get", Some("store")), ("load", None)]);
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Kotlin, path, Some(source))
                .expect("Kotlin pack");
        let Some(mut fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let mut engine = engine_parsed(path, source);
        without_generic_calls(source, &mut fast);
        // `val order = Comparator<Row> { .. }` calls something, too.
        fast.facts.bindings.retain(|binding| {
            let text = source
                .get(binding.value_byte as usize..)
                .unwrap_or_default();
            let value = text.iter().position(|&byte| byte == b'=');
            let call = format!("{}<", binding.type_name.trim_end_matches("()"));
            !value.is_some_and(|at| {
                text[at + 1..]
                    .trim_ascii_start()
                    .starts_with(call.as_bytes())
            }) || engine.facts.bindings.contains(binding)
        });
        without_generic_calls(source, &mut engine);
        with_annotations(source, &fast, &mut engine);
        // `java.lang.Target::class` names no type `java`.
        engine.facts.refs.retain(|reference| {
            let path = source
                .get(reference.byte as usize..)
                .unwrap_or_default()
                .split(|byte| !byte.is_ascii_alphanumeric() && !b"._".contains(byte))
                .next()
                .unwrap_or_default();
            let after = reference.byte as usize + path.len();
            reference.kind != RefKind::Type
                || path.iter().filter(|&&byte| byte == b'.').count() < 2
                || !source[after..].starts_with(b"::")
                || fast.facts.refs.contains(reference)
        });
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
        (
            "forms.kt",
            "package a.b\n\nimport a.c.Row as R\n\nenum class Kind(val size: Int) {\n    BIG(1) { override fun run() = 1\n    }, SMALL(2);\n\n    abstract fun run(): Int\n    companion object {\n        val first: Kind = BIG\n    }\n}\n\nclass Store(\n    private val rows: List<Row>,\n    vararg names: String,\n) : Base<Row>(rows), Face {\n    var size: Int = 0\n        private set\n    val last: Row?\n        get() = rows.lastOrNull()\n    val lazy by lazy { Row() }\n\n    constructor(row: Row) : this(listOf(row)) {\n        size = 1\n    }\n\n    init {\n        require(size >= 0) { \"negative\" }\n    }\n\n    suspend fun load(id: Int = size + 1, on: suspend Scope.(Row) -> Unit = {}): Row? {\n        val (a, b) = pair(id)\n        for ((index, row: Row) in rows.withIndex()) {\n            if (row == last && index !in 1..3) continue else on(row)\n        }\n        loop@ while (true) {\n            break@loop\n        }\n        do { size++ } while (size < limit)\n        val kind = when (val found = find(id)) {\n            is Row -> found.kind\n            in 1..3, null -> { Kind.BIG }\n            !in rows -> throw Missing(id)\n            else -> return null\n        }\n        val text = try { read(a) } catch (e: IOException) { \"no $a ${b.name}\" } finally { close() }\n        val made = object : Listener(1), Other {\n            override fun on(event: Event) = Unit\n        }\n        val add = fun(x: Int, y: Int): Int { return x + y }\n        rows.map { it.name }.filter { name: String -> name != text }.forEach(::println)\n        store[id, 1] = -value as Int\n        val best = first ?: second?.third ?: Row::class.java\n        listOf(1, 2) to made\n        return rows.firstOrNull { row -> row.id == id }!!.copy(size = 2, names = arrayOf(a))\n            .also { made.on(it) }\n    }\n}\n\nfun <T : Any> List<T>.second(): T where T : Face = this[1]\n\ntypealias Handler = (Row, name: String) -> Unit\n",
        ),
        (
            "a.kt",
            "class A : Holder.Base<Int>(1), k.q.Far(), Near.Face<A>, Plain, Own<A>(), Wide.Face<A> by b\n",
        ),
        (
            "x.kt",
            "package com.example.app\n\nimport com.example.lib.Thing\nimport com.example.lib.*\n\nclass Greeter(val name: String, var count: Int = 0) : Base(name) {\n    fun greet(times: Int): String = \"hi\"\n    val label: String\n        get() = name\n}\n",
        ),
        (
            "x.kt",
            "interface Shape {\n fun area(): Double\n}\n\nenum class Color { RED, GREEN, BLUE }\n\nobject Registry {\n val entries: Int = 0\n}\n",
        ),
        (
            "x.kt",
            "const val MAX: Int = 10\nval top: String = \"x\"\nvar counter: Int = 0\ntypealias Handler = (Int) -> Unit\nfun main() { println(counter) }\n",
        ),
        (
            "x.kt",
            "fun run() {\n    val a = compute(1, 2)\n    val b = obj.method(\"x\") { it + 1 }\n    val c = !ready\n    val r = String::length\n    val v = compute(a, b)\n}\n",
        ),
        (
            "x.kt",
            "fun load() { val home = System.getenv(\"HOME\") }\n",
        ),
        (
            "x.kt",
            "class Outer {\n    fun outer() {\n        fun inner(x: Int): Int = x + 1\n        val y = inner(2)\n    }\n}\n",
        ),
        (
            "x.kt",
            "fun f() { val a = x::length; val b = String::length; sink(x::foo) }\nfun sink(f: Any) {}\n",
        ),
        (
            "x.kt",
            "fun f() { val a = id<Int>(3); val b = obj.m<Int>(4); val c = id(3) { 4 }; val d = obj.m { 5 } }\nfun id(x: Int) {}\n",
        ),
        (
            "x.kt",
            "fun f() { a.b.c(1); A.b.c(2); val z = a.b.c; val w = A.b }\n",
        ),
        (
            "x.kt",
            "fun f() { g(a1 + b1, a2 - b2, a3 * b3, a4 / b4, a5 % b5, a6 == b6, a7 != b7, a8 < b8, a9 > b9, a10 <= b10, a11 >= b11, a12 && b12, a13 || b13, a14..b14, a15 ?: b15, a16 is B16, a17 in b17, a18 as B18, a19 !in b19) }\n",
        ),
        (
            "x.kt",
            "enum class E(val x: Int) {\n A(1), B(2) {\n fun f() {}\n }, C;\n fun g() {}\n}\n",
        ),
        ("x.kt", "fun f(): Int = 42\nfun g() = compute(\n1)\n"),
        (
            "x.kt",
            "class Foo(\n val x: Int,\n var y: String = \"s\"\n)\n",
        ),
        (
            "x.kt",
            "fun f() { val s = \"hi ${compute(1)} and $name end\"; val t = \"\"\"raw ${a + b}\"\"\" }\n",
        ),
        (
            "x.kt",
            "fun f() { val a = -neg(1); val b = !not(2); val c = +pos(3) }\n",
        ),
        ("x.kt", "fun f() { a shl b; x to y }\n"),
        (
            "x.kt",
            "fun f(x: Int): Int = when (x) {\n 1 -> compute(1)\n else -> 2\n}\n",
        ),
        (
            "x.kt",
            "fun f() { val (a, b) = pair(); for ((x, y) in items) { sink(x) } }\n",
        ),
        (
            "x.kt",
            "class A {\n companion object Factory {\n fun make() {}\n }\n}\n",
        ),
        ("x.kt", "sealed class S\nclass Sub : S()\n"),
        (
            "x.kt",
            "@file:JvmName(\"X\")\npackage p\n\n@Test\nfun t() { check(1) }\n@Suppress(\"x\")\nfun s() {}\n",
        ),
        (
            "x.kt",
            "fun f(a: List<Int>, b: Map<String, Pair<Int, String>>): Pair<Int, String>? { val c: Array<out Number> = x; return a as Pair<Int, String> }\n",
        ),
        ("x.kt", "fun f(): Int { return x }\n"),
        ("x.kt", "fun f() { if (a) throw E() }\n"),
        ("x.kt", "class A : Iface by impl, Other() { }\n"),
        (
            "x.kt",
            "class A {\n constructor(x: Int) : this() { compute(x) }\n}\n",
        ),
        (
            "x.kt",
            "fun f() { val g = { x: Int, y -> x + y }; items.forEach { it + 1 } }\n",
        ),
        ("x.kt", "fun f() { for (x: Int in xs) { sink(x) } }\n"),
        ("x.kt", "class A { fun f() {}\n fun g() {}\n}\n"),
        ("x.kt", "class A {}\nobject O { }\ninterface I {}\n"),
        (
            "x.kt",
            "fun f(a: List<Int>, b: MyType): MyRet { val d: Array<out Number> = x; return a as MyCast }\n",
        ),
        ("x.kt", "class A {\n val x: Int\n get() = compute(1)\n}\n"),
        (
            "x.kt",
            "fun f() {\n val g = fun(x: Int): Int { return x }\n val o = object : Iface {\n override fun m() { compute2() }\n }\n}\n",
        ),
        (
            "x.kt",
            "fun String.shout(): String { return this }\nfun <T> T.id2(): T { return this }\n",
        ),
        (
            "x.kt",
            "class A {\n var x: Int = 0\n set(v: Int) { field = v }\n}\n",
        ),
        (
            "x.kt",
            "class Box<T : Comparable<T>>(val v: T?) {\n fun get(): T? = v\n}\n",
        ),
        (
            "x.kt",
            "class Outer {\n class Inner {\n fun f() {}\n }\n object Obj {\n fun g() {}\n }\n}\n",
        ),
        (
            "x.kt",
            "data class P(val x: Int) {\n init { require(x > 0) }\n}\n",
        ),
        (
            "x.kt",
            "fun f() { val a = list[0]; val b = a?.length ?: 0; ++count; count++ }\n",
        ),
        (
            "x.kt",
            "fun f(name: String) { val s = \"hi $name ${name.length} end\" }\n",
        ),
        ("x.kt", ""),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.kt", "fun f() {\n foo\n ()\n}\n"),
        ("x.kt", "fun f() { val s = \"open\n}\n"),
        ("x.kt", "val x = 1 val y = 2\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes())? {
                true => {}
                false => return Err(format!("skim bailed on matching fixture:\n{source}")),
            }
        }
        for (path, source) in BAIL_FIXTURES {
            if check(path, source.as_bytes())? {
                return Err(format!("skim completed on bail fixture:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.`$@:", check)
    }

    const KOTLINPOET_ROOT: &str = ".cache/corpus-snapshots/d64a295720a78e668971b183b6994adb1c1ac1a4ad6fbfd7dbf2dcc8e6862b46/source/source";

    fn corpus_kotlin_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "kt") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(KOTLINPOET_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_kotlin_files();
        if files.is_empty() {
            return Err(format!("no Kotlin corpus files under {KOTLINPOET_ROOT}"));
        }
        let (mut identical, mut rejected) = (0usize, 0usize);
        for path in files.iter().take(limit) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source) {
                Ok(true) => identical += 1,
                Ok(false) => return Err(format!("given up: {display}")),
                Err(diff) if diff.starts_with("coverage: fast Complete != engine ParseErrors") => {
                    rejected += 1;
                }
                Err(diff) => return Err(format!("{display}: {diff}")),
            }
        }
        eprintln!("corpus identical={identical} rejected by the grammar={rejected}");
        Ok(())
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        corpus_matches(48)
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("kt", check);
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        corpus_matches(usize::MAX)
    }
}
