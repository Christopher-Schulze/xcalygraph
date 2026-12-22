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

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

type Bail<T> = Result<T, ()>;

/// Extracts Kotlin facts without a syntax tree, or returns `None` (bail) for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    _capture_sql: bool,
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
    let toks: Vec<Token> = Lexer::new_kt(source).collect();
    if toks.iter().any(|token| token.bad) {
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
        no_field_bodies: Vec::new(),
        in_when: false,
    };
    if skim.parse_file().is_err() {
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
    if !stack.is_empty() {
        return false;
    }
    // Newline placements and dotted numbers, over adjacent significant pairs.
    let mut line_starts: Vec<usize> = vec![0];
    for (index, &byte) in text.as_bytes().iter().enumerate() {
        if byte == b'\n' {
            line_starts.push(index + 1);
        }
    }
    let line_at = |byte: usize| line_starts.partition_point(|&start| start <= byte) as u32;
    for pair in sig.windows(2) {
        let prev = &toks[pair[0]];
        let next = &toks[pair[1]];
        let gap = next.line > line_at(prev.end.saturating_sub(1).max(prev.start) as usize);
        let prev_is_atom = matches!(prev.kind, Tok::Word | Tok::Number | Tok::Str | Tok::Rune)
            || matches!(text.as_bytes().get(prev.start as usize), Some(b')' | b']'));
        if gap
            && next.kind == Tok::Punct
            && text.as_bytes().get(next.start as usize) == Some(&b'(')
            && prev_is_atom
            && !(prev.kind == Tok::Word
                && matches!(
                    slice(prev),
                    "if" | "for" | "while" | "when" | "catch" | "synchronized" | "fun"
                ))
        {
            return false;
        }
        if next.kind == Tok::Number
            && prev.kind == Tok::Punct
            && text.as_bytes().get(prev.start as usize) == Some(&b'.')
        {
            return false;
        }
    }
    for triple in sig.windows(3) {
        let num = &toks[triple[0]];
        let dot = &toks[triple[1]];
        let word = &toks[triple[2]];
        if num.kind == Tok::Number
            && dot.kind == Tok::Punct
            && text.as_bytes().get(dot.start as usize) == Some(&b'.')
            && word.kind == Tok::Word
            && slice(num)
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'_')
        {
            return false;
        }
    }
    true
}

/// A Kotlin number literal: hex `0x`, binary `0b`, or decimal with single
/// underscores between digits, an optional fraction and exponent, and an
/// `f`/`F`/`l`/`L` suffix.
fn kotlin_number_valid(text: &str) -> bool {
    let digits_ok = |part: &[u8], radix: u32| -> bool {
        !part.is_empty()
            && !part.starts_with(b"_")
            && !part.ends_with(b"_")
            && !part.windows(2).any(|pair| pair == b"__")
            && part.iter().all(|&byte| (byte as char).is_digit(radix))
    };
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        let hex = hex.strip_suffix(['l', 'L']).unwrap_or(hex);
        return digits_ok(hex.as_bytes(), 16);
    }
    if let Some(bin) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
        let bin = bin.strip_suffix(['l', 'L']).unwrap_or(bin);
        return digits_ok(bin.as_bytes(), 2);
    }
    let body = text.strip_suffix(['f', 'F', 'l', 'L']).unwrap_or(text);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(at) => (
            &body[..at],
            Some(
                body[at + 1..]
                    .strip_prefix(['+', '-'])
                    .unwrap_or(&body[at + 1..]),
            ),
        ),
        None => (body, None),
    };
    if let Some(exponent) = exponent
        && !digits_ok(exponent.as_bytes(), 10)
    {
        return false;
    }
    match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            digits_ok(whole.as_bytes(), 10) && digits_ok(fraction.as_bytes(), 10)
        }
        None => digits_ok(mantissa.as_bytes(), 10),
    }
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
    /// Per open class body: a `;` before the first member turns the grammar
    /// body into an enum body, which captures no fields.
    no_field_bodies: Vec<bool>,
    /// Inside a `when` body: `->` separates entries there and nowhere else.
    in_when: bool,
}

struct RawEnv {
    byte: usize,
    name: String,
}

/// Declaration contexts that change symbol and field capture.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    File,
    ClassBody,
    Block,
    When,
}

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
    "companion",
    "const",
    "lateinit",
    "external",
    "operator",
    "infix",
    "tailrec",
    "suspend",
    "inline",
    "expect",
    "actual",
];

/// Modifiers that may also be plain identifiers (soft keywords).
const SOFT_MODIFIERS: &[&str] = &[
    "external", "operator", "infix", "tailrec", "suspend", "inline",
];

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

/// Words that spell literal or reference atoms rather than `identifier` nodes.
fn is_atom_word(text: &str) -> bool {
    matches!(text, "true" | "false" | "null" | "this" | "super")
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

    /// Two-byte operator at `index` (adjacent punctuation tokens).
    fn op2(&self, index: usize) -> Option<&'static str> {
        if index + 1 >= self.sig.len() || self.tok(index).kind != Tok::Punct {
            return None;
        }
        if self.end_of(index) != self.byte_of(index + 1) || self.tok(index + 1).kind != Tok::Punct {
            return None;
        }
        let pair = (
            self.text.as_bytes().get(self.byte_of(index)).copied(),
            self.text.as_bytes().get(self.byte_of(index + 1)).copied(),
        );
        Some(match pair {
            (Some(b'-'), Some(b'>')) => "->",
            (Some(b':'), Some(b':')) => "::",
            (Some(b'?'), Some(b'.')) => "?.",
            (Some(b'.'), Some(b'.')) => "..",
            (Some(b'='), Some(b'=')) => "==",
            (Some(b'!'), Some(b'=')) => "!=",
            (Some(b'<'), Some(b'=')) => "<=",
            (Some(b'>'), Some(b'=')) => ">=",
            (Some(b'&'), Some(b'&')) => "&&",
            (Some(b'|'), Some(b'|')) => "||",
            (Some(b'+'), Some(b'=')) => "+=",
            (Some(b'-'), Some(b'=')) => "-=",
            (Some(b'*'), Some(b'=')) => "*=",
            (Some(b'/'), Some(b'=')) => "/=",
            (Some(b'%'), Some(b'=')) => "%=",
            (Some(b'+'), Some(b'+')) => "++",
            (Some(b'-'), Some(b'-')) => "--",
            (Some(b'!'), Some(b'!')) => "!!",
            (Some(b'?'), Some(b':')) => "?:",
            _ => return None,
        })
    }

    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    /// Qualifier text for a navigation target starting at `atom`: the target
    /// source including adjacent unary prefixes (`-n` in `-n.eg(1)`).
    fn qualifier_text(&self, atom: usize, dot_idx: usize) -> String {
        let mut qstart = atom;
        while qstart >= 1 {
            let p = qstart - 1;
            if self.tok(p).kind != Tok::Punct
                || !matches!(
                    self.text.as_bytes().get(self.byte_of(p)).copied(),
                    Some(b'-' | b'+' | b'!')
                )
                || self.end_of(p) != self.byte_of(qstart)
            {
                break;
            }
            let unary = p == 0 || {
                let before = p - 1;
                match self.tok(before).kind {
                    Tok::Word => {
                        is_keyword(self.text_of(before)) && !is_atom_word(self.text_of(before))
                    }
                    Tok::Number | Tok::Rune | Tok::Str => false,
                    Tok::Punct => !matches!(
                        self.text.as_bytes().get(self.byte_of(before)).copied(),
                        Some(b')' | b']' | b'}')
                    ),
                    _ => true,
                }
            };
            if !unary {
                break;
            }
            qstart = p;
        }
        facts::clip_space(
            self.text
                .get(self.byte_of(qstart)..self.byte_of(dot_idx))
                .unwrap_or_default(),
            facts::QUALIFIER_TEXT_BUDGET,
        )
    }

    fn emit_ref(&mut self, kind: RefKind, name_index: usize, qualifier: Option<String>, arity: u8) {
        let byte = self.byte_of(name_index);
        let name = self.text_of(name_index).to_owned();
        let entry = self.refs.entry(byte).or_insert(RawRef {
            kind,
            name: name.clone(),
            qualifier: qualifier.clone(),
            arity,
        });
        if Self::priority(kind) >= Self::priority(entry.kind) {
            entry.kind = kind;
            entry.name = name;
            entry.qualifier = qualifier;
            entry.arity = arity;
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
            comments.push(super::strip_comment(text));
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

    fn parse_file(&mut self) -> Bail<()> {
        // File annotations, then the package header, then imports, then
        // declarations, mirroring the grammar's source_file shape.
        let mut index = 0;
        self.pos = 0;
        // Only `@file:` annotations belong to the file itself; others open a declaration.
        while self.punct_is(self.pos, b'@')
            && self.word_is(self.pos + 1, "file")
            && self.punct_is(self.pos + 2, b':')
            && !self.op2_is(self.pos + 2, "::")
        {
            self.pos = self.skip_one_annotation(self.pos)?;
            index = self.pos;
        }
        if index > 0 && index < self.sig.len() && !self.gap_before(index) {
            // A file annotation must end the line (`@file:X package p`).
            return Err(());
        }
        if self.word_is(index, "package") {
            self.pos = index + 1;
            let first = self.pos;
            loop {
                if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                    return Err(());
                }
                self.pos += 1;
                if self.punct_is(self.pos, b'.') && !self.op2_is(self.pos, "..") {
                    self.pos += 1;
                    continue;
                }
                break;
            }
            let last = self.pos - 1;
            self.package = Some(self.text[self.byte_of(first)..self.end_of(last)].to_owned());
        }
        while self.word_is(self.pos, "import") {
            self.parse_import()?;
        }
        if self.pos > 0 && self.pos < self.sig.len() && !self.gap_before(self.pos) {
            return Err(());
        }
        let mut seen_decl = false;
        while self.pos < self.sig.len() {
            if self.punct_is(self.pos, b';') {
                if !seen_decl {
                    return Err(());
                }
                self.pos += 1;
                continue;
            }
            if self.word_is(self.pos, "import") {
                return Err(());
            }
            seen_decl = true;
            self.stmt(Ctx::File)?;
            if self.pos < self.sig.len()
                && !self.punct_is(self.pos, b';')
                && !self.gap_before(self.pos)
            {
                return Err(());
            }
        }
        Ok(())
    }

    fn op2_is(&self, index: usize, op: &str) -> bool {
        self.op2(index) == Some(op)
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
                Tok::Punct if self.punct_is(self.pos, b'.') && !self.op2_is(self.pos, "..") => {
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
}

/// Scan contexts for `scan_expr` stop rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanCtx {
    /// A statement: stops at a newline end, an unmatched `}`, or `;`.
    Stmt,
    /// Call arguments: stops at a top-level `,` or the closing `)`.
    Args,
    /// Grouping or header parentheses: stops at the unmatched closer.
    Gen,
    /// A delegation expression after `by`: stops at `,`, `{`, or newline end.
    DelegateBy,
}

#[derive(Default, Clone, Copy)]
struct ModInfo {
    is_const: bool,
    is_enum: bool,
    is_companion: bool,
}

impl<'a> Skim<'a> {
    /// Consumes annotations at `index`, emitting a type reference for each
    /// annotation name (its first identifier) and scanning any arguments.
    fn skip_annotations(&mut self, mut index: usize) -> Bail<usize> {
        while self.punct_is(index, b'@') {
            index = self.skip_one_annotation(index)?;
        }
        Ok(index)
    }

    /// One `@[use-site:]name[(args)]` annotation at `index`.
    fn skip_one_annotation(&mut self, mut index: usize) -> Bail<usize> {
        index += 1;
        if index < self.sig.len()
            && self.tok(index).kind == Tok::Word
            && matches!(
                self.text_of(index),
                "file"
                    | "property"
                    | "field"
                    | "getter"
                    | "setter"
                    | "receiver"
                    | "param"
                    | "setparam"
                    | "delegate"
            )
            && self.punct_is(index + 1, b':')
            && !self.op2_is(index + 1, "::")
        {
            index += 2;
        }
        if index >= self.sig.len() || self.tok(index).kind != Tok::Word {
            return Err(());
        }
        self.emit_ref(RefKind::Type, index, None, NO_ARITY);
        index += 1;
        while self.punct_is(index, b'.')
            && !self.op2_is(index, "..")
            && index + 1 < self.sig.len()
            && self.tok(index + 1).kind == Tok::Word
        {
            index += 2;
        }
        if self.punct_is(index, b'(') {
            index = self.scan_paren_args(index)?;
        }
        Ok(index)
    }

    /// Pure lookahead over annotations and modifiers: end index, modifier
    /// info, and whether only soft modifiers precede the following token
    /// across a newline (then it is an expression, not a declaration).
    fn modifiers_end(&self, mut index: usize) -> Option<(usize, ModInfo, bool)> {
        let mut info = ModInfo::default();
        let mut only_soft = true;
        let mut saw_soft = false;
        loop {
            if self.punct_is(index, b'@') {
                only_soft = false;
                index += 1;
                if index < self.sig.len()
                    && self.tok(index).kind == Tok::Word
                    && self.punct_is(index + 1, b':')
                    && !self.op2_is(index + 1, "::")
                {
                    index += 2;
                }
                if index >= self.sig.len() || self.tok(index).kind != Tok::Word {
                    return None;
                }
                index += 1;
                while self.punct_is(index, b'.')
                    && !self.op2_is(index, "..")
                    && index + 1 < self.sig.len()
                    && self.tok(index + 1).kind == Tok::Word
                {
                    index += 2;
                }
                if self.punct_is(index, b'(') {
                    index = self.balance_end(index)?;
                }
                continue;
            }
            if index < self.sig.len() && self.tok(index).kind == Tok::Word {
                let text = self.text_of(index);
                if MODIFIERS.contains(&text) {
                    match text {
                        "const" => info.is_const = true,
                        "enum" => info.is_enum = true,
                        "companion" => info.is_companion = true,
                        _ => {}
                    }
                    if SOFT_MODIFIERS.contains(&text) {
                        saw_soft = true;
                    } else {
                        only_soft = false;
                    }
                    index += 1;
                    continue;
                }
            }
            break;
        }
        let soft_gap = only_soft && saw_soft && index > 0 && self.gap_before(index);
        Some((index, info, soft_gap))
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

    /// Whether a declaration starts at `index` under `ctx`.
    fn decl_at(&self, index: usize, ctx: Ctx) -> bool {
        let Some((end, _info, soft_gap)) = self.modifiers_end(index) else {
            return false;
        };
        if soft_gap {
            return false;
        }
        if ctx == Ctx::ClassBody && self.word_is(end, "constructor") {
            return true;
        }
        if end >= self.sig.len() || self.tok(end).kind != Tok::Word {
            return false;
        }
        match self.text_of(end) {
            "class" | "interface" | "object" | "val" | "var" | "typealias" => true,
            "fun" => self.fun_decl_shape(end),
            _ => false,
        }
    }

    /// `fun` at `index` is a declaration when a name (after optional type
    /// parameters and an optional receiver) precedes the parameter list.
    fn fun_decl_shape(&self, index: usize) -> bool {
        let mut cursor = index + 1;
        if self.punct_is(cursor, b'<') {
            let Some(after) = self.balance_end(cursor) else {
                return false;
            };
            cursor = after;
        }
        // Receiver: a type path ending at the dot before the name.
        let after_receiver = (|| {
            let mut probe = cursor;
            if probe >= self.sig.len() || self.tok(probe).kind != Tok::Word {
                return None;
            }
            probe += 1;
            loop {
                if self.punct_is(probe, b'<') {
                    probe = self.balance_end(probe)?;
                }
                if self.punct_is(probe, b'.')
                    && !self.op2_is(probe, "..")
                    && probe + 1 < self.sig.len()
                    && self.tok(probe + 1).kind == Tok::Word
                {
                    let name_at = probe + 1;
                    let mut after = name_at + 1;
                    if self.punct_is(after, b'<') {
                        after = self.balance_end(after)?;
                    }
                    if self.punct_is(after, b'(') {
                        return Some(name_at);
                    }
                    probe += 2;
                    continue;
                }
                return None;
            }
        })();
        let name = after_receiver.unwrap_or(cursor);
        if name >= self.sig.len() || self.tok(name).kind != Tok::Word {
            return false;
        }
        let mut next = name + 1;
        if self.punct_is(next, b'<') {
            let Some(after) = self.balance_end(next) else {
                return false;
            };
            next = after;
        }
        self.punct_is(next, b'(')
    }

    fn stmt(&mut self, ctx: Ctx) -> Bail<()> {
        if self.decl_at(self.pos, ctx) {
            return self.parse_decl(ctx);
        }
        if ctx != Ctx::Block && self.punct_is(self.pos, b'{') {
            // A bare block is not a declaration or member.
            return Err(());
        }
        let init_ok = ctx == Ctx::ClassBody
            && self.word_is(self.pos, "init")
            && self.punct_is(self.pos + 1, b'{');
        if ctx != Ctx::Block && ctx != Ctx::When && !init_ok {
            let companion_obj = self.word_is(self.pos, "companion")
                && self.pos + 1 < self.sig.len()
                && self.tok(self.pos + 1).kind == Tok::Word
                && self.word_is(self.pos + 1, "object");
            if !companion_obj && self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
                // Only declarations and members live at file/class level;
                // a bare word-led statement there is a grammar error.
                return Err(());
            }
        }
        self.scan_expr(ScanCtx::Stmt)
    }

    /// Statements until the unmatched `}` (not consumed). In a class body,
    /// members must start on a new line after the previous member ends.
    fn parse_statements(&mut self, ctx: Ctx) -> Bail<()> {
        if ctx == Ctx::ClassBody {
            self.no_field_bodies.push(false);
        }
        let mut last_end: Option<usize> = None;
        let mut last_was_semi = false;
        loop {
            if self.pos >= self.sig.len() {
                return Err(());
            }
            if self.punct_is(self.pos, b'}') {
                if ctx == Ctx::ClassBody
                    && let Some(end) = last_end
                    && self.tok(self.pos).line == self.line_at(end.saturating_sub(1))
                {
                    return Err(());
                }
                if ctx == Ctx::ClassBody {
                    self.no_field_bodies.pop();
                }
                return Ok(());
            }
            if self.punct_is(self.pos, b';') {
                if last_was_semi {
                    // Two separators in a row are a grammar error.
                    return Err(());
                }
                last_was_semi = true;
                if matches!(ctx, Ctx::Block | Ctx::When) && last_end.is_none() {
                    // A leading `;` in a block is a grammar error.
                    return Err(());
                }
                if ctx == Ctx::ClassBody
                    && let Some(end) = last_end
                    && self.tok(self.pos).line == self.line_at(end.saturating_sub(1))
                {
                    return Err(());
                }
                if ctx == Ctx::ClassBody
                    && last_end.is_none()
                    && let Some(top) = self.no_field_bodies.last_mut()
                {
                    *top = true;
                }
                self.pos += 1;
                continue;
            }
            self.stmt(ctx)?;
            last_was_semi = false;
            let end = self.end_of(self.pos - 1);
            last_end = Some(end);
            if self.pos < self.sig.len()
                && !self.punct_is(self.pos, b'}')
                && !self.punct_is(self.pos, b';')
                && !self.gap_before(self.pos)
            {
                return Err(());
            }
        }
    }

    /// A `{ ... }` block at `pos`: returns its opening byte and closing end.
    fn parse_block(&mut self, ctx: Ctx) -> Bail<(usize, usize)> {
        let start = self.byte_of(self.pos);
        let saved_when = self.in_when;
        self.in_when = ctx == Ctx::When;
        self.pos += 1;
        let statements = self.parse_statements(ctx);
        self.in_when = saved_when;
        statements?;
        let end = self.end_of(self.pos);
        self.pos += 1;
        Ok((start, end))
    }
}

/// A parsed type segment and the byte range of its source text.
struct TypeSeg {
    start: usize,
    end: usize,
    nullable: bool,
    function_type: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParamKind {
    Fun,
    Class,
    Accessor,
}

impl<'a> Skim<'a> {
    /// A type: a primary type plus any `->` function-type result.
    fn parse_type(&mut self) -> Bail<TypeSeg> {
        let mut seg = self.parse_type_primary()?;
        while self.op2_is(self.pos, "->") {
            self.pos += 2;
            let result = self.parse_type()?;
            seg = TypeSeg {
                function_type: true,
                nullable: result.nullable,
                end: result.end,
                ..seg
            };
        }
        Ok(seg)
    }

    fn parse_type_primary(&mut self) -> Bail<TypeSeg> {
        if self.pos >= self.sig.len() {
            return Err(());
        }
        let start_byte = self.byte_of(self.pos);
        if self.punct_is(self.pos, b'(') {
            // Function type parameters, optionally named.
            self.pos += 1;
            loop {
                if self.punct_is(self.pos, b')') {
                    self.pos += 1;
                    break;
                }
                let mut param_name: Option<usize> = None;
                if self.tok(self.pos).kind == Tok::Word
                    && self.punct_is(self.pos + 1, b':')
                    && !self.op2_is(self.pos + 1, "::")
                    && !self.op2_is(self.pos + 1, ":=")
                {
                    param_name = Some(self.pos);
                    self.pos += 2;
                }
                let seg = self.parse_type()?;
                if let Some(name_at) = param_name
                    && !seg.nullable
                    && !seg.function_type
                {
                    self.bindings.push(RawBinding {
                        position: self.byte_of(name_at),
                        name: self.text_of(name_at).to_owned(),
                        type_name: self.declared_or_pattern(&seg),
                        declared: true,
                        call: false,
                        ret: false,
                    });
                }
                if self.punct_is(self.pos, b',') {
                    self.pos += 1;
                    continue;
                }
                if self.punct_is(self.pos, b')') {
                    continue;
                }
                return Err(());
            }
            return Ok(TypeSeg {
                start: start_byte,
                end: self.end_of(self.pos - 1),
                nullable: false,
                function_type: true,
            });
        }
        if self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let first = self.pos;
        self.emit_ref(RefKind::Type, first, None, NO_ARITY);
        self.pos += 1;
        while self.punct_is(self.pos, b'.')
            && !self.op2_is(self.pos, "..")
            && self.pos + 1 < self.sig.len()
            && self.tok(self.pos + 1).kind == Tok::Word
        {
            self.pos += 2;
        }
        if self.punct_is(self.pos, b'(') {
            // Receiver function type: `String.(Int) -> Unit`.
            self.pos += 1;
            loop {
                if self.punct_is(self.pos, b')') {
                    self.pos += 1;
                    break;
                }
                self.parse_type()?;
                if self.punct_is(self.pos, b',') {
                    self.pos += 1;
                    continue;
                }
                if self.punct_is(self.pos, b')') {
                    continue;
                }
                return Err(());
            }
        }
        loop {
            if self.punct_is(self.pos, b'<') {
                self.parse_type_args()?;
            }
            let before_chain = self.pos;
            while self.punct_is(self.pos, b'.')
                && !self.op2_is(self.pos, "..")
                && self.pos + 1 < self.sig.len()
                && self.tok(self.pos + 1).kind == Tok::Word
            {
                self.pos += 2;
            }
            if self.pos == before_chain {
                break;
            }
        }
        let mut nullable = false;
        while self.punct_is(self.pos, b'?')
            && !self.op2_is(self.pos, "?.")
            && !self.op2_is(self.pos, "?:")
        {
            nullable = true;
            self.pos += 1;
        }
        Ok(TypeSeg {
            start: start_byte,
            end: self.end_of(self.pos - 1),
            nullable,
            function_type: false,
        })
    }

    /// Type arguments at `<`: returns the segment count.
    fn parse_type_args(&mut self) -> Bail<usize> {
        self.pos += 1;
        let mut count = 0;
        if self.punct_is(self.pos, b'>') {
            // An empty type argument list (`Comparable<>`) is a grammar error.
            return Err(());
        }
        loop {
            if self.punct_is(self.pos, b'*') {
                self.pos += 1;
            } else {
                if self.word_is(self.pos, "out") || self.word_is(self.pos, "in") {
                    self.pos += 1;
                }
                self.parse_type()?;
            }
            count += 1;
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            if self.punct_is(self.pos, b'>') {
                self.pos += 1;
                return Ok(count);
            }
            return Err(());
        }
    }

    /// Declaration type parameters at `<`: names, variance, and `: Bound`.
    fn parse_type_params(&mut self) -> Bail<()> {
        self.pos += 1;
        if self.punct_is(self.pos, b'>') {
            // An empty type parameter list (`fun <>`) is a grammar error.
            return Err(());
        }
        loop {
            if self.punct_is(self.pos, b'@') {
                self.pos = self.skip_annotations(self.pos)?;
            }
            if self.word_is(self.pos, "out") || self.word_is(self.pos, "in") {
                self.pos += 1;
            }
            if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            self.pos += 1;
            if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
                self.pos += 1;
                self.parse_type()?;
            }
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            if self.punct_is(self.pos, b'>') {
                self.pos += 1;
                return Ok(());
            }
            return Err(());
        }
    }

    /// Whether a top-level assignment `=` appears before the region end:
    /// a comma or closer in argument mode, a newline end in statement mode.
    /// Assignments are statements, so a default value or initializer whose
    /// top level holds one is a grammar error.
    fn top_assign_ahead(&self, from: usize, arg_mode: bool) -> bool {
        let mut depth = 0i32;
        let mut index = from;
        while index < self.sig.len() {
            if depth == 0 {
                if arg_mode && (self.punct_is(index, b',') || self.punct_is(index, b')')) {
                    return false;
                }
                if !arg_mode && index > from && self.gap_before(index) {
                    return false;
                }
                if self.punct_is(index, b'}') || self.punct_is(index, b';') {
                    return false;
                }
                if self.punct_is(index, b'=')
                    && !self.op2_is(index, "==")
                    && !self.op2_is(index, "=>")
                {
                    return true;
                }
            }
            if self.tok(index).kind == Tok::Punct {
                match self.text.as_bytes().get(self.byte_of(index)).copied() {
                    Some(b'(' | b'[' | b'{') => depth += 1,
                    Some(b')' | b']' | b'}') => {
                        depth -= 1;
                        if depth < 0 {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        false
    }

    /// Whether a type segment ends in a `.get`/`.set` chain segment that a
    /// property accessor or function body actually owns.
    fn type_ends_like_accessor(&self, seg: &TypeSeg) -> bool {
        let text = self.text.get(seg.start..seg.end).unwrap_or_default();
        let squashed: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        (squashed.ends_with(".get")
            || squashed.ends_with(".set")
            || squashed.ends_with(".get()")
            || squashed.ends_with(".set()"))
            && (self.punct_is(self.pos, b'(')
                || self.punct_is(self.pos, b'{')
                || self.punct_is(self.pos, b'='))
    }

    fn declared_or_pattern(&self, seg: &TypeSeg) -> String {
        let text = self.text.get(seg.start..seg.end).unwrap_or_default();
        engine::declared_type(self.path, text).unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    /// A parenthesized parameter list at `pos` (the `(`).
    fn parse_params(&mut self, kind: ParamKind) -> Bail<()> {
        self.pos += 1;
        if self.punct_is(self.pos, b')') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            let seg_start = self.pos;
            if self.punct_is(self.pos, b'@') {
                self.pos = self.skip_annotations(self.pos)?;
            }
            while self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
                let text = self.text_of(self.pos);
                if text == "val" || text == "var" {
                    if kind != ParamKind::Class {
                        return Err(());
                    }
                    self.pos += 1;
                } else if MODIFIERS.contains(&text) && text != "const" {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let mut typed: Option<TypeSeg> = None;
            if self.punct_is(self.pos, b'(') {
                // Function, class and accessor parameters cannot destructure.
                return Err(());
            }
            if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            let name_index = self.pos;
            self.pos += 1;
            if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
                self.pos += 1;
                typed = Some(self.parse_type()?);
            } else if kind != ParamKind::Accessor {
                // Function and class parameters require a type.
                return Err(());
            }
            if self.punct_is(self.pos, b'=')
                && !self.op2_is(self.pos, "==")
                && !self.op2_is(self.pos, "=>")
            {
                self.pos += 1;
                if self.top_assign_ahead(self.pos, true) {
                    return Err(());
                }
                self.scan_expr(ScanCtx::Args)?;
            }
            if let (name_at, Some(seg)) = (name_index, &typed)
                && kind != ParamKind::Accessor
                && !seg.nullable
                && !seg.function_type
            {
                let name = self.text_of(name_at).to_owned();
                self.bindings.push(RawBinding {
                    position: self.byte_of(seg_start),
                    type_name: self.declared_or_pattern(seg),
                    name,
                    declared: true,
                    call: false,
                    ret: false,
                });
                if kind == ParamKind::Class {
                    let text = self.text.get(seg.start..seg.end).unwrap_or_default();
                    self.fields.push(RawField {
                        position: self.byte_of(seg_start),
                        name: self.text_of(name_at).to_owned(),
                        type_name: engine::declared_type(self.path, text).unwrap_or_default(),
                    });
                }
            }
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            if self.punct_is(self.pos, b')') {
                self.pos += 1;
                return Ok(());
            }
            return Err(());
        }
    }
}

impl<'a> Skim<'a> {
    fn parse_decl(&mut self, ctx: Ctx) -> Bail<()> {
        let start_index = self.pos;
        let start_byte = self.byte_of(start_index);
        let mut info = ModInfo::default();
        loop {
            if self.punct_is(self.pos, b'@') {
                self.pos = self.skip_annotations(self.pos)?;
                continue;
            }
            if self.pos < self.sig.len()
                && self.tok(self.pos).kind == Tok::Word
                && MODIFIERS.contains(&self.text_of(self.pos))
            {
                match self.text_of(self.pos) {
                    "const" => info.is_const = true,
                    "enum" => info.is_enum = true,
                    "companion" => info.is_companion = true,
                    _ => {}
                }
                self.pos += 1;
                continue;
            }
            break;
        }
        if ctx == Ctx::ClassBody && self.word_is(self.pos, "constructor") {
            return self.parse_secondary_ctor();
        }
        if self.word_is(self.pos, "class") {
            return self.parse_class_like(start_index, start_byte, info, false);
        }
        if self.word_is(self.pos, "interface") {
            return self.parse_class_like(start_index, start_byte, info, true);
        }
        if self.word_is(self.pos, "object") {
            return self.parse_object(start_index, start_byte, info, true);
        }
        if self.word_is(self.pos, "fun") {
            return self.parse_fun_decl(start_index, start_byte);
        }
        if self.word_is(self.pos, "val") || self.word_is(self.pos, "var") {
            return self.parse_property(start_index, start_byte, info, ctx);
        }
        if self.word_is(self.pos, "typealias") {
            return self.parse_typealias(start_index, start_byte);
        }
        Err(())
    }

    fn parse_class_like(
        &mut self,
        start_index: usize,
        start_byte: usize,
        info: ModInfo,
        interface: bool,
    ) -> Bail<()> {
        if info.is_companion {
            return Err(());
        }
        self.pos += 1;
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_index = self.pos;
        let name = self.text_of(name_index).to_owned();
        self.pos += 1;
        if self.punct_is(self.pos, b'<') {
            self.parse_type_params()?;
        }
        if !interface && self.punct_is(self.pos, b'(') {
            self.parse_params(ParamKind::Class)?;
        } else if interface && self.punct_is(self.pos, b'(') {
            return Err(());
        }
        if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
            self.pos += 1;
            self.parse_delegation_list()?;
        }
        let mut body_start = None;
        let end = if self.punct_is(self.pos, b'{') {
            body_start = Some(self.byte_of(self.pos));
            if info.is_enum && !interface {
                self.parse_enum_body()?
            } else {
                self.parse_block(Ctx::ClassBody)?.1
            }
        } else {
            self.end_of(self.pos - 1)
        };
        let kind = if info.is_enum && !interface {
            SymKind::Enum
        } else if interface {
            SymKind::Iface
        } else {
            SymKind::Class
        };
        self.defs.push(RawDef {
            start: start_byte,
            end,
            name,
            kind,
            name_byte: self.byte_of(name_index),
            body_start,
            doc: self.doc_for(start_byte, start_index),
        });
        Ok(())
    }

    /// Supertype list after `:` in a class-like header, through the last
    /// segment (the body brace or a newline end is left unconsumed).
    fn parse_delegation_list(&mut self) -> Bail<()> {
        loop {
            if self.pos >= self.sig.len() {
                return Err(());
            }
            if self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            let first = self.pos;
            self.emit_ref(RefKind::Type, first, None, NO_ARITY);
            self.pos += 1;
            while self.punct_is(self.pos, b'.')
                && !self.op2_is(self.pos, "..")
                && self.pos + 1 < self.sig.len()
                && self.tok(self.pos + 1).kind == Tok::Word
            {
                self.pos += 2;
            }
            // `Holder.Base<T>` extends the nested type, not `Holder`.
            let base = self.pos - 1;
            let qualifier = (base > first)
                .then(|| self.text[self.byte_of(first)..self.end_of(base - 2)].to_owned());
            let mut args = 0;
            if self.punct_is(self.pos, b'<') {
                args = self.parse_type_args()?;
            }
            if self.punct_is(self.pos, b'(') {
                let arity = u8::try_from(args).unwrap_or(NO_ARITY - 1);
                self.emit_ref(RefKind::Inherit, base, qualifier, arity);
                self.pos = self.scan_paren_args(self.pos)?;
            } else if self.word_is(self.pos, "by") {
                self.pos += 1;
                self.scan_expr(ScanCtx::DelegateBy)?;
                let arity = u8::try_from(args).unwrap_or(NO_ARITY - 1);
                self.emit_ref(RefKind::Implement, base, qualifier, arity);
            } else {
                let arity = u8::try_from(args).unwrap_or(NO_ARITY - 1);
                self.emit_ref(RefKind::Implement, base, qualifier, arity);
            }
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                if self.punct_is(self.pos, b'{') {
                    return Ok(());
                }
                continue;
            }
            if self.pos >= self.sig.len()
                || self.punct_is(self.pos, b'{')
                || self.gap_before(self.pos)
            {
                return Ok(());
            }
            return Err(());
        }
    }

    fn parse_object(
        &mut self,
        start_index: usize,
        start_byte: usize,
        info: ModInfo,
        named: bool,
    ) -> Bail<()> {
        self.pos += 1;
        let mut name_index: Option<usize> = None;
        if self.pos < self.sig.len()
            && self.tok(self.pos).kind == Tok::Word
            && !is_keyword(self.text_of(self.pos))
        {
            if !named {
                // An anonymous object expression has no name (`object Iface`).
                return Err(());
            }
            name_index = Some(self.pos);
            self.pos += 1;
        }
        if named && name_index.is_none() && !info.is_companion {
            // A named object declaration needs its name (`object: Obj`).
            return Err(());
        }
        let mut delegated = false;
        if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
            delegated = true;
            self.pos += 1;
            self.parse_delegation_list()?;
        }
        let mut body_start = None;
        let end = if self.punct_is(self.pos, b'{') {
            if self.punct_is(self.pos + 1, b';') {
                // A leading `;` is a grammar error in an object body.
                return Err(());
            }
            body_start = Some(self.byte_of(self.pos));
            self.parse_block(Ctx::ClassBody)?.1
        } else if name_index.is_some() || delegated {
            self.end_of(self.pos - 1)
        } else {
            // Bare `object` without name, delegation or body is a grammar error.
            return Err(());
        };
        if let Some(name_at) = name_index
            && !info.is_companion
        {
            self.defs.push(RawDef {
                start: start_byte,
                end,
                name: self.text_of(name_at).to_owned(),
                kind: SymKind::Class,
                name_byte: self.byte_of(name_at),
                body_start,
                doc: self.doc_for(start_byte, start_index),
            });
        }
        Ok(())
    }

    /// An enum class body: comma-separated entries, then members after `;`.
    fn parse_enum_body(&mut self) -> Bail<usize> {
        self.pos += 1;
        let mut seen_entry = false;
        let mut after_semi = false;
        let mut sep_seen = false;
        let mut last_member_end: Option<usize> = None;
        loop {
            while self.punct_is(self.pos, b',') || self.punct_is(self.pos, b';') {
                if !seen_entry || sep_seen {
                    // Separators may not precede the first entry, and two
                    // separators may not stand in a row.
                    return Err(());
                }
                sep_seen = true;
                after_semi = self.punct_is(self.pos, b';');
                self.pos += 1;
            }
            if self.pos >= self.sig.len() {
                return Err(());
            }
            if self.punct_is(self.pos, b'}') {
                if let Some(member_end) = last_member_end
                    && self.tok(self.pos).line == self.line_at(member_end.saturating_sub(1))
                {
                    // A member directly before `}` on the same line is invalid.
                    return Err(());
                }
                let end = self.end_of(self.pos);
                self.pos += 1;
                return Ok(end);
            }
            if self.enum_entry_at(self.pos) {
                if after_semi {
                    // After `;` only members follow, no further entries.
                    return Err(());
                }
                self.parse_enum_entry()?;
                last_member_end = None;
            } else {
                self.stmt(Ctx::ClassBody)?;
                last_member_end = Some(self.end_of(self.pos - 1));
            }
            seen_entry = true;
            after_semi = false;
            sep_seen = false;
        }
    }

    fn enum_entry_at(&self, index: usize) -> bool {
        let Some((end, _info, soft_gap)) = self.modifiers_end(index) else {
            return false;
        };
        if soft_gap || end >= self.sig.len() || self.tok(end).kind != Tok::Word {
            return false;
        }
        if matches!(
            self.text_of(end),
            "val"
                | "var"
                | "fun"
                | "class"
                | "interface"
                | "object"
                | "typealias"
                | "init"
                | "constructor"
        ) {
            return false;
        }
        let next = end + 1;
        next >= self.sig.len()
            || self.punct_is(next, b',')
            || self.punct_is(next, b';')
            || self.punct_is(next, b'{')
            || self.punct_is(next, b'(')
            || self.punct_is(next, b'}')
            || self.gap_before(next)
    }

    fn parse_enum_entry(&mut self) -> Bail<()> {
        let start_index = self.pos;
        if self.punct_is(self.pos, b'@') {
            self.pos = self.skip_annotations(self.pos)?;
        }
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_index = self.pos;
        self.pos += 1;
        if self.punct_is(self.pos, b'(') {
            self.pos = self.scan_paren_args(self.pos)?;
        }
        let mut body_start = None;
        let end = if self.punct_is(self.pos, b'{') {
            if self.punct_is(self.pos + 1, b';') {
                // A leading `;` is a grammar error in an entry body.
                return Err(());
            }
            body_start = Some(self.byte_of(self.pos));
            self.parse_block(Ctx::ClassBody)?.1
        } else {
            self.end_of(self.pos - 1)
        };
        if self.pos < self.sig.len()
            && !self.punct_is(self.pos, b',')
            && !self.punct_is(self.pos, b';')
            && !self.punct_is(self.pos, b'}')
        {
            // Only a separator or the closing brace may follow an entry.
            return Err(());
        }
        let start_byte = self.byte_of(start_index);
        self.defs.push(RawDef {
            start: start_byte,
            end,
            name: self.text_of(name_index).to_owned(),
            kind: SymKind::Const,
            name_byte: self.byte_of(name_index),
            body_start,
            doc: self.doc_for(start_byte, start_index),
        });
        Ok(())
    }
}

impl<'a> Skim<'a> {
    /// A receiver type path at `pos`, ending just before the function name.
    fn parse_receiver(&mut self) -> Bail<()> {
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        self.emit_ref(RefKind::Type, self.pos, None, NO_ARITY);
        self.pos += 1;
        loop {
            if self.punct_is(self.pos, b'<') {
                self.parse_type_args()?;
            }
            if !(self.punct_is(self.pos, b'.')
                && !self.op2_is(self.pos, "..")
                && self.pos + 1 < self.sig.len()
                && self.tok(self.pos + 1).kind == Tok::Word)
            {
                return Err(());
            }
            if self.punct_is(self.pos + 2, b'(') {
                self.pos += 1;
                return Ok(());
            }
            self.pos += 2;
        }
    }

    fn parse_fun_decl(&mut self, start_index: usize, start_byte: usize) -> Bail<()> {
        self.pos += 1;
        if self.punct_is(self.pos, b'<') {
            self.parse_type_params()?;
        }
        // Optional receiver type: a type path ending at the dot before the name.
        if self.pos < self.sig.len()
            && self.tok(self.pos).kind == Tok::Word
            && self.punct_is(self.pos + 1, b'.')
            && !self.op2_is(self.pos + 1, "..")
            && self.pos + 2 < self.sig.len()
            && self.tok(self.pos + 2).kind == Tok::Word
        {
            self.parse_receiver()?;
        }
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_index = self.pos;
        self.pos += 1;
        if !self.punct_is(self.pos, b'(') {
            return Err(());
        }
        self.parse_params(ParamKind::Fun)?;
        if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
            self.pos += 1;
            let seg = self.parse_type()?;
            if self.type_ends_like_accessor(&seg) {
                return Err(());
            }
            if !seg.nullable && !seg.function_type {
                let text = self.text.get(seg.start..seg.end).unwrap_or_default();
                self.bindings.push(RawBinding {
                    position: start_byte,
                    name: String::new(),
                    type_name: engine::result_type(self.path, text),
                    declared: true,
                    call: false,
                    ret: true,
                });
            }
        }
        let mut body_start = None;
        let end = if self.punct_is(self.pos, b'{') {
            body_start = Some(self.byte_of(self.pos));
            self.parse_block(Ctx::Block)?.1
        } else if self.punct_is(self.pos, b'=')
            && !self.op2_is(self.pos, "==")
            && !self.op2_is(self.pos, "=>")
        {
            body_start = Some(self.byte_of(self.pos));
            self.pos += 1;
            if self.top_assign_ahead(self.pos, false) {
                return Err(());
            }
            self.scan_expr(ScanCtx::Stmt)?;
            self.end_of(self.pos - 1)
        } else {
            self.end_of(self.pos - 1)
        };
        self.defs.push(RawDef {
            start: start_byte,
            end,
            name: self.text_of(name_index).to_owned(),
            kind: SymKind::Fn,
            name_byte: self.byte_of(name_index),
            body_start,
            doc: self.doc_for(start_byte, start_index),
        });
        Ok(())
    }

    /// End (past `)`) of a destructuring list at `start`, validating the
    /// entries: `name[: type]` or nested lists, comma-separated.
    fn destructuring_end(&self, start: usize) -> Bail<usize> {
        // Destructuring entries are `name[: type][= expr]` or nested
        // lists, comma-separated (`val (, b)` and `val (a b)` are invalid).
        let mut depth = 0usize;
        let mut seg_state = 0u8; // 0=start, 1=after name, 2=rest, 3=after `@`
        let mut j = start;
        let end = loop {
            if j >= self.sig.len() {
                return Err(());
            }
            if self.punct_is(j, b'(') || self.punct_is(j, b'[') || self.punct_is(j, b'{') {
                depth += 1;
                if depth == 2 {
                    match seg_state {
                        1 => return Err(()),
                        3 => {}
                        _ => seg_state = 2,
                    }
                }
            } else if self.punct_is(j, b')') || self.punct_is(j, b']') || self.punct_is(j, b'}') {
                depth -= 1;
                if depth == 0 {
                    if seg_state == 0 || seg_state == 3 || seg_state == 4 {
                        return Err(());
                    }
                    break j + 1;
                }
            } else if depth == 1 {
                if self.punct_is(j, b',') {
                    if seg_state == 0 || seg_state == 3 || seg_state == 4 {
                        return Err(());
                    }
                    seg_state = 0;
                } else {
                    match seg_state {
                        0 => {
                            if self.tok(j).kind == Tok::Word {
                                seg_state = 1;
                            } else {
                                // Annotations are not allowed on
                                // destructuring entries (`val (@a, b)`).
                                return Err(());
                            }
                        }
                        3 => {
                            if self.tok(j).kind == Tok::Word {
                                seg_state = 1;
                            } else {
                                return Err(());
                            }
                        }
                        1 => {
                            if self.punct_is(j, b':') && !self.op2_is(j, "::") {
                                seg_state = 4;
                            } else {
                                return Err(());
                            }
                        }
                        4 => {
                            if self.tok(j).kind == Tok::Word {
                                seg_state = 2;
                            } else {
                                return Err(());
                            }
                        }
                        _ => {}
                    }
                }
            }
            j += 1;
        };
        Ok(end)
    }

    fn parse_property(
        &mut self,
        start_index: usize,
        start_byte: usize,
        info: ModInfo,
        ctx: Ctx,
    ) -> Bail<()> {
        self.pos += 1;
        let mut name_index: Option<usize> = None;
        let mut destructured = false;
        if self.punct_is(self.pos, b'(') {
            destructured = true;
            self.pos = self.destructuring_end(self.pos)?;
        } else {
            if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            name_index = Some(self.pos);
            self.pos += 1;
        }
        let mut typed: Option<TypeSeg> = None;
        if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
            if destructured {
                return Err(());
            }
            self.pos += 1;
            typed = Some(self.parse_type()?);
            if typed
                .as_ref()
                .is_some_and(|seg| self.type_ends_like_accessor(seg))
            {
                return Err(());
            }
        }
        let mut ctor_call: Option<(usize, String)> = None;
        let end = if self.punct_is(self.pos, b'=')
            && !self.op2_is(self.pos, "==")
            && !self.op2_is(self.pos, "=>")
        {
            self.pos += 1;
            if self.top_assign_ahead(self.pos, false) {
                return Err(());
            }
            let init_start = self.pos;
            let lambda_end = if self.punct_is(self.pos + 1, b'{') {
                let mut depth = 0usize;
                let mut j = self.pos + 1;
                let mut found = None;
                while j < self.sig.len() {
                    if self.tok(j).kind == Tok::Punct {
                        if self.punct_is(j, b'{') {
                            depth += 1;
                        } else if self.punct_is(j, b'}') {
                            depth -= 1;
                            if depth == 0 {
                                found = Some(j + 1);
                                break;
                            }
                        }
                    }
                    j += 1;
                }
                found
            } else {
                None
            };
            // The initializer ends at `after` only when the next token cannot
            // continue the expression (a following `.apply {}` chain or a
            // binary operator makes the init a navigation/binary expression).
            let init_done = |after: usize| {
                after >= self.sig.len()
                    || self.punct_is(after, b';')
                    || self.punct_is(after, b'}')
                    || (self.gap_before(after)
                        && !self.punct_is(after, b'.')
                        && !self.op2_is(after, "?.")
                        && !self.op2_is(after, "::")
                        && !self.binop_at(after).is_some_and(|(_, _, b)| b)
                        && !self.word_is(after, "in")
                        && !self.word_is(after, "is")
                        && !self.word_is(after, "as"))
            };
            if typed.is_none()
                && name_index.is_some()
                && self.pos < self.sig.len()
                && self.tok(self.pos).kind == Tok::Word
                && !is_keyword(self.text_of(self.pos))
                && (self.punct_is(self.pos + 1, b'(')
                    && self.balance_end(self.pos + 1).is_some_and(init_done)
                    || (self.punct_is(self.pos + 1, b'{')
                        && !self.gap_before(self.pos + 1)
                        && lambda_end.is_some_and(init_done)))
            {
                // A trailing lambda wraps the call in another call (grammar
                // shape), so no ctor/call binding pattern matches.
                ctor_call = Some((self.pos, self.text_of(self.pos).to_owned()));
            }
            self.scan_expr(ScanCtx::Stmt)?;
            if let Some((word_index, callee)) = &ctor_call {
                let name_at = name_index.ok_or(())?;
                let first = callee.as_bytes().first().copied().unwrap_or_default();
                if first.is_ascii_uppercase() {
                    self.bindings.push(RawBinding {
                        position: start_byte,
                        name: self.text_of(name_at).to_owned(),
                        type_name: engine::type_name(callee),
                        declared: true,
                        call: false,
                        ret: false,
                    });
                } else if first.is_ascii_lowercase() || first == b'_' {
                    self.bindings.push(RawBinding {
                        position: start_byte,
                        name: self.text_of(name_at).to_owned(),
                        type_name: callee.clone(),
                        declared: false,
                        call: true,
                        ret: false,
                    });
                }
                let _ = word_index;
            }
            // A sole identifier initializer is a value reference (not after
            // a destructuring declaration, whose pattern differs).
            if !destructured
                && self.pos - init_start == 1
                && self.tok(init_start).kind == Tok::Word
                && !is_atom_word(self.text_of(init_start))
                && !is_keyword(self.text_of(init_start))
            {
                self.emit_ref(RefKind::Value, init_start, None, NO_ARITY);
            }
            if self.word_is(self.pos, "get") || self.word_is(self.pos, "set") {
                self.parse_accessors()?;
            }
            self.end_of(self.pos - 1)
        } else if self.word_is(self.pos, "by") {
            self.pos += 1;
            self.scan_expr(ScanCtx::DelegateBy)?;
            self.end_of(self.pos - 1)
        } else if self.word_is(self.pos, "get") || self.word_is(self.pos, "set") {
            self.parse_accessors()?;
            self.end_of(self.pos - 1)
        } else {
            // A non-declaration follower (`et() = ...`) is a grammar error,
            // not the next statement, outside a block: after an init-less
            // property only a declaration keyword, an annotation, `init {}`,
            // or `companion object` can follow.
            if ctx != Ctx::Block && self.pos < self.sig.len() {
                let follower = self.tok(self.pos).kind == Tok::Word;
                if follower {
                    let word = self.text_of(self.pos);
                    let init_block = word == "init" && self.punct_is(self.pos + 1, b'{');
                    let companion_ok = word == "companion"
                        && self.pos + 1 < self.sig.len()
                        && self.tok(self.pos + 1).kind == Tok::Word
                        && self.word_is(self.pos + 1, "object");
                    if !is_keyword(word) && !init_block && !companion_ok {
                        return Err(());
                    }
                }
            }
            self.end_of(self.pos - 1)
        };
        if let (Some(name_at), Some(seg)) = (name_index, &typed)
            && !seg.nullable
            && !seg.function_type
        {
            let text = self.text.get(seg.start..seg.end).unwrap_or_default();
            self.bindings.push(RawBinding {
                position: start_byte,
                name: self.text_of(name_at).to_owned(),
                type_name: self.declared_or_pattern(seg),
                declared: true,
                call: false,
                ret: false,
            });
            if ctx == Ctx::ClassBody && !self.no_field_bodies.last().copied().unwrap_or(false) {
                self.fields.push(RawField {
                    position: start_byte,
                    name: self.text_of(name_at).to_owned(),
                    type_name: engine::declared_type(self.path, text).unwrap_or_default(),
                });
            }
        }
        if ctx == Ctx::File
            && let Some(name_at) = name_index
        {
            self.defs.push(RawDef {
                start: start_byte,
                end,
                name: self.text_of(name_at).to_owned(),
                kind: if info.is_const {
                    SymKind::Const
                } else {
                    SymKind::Var
                },
                name_byte: self.byte_of(name_at),
                body_start: None,
                doc: self.doc_for(start_byte, start_index),
            });
        }
        // A `;` detaches a following accessor from this property: grammar error.
        if self.punct_is(self.pos, b';') {
            let after = self.pos + 1;
            if after < self.sig.len()
                && self.tok(after).kind == Tok::Word
                && (self.word_is(after, "get") || self.word_is(after, "set"))
                && (self.punct_is(after + 1, b'(')
                    || self.punct_is(after + 1, b'{')
                    || self.punct_is(after + 1, b'='))
            {
                return Err(());
            }
        }
        Ok(())
    }

    /// Getter/setter accessors of a property at `pos`.
    fn parse_accessors(&mut self) -> Bail<()> {
        loop {
            self.pos += 1;
            if self.punct_is(self.pos, b'(') {
                self.parse_params(ParamKind::Accessor)?;
            }
            if self.punct_is(self.pos, b'=')
                && !self.op2_is(self.pos, "==")
                && !self.op2_is(self.pos, "=>")
            {
                self.pos += 1;
                if self.top_assign_ahead(self.pos, false) {
                    return Err(());
                }
                self.scan_expr(ScanCtx::Stmt)?;
            } else if self.punct_is(self.pos, b'{') {
                self.parse_block(Ctx::Block)?;
            } else {
                return Err(());
            }
            if !(self.word_is(self.pos, "get") || self.word_is(self.pos, "set")) {
                return Ok(());
            }
        }
    }

    fn parse_typealias(&mut self, start_index: usize, start_byte: usize) -> Bail<()> {
        self.pos += 1;
        if self.punct_is(self.pos, b'<') {
            self.parse_type_params()?;
        }
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_index = self.pos;
        self.pos += 1;
        if !(self.punct_is(self.pos, b'=')
            && !self.op2_is(self.pos, "==")
            && !self.op2_is(self.pos, "=>"))
        {
            return Err(());
        }
        self.pos += 1;
        let seg = self.parse_type()?;
        self.defs.push(RawDef {
            start: start_byte,
            end: seg.end,
            name: self.text_of(name_index).to_owned(),
            kind: SymKind::Alias,
            name_byte: self.byte_of(name_index),
            body_start: None,
            doc: self.doc_for(start_byte, start_index),
        });
        Ok(())
    }

    fn parse_secondary_ctor(&mut self) -> Bail<()> {
        self.pos += 1;
        if !self.punct_is(self.pos, b'(') {
            return Err(());
        }
        self.parse_params(ParamKind::Fun)?;
        if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
            self.pos += 1;
            if !self.word_is(self.pos, "this") && !self.word_is(self.pos, "super") {
                // Delegation targets are `this(...)` or `super(...)` only.
                return Err(());
            }
            self.scan_expr(ScanCtx::DelegateBy)?;
        }
        if self.punct_is(self.pos, b'{') {
            self.parse_block(Ctx::Block)?;
        }
        Ok(())
    }
}

/// Binary-operator texts whose direct identifier operands are value
/// references (patterns on `binary_expression` leaves).
const BINOPS: &[&str] = &[
    "+", "-", "*", "/", "%", "==", "!=", "<", ">", "<=", ">=", "&&", "||", "?:",
];

impl<'a> Skim<'a> {
    fn ident_ok(&self, index: usize) -> bool {
        index < self.sig.len()
            && self.tok(index).kind == Tok::Word
            && !is_keyword(self.text_of(index))
            && !is_atom_word(self.text_of(index))
    }

    /// The operator at `index` when an operand could precede it: text, token
    /// length, and whether it is a binary operator for value references.
    fn binop_at(&self, index: usize) -> Option<(&'static str, usize, bool)> {
        if index >= self.sig.len() {
            return None;
        }
        if let Some(op) = self.op2(index) {
            let binary = BINOPS.contains(&op);
            return Some((op, 2, binary));
        }
        if self.tok(index).kind == Tok::Punct {
            let byte = self.text.as_bytes().get(self.byte_of(index)).copied()?;
            let text: &'static str = match byte {
                b'+' => "+",
                b'-' => "-",
                b'*' => "*",
                b'/' => "/",
                b'%' => "%",
                b'<' => "<",
                b'>' => ">",
                _ => return None,
            };
            return Some((text, 1, true));
        }
        None
    }

    /// Value-argument parentheses at `index`: returns the index past `)` and
    /// the argument count, emitting sole-argument value references.
    fn scan_paren_args_counted(&mut self, mut index: usize) -> Bail<(usize, u8)> {
        index += 1;
        let mut count = 0usize;
        loop {
            if index >= self.sig.len() {
                return Err(());
            }
            if self.punct_is(index, b')') {
                return Ok((index + 1, u8::try_from(count).unwrap_or(NO_ARITY - 1)));
            }
            let arg_start = index;
            self.pos = index;
            self.scan_expr(ScanCtx::Args)?;
            index = self.pos;
            if index == arg_start {
                // An empty argument (`f(,1)`) is a grammar error.
                return Err(());
            }
            if index > arg_start {
                count += 1;
                // A named argument (`n = v`) makes both identifiers value
                // references: the pattern captures every direct identifier
                // child of the value argument.
                let named = self.ident_ok(arg_start)
                    && self.punct_is(arg_start + 1, b'=')
                    && !self.op2_is(arg_start + 1, "==");
                let value_start = if named {
                    self.emit_ref(RefKind::Value, arg_start, None, NO_ARITY);
                    arg_start + 2
                } else {
                    arg_start
                };
                let nav_len = if self.punct_is(value_start + 1, b'.')
                    && !self.op2_is(value_start + 1, "..")
                {
                    1
                } else if self.op2_is(value_start + 1, "?.") || self.op2_is(value_start + 1, "::") {
                    2
                } else {
                    0
                };
                let span = index.saturating_sub(value_start);
                if span == 1 && self.ident_ok(value_start) {
                    self.emit_ref(RefKind::Value, value_start, None, NO_ARITY);
                } else if nav_len > 0
                    && span == nav_len + 2
                    && self.ident_ok(value_start)
                    && self.ident_ok(value_start + nav_len + 1)
                {
                    let qualifier = self.text_of(value_start).to_owned();
                    self.emit_ref(
                        RefKind::Value,
                        value_start + nav_len + 1,
                        Some(qualifier),
                        NO_ARITY,
                    );
                }
            }
            if self.punct_is(index, b',') {
                index += 1;
                continue;
            }
            if self.punct_is(index, b')') {
                return Ok((index + 1, u8::try_from(count).unwrap_or(NO_ARITY - 1)));
            }
            return Err(());
        }
    }

    fn scan_paren_args(&mut self, index: usize) -> Bail<usize> {
        Ok(self.scan_paren_args_counted(index)?.0)
    }

    /// Grouping or header parentheses at `index`: index past `)` after a
    /// generic scan (no value-argument sole references).
    fn scan_paren_gen(&mut self, index: usize) -> Bail<usize> {
        self.pos = index + 1;
        self.scan_expr(ScanCtx::Gen)?;
        if self.pos == index + 1 || !self.punct_is(self.pos, b')') {
            return Err(());
        }
        Ok(self.pos + 1)
    }

    /// Whether the token at `index` starts a new atom (for adjacency checks).
    fn atom_start_token(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Word => !is_keyword(self.text_of(index)),
            Tok::Number | Tok::Rune => true,
            Tok::Str => !self.text_of(index).starts_with('}'),
            Tok::Punct => false,
            _ => false,
        }
    }

    /// Whether an expression continues at `index` across a newline.
    fn continuation_at(&self, index: usize, prev_block_close: bool) -> bool {
        if self.punct_is(index, b'.') && !self.op2_is(index, "..") {
            return true;
        }
        if self.op2_is(index, "?.") || self.op2_is(index, "::") || self.op2_is(index, "..") {
            return true;
        }
        if self.punct_is(index, b'[') || self.binop_at(index).is_some() {
            return true;
        }
        if self.punct_is(index, b'!')
            && index + 1 < self.sig.len()
            && self.tok(index + 1).kind == Tok::Word
            && self.text_of(index + 1) == "in"
            && self.end_of(index) == self.byte_of(index + 1)
        {
            return true;
        }
        if self.tok(index).kind == Tok::Word {
            let word = self.text_of(index);
            if matches!(word, "in" | "is" | "as") {
                return true;
            }
            if matches!(word, "else" | "catch" | "finally" | "while") && prev_block_close {
                return true;
            }
        }
        false
    }

    /// Index of the `->` of a lambda whose brace opens at `open`, when the
    /// tokens ahead read as a parameter list; `None` for a plain block.
    fn lambda_arrow_ahead(&self, open: usize) -> Option<usize> {
        let mut depth = 0i32;
        let mut index = open + 1;
        while index < self.sig.len() {
            match self.tok(index).kind {
                Tok::Word => index += 1,
                Tok::Number | Tok::Str | Tok::Rune => return None,
                Tok::Punct => {
                    if depth == 0 && self.op2_is(index, "->") {
                        return Some(index);
                    }
                    match self.text.as_bytes().get(self.byte_of(index)).copied() {
                        Some(b'(' | b'[' | b'{') => depth += 1,
                        Some(b')' | b']') => depth -= 1,
                        Some(b'}') => {
                            if depth == 0 {
                                return None;
                            }
                            depth -= 1;
                        }
                        Some(
                            b',' | b':' | b'.' | b'<' | b'>' | b'?' | b'*' | b'@' | b'=' | b'&',
                        ) => {}
                        _ => return None,
                    }
                    if depth < 0 {
                        return None;
                    }
                    index += 1;
                }
                _ => return None,
            }
        }
        None
    }

    /// A lambda literal at `{`: optional typed parameters, then statements.
    fn scan_lambda(&mut self) -> Bail<()> {
        let arrow = self.lambda_arrow_ahead(self.pos);
        self.pos += 1;
        if let Some(arrow) = arrow {
            while self.pos < arrow {
                if self.punct_is(self.pos, b'(') {
                    self.pos = self.balance_end(self.pos).ok_or(())?;
                } else if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
                    self.pos += 1;
                } else {
                    return Err(());
                }
                if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
                    self.pos += 1;
                    self.parse_type()?;
                }
                if self.punct_is(self.pos, b',') {
                    self.pos += 1;
                    continue;
                }
                if self.pos < arrow {
                    return Err(());
                }
            }
            if self.pos != arrow {
                return Err(());
            }
            self.pos += 2;
        }
        self.parse_statements(Ctx::Block)?;
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    /// Anonymous `fun(...)` in expression position at `self.pos`.
    fn scan_anon_fun(&mut self) -> Bail<()> {
        self.pos += 1;
        if self.punct_is(self.pos, b'<') {
            self.parse_type_params()?;
        }
        if !self.punct_is(self.pos, b'(') {
            return Err(());
        }
        self.parse_params(ParamKind::Fun)?;
        if self.punct_is(self.pos, b':') && !self.op2_is(self.pos, "::") {
            self.pos += 1;
            let seg = self.parse_type()?;
            if self.type_ends_like_accessor(&seg) {
                return Err(());
            }
        }
        if self.punct_is(self.pos, b'{') {
            self.parse_block(Ctx::Block)?;
        } else if self.punct_is(self.pos, b'=')
            && !self.op2_is(self.pos, "==")
            && !self.op2_is(self.pos, "=>")
        {
            self.pos += 1;
            if self.top_assign_ahead(self.pos, false) {
                return Err(());
            }
            self.scan_expr(ScanCtx::Stmt)?;
        } else {
            return Err(());
        }
        Ok(())
    }

    /// The `System.getenv("NAME")` literal at the argument token `index`
    /// (a named argument `name = "NAME"` counts as well).
    fn env_arg(&self, index: usize) -> Option<String> {
        let mut index = index;
        if self.ident_ok(index) && self.punct_is(index + 1, b'=') && !self.op2_is(index + 1, "==") {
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

    /// Scans one expression region in `ctx`, emitting references, bindings
    /// and env reads. Nested parentheses, brackets and braces recurse.
    fn scan_expr(&mut self, ctx: ScanCtx) -> Bail<()> {
        if self.pos >= self.sig.len() {
            // An empty expression region (truncated after `=`/`by`/`in`) is
            // a grammar error, never a complete scan.
            return Err(());
        }
        let frame_start = self.pos;
        let mut expect_operand = true;
        let mut operand_end = false;
        let mut last_binary = false;
        let mut prev_unary = false;
        let mut prev_nav: Option<usize> = None;
        let mut atom_start: Option<usize> = None;
        let mut last_call: Option<usize> = None;
        let mut brace_block_next = ctx == ScanCtx::Stmt;
        let mut brace_when = false;
        let mut saw_arrow = false;
        let mut saw_assign = false;
        let mut after_in_op = false;
        let mut prev_block_close = false;
        let mut prev_jump_kw = false;
        let mut jump_labeled = false;
        let mut interp_depth = 0usize;
        while self.pos < self.sig.len() {
            let i = self.pos;
            if i > frame_start {
                match ctx {
                    ScanCtx::Stmt => {
                        if self.in_when
                            && self.gap_before(i)
                            && expect_operand
                            && !prev_block_close
                            && self.word_is(i, "else")
                        {
                            // The next entry starts here; the dangling
                            // operator before it is a grammar error.
                            break;
                        }
                        if self.punct_is(i, b';') && interp_depth > 0 {
                            // No statements inside a template interpolation.
                            return Err(());
                        }
                        if self.punct_is(i, b'}') || self.punct_is(i, b';') {
                            break;
                        }
                        if self.gap_before(i)
                            && (operand_end || prev_jump_kw)
                            && !self.continuation_at(i, prev_block_close)
                        {
                            break;
                        }
                    }
                    ScanCtx::Args => {
                        if self.punct_is(i, b',') || self.punct_is(i, b')') {
                            break;
                        }
                    }
                    ScanCtx::Gen => {
                        if self.punct_is(i, b')') || self.punct_is(i, b']') {
                            break;
                        }
                    }
                    ScanCtx::DelegateBy => {
                        if self.punct_is(i, b',')
                            || self.punct_is(i, b';')
                            || self.punct_is(i, b'}')
                        {
                            break;
                        }
                        if self.punct_is(i, b'{') && (self.gap_before(i) || last_call.is_none()) {
                            break;
                        }
                        if self.gap_before(i)
                            && (operand_end || prev_jump_kw)
                            && !self.continuation_at(i, prev_block_close)
                        {
                            break;
                        }
                    }
                }
                // An identifier between two operands is an infix call
                // (`a shl b`): neither side gains a value reference.
                if operand_end
                    && prev_nav.is_none()
                    && self.tok(i).kind == Tok::Word
                    && !is_keyword(self.text_of(i))
                    && i + 1 < self.sig.len()
                    && (self.atom_start_token(i + 1)
                        || self.punct_is(i + 1, b'(')
                        || self.punct_is(i + 1, b'!')
                        || self.punct_is(i + 1, b'-')
                        || self.punct_is(i + 1, b'+'))
                {
                    self.pos += 1;
                    expect_operand = true;
                    operand_end = false;
                    last_binary = false;
                    prev_unary = false;
                    atom_start = None;
                    prev_nav = None;
                    last_call = None;
                    brace_block_next = false;
                    prev_block_close = false;
                    prev_jump_kw = false;
                    continue;
                }
                if operand_end
                    && (ctx != ScanCtx::Stmt || !self.gap_before(i))
                    && self.atom_start_token(i)
                {
                    return Err(());
                }
            }
            let token = *self.tok(i);
            match token.kind {
                Tok::Str => {
                    let text = self.text_of(i);
                    let resume = text.starts_with('}');
                    self.pos += 1;
                    if text.ends_with("${") {
                        interp_depth += 1;
                        expect_operand = true;
                        operand_end = false;
                        last_binary = false;
                        prev_unary = false;
                        atom_start = None;
                        prev_nav = None;
                        last_call = None;
                        brace_block_next = false;
                        prev_block_close = false;
                        prev_jump_kw = false;
                    } else {
                        if resume {
                            interp_depth = interp_depth.saturating_sub(1);
                        }
                        if resume && expect_operand {
                            // The interpolation expression must be complete
                            // before its closing `}` (`${a + }` is an error).
                            let jump_ok = prev_jump_kw
                                && i >= 1
                                && self.tok(i - 1).kind == Tok::Word
                                && matches!(self.text_of(i - 1), "return" | "break" | "continue");
                            if !jump_ok {
                                return Err(());
                            }
                        }
                        if expect_operand && !resume {
                            atom_start = Some(i);
                        }
                        expect_operand = false;
                        operand_end = true;
                        last_binary = false;
                        prev_unary = false;
                        prev_nav = None;
                        last_call = None;
                        brace_block_next = false;
                        prev_block_close = false;
                        prev_jump_kw = false;
                    }
                }
                Tok::Number | Tok::Rune => {
                    if expect_operand {
                        atom_start = Some(i);
                    }
                    self.pos += 1;
                    expect_operand = false;
                    operand_end = true;
                    last_binary = false;
                    prev_unary = false;
                    prev_nav = None;
                    last_call = None;
                    brace_block_next = false;
                    prev_block_close = false;
                    prev_jump_kw = false;
                }
                Tok::Word => {
                    let word = self.text_of(i);
                    if let Some(dot_idx) = prev_nav {
                        if word == "class" && self.op2_is(dot_idx, "::") {
                            // A class literal (`Foo::class`): a complete operand.
                            if let Some(a) = atom_start
                                && a + 1 == dot_idx
                                && self.ident_ok(a)
                                && self
                                    .text_of(a)
                                    .as_bytes()
                                    .first()
                                    .is_some_and(|byte| byte.is_ascii_uppercase())
                            {
                                let qualifier = self.text_of(a).to_owned();
                                self.emit_ref(RefKind::Value, i, Some(qualifier), NO_ARITY);
                            }
                            self.pos += 1;
                            expect_operand = false;
                            operand_end = true;
                            last_binary = false;
                            prev_unary = false;
                            prev_nav = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                            continue;
                        }
                        if is_keyword(word) || is_atom_word(word) {
                            return Err(());
                        }
                        if let Some(a) = atom_start
                            && a + 1 == dot_idx
                            && self.ident_ok(a)
                            && self
                                .text_of(a)
                                .as_bytes()
                                .first()
                                .is_some_and(|byte| byte.is_ascii_uppercase())
                        {
                            let qualifier = self.text_of(a).to_owned();
                            self.emit_ref(RefKind::Value, i, Some(qualifier), NO_ARITY);
                        }
                        if self.punct_is(i + 1, b'(') {
                            let a = atom_start.ok_or(())?;
                            if word == "getenv"
                                && self.text_of(a) == "System"
                                && dot_idx == a + 1
                                && let Some(name) = self.env_arg(i + 2)
                            {
                                self.envs.push(RawEnv {
                                    byte: self.byte_of(a),
                                    name,
                                });
                            }
                            let qualifier = self.qualifier_text(a, dot_idx);
                            let (after, arity) = self.scan_paren_args_counted(i + 1)?;
                            self.emit_ref(RefKind::Call, i, Some(qualifier), arity);
                            self.pos = after;
                            last_call = Some(self.byte_of(i));
                        } else if self.punct_is(i + 1, b'{') && !self.gap_before(i + 1) {
                            let a = atom_start.ok_or(())?;
                            let qualifier = self.qualifier_text(a, dot_idx);
                            self.emit_ref(RefKind::Call, i, Some(qualifier), 1);
                            self.pos = i + 1;
                            self.scan_lambda()?;
                            last_call = None;
                        } else {
                            if self.punct_is(i + 1, b'@')
                                && i + 2 < self.sig.len()
                                && self.tok(i + 2).kind == Tok::Word
                                && let Some(a) = atom_start
                            {
                                // `obj.m@ann {}`: the annotated lambda is the
                                // call argument of the navigation target.
                                let qualifier = self.qualifier_text(a, dot_idx);
                                self.emit_ref(RefKind::Call, i, Some(qualifier), 1);
                            }
                            self.pos += 1;
                            last_call = None;
                        }
                        expect_operand = false;
                        operand_end = true;
                        last_binary = false;
                        prev_unary = false;
                        prev_nav = None;
                        brace_block_next = false;
                        prev_block_close = false;
                        prev_jump_kw = false;
                        continue;
                    }
                    if !expect_operand && matches!(word, "in" | "is" | "as") {
                        self.pos += 1;
                        if word == "in" {
                            after_in_op = true;
                            expect_operand = true;
                            operand_end = false;
                            last_binary = false;
                            prev_unary = false;
                            atom_start = None;
                            last_call = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                        } else {
                            self.parse_type()?;
                            expect_operand = false;
                            operand_end = true;
                            last_binary = false;
                            prev_unary = false;
                            atom_start = None;
                            last_call = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                        }
                        continue;
                    }
                    if expect_operand && matches!(word, "else" | "catch" | "finally")
                        || prev_block_close && matches!(word, "else" | "catch" | "finally")
                    {
                        self.pos += 1;
                        if self.punct_is(self.pos, b'(') {
                            self.pos = self.scan_paren_gen(self.pos)?;
                        }
                        if word == "else" && self.op2_is(self.pos, "->") {
                            // A `when` else entry: `else -> expr`.
                            if saw_arrow {
                                return Err(());
                            }
                            saw_arrow = true;
                            self.pos += 2;
                        }
                        brace_block_next = true;
                        expect_operand = true;
                        operand_end = false;
                        last_binary = false;
                        prev_unary = false;
                        atom_start = None;
                        prev_nav = None;
                        last_call = None;
                        prev_block_close = false;
                        prev_jump_kw = false;
                        continue;
                    }
                    if expect_operand {
                        match word {
                            "fun" => {
                                let fun_index = i;
                                self.scan_anon_fun()?;
                                atom_start = Some(fun_index);
                                expect_operand = false;
                                operand_end = true;
                                last_binary = false;
                                prev_unary = false;
                                prev_nav = None;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "object" => {
                                let byte = self.byte_of(i);
                                self.parse_object(i, byte, ModInfo::default(), false)?;
                                atom_start = Some(i);
                                expect_operand = false;
                                operand_end = true;
                                last_binary = false;
                                prev_unary = false;
                                prev_nav = None;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "if" | "while" | "when" | "synchronized" => {
                                self.pos += 1;
                                if self.punct_is(self.pos, b'(') {
                                    self.pos = self.scan_paren_gen(self.pos)?;
                                }
                                brace_block_next = true;
                                brace_when = word == "when";
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "for" => {
                                let for_byte = self.byte_of(i);
                                self.pos += 1;
                                if self.punct_is(self.pos, b'(') {
                                    self.pos += 1;
                                    if self.punct_is(self.pos, b'(') {
                                        // Destructuring loop variable: no binding.
                                        self.pos = self.destructuring_end(self.pos)?;
                                        if self.punct_is(self.pos, b':')
                                            && !self.op2_is(self.pos, "::")
                                        {
                                            return Err(());
                                        }
                                    } else if self.ident_ok(self.pos) {
                                        let name = self.text_of(self.pos).to_owned();
                                        self.pos += 1;
                                        if self.punct_is(self.pos, b':')
                                            && !self.op2_is(self.pos, "::")
                                        {
                                            self.pos += 1;
                                            let seg = self.parse_type()?;
                                            if !seg.nullable && !seg.function_type {
                                                self.bindings.push(RawBinding {
                                                    position: for_byte,
                                                    name,
                                                    type_name: self.declared_or_pattern(&seg),
                                                    declared: true,
                                                    call: false,
                                                    ret: false,
                                                });
                                            }
                                        }
                                    }
                                    if !self.word_is(self.pos, "in") {
                                        return Err(());
                                    }
                                    self.pos += 1;
                                    self.scan_expr(ScanCtx::Gen)?;
                                    if !self.punct_is(self.pos, b')') {
                                        return Err(());
                                    }
                                    self.pos += 1;
                                }
                                brace_block_next = true;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "catch" => {
                                self.pos += 1;
                                if self.punct_is(self.pos, b'(') {
                                    self.pos = self.scan_paren_gen(self.pos)?;
                                }
                                brace_block_next = true;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "else" | "try" | "finally" | "do" => {
                                self.pos += 1;
                                brace_block_next = true;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "init" if self.punct_is(i + 1, b'{') => {
                                self.pos += 1;
                                brace_block_next = true;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            "return" | "throw" | "break" | "continue" => {
                                self.pos += 1;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = true;
                                continue;
                            }
                            "class" | "interface" | "val" | "var" | "typealias" => {
                                return Err(());
                            }
                            _ => {}
                        }
                    }
                    if word == "while" && prev_block_close {
                        self.pos += 1;
                        if self.punct_is(self.pos, b'(') {
                            self.pos = self.scan_paren_gen(self.pos)?;
                        }
                        expect_operand = false;
                        operand_end = true;
                        last_binary = false;
                        prev_unary = false;
                        atom_start = None;
                        prev_nav = None;
                        last_call = None;
                        brace_block_next = false;
                        prev_block_close = false;
                        prev_jump_kw = false;
                        continue;
                    }
                    let atom = is_atom_word(word);
                    if is_keyword(word) && !atom {
                        return Err(());
                    }
                    if atom && operand_end && !expect_operand {
                        // An atom right after a complete operand (`eturn this`).
                        return Err(());
                    }
                    if self.ident_ok(i) {
                        let next_binop = self.binop_at(i + 1).is_some_and(|(_, _, b)| b);
                        // An `in` right operand before a comparison-or-weaker
                        // operator is nested inside the infix expression, not
                        // a direct binary operand (`a in b < c` groups left).
                        let next_cmp_after_in = after_in_op
                            && matches!(
                                self.binop_at(i + 1).map(|(op, _, _)| op),
                                Some("<" | ">" | "<=" | ">=" | "==" | "!=" | "&&" | "||")
                            );
                        let followed_blocked = self.punct_is(i + 1, b'(')
                            || self.punct_is(i + 1, b'[')
                            || self.punct_is(i + 1, b'{')
                            || (self.punct_is(i + 1, b'.') && !self.op2_is(i + 1, ".."))
                            || self.op2_is(i + 1, "?.")
                            || self.op2_is(i + 1, "::")
                            || self.op2_is(i + 1, "!!")
                            || self.op2_is(i + 1, "++")
                            || self.op2_is(i + 1, "--");
                        if (last_binary || next_binop)
                            && !prev_unary
                            && !followed_blocked
                            && !self.punct_is(i + 1, b'@')
                            && !(i >= 2 && self.op2_is(i - 2, ".."))
                            && !next_cmp_after_in
                        {
                            self.emit_ref(RefKind::Value, i, None, NO_ARITY);
                        }
                        after_in_op = false;
                    }
                    if expect_operand {
                        atom_start = Some(i);
                    }
                    if self.punct_is(i + 1, b'(') {
                        let (after, arity) = self.scan_paren_args_counted(i + 1)?;
                        if !atom {
                            self.emit_ref(RefKind::Call, i, None, arity);
                            last_call = Some(self.byte_of(i));
                        } else {
                            last_call = None;
                        }
                        self.pos = after;
                    } else if self.punct_is(i + 1, b'{') && !self.gap_before(i + 1) {
                        if !atom {
                            self.emit_ref(RefKind::Call, i, None, 1);
                        }
                        self.pos = i + 1;
                        self.scan_lambda()?;
                        last_call = None;
                    } else {
                        self.pos += 1;
                        last_call = None;
                    }
                    expect_operand = false;
                    operand_end = true;
                    last_binary = false;
                    prev_unary = false;
                    prev_nav = None;
                    brace_block_next = false;
                    prev_block_close = false;
                    prev_jump_kw = false;
                }
                Tok::Punct => {
                    let byte = self
                        .text
                        .as_bytes()
                        .get(self.byte_of(i))
                        .copied()
                        .ok_or(())?;
                    match byte {
                        b'(' => {
                            let prev_close =
                                i > 0 && (self.punct_is(i - 1, b')') || self.punct_is(i - 1, b']'));
                            if operand_end && prev_close {
                                let (after, _arity) = self.scan_paren_args_counted(i)?;
                                self.pos = after;
                            } else if operand_end {
                                return Err(());
                            } else {
                                self.pos = self.scan_paren_gen(i)?;
                                atom_start = Some(i);
                            }
                            expect_operand = false;
                            operand_end = true;
                            last_binary = false;
                            prev_unary = false;
                            prev_nav = None;
                            last_call = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                        }
                        b'[' => {
                            if expect_operand {
                                return Err(());
                            }
                            self.pos = i + 1;
                            self.scan_expr(ScanCtx::Gen)?;
                            if self.pos == i + 1 || !self.punct_is(self.pos, b']') {
                                return Err(());
                            }
                            self.pos += 1;
                            expect_operand = false;
                            operand_end = true;
                            last_binary = false;
                            prev_unary = false;
                            prev_nav = None;
                            last_call = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                        }
                        b'{' => {
                            let lambda_first =
                                i == frame_start && self.lambda_arrow_ahead(i).is_some();
                            let is_when = brace_when;
                            brace_when = false;
                            if brace_block_next && !lambda_first {
                                self.parse_block(if is_when { Ctx::When } else { Ctx::Block })?;
                                prev_block_close = true;
                                atom_start = None;
                            } else if last_call.is_some() && !self.gap_before(i) {
                                // A trailing lambda after parenthesized arguments
                                // does not add to the call arity.
                                self.scan_lambda()?;
                                prev_block_close = false;
                            } else if expect_operand || (operand_end && !self.gap_before(i)) {
                                let fresh_atom = atom_start.is_none();
                                self.scan_lambda()?;
                                if fresh_atom {
                                    atom_start = Some(i);
                                }
                                prev_block_close = false;
                            } else {
                                self.parse_block(Ctx::Block)?;
                                prev_block_close = true;
                                atom_start = None;
                            }
                            last_call = None;
                            expect_operand = false;
                            operand_end = true;
                            last_binary = false;
                            prev_unary = false;
                            prev_nav = None;
                            brace_block_next = false;
                            prev_jump_kw = false;
                        }
                        b'.' => {
                            if expect_operand {
                                return Err(());
                            }
                            if self.op2_is(i, "..") {
                                self.pos += 2;
                                atom_start = None;
                            } else {
                                self.pos += 1;
                                if self.pos >= self.sig.len()
                                    || self.tok(self.pos).kind != Tok::Word
                                {
                                    // Navigation requires a member name (`a.1`, `a.(x)`).
                                    return Err(());
                                }
                                prev_nav = Some(i);
                            }
                            expect_operand = true;
                            operand_end = false;
                            last_binary = false;
                            prev_unary = false;
                            last_call = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                        }
                        b'@' => {
                            // After a navigation member (`obj.m@ann {}`) the `@`
                            // opens an annotated lambda: the name is a type
                            // reference and a lambda body must follow.
                            let nav_prev = i >= 2
                                && self.tok(i - 1).kind == Tok::Word
                                && (self.punct_is(i - 2, b'.')
                                    && !(i >= 3
                                        && self.punct_is(i - 3, b'.')
                                        && self.punct_is(i - 2, b'.'))
                                    || self.op2_is(i - 2, "?.")
                                    || (i >= 3
                                        && self.punct_is(i - 3, b':')
                                        && self.punct_is(i - 2, b':')));
                            let nav_head = nav_prev
                                && i + 1 < self.sig.len()
                                && self.tok(i + 1).kind == Tok::Word;
                            if nav_head {
                                let name = i + 1;
                                self.emit_ref(RefKind::Type, name, None, NO_ARITY);
                                self.pos = name + 1;
                                if self.punct_is(self.pos, b'(') {
                                    let (after, _arity) = self.scan_paren_args_counted(self.pos)?;
                                    self.pos = after;
                                }
                                if !self.punct_is(self.pos, b'{') {
                                    return Err(());
                                }
                                self.scan_lambda()?;
                                expect_operand = false;
                                operand_end = true;
                                last_binary = false;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = false;
                                continue;
                            }
                            // Jump labels (`return@foo`): the word after `@`
                            // is the label, not the returned expression.
                            if i >= 1
                                && self.tok(i - 1).kind == Tok::Word
                                && matches!(self.text_of(i - 1), "return" | "break" | "continue")
                                && i + 1 < self.sig.len()
                                && self.tok(i + 1).kind == Tok::Word
                                && self.end_of(i - 1) == self.byte_of(i)
                                && self.end_of(i) == self.byte_of(i + 1)
                            {
                                self.pos = i + 2;
                                jump_labeled = true;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                prev_nav = None;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                continue;
                            }
                            // Labels only (`foo@ {}`): never at a
                            // frame start (annotations belong to declarations)
                            // and the label name stays on the same line.
                            if i == 0 || self.tok(i - 1).kind != Tok::Word || nav_prev {
                                // A label needs a plain identifier on its left,
                                // not a navigation member (`obj.m@ {}`).
                                return Err(());
                            }
                            if i >= 2 && (self.word_is(i - 2, "as") || self.word_is(i - 2, "is")) {
                                // `@` after a cast type name (`a as M@y`) is invalid.
                                return Err(());
                            }
                            let prev_word = self.text_of(i - 1);
                            if is_keyword(prev_word) && !matches!(prev_word, "this" | "super") {
                                return Err(());
                            }
                            if i == frame_start
                                || i + 1 >= self.sig.len()
                                || !(self.tok(i + 1).kind == Tok::Word
                                    || self.punct_is(i + 1, b'{'))
                                || self.gap_before(i + 1)
                            {
                                return Err(());
                            }
                            self.pos += 1;
                            expect_operand = true;
                            operand_end = false;
                            last_binary = false;
                            prev_unary = false;
                            prev_nav = None;
                            last_call = None;
                            brace_block_next = false;
                            prev_block_close = false;
                            prev_jump_kw = false;
                        }
                        b':' => {
                            if expect_operand {
                                return Err(());
                            }
                            if self.op2_is(i, "::") {
                                self.pos += 2;
                                if self.pos >= self.sig.len()
                                    || self.tok(self.pos).kind != Tok::Word
                                {
                                    return Err(());
                                }
                                prev_nav = Some(i);
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = false;
                            } else {
                                return Err(());
                            }
                        }
                        b'?' => {
                            if expect_operand {
                                return Err(());
                            }
                            if self.op2_is(i, "?.") {
                                self.pos += 2;
                                if self.pos >= self.sig.len()
                                    || self.tok(self.pos).kind != Tok::Word
                                {
                                    return Err(());
                                }
                                prev_nav = Some(i);
                                expect_operand = true;
                                operand_end = false;
                                last_binary = false;
                                prev_unary = false;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = false;
                            } else if self.op2_is(i, "?:") {
                                self.pos += 2;
                                expect_operand = true;
                                operand_end = false;
                                last_binary = true;
                                prev_unary = false;
                                atom_start = None;
                                prev_nav = None;
                                last_call = None;
                                brace_block_next = false;
                                prev_block_close = false;
                                prev_jump_kw = false;
                            } else {
                                return Err(());
                            }
                        }
                        _ => {
                            if let Some(op) = self.op2(i) {
                                match op {
                                    "->" => {
                                        if expect_operand || !self.in_when || saw_arrow {
                                            // `->` separates `when` entries only,
                                            // once per entry.
                                            return Err(());
                                        }
                                        saw_arrow = true;
                                        self.pos += 2;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = false;
                                        prev_unary = false;
                                        atom_start = None;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    "++" | "--" if !expect_operand => {
                                        self.pos += 2;
                                        expect_operand = false;
                                        operand_end = true;
                                        last_binary = false;
                                        prev_unary = false;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    "++" | "--" => {
                                        self.pos += 2;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = false;
                                        prev_unary = true;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    "!!" => {
                                        if expect_operand {
                                            return Err(());
                                        }
                                        self.pos += 2;
                                        expect_operand = false;
                                        operand_end = true;
                                        last_binary = false;
                                        prev_unary = false;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    "==" | "!=" | "<=" | ">=" | "&&" | "||" => {
                                        if expect_operand {
                                            return Err(());
                                        }
                                        self.pos += 2;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = true;
                                        prev_unary = false;
                                        atom_start = None;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    "+=" | "-=" | "*=" | "/=" | "%=" => {
                                        if expect_operand
                                            || matches!(
                                                ctx,
                                                ScanCtx::Args | ScanCtx::Gen | ScanCtx::DelegateBy
                                            )
                                        {
                                            // Compound assignment is a statement.
                                            return Err(());
                                        }
                                        self.pos += 2;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = false;
                                        prev_unary = false;
                                        atom_start = None;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    _ => return Err(()),
                                }
                            } else {
                                match byte {
                                    b'+' | b'-' => {
                                        let binary = operand_end;
                                        self.pos += 1;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = binary;
                                        prev_unary = !binary;
                                        atom_start = None;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    b'*' | b'/' | b'%' | b'<' | b'>' => {
                                        if expect_operand {
                                            return Err(());
                                        }
                                        self.pos += 1;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = true;
                                        prev_unary = false;
                                        atom_start = None;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    b'=' => {
                                        if expect_operand
                                            || self.in_when
                                            || saw_assign
                                            || matches!(ctx, ScanCtx::Gen | ScanCtx::DelegateBy)
                                        {
                                            // No assignment inside a `when` entry,
                                            // and only one per statement frame.
                                            return Err(());
                                        }
                                        saw_assign = true;
                                        if matches!(ctx, ScanCtx::Args)
                                            && !matches!(atom_start, Some(a) if a == frame_start && i == a + 1)
                                        {
                                            // In arguments `=` is only the
                                            // named-argument separator after a
                                            // single identifier (`x::f = v` is not).
                                            return Err(());
                                        }
                                        self.pos += 1;
                                        expect_operand = true;
                                        operand_end = false;
                                        last_binary = false;
                                        prev_unary = false;
                                        atom_start = None;
                                        prev_nav = None;
                                        last_call = None;
                                        brace_block_next = false;
                                        prev_block_close = false;
                                        prev_jump_kw = false;
                                    }
                                    b'!' => {
                                        if !expect_operand
                                            && i + 1 < self.sig.len()
                                            && self.tok(i + 1).kind == Tok::Word
                                            && self.text_of(i + 1) == "in"
                                            && self.end_of(i) == self.byte_of(i + 1)
                                        {
                                            // `!in`: neither operand is a value reference.
                                            self.pos += 2;
                                            after_in_op = true;
                                            expect_operand = true;
                                            operand_end = false;
                                            last_binary = false;
                                            prev_unary = false;
                                            atom_start = None;
                                            prev_nav = None;
                                            last_call = None;
                                            brace_block_next = false;
                                            prev_block_close = false;
                                            prev_jump_kw = false;
                                        } else if !expect_operand {
                                            return Err(());
                                        } else {
                                            self.pos += 1;
                                            expect_operand = true;
                                            operand_end = false;
                                            last_binary = false;
                                            prev_unary = true;
                                            prev_nav = None;
                                            last_call = None;
                                            brace_block_next = false;
                                            prev_block_close = false;
                                            prev_jump_kw = false;
                                        }
                                    }
                                    _ => return Err(()),
                                }
                            }
                        }
                    }
                }
                _ => return Err(()),
            }
        }
        let _ = prev_unary;
        if ctx == ScanCtx::Stmt && self.in_when && self.pos > frame_start && !saw_arrow {
            // A `when` entry without `->` is a grammar error.
            return Err(());
        }
        // A region that ends still expecting an operand (`0<)`, `a +` at
        // EOF) is a grammar error, except after a bare jump keyword.
        if self.pos > frame_start && expect_operand {
            let prev = self.pos - 1;
            let jump_ok = prev_jump_kw
                && (jump_labeled
                    || self.tok(prev).kind == Tok::Word
                        && matches!(self.text_of(prev), "return" | "break" | "continue"));
            if !jump_ok {
                return Err(());
            }
        }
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
                None => {
                    let slice = self.text.get(def.start..def.end).unwrap_or_default();
                    let upto = slice
                        .as_bytes()
                        .iter()
                        .position(|&byte| byte == b'{' || byte == b'\n')
                        .unwrap_or(slice.len());
                    &slice[..upto]
                }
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
        let mut seen_values: HashSet<(String, Option<String>, Option<u32>)> = HashSet::default();
        refs.retain(|reference| {
            reference.kind != RefKind::Value
                || seen_values.insert((
                    reference.name.to_string(),
                    reference.qualifier.as_deref().map(str::to_owned),
                    reference.scope,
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
    use super::super::support::first_difference;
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
        let post_parse = Some(crate::extract::sql::post_parse as engine::PostParse);
        let mut parsed = engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            post_parse,
        );
        crate::extract::lang::kotlin::receiver_lambda_bindings(source, &mut parsed.facts);
        parsed
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Kotlin, path, Some(source))
                .expect("Kotlin pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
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
        ("x.kt", "interface Shape { fun area(): Double }\n"),
        ("x.kt", "class A { fun f() {} }\n"),
        ("x.kt", "class A { fun f() {}; fun g() {} }\n"),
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
        let mut checked = 0usize;
        let mut bailed = 0usize;
        for (path, source) in MATCH_FIXTURES {
            let bytes = source.as_bytes();
            let mut variants: Vec<Vec<u8>> = Vec::new();
            for end in 0..=bytes.len() {
                variants.push(bytes[..end].to_vec());
            }
            for index in 0..bytes.len() {
                let mut deleted = bytes.to_vec();
                deleted.remove(index);
                variants.push(deleted);
            }
            for index in 0..=bytes.len() {
                for &insert in b"{}[]()'\";=<.`$@:" {
                    let mut inserted = bytes.to_vec();
                    inserted.insert(index, insert);
                    variants.push(inserted);
                }
            }
            for variant in &variants {
                checked += 1;
                match check(path, variant) {
                    Ok(true) => {}
                    Ok(false) => bailed += 1,
                    Err(diff) => {
                        return Err(format!(
                            "mutation diff (checked {checked}, bailed {bailed}):\n{}\n---\n{}",
                            String::from_utf8_lossy(variant),
                            diff
                        ));
                    }
                }
            }
        }
        eprintln!("mutations checked={checked} bailed={bailed} diffs=0");
        Ok(())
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

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_kotlin_files();
        if files.is_empty() {
            return Err(format!("no Kotlin corpus files under {KOTLINPOET_ROOT}"));
        }
        let mut identical = 0usize;
        let mut bailed = 0usize;
        for path in files.iter().take(48) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source)? {
                true => identical += 1,
                false => bailed += 1,
            }
        }
        eprintln!("corpus sample identical={identical} bailed={bailed}");
        Ok(())
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        let files = corpus_kotlin_files();
        let mut identical = 0usize;
        let mut bailed = 0usize;
        for path in &files {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source) {
                Ok(true) => identical += 1,
                Ok(false) => bailed += 1,
                Err(diff) => {
                    return Err(format!(
                        "full corpus diff in {} (identical {identical}, bailed {bailed}):\n{diff}",
                        path.display()
                    ));
                }
            }
        }
        eprintln!(
            "corpus full files={} identical={identical} bailed={bailed} diffs=0",
            files.len()
        );
        Ok(())
    }
}
