//! Swift fast skim: hand-written token scan producing the same facts as
//! the tree-sitter engine (`queries/swift.scm`), or bail to the engine.
//! The differential oracle in this file proves parity over fixtures,
//! mutations and the swift-argument-parser corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    self, Coverage, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity,
    SourceIdentityKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

type Bail<T> = Result<T, ()>;

/// Extracts Swift facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let mut toks: Vec<Token> = Lexer::new_sw(source).collect();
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
    toks.push(Token {
        kind: Tok::Punct,
        start: source.len() as u32,
        end: source.len() as u32,
        line: toks.last().map_or(1, |token| token.line),
        bad: false,
    });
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
        imports: Vec::new(),
        impl_owner: Vec::new(),
        hash_if_depth: 0,
        param_labels: Vec::new(),
        param_defaulted: Vec::new(),
        closure_depth: 0,
    };
    if skim.parse_file().is_err() {
        return None;
    }
    let total = skim.defs.len() + skim.refs.len() + skim.bindings.len() + skim.imports.len();
    if total > MAX_MATCHES {
        return None;
    }
    Some(skim.assemble())
}

/// Availability arguments spell the platform as a bare alphabetic word
/// (`iOS 13`); a segment opening with a digit-carrying word (`iOS13`)
/// is a parse error in the engine grammar.
fn availability_args_valid(text: &str, toks: &[Token], sig: &[usize]) -> bool {
    let slice = |token: &Token| {
        text.get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    };
    let punct = |token: &Token| {
        if token.kind == Tok::Punct {
            text.as_bytes().get(token.start as usize).copied()
        } else {
            None
        }
    };
    let mut position = 0usize;
    while position + 2 < sig.len() {
        let marker = &toks[sig[position]];
        let name = &toks[sig[position + 1]];
        let open = &toks[sig[position + 2]];
        if !matches!(punct(marker), Some(b'@' | b'#'))
            || name.kind != Tok::Word
            || slice(name) != "available"
            || punct(open) != Some(b'(')
        {
            position += 1;
            continue;
        }
        #[derive(Clone, Copy, PartialEq)]
        enum SegmentPrev {
            None,
            Word,
            Number,
            Dot,
            Colon,
            Star,
        }
        let mut depth = 1i32;
        let mut prev = SegmentPrev::None;
        let mut segment_key = String::new();
        let mut index = position + 3;
        while index < sig.len() {
            let token = &toks[sig[index]];
            match punct(token) {
                Some(b'(' | b'[' | b'{') => {
                    depth += 1;
                    prev = SegmentPrev::Star;
                }
                Some(b')') => {
                    depth -= 1;
                    if depth == 0 {
                        if prev == SegmentPrev::Dot {
                            return false;
                        }
                        break;
                    }
                    prev = SegmentPrev::Star;
                }
                Some(b']' | b'}') => {
                    depth -= 1;
                    prev = SegmentPrev::Star;
                }
                Some(b',') if depth == 1 => {
                    if prev == SegmentPrev::Dot {
                        return false;
                    }
                    prev = SegmentPrev::None;
                    segment_key.clear();
                }
                Some(b'*') if depth == 1 => {
                    if prev != SegmentPrev::None {
                        return false;
                    }
                    prev = SegmentPrev::Star;
                }
                Some(b'.') if depth == 1 => {
                    if prev != SegmentPrev::Number {
                        return false;
                    }
                    prev = SegmentPrev::Dot;
                }
                Some(b':') if depth == 1 => {
                    if prev != SegmentPrev::Word
                        || !matches!(
                            segment_key.as_str(),
                            "deprecated" | "obsoleted" | "introduced" | "renamed" | "message"
                        )
                    {
                        return false;
                    }
                    prev = SegmentPrev::Colon;
                }
                Some(_) if depth == 1 => {
                    return false;
                }
                _ => {
                    if depth == 1 {
                        match token.kind {
                            Tok::Word => {
                                if prev == SegmentPrev::None
                                    && slice(token).bytes().any(|byte| byte.is_ascii_digit())
                                {
                                    return false;
                                }
                                if prev != SegmentPrev::None {
                                    return false;
                                }
                                segment_key = slice(token).to_owned();
                                prev = SegmentPrev::Word;
                            }
                            Tok::Number => {
                                let colon_number = prev == SegmentPrev::Colon
                                    && matches!(
                                        segment_key.as_str(),
                                        "deprecated" | "obsoleted" | "introduced"
                                    );
                                if !matches!(prev, SegmentPrev::Word | SegmentPrev::Dot)
                                    && !colon_number
                                {
                                    return false;
                                }
                                prev = SegmentPrev::Number;
                            }
                            Tok::Str | Tok::Rune => {
                                if prev != SegmentPrev::Colon
                                    || !matches!(segment_key.as_str(), "renamed" | "message")
                                {
                                    return false;
                                }
                                prev = SegmentPrev::Star;
                            }
                            _ => {
                                prev = SegmentPrev::Star;
                            }
                        }
                    }
                }
            }
            index += 1;
        }
        position = index;
    }
    true
}

/// Token-level validity: bracket balance over significant tokens and Swift
/// number shapes. Structural nonsense is left to the parser, which bails on
/// shapes it cannot prove.
fn valid_tokens(text: &str, toks: &[Token], sig: &[usize]) -> bool {
    if !availability_args_valid(text, toks, sig) {
        return false;
    }
    let slice = |token: &Token| {
        text.get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    };
    let mut stack: Vec<u8> = Vec::new();
    let mut prev: Option<&Token> = None;
    for (position, &index) in sig.iter().enumerate() {
        let token = &toks[index];
        if token.kind == Tok::Punct
            && text.as_bytes().get(token.start as usize).copied() == Some(b'#')
            && let Some(&next_index) = sig.get(position + 1)
        {
            let next = &toks[next_index];
            if next.kind == Tok::Word
                && next.start == token.end
                && !matches!(
                    slice(next),
                    "available"
                        | "if"
                        | "elseif"
                        | "else"
                        | "endif"
                        | "selector"
                        | "keyPath"
                        | "file"
                        | "filePath"
                        | "line"
                        | "column"
                        | "function"
                        | "dsohandle"
                        | "warning"
                        | "error"
                )
            {
                return false;
            }
        }
        if token.kind == Tok::Punct
            && text.as_bytes().get(token.start as usize).copied() == Some(b'#')
            && let Some(prev_token) = prev
            && prev_token.end == token.start
            && matches!(
                prev_token.kind,
                Tok::Word | Tok::Number | Tok::Str | Tok::Rune
            )
        {
            return false;
        }
        prev = Some(token);
        match token.kind {
            Tok::Number => {
                if !swift_number_valid(slice(token)) {
                    return false;
                }
            }
            Tok::Word => {
                if !word_valid(slice(token)) {
                    return false;
                }
            }
            Tok::Str => {
                if !swift_string_escapes_valid(slice(token)) {
                    return false;
                }
            }
            Tok::Punct => {
                let byte = text.as_bytes().get(token.start as usize).copied();
                match byte {
                    Some(b'(' | b'[' | b'{') => stack.push(byte.unwrap_or_default()),
                    Some(b')') if stack.pop() != Some(b'(') => return false,
                    Some(b']') if stack.pop() != Some(b'[') => return false,
                    Some(b'}') if stack.pop() != Some(b'{') => return false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    stack.is_empty()
}

/// Escape shapes inside one first-segment string token (continuation
/// segments start with the interpolation `)` and stay unchecked): after the
/// raw-string `#` run, a backslash with exactly that many `#` must spell a
/// plain escape, `\(` interpolation, or `\u{hex}`.
fn swift_string_escapes_valid(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.first() == Some(&b')') {
        return true;
    }
    let mut hashes = 0usize;
    while bytes.get(hashes) == Some(&b'#') {
        hashes += 1;
    }
    if bytes.get(hashes) != Some(&b'"') {
        return true;
    }
    let mut index = hashes;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        let mut after = index + 1;
        let mut run = 0usize;
        while bytes.get(after) == Some(&b'#') {
            run += 1;
            after += 1;
        }
        if hashes > 0 && run != hashes {
            index += 1;
            continue;
        }
        match bytes.get(after) {
            Some(b'0' | b'\\' | b't' | b'n' | b'r' | b'"' | b'\'' | b'(' | b'\n') => {
                index = after + 1;
            }
            Some(b'\r') if bytes.get(after + 1) == Some(&b'\n') => {
                index = after + 2;
            }
            Some(b'u') => {
                if bytes.get(after + 1) != Some(&b'{') {
                    return false;
                }
                let mut hex_end = after + 2;
                let hex_start = hex_end;
                while matches!(bytes.get(hex_end), Some(byte) if byte.is_ascii_hexdigit()) {
                    hex_end += 1;
                }
                if hex_end == hex_start || bytes.get(hex_end) != Some(&b'}') {
                    return false;
                }
                index = hex_end + 1;
            }
            _ => return false,
        }
    }
    true
}

/// A Swift number literal token as the shared lexer cuts it: hex `0x`,
/// octal `0o`, binary `0b`, or decimal digits/underscores with an optional
/// fraction and exponent marker. An exponent sign and digits after `e` are
/// separate tokens (`1e-3` lexes as `1e`, `-`, `3`), so a trailing exponent
/// marker alone is accepted here; the parser bails on the shapes that proves
/// invalid.
fn swift_number_valid(text: &str) -> bool {
    let digits_ok = |part: &[u8], radix: u32| -> bool {
        !part.is_empty()
            && !part.starts_with(b"_")
            && !part.ends_with(b"_")
            && !part.windows(2).any(|pair| pair == b"__")
            && part.iter().all(|&byte| (byte as char).is_digit(radix))
    };
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return digits_ok(hex.as_bytes(), 16);
    }
    if let Some(oct) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
        return digits_ok(oct.as_bytes(), 8);
    }
    if let Some(bin) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
        return digits_ok(bin.as_bytes(), 2);
    }
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    if let Some(exponent) = exponent
        && !exponent.is_empty()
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

/// A Swift identifier token: backtick-quoted (non-empty inside), or a Unicode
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
    /// Extension (`impl`) target when the definition sits inside one.
    owner: Option<String>,
    /// Direct `user_type` return type segment texts for the empty-name
    /// return bindings (one per path segment identifier).
    ret_types: Vec<String>,
    /// Labeled-call source identity (`name(label:...)`) for functions and
    /// initializers with parameters.
    identity: Option<String>,
}

struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    arity: u8,
    identity: Option<String>,
}

struct RawBinding {
    position: usize,
    name: String,
    type_name: String,
    declared: bool,
    call: bool,
    ret: bool,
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
    imports: Vec<Import>,
    /// Stack of enclosing extension targets, innermost last.
    impl_owner: Vec<String>,
    /// Open `#if` directive count at file level (an anchored `var` pattern
    /// only fires outside conditional compilation).
    hash_if_depth: usize,
    /// Labels and defaulted flags of the most recently parsed parameter
    /// list, for the labeled source identity of the enclosing declaration.
    param_labels: Vec<String>,
    param_defaulted: Vec<bool>,
    /// Closure bodies currently open (the `$0` shorthand is only valid there).
    closure_depth: usize,
}

/// Words that spell literal or reference atoms rather than `simple_identifier`
/// nodes (plus `Self`, which *is* one).
fn is_nonident_word(text: &str) -> bool {
    matches!(text, "true" | "false" | "nil" | "self" | "super")
}

/// Declaration modifiers consumed as part of a declaration's prefix run.
const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "fileprivate",
    "internal",
    "open",
    "final",
    "static",
    "class",
    "override",
    "mutating",
    "nonmutating",
    "convenience",
    "required",
    "weak",
    "unowned",
    "lazy",
    "optional",
    "indirect",
    "prefix",
    "postfix",
    "infix",
    "nonisolated",
    "isolated",
    "consuming",
    "borrowing",
    "sending",
];

/// Words that start a declaration after a prefix run.
const DECL_KEYWORDS: &[&str] = &[
    "func",
    "init",
    "var",
    "let",
    "subscript",
    "deinit",
    "typealias",
    "class",
    "struct",
    "enum",
    "actor",
    "protocol",
    "extension",
    "case",
    "import",
    "associatedtype",
];

fn is_modifier(text: &str) -> bool {
    MODIFIERS.contains(&text)
}

fn is_decl_keyword(text: &str) -> bool {
    DECL_KEYWORDS.contains(&text)
}

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> &'a Token {
        match self.sig.get(index) {
            Some(token_index) => &self.toks[*token_index],
            None => &self.toks[self.toks.len() - 1],
        }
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

    /// Whether a newline separates token `index` from the previous one.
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

    /// Adjacent punctuation pair at `index` starts a multi-byte operator;
    /// returns the operator text when `index` and `index+1` are adjacent
    /// punctuation tokens.
    fn op2_is(&self, index: usize, first: u8, second: u8) -> bool {
        self.punct_is(index, first)
            && self.punct_is(index + 1, second)
            && self.end_of(index) == self.byte_of(index + 1)
    }

    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    fn emit_ref(
        &mut self,
        kind: RefKind,
        name_index: usize,
        qualifier: Option<String>,
        arity: u8,
        identity: Option<String>,
    ) {
        let byte = self.byte_of(name_index);
        let name = self.text_of(name_index).to_owned();
        let entry = self.refs.entry(byte).or_insert_with(|| RawRef {
            kind,
            name: name.clone(),
            qualifier: qualifier.clone(),
            arity,
            identity: identity.clone(),
        });
        if Self::priority(kind) >= Self::priority(entry.kind) {
            entry.kind = kind;
            entry.name = name;
            entry.qualifier = qualifier;
            entry.arity = arity;
            entry.identity = identity;
        }
    }

    fn emit_named_ref(
        &mut self,
        kind: RefKind,
        byte: usize,
        name: &str,
        qualifier: Option<String>,
        arity: u8,
    ) {
        let entry = self.refs.entry(byte).or_insert_with(|| RawRef {
            kind,
            name: name.to_owned(),
            qualifier: qualifier.clone(),
            arity,
            identity: None,
        });
        if Self::priority(kind) >= Self::priority(entry.kind) {
            entry.kind = kind;
            entry.name = name.to_owned();
            entry.qualifier = qualifier;
            entry.arity = arity;
            entry.identity = None;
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
        let hi = self.sig[sig_index.min(self.sig.len().saturating_sub(1))];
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
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut kinds: Vec<SymKind> = Vec::with_capacity(self.defs.len());
        for (index, def) in self.defs.iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && (def.owner.is_some() || parent_is_type) && !parent_is_fn {
                kind = SymKind::Method;
            }
            kinds.push(kind);
            let owner = match &def.owner {
                Some(owner) => owner.clone(),
                None => match (kind == SymKind::Method && parent_is_type, parent) {
                    (true, Some(p)) => self.defs[p].name.clone(),
                    _ => String::new(),
                },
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
        // Return bindings (empty name) for functions with a captured direct
        // user_type return type; scope is the function definition itself.
        for def in &self.defs {
            for ret in &def.ret_types {
                let type_name = engine::result_type(self.path, ret);
                if !type_name.is_empty() {
                    self.bindings.push(RawBinding {
                        position: def.start,
                        name: String::new(),
                        type_name,
                        declared: true,
                        call: false,
                        ret: true,
                    });
                }
            }
        }
        let def_name_bytes: HashSet<usize> = self.defs.iter().map(|def| def.name_byte).collect();
        let local_fns: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut refs: Vec<(Ref, Option<String>)> = Vec::new();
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
            refs.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name.clone().into(),
                    qualifier: raw.qualifier.clone().map(Name::from),
                    scope: scope_of(*byte),
                    line: self.line_at(*byte),
                    byte: u32::try_from(*byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                },
                raw.identity.clone(),
            ));
        }
        refs.sort_by(|a, b| {
            (
                a.0.line,
                &a.0.name,
                a.0.kind,
                &a.0.qualifier,
                a.0.scope,
                a.0.byte,
            )
                .cmp(&(
                    b.0.line,
                    &b.0.name,
                    b.0.kind,
                    &b.0.qualifier,
                    b.0.scope,
                    b.0.byte,
                ))
        });
        let mut seen_values: HashSet<(String, Option<String>, Option<u32>)> = HashSet::default();
        refs.retain(|(reference, _)| {
            reference.kind != RefKind::Value
                || seen_values.insert((
                    reference.name.to_string(),
                    reference.qualifier.as_deref().map(str::to_owned),
                    reference.scope,
                ))
        });
        let mut source_identities: Vec<SourceIdentity> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            if let Some(identity) = &def.identity
                && let Ok(index) = u32::try_from(index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Symbol,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        for (index, (_, identity)) in refs.iter().enumerate() {
            if let Some(identity) = identity
                && let Ok(index) = u32::try_from(index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Reference,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        source_identities.sort_unstable_by_key(|entry| (entry.kind, entry.index));
        let refs: Vec<Ref> = refs.into_iter().map(|(reference, _)| reference).collect();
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
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                package: None,
                symbols,
                imports,
                refs,
                bindings,
                coverage: Coverage::Complete,
                source_identities: (!source_identities.is_empty())
                    .then(|| source_identities.into_boxed_slice()),
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

/// Shape of a parsed type for binding directness: only a plain path type
/// (`Outer.Inner`, optionally with generic arguments and `!`/`...` postfixes)
/// is a direct `user_type`.
struct TypeInfo {
    direct: bool,
    first_ident: Option<usize>,
    last_ident: Option<usize>,
    generic_count: u8,
    /// Sig range of a plain path head type (before `!`/`...`/`?` postfixes).
    head: Option<(usize, usize)>,
    /// Path-type segments `(ident index, generic argument count)` in order.
    segments: Vec<(usize, u8)>,
}

impl<'a> Skim<'a> {
    /// Dry-run: skip a balanced `open..close` token run starting at `from`
    /// (which must sit on the opener); returns the index past the closer.
    fn dry_skip_balanced(&self, mut index: usize, open: u8, close: u8) -> Option<usize> {
        if !self.punct_is(index, open) {
            return None;
        }
        let mut depth = 0usize;
        while index < self.sig.len() {
            if self.punct_is(index, open) {
                depth += 1;
            } else if self.punct_is(index, close) {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            index += 1;
        }
        None
    }

    /// Consumes a balanced `open..close` run at `pos`; errors out on EOF.
    fn skip_balanced(&mut self, open: u8, close: u8) -> Bail<()> {
        let mut depth = 0usize;
        while self.pos < self.sig.len() {
            if self.punct_is(self.pos, open) {
                depth += 1;
            } else if self.punct_is(self.pos, close) {
                depth -= 1;
                self.pos += 1;
                if depth == 0 {
                    return Ok(());
                }
                continue;
            }
            self.pos += 1;
        }
        Err(())
    }

    /// Lookahead: the sig index of the declaration keyword after an attribute
    /// and modifier run starting at `from`, when one follows.
    fn decl_ahead(&self, from: usize) -> Option<usize> {
        let mut index = from;
        loop {
            if self.punct_is(index, b'@') {
                if index + 1 >= self.sig.len() || self.tok(index + 1).kind != Tok::Word {
                    return None;
                }
                if is_control_word(self.text_of(index + 1)) {
                    return None;
                }
                index += 2;
                if self.punct_is(index, b'<') {
                    index = self.dry_skip_angles(index)?;
                }
                if self.punct_is(index, b'(') {
                    index = self.dry_skip_balanced(index, b'(', b')')?;
                }
                continue;
            }
            if index < self.sig.len() && self.tok(index).kind == Tok::Word {
                let word = self.text_of(index);
                if word == "class" {
                    let next_is_decl_or_modifier = index + 1 < self.sig.len()
                        && self.tok(index + 1).kind == Tok::Word
                        && (is_decl_keyword(self.text_of(index + 1))
                            || is_modifier(self.text_of(index + 1)));
                    if !next_is_decl_or_modifier {
                        break;
                    }
                } else if !is_modifier(word) {
                    break;
                }
                index += 1;
                if word == "private" && self.punct_is(index, b'(') {
                    // `private(set)`: exactly one `set` word inside.
                    if !(self.word_is(index + 1, "set") && self.punct_is(index + 2, b')')) {
                        return None;
                    }
                    index += 3;
                }
                continue;
            }
            break;
        }
        if index < self.sig.len()
            && self.tok(index).kind == Tok::Word
            && is_decl_keyword(self.text_of(index))
        {
            Some(index)
        } else {
            None
        }
    }

    /// Skips a balanced angle-bracket run (generic arguments) for lookahead,
    /// keeping `->` pairs inside function types from closing the run.
    fn dry_skip_angles(&self, mut index: usize) -> Option<usize> {
        if !self.punct_is(index, b'<') {
            return None;
        }
        let mut depth = 0usize;
        while index < self.sig.len() {
            if self.op2_is(index, b'-', b'>') {
                index += 2;
                continue;
            }
            if self.punct_is(index, b'<') {
                depth += 1;
            } else if self.punct_is(index, b'>') {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            index += 1;
        }
        None
    }

    /// One attribute at `pos` (`@`): emits the attribute name type reference
    /// and any generic-argument type references, skips its arguments. In a
    /// type context, a following `(...)` that leads a function type
    /// (`@escaping (Int) -> Void`) belongs to the type, not the attribute.
    fn parse_attribute(&mut self) -> Bail<()> {
        self.parse_attribute_ctx(false)
    }

    fn parse_attribute_ctx(&mut self, type_context: bool) -> Bail<()> {
        self.pos += 1; // `@`
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        if self.word_is(self.pos, "inout") {
            return Err(());
        }
        if !type_context
            || !matches!(
                self.text_of(self.pos),
                "escaping" | "autoclosure" | "noescape"
            )
        {
            self.emit_ref(RefKind::Type, self.pos, None, NO_ARITY, None);
        }
        self.pos += 1;
        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
            self.parse_generic_arg_types()?;
        }
        if self.punct_is(self.pos, b'(') {
            if let Some(past) = self.dry_skip_balanced(self.pos, b'(', b')') {
                let first = self.pos + 1;
                if first + 1 < past {
                    let first_ok = matches!(
                        self.tok(first).kind,
                        Tok::Word | Tok::Number | Tok::Str | Tok::Rune
                    ) || (self.tok(first).kind == Tok::Punct
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(first)).copied(),
                            Some(b'(' | b'[' | b'{' | b'#' | b'\\' | b'-' | b'!' | b'~')
                        ));
                    if !first_ok {
                        return Err(());
                    }
                }
                let mut index = self.pos + 1;
                let mut seg_operands = 0usize;
                let mut attr_depth = 0i32;
                while index + 1 < past {
                    if index + 2 == past
                        && self.tok(index).kind == Tok::Punct
                        && !(self.punct_is(index, b'*') && self.punct_is(index - 1, b','))
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(index)).copied(),
                            Some(
                                b'+' | b'-'
                                    | b'*'
                                    | b'/'
                                    | b'%'
                                    | b'<'
                                    | b'>'
                                    | b'='
                                    | b'&'
                                    | b'|'
                                    | b'^'
                                    | b'~'
                                    | b'?'
                                    | b':'
                                    | b'.'
                                    | b','
                            )
                        )
                    {
                        return Err(());
                    }
                    if self.punct_is(index, b';')
                        || self.punct_is(index, b'$')
                        || self.punct_is(index, b'@')
                    {
                        return Err(());
                    }
                    if self.punct_is(index, b'=') && !self.op2_is(index, b'=', b'=') {
                        return Err(());
                    }
                    if self.punct_is(index, b'<') && self.tok(index - 1).kind == Tok::Number {
                        return Err(());
                    }
                    if self.punct_is(index, b':') && self.tok(index - 1).kind == Tok::Number {
                        return Err(());
                    }
                    if self.punct_is(index, b'*') && !self.punct_is(index - 1, b',') {
                        return Err(());
                    }
                    if self.punct_is(index, b'.') && self.tok(index + 1).kind != Tok::Word {
                        return Err(());
                    }
                    if self.punct_is(index, b':') && attr_depth == 0 && seg_operands != 1 {
                        return Err(());
                    }
                    if self.tok(index).kind == Tok::Punct {
                        match self.text.as_bytes().get(self.byte_of(index)).copied() {
                            Some(b'(' | b'[' | b'{') => attr_depth += 1,
                            Some(b')' | b']' | b'}') => attr_depth -= 1,
                            Some(b',') if attr_depth == 0 => seg_operands = 0,
                            _ => {}
                        }
                    } else if matches!(
                        self.tok(index).kind,
                        Tok::Word | Tok::Number | Tok::Str | Tok::Rune
                    ) {
                        let prev_operand = index > first
                            && matches!(
                                self.tok(index - 1).kind,
                                Tok::Word | Tok::Number | Tok::Rune
                            )
                            && self.tok(index).kind != Tok::Str;
                        if prev_operand
                            && !(attr_depth == 0
                                && seg_operands == 1
                                && self.tok(index - 1).kind == Tok::Word
                                && self.tok(index).kind == Tok::Number)
                        {
                            return Err(());
                        }
                        seg_operands += 1;
                    }
                    index += 1;
                }
            }
            let skip_args = !type_context
                || !(self
                    .dry_skip_balanced(self.pos, b'(', b')')
                    .is_some_and(|past| self.op2_is(past, b'-', b'>')));
            if skip_args {
                self.skip_balanced(b'(', b')')?;
            }
        }
        Ok(())
    }

    /// Consumes the attribute and modifier run the lookahead committed to.
    fn parse_prefix_run(&mut self) -> Bail<()> {
        loop {
            if self.punct_is(self.pos, b'@') {
                self.parse_attribute()?;
                continue;
            }
            if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
                let word = self.text_of(self.pos).to_owned();
                if word == "class" {
                    let next_is_decl_or_modifier = self.pos + 1 < self.sig.len()
                        && self.tok(self.pos + 1).kind == Tok::Word
                        && (is_decl_keyword(self.text_of(self.pos + 1))
                            || is_modifier(self.text_of(self.pos + 1)));
                    if !next_is_decl_or_modifier {
                        break;
                    }
                } else if !is_modifier(&word) {
                    break;
                }
                self.pos += 1;
                if word == "private" && self.punct_is(self.pos, b'(') {
                    if !(self.word_is(self.pos + 1, "set") && self.punct_is(self.pos + 2, b')')) {
                        return Err(());
                    }
                    self.pos += 3;
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    /// `async` / `throws` / `rethrows` markers (with a typed-throws type).
    fn parse_marker_run(&mut self) -> Bail<bool> {
        let mut any = false;
        while self.pos < self.sig.len()
            && matches!(self.text_of(self.pos), "async" | "throws" | "rethrows")
            && self.tok(self.pos).kind == Tok::Word
        {
            let throws = self.word_is(self.pos, "throws");
            self.pos += 1;
            any = true;
            if throws && self.punct_is(self.pos, b'(') {
                self.pos += 1;
                self.parse_type()?;
                if !self.punct_is(self.pos, b')') {
                    return Err(());
                }
                self.pos += 1;
            }
        }
        Ok(any)
    }

    /// Generic argument types at `<`: returns the top-level argument count.
    fn parse_generic_arg_types(&mut self) -> Bail<u8> {
        self.pos += 1; // `<`
        let mut count = 0u8;
        loop {
            self.parse_type()?;
            count = count.saturating_add(1).min(254);
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            break;
        }
        if !self.punct_is(self.pos, b'>') {
            return Err(());
        }
        self.pos += 1;
        Ok(count)
    }

    /// Generic parameter list at `<` (declaration site): names are not
    /// references, constraint types are.
    fn parse_generic_params(&mut self) -> Bail<()> {
        self.pos += 1; // `<`
        loop {
            if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            self.pos += 1;
            if self.punct_is(self.pos, b':') {
                self.pos += 1;
                self.parse_type()?;
            } else if self.op2_is(self.pos, b'=', b'=') {
                self.pos += 2;
                self.parse_type()?;
            }
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            break;
        }
        if !self.punct_is(self.pos, b'>') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    /// A `where` clause at `pos`: subjects are not references, constraint
    /// types are. Stops before the body brace or the clause end.
    fn parse_where(&mut self) -> Bail<()> {
        self.pos += 1; // `where`
        loop {
            if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            self.pos += 1;
            while self.punct_is(self.pos, b'.') && self.tok(self.pos + 1).kind == Tok::Word {
                self.pos += 2;
            }
            if self.punct_is(self.pos, b'<')
                && !self.gap_before(self.pos)
                && let Some(past) = self.dry_skip_angles(self.pos)
            {
                self.pos = past;
            }
            if self.punct_is(self.pos, b':') {
                self.pos += 1;
            } else if self.op2_is(self.pos, b'=', b'=') {
                self.pos += 2;
            } else {
                return Err(());
            }
            self.parse_type()?;
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            break;
        }
        Ok(())
    }

    /// An inheritance list after `:`: the first identifier of each type is
    /// the `implement` reference, the rest are type references.
    fn parse_inheritance(&mut self) -> Bail<()> {
        self.pos += 1; // `:`
        loop {
            let info = self.parse_type()?;
            if !info.direct || info.segments.is_empty() {
                return Err(());
            }
            for (segment, generic_count) in info.segments {
                self.emit_ref(RefKind::Implement, segment, None, generic_count, None);
            }
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            break;
        }
        Ok(())
    }

    /// Parses one type at `pos`, emitting type references.
    fn parse_type(&mut self) -> Bail<TypeInfo> {
        if self.pos >= self.sig.len() {
            return Err(());
        }
        while self.punct_is(self.pos, b'@') {
            self.parse_attribute_ctx(true)?;
        }
        if self.word_is(self.pos, "some") || self.word_is(self.pos, "any") {
            self.pos += 1;
            let inner = self.parse_type()?;
            return Ok(TypeInfo {
                direct: false,
                first_ident: inner.first_ident,
                last_ident: inner.last_ident,
                generic_count: 0,
                head: inner.head,
                segments: inner.segments,
            });
        }
        if self.word_is(self.pos, "inout") {
            self.pos += 1;
            let inner = self.parse_type()?;
            return Ok(TypeInfo {
                direct: false,
                first_ident: inner.first_ident,
                last_ident: inner.last_ident,
                generic_count: inner.generic_count,
                head: inner.head,
                segments: inner.segments,
            });
        }
        let mut info = if self.punct_is(self.pos, b'[') {
            self.pos += 1;
            self.parse_type()?;
            if self.punct_is(self.pos, b':') {
                self.pos += 1;
                self.parse_type()?;
            }
            if !self.punct_is(self.pos, b']') {
                return Err(());
            }
            self.pos += 1;
            TypeInfo {
                direct: false,
                first_ident: None,
                last_ident: None,
                generic_count: 0,
                head: None,
                segments: Vec::new(),
            }
        } else if self.punct_is(self.pos, b'(') {
            self.pos += 1;
            loop {
                if self.punct_is(self.pos, b')') {
                    break;
                }
                if self.pos < self.sig.len()
                    && self.tok(self.pos).kind == Tok::Word
                    && self.punct_is(self.pos + 1, b':')
                {
                    self.pos += 2;
                }
                self.parse_type()?;
                if self.punct_is(self.pos, b',') {
                    self.pos += 1;
                    continue;
                }
                break;
            }
            if !self.punct_is(self.pos, b')') {
                return Err(());
            }
            self.pos += 1;
            TypeInfo {
                direct: false,
                first_ident: None,
                last_ident: None,
                generic_count: 0,
                head: None,
                segments: Vec::new(),
            }
        } else if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
            let first = self.pos;
            self.emit_ref(RefKind::Type, self.pos, None, NO_ARITY, None);
            self.pos += 1;
            let mut generic_count = 0u8;
            let mut last_ident = first;
            let mut segments: Vec<(usize, u8)> = Vec::new();
            let mut direct = true;
            loop {
                if self.punct_is(self.pos, b'.')
                    && self.tok(self.pos + 1).kind == Tok::Word
                    && matches!(self.text_of(self.pos + 1), "Type" | "Protocol")
                {
                    self.emit_ref(RefKind::Type, self.pos + 1, None, NO_ARITY, None);
                    self.pos += 2;
                    direct = false;
                    break;
                }
                if self.punct_is(self.pos, b'.') && self.tok(self.pos + 1).kind == Tok::Word {
                    self.emit_ref(RefKind::Type, self.pos + 1, None, NO_ARITY, None);
                    segments.push((last_ident, generic_count));
                    last_ident = self.pos + 1;
                    self.pos += 2;
                    generic_count = 0;
                    continue;
                }
                if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
                    generic_count = self.parse_generic_arg_types()?;
                    continue;
                }
                break;
            }
            segments.push((last_ident, generic_count));
            TypeInfo {
                direct,
                first_ident: Some(first),
                last_ident: Some(last_ident),
                generic_count,
                head: Some((first, self.pos)),
                segments,
            }
        } else {
            return Err(());
        };
        loop {
            if self.punct_is(self.pos, b'?') {
                self.pos += 1;
                info.direct = false;
                continue;
            }
            if self.punct_is(self.pos, b'!') {
                self.pos += 1;
                continue;
            }
            if self.op2_is(self.pos, b'.', b'.')
                && self.punct_is(self.pos + 2, b'.')
                && self.end_of(self.pos + 1) == self.byte_of(self.pos + 2)
            {
                self.pos += 3;
                continue;
            }
            if self.pos < self.sig.len()
                && self.tok(self.pos).kind == Tok::Word
                && matches!(self.text_of(self.pos), "async" | "throws" | "rethrows")
            {
                self.parse_marker_run()?;
                if !self.op2_is(self.pos, b'-', b'>') {
                    return Err(());
                }
            }
            if self.op2_is(self.pos, b'-', b'>') {
                self.pos += 2;
                self.parse_type()?;
                info.direct = false;
                continue;
            }
            if self.punct_is(self.pos, b'&') {
                self.pos += 1;
                self.parse_type()?;
                info.direct = false;
                continue;
            }
            break;
        }
        Ok(info)
    }
}

/// Declaration contexts that change capture.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    File,
    TypeBody,
    EnumBody,
    ProtocolBody,
    Block,
}

impl<'a> Skim<'a> {
    /// Consumes a `#if`/`#elseif`/`#else`/`#endif` directive line when one
    /// starts at `pos`. Conditional-compilation bodies stay transparent.
    fn skip_hash_directive(&mut self) -> Bail<bool> {
        if !self.punct_is(self.pos, b'#')
            || self.tok(self.pos + 1).kind != Tok::Word
            || (self.pos > 0 && !self.gap_before(self.pos))
        {
            return Ok(false);
        }
        let word = self.text_of(self.pos + 1);
        match word {
            "if" => self.hash_if_depth += 1,
            "endif" => {
                if self.hash_if_depth == 0 {
                    return Err(());
                }
                self.hash_if_depth -= 1;
            }
            "elseif" | "else" => {
                if self.hash_if_depth == 0 {
                    return Err(());
                }
            }
            _ => return Ok(false),
        }
        let line = self.tok(self.pos).line;
        let directive_start = self.pos;
        let mut prev_word = false;
        let mut directive_question = false;
        let mut known_depth = 0i32;
        let mut known_pending = false;
        let mut directive_tokens = 0usize;
        while self.pos < self.sig.len() && self.tok(self.pos).line == line {
            if directive_tokens >= 2 {
                if directive_tokens == 2 {
                    let first_ok =
                        matches!(self.tok(self.pos).kind, Tok::Word | Tok::Number | Tok::Str)
                            || (self.tok(self.pos).kind == Tok::Punct
                                && matches!(
                                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                                    Some(b'!' | b'(')
                                ));
                    if !first_ok {
                        return Err(());
                    }
                }
                if self.punct_is(self.pos, b'?') && !self.op2_is(self.pos, b'?', b'.') {
                    directive_question = true;
                }
                if self.punct_is(self.pos, b':') {
                    if !directive_question {
                        return Err(());
                    }
                    directive_question = false;
                }
                if self.tok(self.pos).kind == Tok::Word && prev_word {
                    return Err(());
                }
                if (self.punct_is(self.pos, b'<') || self.punct_is(self.pos, b'.'))
                    && known_depth > 0
                {
                    return Err(());
                }
                if self.tok(self.pos).kind == Tok::Word
                    && matches!(
                        self.text_of(self.pos),
                        "canImport" | "os" | "arch" | "swift" | "targetEnvironment"
                    )
                    && self.punct_is(self.pos + 1, b'(')
                {
                    known_pending = true;
                } else if self.punct_is(self.pos, b'(') && known_pending {
                    known_depth += 1;
                    known_pending = false;
                } else if self.punct_is(self.pos, b'(') && known_depth > 0 {
                    known_depth += 1;
                } else if self.punct_is(self.pos, b')') && known_depth > 0 {
                    known_depth -= 1;
                }
                if (self.punct_is(self.pos, b'<') || self.punct_is(self.pos, b'.'))
                    && self.pos > 1
                    && ((self.punct_is(self.pos - 1, b'(')
                        && matches!(
                            self.text_of(self.pos - 2),
                            "canImport" | "os" | "arch" | "swift" | "targetEnvironment"
                        ))
                        || matches!(
                            self.text_of(self.pos - 1),
                            "canImport" | "os" | "arch" | "swift" | "targetEnvironment"
                        ))
                {
                    return Err(());
                }
                if self.punct_is(self.pos, b'{')
                    || self.punct_is(self.pos, b'}')
                    || self.punct_is(self.pos, b';')
                    || self.punct_is(self.pos, b'$')
                    || self.punct_is(self.pos, b'@')
                    || (self.punct_is(self.pos, b'=') && !self.op2_is(self.pos, b'=', b'='))
                {
                    return Err(());
                }
                prev_word = self.tok(self.pos).kind == Tok::Word;
            }
            directive_tokens += 1;
            self.pos += 1;
        }
        if directive_tokens > 2 {
            let last = self.pos - 1;
            if self.tok(last).kind == Tok::Punct
                && matches!(
                    self.text.as_bytes().get(self.byte_of(last)).copied(),
                    Some(
                        b'+' | b'-'
                            | b'*'
                            | b'/'
                            | b'%'
                            | b'<'
                            | b'>'
                            | b'='
                            | b'&'
                            | b'|'
                            | b'^'
                            | b'~'
                            | b'?'
                            | b':'
                            | b'.'
                            | b','
                    )
                )
            {
                return Err(());
            }
        }
        if matches!(word, "if" | "elseif") {
            self.directive_value_refs(directive_start, line);
        }
        Ok(true)
    }

    /// Value references from unknown call-like `#if` conditions: the known
    /// compiler-condition names (`canImport`, `os`, ...) take identifier
    /// arguments, anything else parses as an expression whose parenthesized
    /// first arguments are value references.
    fn directive_value_refs(&mut self, start: usize, line: u32) {
        let mut index = start;
        while index < self.sig.len() && self.tok(index).line == line {
            if self.tok(index).kind == Tok::Word
                && self.punct_is(index + 1, b'(')
                && !matches!(
                    self.text_of(index),
                    "canImport" | "os" | "arch" | "swift" | "targetEnvironment"
                )
                && let Some(past) = self.dry_skip_balanced(index + 1, b'(', b')')
            {
                let mut inner = index + 2;
                while inner + 1 < past {
                    if self.tok(inner).kind == Tok::Word
                        && !is_nonident_word(self.text_of(inner))
                        && (self.punct_is(inner - 1, b'(') || self.punct_is(inner - 1, b','))
                    {
                        self.emit_ref(RefKind::Value, inner, None, NO_ARITY, None);
                    }
                    inner += 1;
                }
                let mut labels: Vec<String> = Vec::new();
                if index + 2 < past - 1 {
                    let mut depth = 0i32;
                    let mut seg_start = index + 2;
                    let mut cursor = index + 2;
                    loop {
                        if cursor >= past - 1 {
                            labels.push(
                                if self.tok(seg_start).kind == Tok::Word
                                    && seg_start + 2 < cursor
                                    && self.punct_is(seg_start + 1, b':')
                                    && !self.op2_is(seg_start + 1, b':', b':')
                                {
                                    self.text_of(seg_start).to_owned()
                                } else {
                                    "_".to_owned()
                                },
                            );
                            break;
                        }
                        if self.tok(cursor).kind == Tok::Punct {
                            let byte = self.text.as_bytes().get(self.byte_of(cursor)).copied();
                            match byte {
                                Some(b'(' | b'[' | b'{') => depth += 1,
                                Some(b')' | b']' | b'}') => depth -= 1,
                                Some(b',') if depth == 0 => {
                                    labels.push(
                                        if self.tok(seg_start).kind == Tok::Word
                                            && seg_start + 2 < cursor
                                            && self.punct_is(seg_start + 1, b':')
                                            && !self.op2_is(seg_start + 1, b':', b':')
                                        {
                                            self.text_of(seg_start).to_owned()
                                        } else {
                                            "_".to_owned()
                                        },
                                    );
                                    seg_start = cursor + 1;
                                }
                                _ => {}
                            }
                        }
                        cursor += 1;
                    }
                }
                let arity = labels.len().min(255) as u8;
                let identity = swift_labeled_identity(self.text_of(index), &labels, None);
                if index != start + 2 {
                    let qualifier = if index >= 2
                        && self.punct_is(index - 1, b'.')
                        && self.tok(index - 2).kind == Tok::Word
                    {
                        self.text
                            .get(self.byte_of(start)..self.end_of(index - 2))
                            .map(str::to_owned)
                    } else {
                        None
                    };
                    self.emit_ref(RefKind::Call, index, qualifier, arity, identity);
                }
                index = past;
                continue;
            }
            index += 1;
        }
    }

    fn parse_file(&mut self) -> Bail<()> {
        let mut seen_decl = false;
        while self.pos < self.sig.len() {
            if self.punct_is(self.pos, b';') {
                if !seen_decl || self.gap_before(self.pos) {
                    return Err(());
                }
                self.pos += 1;
                seen_decl = false;
                continue;
            }
            seen_decl = true;
            if self.skip_hash_directive()? {
                continue;
            }
            if !self.at_boundary() {
                return Err(());
            }
            let Some(decl_idx) = self.decl_ahead(self.pos) else {
                return Err(());
            };
            let start = self.pos;
            self.parse_decl(start, decl_idx, Ctx::File)?;
        }
        if self.hash_if_depth != 0 {
            return Err(());
        }
        Ok(())
    }

    /// Members of a type, enum, or protocol body up to (not consuming) `}`.
    fn parse_members(&mut self, ctx: Ctx) -> Bail<()> {
        let depth0 = self.hash_if_depth;
        let mut seen_member = false;
        loop {
            if self.pos >= self.sig.len() || self.punct_is(self.pos, b'}') {
                break;
            }
            if self.punct_is(self.pos, b';') {
                if !seen_member || self.gap_before(self.pos) {
                    return Err(());
                }
                self.pos += 1;
                if self.punct_is(self.pos, b'}') {
                    return Err(());
                }
                seen_member = false;
                continue;
            }
            seen_member = true;
            if self.skip_hash_directive()? {
                continue;
            }
            if !self.at_boundary() {
                return Err(());
            }
            let Some(decl_idx) = self.decl_ahead(self.pos) else {
                return Err(());
            };
            let start = self.pos;
            self.parse_decl(start, decl_idx, ctx)?;
        }
        if self.hash_if_depth != depth0 {
            return Err(());
        }
        Ok(())
    }

    /// Dispatches one declaration whose prefix run starts at `start_idx` and
    /// whose keyword sits at `decl_idx` (lookahead-proven).
    fn parse_decl(&mut self, start_idx: usize, _decl_idx: usize, ctx: Ctx) -> Bail<()> {
        self.parse_prefix_run()?;
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let kw = self.text_of(self.pos).to_owned();
        match kw.as_str() {
            "func" => self.parse_function(start_idx, ctx),
            "init" => match ctx {
                Ctx::TypeBody | Ctx::EnumBody | Ctx::ProtocolBody => {
                    self.parse_init(start_idx, ctx)
                }
                _ => Err(()),
            },
            "var" | "let" => match ctx {
                Ctx::ProtocolBody => self.parse_protocol_property(),
                _ => self.parse_property(start_idx, ctx),
            },
            "subscript" => match ctx {
                Ctx::TypeBody | Ctx::EnumBody | Ctx::ProtocolBody => self.parse_subscript(ctx),
                _ => Err(()),
            },
            "deinit" => match ctx {
                Ctx::TypeBody | Ctx::EnumBody => self.parse_deinit(),
                _ => Err(()),
            },
            "typealias" => self.parse_typealias(start_idx),
            "class" | "struct" | "enum" | "actor" => self.parse_type_decl(start_idx),
            "protocol" => {
                if ctx == Ctx::File {
                    self.parse_protocol_decl(start_idx)
                } else {
                    Err(())
                }
            }
            "extension" => {
                if ctx == Ctx::File {
                    self.parse_extension(start_idx)
                } else {
                    Err(())
                }
            }
            "case" => {
                if ctx == Ctx::EnumBody {
                    self.parse_case_entry(start_idx)
                } else {
                    Err(())
                }
            }
            "import" => {
                if ctx == Ctx::File {
                    self.parse_import(start_idx)
                } else {
                    Err(())
                }
            }
            "associatedtype" => {
                if ctx == Ctx::ProtocolBody {
                    self.parse_associatedtype()
                } else {
                    Err(())
                }
            }
            _ => Err(()),
        }
    }

    fn push_def(&mut self, def: RawDef) -> usize {
        self.defs.push(def);
        self.defs.len() - 1
    }

    fn parse_type_decl(&mut self, start_idx: usize) -> Bail<()> {
        let kw = self.text_of(self.pos).to_owned();
        self.pos += 1;
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_idx = self.pos;
        let name = self.text_of(name_idx).to_owned();
        self.pos += 1;
        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
            self.parse_generic_params()?;
        }
        if self.punct_is(self.pos, b':') {
            self.parse_inheritance()?;
        }
        if self.word_is(self.pos, "where") {
            self.parse_where()?;
        }
        if !self.punct_is(self.pos, b'{') {
            return Err(());
        }
        let body_byte = self.byte_of(self.pos);
        self.pos += 1;
        let kind = match kw.as_str() {
            "class" | "actor" => SymKind::Class,
            "struct" => SymKind::Struct,
            _ => SymKind::Enum,
        };
        let start_byte = self.byte_of(start_idx);
        let def_pos = self.push_def(RawDef {
            start: start_byte,
            end: 0,
            name,
            kind,
            name_byte: self.byte_of(name_idx),
            body_start: Some(body_byte),
            doc: self.doc_for(start_byte, start_idx),
            owner: self.impl_owner.last().cloned(),
            ret_types: Vec::new(),
            identity: None,
        });
        if kw == "enum" {
            self.parse_members(Ctx::EnumBody)?;
        } else {
            self.parse_members(Ctx::TypeBody)?;
        }
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        let end = self.end_of(self.pos - 1);
        self.defs[def_pos].end = end;
        Ok(())
    }

    fn parse_protocol_decl(&mut self, start_idx: usize) -> Bail<()> {
        self.pos += 1; // `protocol`
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_idx = self.pos;
        let name = self.text_of(name_idx).to_owned();
        self.pos += 1;
        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
            self.parse_generic_params()?;
        }
        if self.punct_is(self.pos, b':') {
            self.parse_inheritance()?;
        }
        if self.word_is(self.pos, "where") {
            self.parse_where()?;
        }
        if !self.punct_is(self.pos, b'{') {
            return Err(());
        }
        let body_byte = self.byte_of(self.pos);
        self.pos += 1;
        let start_byte = self.byte_of(start_idx);
        let def_pos = self.push_def(RawDef {
            start: start_byte,
            end: 0,
            name,
            kind: SymKind::Iface,
            name_byte: self.byte_of(name_idx),
            body_start: Some(body_byte),
            doc: self.doc_for(start_byte, start_idx),
            owner: self.impl_owner.last().cloned(),
            ret_types: Vec::new(),
            identity: None,
        });
        self.parse_members(Ctx::ProtocolBody)?;
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        let end = self.end_of(self.pos - 1);
        self.defs[def_pos].end = end;
        Ok(())
    }

    fn parse_extension(&mut self, _start_idx: usize) -> Bail<()> {
        self.pos += 1; // `extension`
        let info = self.parse_type()?;
        let owner = info
            .segments
            .first()
            .map(|(index, _)| self.text_of(*index).to_owned())
            .unwrap_or_default();
        if self.punct_is(self.pos, b':') {
            self.parse_inheritance()?;
        }
        if self.word_is(self.pos, "where") {
            self.parse_where()?;
        }
        if !self.punct_is(self.pos, b'{') {
            return Err(());
        }
        self.pos += 1;
        self.impl_owner.push(owner);
        let result = self.parse_members(Ctx::TypeBody);
        self.impl_owner.pop();
        result?;
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    fn parse_case_entry(&mut self, start_idx: usize) -> Bail<()> {
        self.pos += 1; // `case`
        let mut last_name: usize;
        loop {
            let mut entry_payload = false;
            if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                return Err(());
            }
            last_name = self.pos;
            self.pos += 1;
            if self.punct_is(self.pos, b'(') {
                entry_payload = true;
                self.pos += 1;
                loop {
                    if self.punct_is(self.pos, b')') {
                        break;
                    }
                    self.parse_type()?;
                    if self.punct_is(self.pos, b',') {
                        self.pos += 1;
                        continue;
                    }
                    break;
                }
                if !self.punct_is(self.pos, b')') {
                    return Err(());
                }
                self.pos += 1;
            }
            if self.punct_is(self.pos, b'=') && !self.op2_is(self.pos, b'=', b'=') {
                if entry_payload {
                    return Err(());
                }
                self.pos += 1;
                let before = self.pos;
                self.scan_steps(ScanMode::UntilComma)?;
                if self.pos == before {
                    return Err(());
                }
            }
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                continue;
            }
            break;
        }
        if self.punct_is(self.pos, b';') {
            self.pos += 1;
        }
        let name_idx = last_name;
        let start_byte = self.byte_of(start_idx);
        let end = self.end_of(self.pos - 1);
        self.push_def(RawDef {
            start: start_byte,
            end,
            name: self.text_of(name_idx).to_owned(),
            kind: SymKind::Const,
            name_byte: self.byte_of(name_idx),
            body_start: None,
            doc: self.doc_for(start_byte, start_idx),
            owner: self.impl_owner.last().cloned(),
            ret_types: Vec::new(),
            identity: None,
        });
        Ok(())
    }

    fn parse_typealias(&mut self, start_idx: usize) -> Bail<()> {
        self.pos += 1; // `typealias`
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_idx = self.pos;
        let name = self.text_of(name_idx).to_owned();
        self.pos += 1;
        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
            self.parse_generic_params()?;
        }
        if !self.punct_is(self.pos, b'=') || self.op2_is(self.pos, b'=', b'=') {
            return Err(());
        }
        self.pos += 1;
        self.parse_type()?;
        let start_byte = self.byte_of(start_idx);
        let end = self.end_of(self.pos - 1);
        self.push_def(RawDef {
            start: start_byte,
            end,
            name,
            kind: SymKind::Alias,
            name_byte: self.byte_of(name_idx),
            body_start: None,
            doc: self.doc_for(start_byte, start_idx),
            owner: self.impl_owner.last().cloned(),
            ret_types: Vec::new(),
            identity: None,
        });
        Ok(())
    }

    fn parse_associatedtype(&mut self) -> Bail<()> {
        self.pos += 1; // `associatedtype`
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let name_idx = self.pos;
        self.pos += 1;
        let _ = name_idx;
        if self.punct_is(self.pos, b':') {
            self.pos += 1;
            self.parse_type()?;
        }
        if self.punct_is(self.pos, b'=') {
            self.pos += 1;
            self.parse_type()?;
        }
        Ok(())
    }

    fn parse_protocol_property(&mut self) -> Bail<()> {
        self.pos += 1; // `var` / `let`
        if self.tok(self.pos).kind == Tok::Word {
            self.pos += 1;
        } else if self.punct_is(self.pos, b'(') {
            self.skip_balanced(b'(', b')')?;
        } else {
            return Err(());
        }
        if self.punct_is(self.pos, b':') {
            self.pos += 1;
            self.parse_type()?;
        }
        if self.punct_is(self.pos, b'{') {
            self.pos += 1;
            let mut accessors = 0usize;
            while self.tok(self.pos).kind == Tok::Word
                && matches!(self.text_of(self.pos), "get" | "set")
            {
                accessors += 1;
                self.pos += 1;
            }
            if accessors == 0 || !self.punct_is(self.pos, b'}') {
                return Err(());
            }
            self.pos += 1;
        } else if self.punct_is(self.pos, b'=') {
            return Err(());
        }
        Ok(())
    }

    /// Skips tokens up to and including the matching `}` of an already
    /// consumed `{`, without scanning them.
    fn parse_import(&mut self, start_idx: usize) -> Bail<()> {
        self.pos += 1; // `import`
        if self.pos < self.sig.len()
            && self.tok(self.pos).kind == Tok::Word
            && matches!(
                self.text_of(self.pos),
                "class" | "struct" | "enum" | "protocol" | "typealias"
            )
        {
            self.pos += 1;
        }
        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        let path_start = self.byte_of(self.pos);
        let path_end_idx = self.pos;
        self.pos += 1;
        let mut last = path_end_idx;
        while self.punct_is(self.pos, b'.') && self.tok(self.pos + 1).kind == Tok::Word {
            self.pos += 2;
            last = self.pos - 1;
        }
        let spec: String = self
            .text
            .get(path_start..self.end_of(last))
            .unwrap_or_default()
            .to_owned();
        self.imports.push(Import {
            spec: spec.into(),
            line: self.line_at(self.byte_of(start_idx)),
            ..Import::default()
        });
        Ok(())
    }

    fn parse_function(&mut self, start_idx: usize, ctx: Ctx) -> Bail<()> {
        self.pos += 1; // `func`
        let mut name_idx: Option<usize> = None;
        if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
            name_idx = Some(self.pos);
            self.pos += 1;
        } else {
            // Operator declaration: consume the operator name puncts as one
            // byte-adjacent run; a lone `=` is no declarable operator.
            let name_start = self.pos;
            let mut consumed = false;
            while self.pos < self.sig.len()
                && self.tok(self.pos).kind == Tok::Punct
                && (self.pos == name_start || self.byte_of(self.pos) == self.end_of(self.pos - 1))
                && !matches!(
                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                    Some(
                        b'(' | b')'
                            | b'['
                            | b']'
                            | b'{'
                            | b'}'
                            | b','
                            | b';'
                            | b':'
                            | b'$'
                            | b'@'
                            | b'#'
                    )
                )
            {
                self.pos += 1;
                consumed = true;
            }
            if !consumed {
                return Err(());
            }
            let name_text = self
                .text
                .get(self.byte_of(name_start)..self.end_of(self.pos - 1))
                .unwrap_or_default();
            if name_text == "=" || name_text.contains('.') {
                return Err(());
            }
        }
        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
            self.parse_generic_params()?;
        }
        self.parse_params()?;
        let param_labels = std::mem::take(&mut self.param_labels);
        let param_defaulted = std::mem::take(&mut self.param_defaulted);
        self.parse_marker_run()?;
        let mut ret_types: Vec<String> = Vec::new();
        if self.op2_is(self.pos, b'-', b'>') {
            self.pos += 2;
            let info = self.parse_type()?;
            if info.direct && ctx != Ctx::ProtocolBody {
                ret_types = info
                    .segments
                    .iter()
                    .map(|(index, _)| self.text_of(*index).to_owned())
                    .collect();
            }
        }
        if self.word_is(self.pos, "where") {
            self.parse_where()?;
        }
        let (body_start, end) = if self.punct_is(self.pos, b'{') {
            if ctx == Ctx::ProtocolBody {
                return Err(());
            }
            let body = self.byte_of(self.pos);
            self.pos += 1;
            self.parse_statements(false)?;
            if !self.punct_is(self.pos, b'}') {
                return Err(());
            }
            self.pos += 1;
            (Some(body), self.end_of(self.pos - 1))
        } else {
            if ctx != Ctx::ProtocolBody {
                return Err(());
            }
            (None, self.end_of(self.pos - 1))
        };
        if let Some(name_idx) = name_idx {
            let start_byte = self.byte_of(start_idx);
            self.push_def(RawDef {
                start: start_byte,
                end,
                name: self.text_of(name_idx).to_owned(),
                kind: if ctx == Ctx::ProtocolBody {
                    SymKind::Method
                } else {
                    SymKind::Fn
                },
                name_byte: self.byte_of(name_idx),
                body_start,
                doc: self.doc_for(start_byte, start_idx),
                owner: self.impl_owner.last().cloned(),
                ret_types,
                identity: swift_labeled_identity(
                    self.text_of(name_idx),
                    &param_labels,
                    Some(&param_defaulted),
                ),
            });
        }
        Ok(())
    }

    fn parse_init(&mut self, start_idx: usize, ctx: Ctx) -> Bail<()> {
        let kw_idx = self.pos;
        self.pos += 1; // `init`
        if self.punct_is(self.pos, b'?') || self.punct_is(self.pos, b'!') {
            self.pos += 1;
        }
        self.parse_params()?;
        let param_labels = std::mem::take(&mut self.param_labels);
        let param_defaulted = std::mem::take(&mut self.param_defaulted);
        let identity = swift_labeled_identity("init", &param_labels, Some(&param_defaulted));
        self.parse_marker_run()?;
        if self.op2_is(self.pos, b'-', b'>') {
            return Err(());
        }
        let (body_start, end) = if self.punct_is(self.pos, b'{') {
            if ctx == Ctx::ProtocolBody {
                return Err(());
            }
            let body = self.byte_of(self.pos);
            self.pos += 1;
            self.parse_statements(false)?;
            if !self.punct_is(self.pos, b'}') {
                return Err(());
            }
            self.pos += 1;
            (Some(body), self.end_of(self.pos - 1))
        } else {
            if ctx != Ctx::ProtocolBody {
                return Err(());
            }
            (None, self.end_of(self.pos - 1))
        };
        let start_byte = self.byte_of(start_idx);
        self.push_def(RawDef {
            start: start_byte,
            end,
            name: "init".to_owned(),
            kind: SymKind::Method,
            name_byte: self.byte_of(kw_idx),
            body_start,
            doc: self.doc_for(start_byte, start_idx),
            owner: self.impl_owner.last().cloned(),
            ret_types: Vec::new(),
            identity,
        });
        Ok(())
    }

    fn parse_subscript(&mut self, ctx: Ctx) -> Bail<()> {
        self.pos += 1; // `subscript`
        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
            self.parse_generic_params()?;
        }
        self.parse_params()?;
        self.parse_marker_run()?;
        if !self.op2_is(self.pos, b'-', b'>') {
            return Err(());
        }
        self.pos += 2;
        self.parse_type()?;
        if self.word_is(self.pos, "where") {
            self.parse_where()?;
        }
        if self.punct_is(self.pos, b'{') {
            self.pos += 1;
            if ctx == Ctx::ProtocolBody {
                let mut accessors = 0usize;
                while self.tok(self.pos).kind == Tok::Word
                    && matches!(self.text_of(self.pos), "get" | "set")
                {
                    accessors += 1;
                    self.pos += 1;
                }
                if accessors == 0 || !self.punct_is(self.pos, b'}') {
                    return Err(());
                }
                self.pos += 1;
            } else {
                self.parse_statements(false)?;
                if !self.punct_is(self.pos, b'}') {
                    return Err(());
                }
                self.pos += 1;
            }
            return Ok(());
        }
        if ctx != Ctx::ProtocolBody {
            return Err(());
        }
        Ok(())
    }

    fn parse_deinit(&mut self) -> Bail<()> {
        self.pos += 1; // `deinit`
        if !self.punct_is(self.pos, b'{') {
            return Err(());
        }
        self.pos += 1;
        self.parse_statements(false)?;
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    /// A parameter list at `(`: emits parameter bindings and scans types and
    /// default values.
    fn parse_params(&mut self) -> Bail<()> {
        if !self.punct_is(self.pos, b'(') {
            return Err(());
        }
        self.param_labels.clear();
        self.param_defaulted.clear();
        self.pos += 1;
        if self.punct_is(self.pos, b')') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            let param_start = self.pos;
            let mut had_attribute = false;
            let mut idents: Vec<usize> = Vec::new();
            loop {
                if self.punct_is(self.pos, b'@') {
                    if !idents.is_empty() {
                        return Err(());
                    }
                    had_attribute = true;
                    self.parse_attribute()?;
                    continue;
                }
                if self.punct_is(self.pos, b':') {
                    self.pos += 1;
                    break;
                }
                if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
                    idents.push(self.pos);
                    self.pos += 1;
                    continue;
                }
                return Err(());
            }
            if idents.len() > 2 {
                return Err(());
            }
            let internal = *idents.last().ok_or(())?;
            let label = if idents.len() == 2 {
                self.text_of(idents[0]).to_owned()
            } else {
                self.text_of(internal).to_owned()
            };
            let mut defaulted = false;
            let type_start = self.pos;
            let info = self.parse_type()?;
            if info.direct {
                let (head_start, head_end) = info.head.unwrap_or((type_start, self.pos));
                let type_text = self
                    .text
                    .get(self.byte_of(head_start)..self.end_of(head_end - 1))
                    .unwrap_or_default();
                let type_name = engine::declared_type(self.path, type_text)
                    .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned());
                self.bindings.push(RawBinding {
                    position: if had_attribute {
                        self.byte_of(internal)
                    } else {
                        self.byte_of(param_start)
                    },
                    name: self.text_of(internal).to_owned(),
                    type_name,
                    declared: true,
                    call: false,
                    ret: false,
                });
            }
            if self.punct_is(self.pos, b'=') {
                if self.op2_is(self.pos, b'=', b'=') {
                    return Err(());
                }
                defaulted = true;
                self.pos += 1;
                let value_start = self.pos;
                self.scan_steps(ScanMode::ArgList(b')'))?;
                if self.pos == value_start {
                    return Err(());
                }
            }
            self.param_labels.push(label);
            self.param_defaulted.push(defaulted);
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                if self.punct_is(self.pos, b')') {
                    return Err(());
                }
                continue;
            }
            if self.punct_is(self.pos, b')') {
                self.pos += 1;
                break;
            }
            return Err(());
        }
        Ok(())
    }

    fn parse_property(&mut self, start_idx: usize, ctx: Ctx) -> Bail<()> {
        self.pos += 1; // `var` / `let`
        let mut name_idx: Option<usize> = None;
        if self.pos < self.sig.len()
            && self.tok(self.pos).kind == Tok::Word
            && !self.word_is(self.pos, "_")
        {
            name_idx = Some(self.pos);
            self.pos += 1;
        } else if self.word_is(self.pos, "_") {
            self.pos += 1;
        } else if self.punct_is(self.pos, b'(') {
            self.skip_balanced(b'(', b')')?;
        } else {
            return Err(());
        }
        if self.punct_is(self.pos, b':') {
            self.pos += 1;
            self.parse_type()?;
        }
        if self.punct_is(self.pos, b'{') {
            self.pos += 1;
            self.parse_statements(false)?;
            if !self.punct_is(self.pos, b'}') {
                return Err(());
            }
            self.pos += 1;
        } else if self.punct_is(self.pos, b'=') {
            if self.op2_is(self.pos, b'=', b'=') {
                return Err(());
            }
            self.pos += 1;
            let init_start = self.pos;
            self.scan_steps(ScanMode::UntilBoundary)?;
            if self.pos == init_start {
                return Err(());
            }
            if let Some(name_idx) = name_idx {
                self.maybe_ctor_binding(self.byte_of(start_idx), name_idx, init_start, self.pos);
            }
        }
        if self.punct_is(self.pos, b',') {
            return Err(());
        }
        if ctx == Ctx::File
            && self.hash_if_depth == 0
            && let Some(name_idx) = name_idx
        {
            let start_byte = self.byte_of(start_idx);
            let end = self.end_of(self.pos - 1);
            self.push_def(RawDef {
                start: start_byte,
                end,
                name: self.text_of(name_idx).to_owned(),
                kind: SymKind::Var,
                name_byte: self.byte_of(name_idx),
                body_start: None,
                doc: self.doc_for(start_byte, start_idx),
                owner: self.impl_owner.last().cloned(),
                ret_types: Vec::new(),
                identity: None,
            });
        }
        Ok(())
    }

    /// The constructor/call binding of a property initializer: the value is
    /// exactly a call on a plain identifier, `Maker()` (declared) or
    /// `build()` (call).
    fn maybe_ctor_binding(&mut self, decl_start: usize, name_idx: usize, start: usize, end: usize) {
        if start >= end || self.tok(start).kind != Tok::Word {
            return;
        }
        let callee = self.text_of(start);
        if is_nonident_word(callee) {
            return;
        }
        let mut index = start + 1;
        if index >= end {
            return;
        }
        if self.punct_is(index, b'(') && !self.gap_before(index) {
            let Some(past) = self.dry_skip_balanced(index, b'(', b')') else {
                return;
            };
            index = past;
            while index < end && self.punct_is(index, b'{') {
                let Some(past) = self.dry_skip_balanced(index, b'{', b'}') else {
                    return;
                };
                index = past;
            }
        } else if self.punct_is(index, b'[') && !self.gap_before(index) {
            let Some(past) = self.dry_skip_balanced(index, b'[', b']') else {
                return;
            };
            index = past;
        } else if self.punct_is(index, b'{') {
            let Some(past) = self.dry_skip_balanced(index, b'{', b'}') else {
                return;
            };
            index = past;
            while index < end {
                if self.punct_is(index, b'{') {
                    let Some(past) = self.dry_skip_balanced(index, b'{', b'}') else {
                        return;
                    };
                    index = past;
                } else if self.tok(index).kind == Tok::Word
                    && self.punct_is(index + 1, b':')
                    && self.punct_is(index + 2, b'{')
                {
                    let Some(past) = self.dry_skip_balanced(index + 2, b'{', b'}') else {
                        return;
                    };
                    index = past;
                } else {
                    break;
                }
            }
        } else {
            return;
        }
        if index != end {
            return;
        }
        let Some(first) = callee.as_bytes().first().copied() else {
            return;
        };
        let (declared, call) = if first.is_ascii_uppercase() {
            (true, false)
        } else if first.is_ascii_lowercase() || first == b'_' {
            (false, true)
        } else {
            return;
        };
        self.bindings.push(RawBinding {
            position: decl_start,
            name: self.text_of(name_idx).to_owned(),
            type_name: if declared {
                engine::type_name(callee)
            } else {
                callee.to_owned()
            },
            declared,
            call,
            ret: false,
        });
    }
}

/// How `scan_steps` stops at frame depth zero.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    /// Property initializer / case raw value: stop at a statement boundary.
    UntilBoundary,
    /// Control header: stop before the body `{`.
    UntilBrace,
    /// Switch case pattern: stop before the `:`.
    UntilColon,
    /// Call arguments: stop before `,` or the closing bracket.
    ArgList(u8),
    /// Case-entry raw value: stop before `,`, `}` or a statement boundary.
    UntilComma,
    /// Parenthesized/bracketed group: stop before the closing bracket.
    UntilClose(u8),
    /// String interpolation body: stop before the continuation segment.
    UntilStrSegment,
}

impl ScanMode {
    fn allows_trailing(self) -> bool {
        !matches!(self, ScanMode::UntilBrace | ScanMode::UntilColon)
    }
}

impl<'a> Skim<'a> {
    /// Whether the step at `pos` starts an operand (casts count as operators).
    fn step_is_operand_start(&self) -> bool {
        if self.word_is(self.pos, "as") || self.word_is(self.pos, "is") {
            return false;
        }
        match self.tok(self.pos).kind {
            Tok::Word | Tok::Number | Tok::Str | Tok::Rune => true,
            Tok::Punct => matches!(
                self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                Some(b'(' | b'[' | b'{' | b'#' | b'\\' | b'.')
            ),
            _ => false,
        }
    }

    fn scan_steps(&mut self, mode: ScanMode) -> Bail<()> {
        let scan_start = self.pos;
        let pure_expr = matches!(
            mode,
            ScanMode::UntilBoundary
                | ScanMode::ArgList(_)
                | ScanMode::UntilComma
                | ScanMode::UntilBrace
                | ScanMode::UntilClose(_)
                | ScanMode::UntilStrSegment
                | ScanMode::UntilColon
        );
        let mut prev_operand = false;
        let mut prev_prefix = false;
        let mut saw_question = false;
        let mut segment_steps = 0usize;
        let mut segment_start = scan_start;
        let mut after_label = false;
        let mut dict_value_pending = false;
        let mut group_had_label = false;
        let mut segment_had_label = false;
        let mut segment_nonempty = false;
        let mut completed_no_label = false;
        let mut binding_pending = false;
        let mut binding_ready = false;
        let mut prev_was_question = false;
        let mut segment_has_operand = false;
        let mut segment_fresh = true;
        let mut last_unary = false;
        let mut last_operator = false;
        loop {
            if self.pos >= self.sig.len() {
                break;
            }
            match mode {
                ScanMode::ArgList(close) => {
                    if self.punct_is(self.pos, b';') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b',') || self.punct_is(self.pos, close) {
                        break;
                    }
                }
                ScanMode::UntilBrace => {
                    if self.punct_is(self.pos, b';') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b'{') {
                        break;
                    }
                }
                ScanMode::UntilColon => {
                    if self.punct_is(self.pos, b';') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b':') {
                        break;
                    }
                    if self.pos > scan_start && self.boundary_stop() {
                        break;
                    }
                }
                ScanMode::UntilStrSegment => {
                    if self.punct_is(self.pos, b';') {
                        return Err(());
                    }
                    if self.tok(self.pos).kind == Tok::Str
                        && self.text_of(self.pos).starts_with(')')
                    {
                        break;
                    }
                }
                ScanMode::UntilClose(close) => {
                    if self.punct_is(self.pos, b';') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, close) {
                        if dict_value_pending {
                            return Err(());
                        }
                        if group_had_label && segment_nonempty && !segment_had_label {
                            return Err(());
                        }
                        break;
                    }
                }
                ScanMode::UntilComma => {
                    if self.punct_is(self.pos, b',')
                        || self.punct_is(self.pos, b'}')
                        || self.punct_is(self.pos, b';')
                    {
                        break;
                    }
                    if self.pos > scan_start && self.boundary_stop() {
                        break;
                    }
                    if self.tok(self.pos).kind == Tok::Word
                        && is_decl_keyword(self.text_of(self.pos))
                    {
                        break;
                    }
                }
                ScanMode::UntilBoundary => {
                    if self.punct_is(self.pos, b'}') || self.punct_is(self.pos, b';') {
                        break;
                    }
                    if self.pos > scan_start && self.boundary_stop() {
                        break;
                    }
                    if self.tok(self.pos).kind == Tok::Word
                        && is_decl_keyword(self.text_of(self.pos))
                    {
                        break;
                    }
                }
            }
            if (pure_expr || matches!(mode, ScanMode::UntilBrace))
                && segment_fresh
                && !(matches!(mode, ScanMode::UntilClose(_)) && self.punct_is(self.pos, b':'))
            {
                let dot_ok = self.punct_is(self.pos, b'.')
                    && self.pos + 1 < self.sig.len()
                    && self.tok(self.pos + 1).kind == Tok::Word
                    && self.byte_of(self.pos + 1) == self.end_of(self.pos);
                let first_ok = (dot_ok
                    || (self.step_is_operand_start() && !self.punct_is(self.pos, b'.')))
                    && !(self.punct_is(self.pos, b'(') && self.punct_is(self.pos + 1, b')'))
                    || matches!(self.text_of(self.pos), "try" | "await" | "throw")
                    || (self.tok(self.pos).kind == Tok::Punct
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                            Some(b'-' | b'!' | b'~')
                        ))
                    || (self.punct_is(self.pos, b'$')
                        && self.closure_depth > 0
                        && self.pos + 1 < self.sig.len()
                        && self.tok(self.pos + 1).kind == Tok::Number
                        && self.byte_of(self.pos + 1) == self.end_of(self.pos));
                if !first_ok {
                    return Err(());
                }
            }
            if pure_expr && self.punct_is(self.pos, b',') {
                if dict_value_pending || (segment_steps > 0 && last_operator) {
                    return Err(());
                }
                if segment_steps > 0 && !segment_has_operand {
                    return Err(());
                }
                if matches!(mode, ScanMode::UntilClose(_)) && segment_nonempty {
                    if group_had_label && !segment_had_label {
                        return Err(());
                    }
                    if !segment_had_label {
                        completed_no_label = true;
                    }
                }
                segment_had_label = false;
                segment_nonempty = false;
                segment_steps = 0;
                segment_has_operand = false;
                segment_fresh = true;
                segment_start = self.pos + 1;
                saw_question = false;
                after_label = false;
            }
            if pure_expr
                && self.punct_is(self.pos, b'?')
                && !self.op2_is(self.pos, b'?', b'.')
                && !prev_prefix
                && !self.double_question_at(self.pos + 1)
                && !self.double_question_at(self.pos)
            {
                saw_question = true;
            }
            if pure_expr && self.punct_is(self.pos, b':') {
                if prev_was_question {
                    return Err(());
                }
                let label_ok = (matches!(mode, ScanMode::ArgList(_))
                    && segment_steps == 1
                    && self.pos == segment_start + 1
                    && self.tok(segment_start).kind == Tok::Word
                    && !matches!(self.text_of(segment_start), "self" | "super"))
                    || match mode {
                        ScanMode::UntilClose(close) => {
                            prev_operand || self.punct_is(self.pos + 1, close)
                        }
                        _ => false,
                    };
                if !saw_question && !label_ok {
                    return Err(());
                }
                after_label = label_ok && !saw_question;
                if matches!(mode, ScanMode::UntilClose(_))
                    && label_ok
                    && !saw_question
                    && prev_operand
                {
                    dict_value_pending = true;
                }
                if matches!(mode, ScanMode::UntilClose(_)) && label_ok && !saw_question {
                    if completed_no_label && !group_had_label {
                        return Err(());
                    }
                    group_had_label = true;
                    segment_had_label = true;
                }
                if matches!(mode, ScanMode::UntilClose(_)) && label_ok {
                    segment_has_operand = true;
                }
                saw_question = false;
            }
            if self.punct_is(self.pos, b',') {
                binding_pending = false;
                binding_ready = false;
            }
            if self.punct_is(self.pos, b'=')
                && self.pos > 0
                && self.punct_is(self.pos - 1, b'=')
                && self.byte_of(self.pos) != self.end_of(self.pos - 1)
            {
                return Err(());
            }
            if matches!(mode, ScanMode::UntilBrace | ScanMode::UntilColon)
                && binding_ready
                && self.punct_is(self.pos, b'=')
                && self.op2_is(self.pos, b'=', b'=')
            {
                return Err(());
            }
            if !((matches!(mode, ScanMode::UntilBrace | ScanMode::UntilColon)) && binding_ready)
                && self.punct_is(self.pos, b'=')
                && !self.op2_is(self.pos, b'=', b'=')
            {
                return Err(());
            }
            if pure_expr
                && self.punct_is(self.pos, b'$')
                && !(self.closure_depth > 0
                    && self.pos + 1 < self.sig.len()
                    && self.tok(self.pos + 1).kind == Tok::Number
                    && self.byte_of(self.pos + 1) == self.end_of(self.pos))
            {
                return Err(());
            }
            if pure_expr
                && (self.word_is(self.pos, "as") || self.word_is(self.pos, "is"))
                && !prev_operand
            {
                return Err(());
            }
            if pure_expr && self.punct_is(self.pos, b'@') {
                return Err(());
            }
            if pure_expr
                && last_operator
                && self.tok(self.pos).kind == Tok::Punct
                && matches!(
                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                    Some(
                        b'+' | b'-'
                            | b'*'
                            | b'/'
                            | b'%'
                            | b'<'
                            | b'>'
                            | b'='
                            | b'&'
                            | b'|'
                            | b'^'
                            | b'~'
                            | b'?'
                            | b':'
                            | b'.'
                    )
                )
                && !matches!(
                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                    Some(b'-' | b'!' | b'~')
                )
                && !(self.pos > 0
                    && self.tok(self.pos - 1).kind == Tok::Punct
                    && self.byte_of(self.pos) == self.end_of(self.pos - 1)
                    && (self
                        .text
                        .as_bytes()
                        .get(self.byte_of(self.pos - 1))
                        .copied()
                        == self.text.as_bytes().get(self.byte_of(self.pos)).copied()
                        || (self.punct_is(self.pos, b'=')
                            && matches!(
                                self.text
                                    .as_bytes()
                                    .get(self.byte_of(self.pos - 1))
                                    .copied(),
                                Some(b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^')
                            ))))
            {
                return Err(());
            }
            if after_label && !self.punct_is(self.pos, b':') {
                let dot_ok = self.punct_is(self.pos, b'.')
                    && self.pos + 1 < self.sig.len()
                    && self.tok(self.pos + 1).kind == Tok::Word
                    && self.byte_of(self.pos + 1) == self.end_of(self.pos);
                let value_ok = dot_ok
                    || (self.step_is_operand_start() && !self.punct_is(self.pos, b'.'))
                    || matches!(self.text_of(self.pos), "try" | "await" | "throw")
                    || (self.tok(self.pos).kind == Tok::Punct
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                            Some(b'-' | b'!' | b'~')
                        ));
                if !value_ok {
                    return Err(());
                }
                after_label = false;
                dict_value_pending = false;
            }
            let operand_start =
                (pure_expr || matches!(mode, ScanMode::UntilBrace)) && self.step_is_operand_start();
            if binding_pending && !operand_start {
                return Err(());
            }
            if operand_start
                && prev_operand
                && !prev_prefix
                && !(prev_was_question && self.ternary_colon_ahead())
            {
                return Err(());
            }
            segment_steps += 1;
            let step_start = self.pos;
            if !self.punct_is(step_start, b',') {
                segment_fresh = false;
                segment_nonempty = true;
            }
            let word = if self.tok(self.pos).kind == Tok::Word {
                self.text_of(self.pos).to_owned()
            } else {
                String::new()
            };
            self.scan_expr_step(mode.allows_trailing())?;
            prev_prefix = operand_start
                && matches!(word.as_str(), "try" | "await" | "throw" | "let" | "case")
                || (prev_prefix
                    && (self.punct_is(step_start, b'?') || self.punct_is(step_start, b'!')));
            if operand_start && binding_pending {
                binding_ready = true;
                binding_pending = false;
            }
            if word == "let" || word == "case" {
                binding_pending = true;
                binding_ready = false;
            }
            if matches!(mode, ScanMode::UntilBrace) && self.punct_is(step_start, b'=') {
                binding_ready = false;
            }
            if word == "as" {
                binding_ready = false;
            }
            prev_was_question = self.punct_is(step_start, b'?')
                && prev_operand
                && !self.double_question_at(step_start);
            if operand_start {
                segment_has_operand = true;
            }
            last_unary = self.tok(step_start).kind == Tok::Punct
                && matches!(
                    self.text.as_bytes().get(self.byte_of(step_start)).copied(),
                    Some(b'-' | b'!' | b'~')
                );
            prev_operand = operand_start
                || (pure_expr && (word == "as" || word == "is"))
                || ((self.punct_is(step_start, b'?') || self.punct_is(step_start, b'!'))
                    && prev_operand
                    && !self.double_question_at(step_start));
            last_operator = pure_expr
                && self.tok(step_start).kind == Tok::Punct
                && !(self.punct_is(step_start, b':') && after_label)
                && matches!(
                    self.text.as_bytes().get(self.byte_of(step_start)).copied(),
                    Some(
                        b'+' | b'-'
                            | b'*'
                            | b'/'
                            | b'%'
                            | b'<'
                            | b'>'
                            | b'='
                            | b'&'
                            | b'|'
                            | b'^'
                            | b'~'
                            | b'?'
                            | b':'
                            | b'.'
                    )
                );
        }
        if pure_expr && last_operator && self.pos > scan_start {
            return Err(());
        }
        if pure_expr && segment_steps > 0 && !segment_has_operand {
            return Err(());
        }
        if pure_expr && last_unary && self.pos > scan_start {
            return Err(());
        }
        Ok(())
    }

    /// Whether the token at `index` is the second `?` of an adjacent
    /// nil-coalescing pair.
    fn double_question_at(&self, index: usize) -> bool {
        index > 0
            && self.punct_is(index, b'?')
            && self.punct_is(index - 1, b'?')
            && self.byte_of(index) == self.end_of(index - 1)
    }

    /// Whether a `:` follows at frame depth zero before the segment ends
    /// (the `?` just consumed opens a ternary).
    fn ternary_colon_ahead(&self) -> bool {
        let mut depth = 0i32;
        let mut index = self.pos;
        while index < self.sig.len() {
            if self.tok(index).kind == Tok::Punct {
                let byte = self.text.as_bytes().get(self.byte_of(index)).copied();
                match byte {
                    Some(b'(' | b'[' | b'{') => depth += 1,
                    Some(b')' | b']' | b'}') => {
                        if depth == 0 {
                            return false;
                        }
                        depth -= 1;
                    }
                    Some(b',') | Some(b';') if depth == 0 => return false,
                    Some(b':') if depth == 0 => return true,
                    _ => {}
                }
            }
            index += 1;
        }
        false
    }

    /// Whether the token at `pos` starts a new statement rather than an
    /// expression continuation (leading operator or operator-terminated line).
    fn boundary_stop(&self) -> bool {
        if !self.gap_before(self.pos) {
            return false;
        }
        if self.tok(self.pos).kind == Tok::Punct {
            let byte = self.text.as_bytes().get(self.byte_of(self.pos)).copied();
            if matches!(
                byte,
                Some(
                    b'+' | b'-'
                        | b'*'
                        | b'/'
                        | b'%'
                        | b'<'
                        | b'>'
                        | b'&'
                        | b'|'
                        | b'^'
                        | b'~'
                        | b'.'
                )
            ) {
                return false;
            }
            if byte == Some(b'?') && self.punct_is(self.pos + 1, b'.') {
                return false;
            }
        }
        let prev = self.pos - 1;
        if self.tok(prev).kind == Tok::Punct {
            let byte = self.text.as_bytes().get(self.byte_of(prev)).copied();
            if matches!(
                byte,
                Some(
                    b'+' | b'-'
                        | b'*'
                        | b'/'
                        | b'%'
                        | b'<'
                        | b'>'
                        | b'='
                        | b'&'
                        | b'|'
                        | b'^'
                        | b'~'
                        | b'?'
                        | b':'
                )
            ) {
                return false;
            }
        }
        true
    }

    fn scan_until_close(&mut self, close: u8) -> Bail<()> {
        self.scan_steps(ScanMode::UntilClose(close))?;
        if !self.punct_is(self.pos, close) {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    fn scan_expr_step(&mut self, allow_trailing: bool) -> Bail<()> {
        if self.pos >= self.sig.len() {
            return Err(());
        }
        if self.word_is(self.pos, "as") || self.word_is(self.pos, "is") {
            self.pos += 1;
            if self.punct_is(self.pos, b'?') || self.punct_is(self.pos, b'!') {
                self.pos += 1;
            }
            self.parse_type()?;
            return Ok(());
        }
        match self.tok(self.pos).kind {
            Tok::Word | Tok::Number | Tok::Str | Tok::Rune => self.parse_atom_chain(allow_trailing),
            Tok::Punct => {
                let byte = self.text.as_bytes().get(self.byte_of(self.pos)).copied();
                match byte {
                    Some(b'(') => {
                        self.pos += 1;
                        if self.punct_is(self.pos, b')') {
                            return Err(());
                        }
                        self.scan_until_close(b')')
                    }
                    Some(b'[') => {
                        self.pos += 1;
                        self.scan_until_close(b']')
                    }
                    Some(b'{') => self.parse_closure_block(),
                    Some(b'#') => {
                        self.pos += 1;
                        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                            return Err(());
                        }
                        self.pos += 1;
                        if self.punct_is(self.pos, b'(') {
                            self.skip_balanced(b'(', b')')?;
                        }
                        Ok(())
                    }
                    Some(b'\\') => {
                        self.pos += 1;
                        if self.pos >= self.sig.len() || self.tok(self.pos).kind != Tok::Word {
                            return Err(());
                        }
                        self.pos += 1;
                        while self.punct_is(self.pos, b'.')
                            && self.tok(self.pos + 1).kind == Tok::Word
                        {
                            self.pos += 2;
                        }
                        if self.punct_is(self.pos, b'[') {
                            self.skip_balanced(b'[', b']')?;
                        }
                        if self.punct_is(self.pos, b'<') && !self.gap_before(self.pos) {
                            return Err(());
                        }
                        Ok(())
                    }
                    Some(b')' | b']' | b'}') => Err(()),
                    Some(b'.') => {
                        self.pos += 1;
                        if self.pos < self.sig.len()
                            && self.tok(self.pos).kind == Tok::Word
                            && self.byte_of(self.pos) == self.end_of(self.pos - 1)
                        {
                            self.pos += 1;
                            Ok(())
                        } else {
                            Err(())
                        }
                    }
                    _ => {
                        self.pos += 1;
                        Ok(())
                    }
                }
            }
            _ => Err(()),
        }
    }

    /// At a `{`: a closure literal or bare block. A closure signature
    /// (`{ (x: T) in ... }`, `{ x in ... }`) is parsed for its types.
    fn parse_closure_block(&mut self) -> Bail<()> {
        let save = self.pos;
        self.pos += 1;
        if self.closure_sig_precheck() {
            self.parse_closure_signature()?;
        } else {
            self.pos = save + 1;
        }
        self.closure_depth += 1;
        let body = self.parse_statements(false);
        self.closure_depth -= 1;
        body?;
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    /// Dry-run: does the block starting just past `{` open with a closure
    /// signature ending in `in`?
    fn closure_sig_precheck(&self) -> bool {
        let mut index = self.pos;
        if self.punct_is(index, b'[') {
            let Some(past) = self.dry_skip_balanced(index, b'[', b']') else {
                return false;
            };
            index = past;
        }
        if self.punct_is(index, b'(') {
            let Some(past) = self.dry_skip_balanced(index, b'(', b')') else {
                return false;
            };
            index = past;
            while matches!(self.text_of(index), "async" | "throws" | "rethrows")
                && self.tok(index).kind == Tok::Word
            {
                let throws = self.word_is(index, "throws");
                index += 1;
                if throws && self.punct_is(index, b'(') {
                    let Some(past) = self.dry_skip_balanced(index, b'(', b')') else {
                        return false;
                    };
                    index = past;
                }
            }
            if self.op2_is(index, b'-', b'>') {
                return self.dry_find_in(index + 2);
            }
            return self.word_is(index, "in");
        }
        if index >= self.sig.len() || self.tok(index).kind != Tok::Word {
            return false;
        }
        loop {
            if index >= self.sig.len() || self.tok(index).kind != Tok::Word {
                return false;
            }
            index += 1;
            if self.word_is(index, "in") {
                return true;
            }
            if self.punct_is(index, b',') {
                index += 1;
                continue;
            }
            return false;
        }
    }

    fn dry_find_in(&self, mut index: usize) -> bool {
        let mut depth = 0i32;
        while index < self.sig.len() {
            if depth == 0 && self.word_is(index, "in") {
                return true;
            }
            if self.punct_is(index, b'(')
                || self.punct_is(index, b'[')
                || self.punct_is(index, b'{')
            {
                depth += 1;
            } else if self.punct_is(index, b')') || self.punct_is(index, b']') {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            } else if self.punct_is(index, b'}') {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            } else if depth == 0 && self.punct_is(index, b';') {
                return false;
            }
            index += 1;
        }
        false
    }

    /// Parses a proven closure signature: capture list, parameter types,
    /// markers, optional return type, and the `in` keyword.
    fn parse_closure_signature(&mut self) -> Bail<()> {
        if self.punct_is(self.pos, b'[') {
            self.skip_balanced(b'[', b']')?;
        }
        if self.punct_is(self.pos, b'(') {
            self.pos += 1;
            if !self.punct_is(self.pos, b')') {
                loop {
                    let mut saw_colon = false;
                    let mut word_count = 0usize;
                    loop {
                        if self.punct_is(self.pos, b'@') {
                            self.parse_attribute()?;
                            continue;
                        }
                        if self.punct_is(self.pos, b':') {
                            if word_count == 0 {
                                return Err(());
                            }
                            self.pos += 1;
                            saw_colon = true;
                            break;
                        }
                        if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word {
                            word_count += 1;
                            self.pos += 1;
                            continue;
                        }
                        if self.punct_is(self.pos, b',') || self.punct_is(self.pos, b')') {
                            if !saw_colon && word_count > 1 {
                                return Err(());
                            }
                            break;
                        }
                        return Err(());
                    }
                    if saw_colon {
                        self.parse_type()?;
                    }
                    if self.punct_is(self.pos, b',') {
                        self.pos += 1;
                        if self.punct_is(self.pos, b')') {
                            return Err(());
                        }
                        continue;
                    }
                    if self.punct_is(self.pos, b')') {
                        self.pos += 1;
                        break;
                    }
                    return Err(());
                }
            } else {
                self.pos += 1;
            }
        } else {
            while !self.word_is(self.pos, "in") {
                if (self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Word)
                    || self.punct_is(self.pos, b',')
                {
                    self.pos += 1;
                    continue;
                }
                return Err(());
            }
        }
        self.parse_marker_run()?;
        if self.op2_is(self.pos, b'-', b'>') {
            self.pos += 2;
            self.parse_type()?;
        }
        if !self.word_is(self.pos, "in") {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    /// Consumes one trailing closure at `pos` (labelled forms included).
    fn parse_trailing_closure(&mut self) -> Bail<()> {
        if self.punct_is(self.pos, b'{') {
            return self.parse_closure_block();
        }
        self.pos += 2; // label and `:`
        self.parse_closure_block()
    }

    fn trailing_closure_ahead(&self, after_paren: bool) -> bool {
        (self.punct_is(self.pos, b'{') && (!after_paren || !self.gap_before(self.pos)))
            || (self.pos < self.sig.len()
                && self.tok(self.pos).kind == Tok::Word
                && (!after_paren || !self.gap_before(self.pos))
                && self.punct_is(self.pos + 1, b':')
                && self.punct_is(self.pos + 2, b'{'))
    }

    /// Dry-run from the `<` at `from`: the index just past the matching `>`
    /// when the angle run balances.
    fn angles_ahead(&self, from: usize) -> Option<usize> {
        let mut depth = 0i32;
        let mut index = from;
        while index < self.sig.len() {
            if self.op2_is(index, b'-', b'>') {
                index += 2;
                continue;
            }
            if self.punct_is(index, b'<') {
                depth += 1;
            } else if self.punct_is(index, b'>') {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            } else if self.punct_is(index, b';') && depth == 1 {
                return None;
            }
            index += 1;
        }
        None
    }

    fn emit_call_ref(
        &mut self,
        segment: Option<usize>,
        via_nav: bool,
        chain_start: usize,
        dot_byte: Option<usize>,
        arity: u8,
        labels: &[String],
    ) {
        let Some(seg) = segment else {
            return;
        };
        let qualifier = if via_nav {
            Some(facts::clip_space(
                self.text
                    .get(chain_start..dot_byte.unwrap_or(chain_start))
                    .unwrap_or_default(),
                facts::QUALIFIER_TEXT_BUDGET,
            ))
        } else {
            None
        };
        let identity = (labels.len() == arity as usize)
            .then(|| swift_labeled_identity(self.text_of(seg), labels, None))
            .flatten();
        self.emit_ref(RefKind::Call, seg, qualifier, arity, identity);
    }

    /// Consumes the interpolation bodies and continuation segments of a
    /// string atom: a segment ending in the interpolation opener is
    /// followed by the body tokens and a continuation segment whose text
    /// starts with the closing `)`.
    fn consume_string_interp(&mut self, first: usize) -> Bail<()> {
        let mut seg = first;
        loop {
            let bytes = self.text_of(seg).as_bytes();
            let mut end = bytes.len();
            if end == 0 || bytes[end - 1] != b'(' {
                return Ok(());
            }
            end -= 1;
            while end > 0 && bytes[end - 1] == b'#' {
                end -= 1;
            }
            if end == 0 || bytes[end - 1] != b'\\' {
                return Ok(());
            }
            if self.tok(self.pos).kind == Tok::Str {
                return Err(());
            }
            self.scan_steps(ScanMode::UntilStrSegment)?;
            if self.tok(self.pos).kind != Tok::Str {
                return Err(());
            }
            seg = self.pos;
            self.pos += 1;
        }
    }

    /// Whether the expression starting at `atom` is the value of a
    /// `let`/`var`/`case` binding: a depth-zero `=` precedes it in the
    /// same line segment, introduced by the binding keyword.
    fn in_binding_value(&self, atom: usize) -> bool {
        let mut depth = 0i32;
        let mut saw_equals = false;
        let mut index = atom;
        while index > 0 {
            index -= 1;
            if depth == 0 && !saw_equals && self.gap_before(index + 1) {
                return false;
            }
            if self.tok(index).kind == Tok::Punct {
                let byte = self.text.as_bytes().get(self.byte_of(index)).copied();
                match byte {
                    Some(b')' | b']' | b'}') => depth += 1,
                    Some(b'(' | b'[' | b'{') => {
                        if depth == 0 {
                            return false;
                        }
                        depth -= 1;
                    }
                    Some(b',' | b';') if depth == 0 => return false,
                    Some(b'=') if depth == 0 => {
                        if index > 0
                            && self.punct_is(index - 1, b'=')
                            && self.end_of(index - 1) == self.byte_of(index)
                        {
                            index -= 1;
                            continue;
                        }
                        if index + 1 < self.sig.len()
                            && self.punct_is(index + 1, b'=')
                            && self.end_of(index) == self.byte_of(index + 1)
                        {
                            continue;
                        }
                        saw_equals = true;
                    }
                    _ => {}
                }
            } else if depth == 0
                && saw_equals
                && self.tok(index).kind == Tok::Word
                && matches!(self.text_of(index), "let" | "var" | "case")
            {
                return true;
            }
        }
        false
    }

    fn parse_atom_chain(&mut self, allow_trailing: bool) -> Bail<()> {
        let atom = self.pos;
        let is_word = self.tok(atom).kind == Tok::Word;
        self.pos += 1;
        let mut chain_start = self.byte_of(atom);
        let mut back = atom;
        while back > 0 {
            let p = back - 1;
            if self.tok(p).kind != Tok::Punct
                || self.end_of(p) != self.byte_of(back)
                || !matches!(
                    self.text.as_bytes().get(self.byte_of(p)).copied(),
                    Some(b'-' | b'+' | b'!' | b'~')
                )
            {
                break;
            }
            let unary = p == 0 || {
                let before = p - 1;
                match self.tok(before).kind {
                    Tok::Word => {
                        is_nonident_word(self.text_of(before))
                            && !matches!(self.text_of(before), "self" | "super")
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
            chain_start = self.byte_of(p);
            back = p;
        }
        if self.tok(atom).kind == Tok::Str {
            self.consume_string_interp(atom)?;
        }
        let mut segment: Option<usize> = if is_word { Some(atom) } else { None };
        let mut callable = true;
        let mut saw_paren_call = false;
        let mut via_nav = false;
        let mut dot_byte: Option<usize> = None;
        loop {
            if segment.is_some()
                && self.punct_is(self.pos, b'<')
                && !self.gap_before(self.pos)
                && !self.op2_is(self.pos, b'<', b'=')
                && self.angles_ahead(self.pos).is_none()
                && self.tok(self.pos + 1).kind == Tok::Word
                && (self.punct_is(self.pos + 2, b'.')
                    || self.punct_is(self.pos + 2, b'{')
                    || self.punct_is(self.pos + 2, b'(')
                    || self.punct_is(self.pos + 2, b'[')
                    || self.punct_is(self.pos + 2, b'<'))
            {
                return Err(());
            }
            if segment.is_some()
                && self.punct_is(self.pos, b'<')
                && !self.gap_before(self.pos)
                && !self.op2_is(self.pos, b'<', b'=')
                && let Some(past) = self.angles_ahead(self.pos)
            {
                let after_is_call = self.punct_is(past, b'(') && !self.gap_before(past);
                if after_is_call {
                    if !via_nav && let Some(seg) = segment {
                        self.emit_ref(RefKind::Type, seg, None, NO_ARITY, None);
                    }
                    let angle_pos = self.pos;
                    let empty_args = self.punct_is(past + 1, b')');
                    let refs_before: Vec<usize> = self.refs.keys().copied().collect();
                    self.parse_generic_arg_types()?;
                    if via_nav {
                        if empty_args {
                            let mut chain = atom;
                            while chain < angle_pos {
                                if self.tok(chain).kind == Tok::Word {
                                    self.emit_ref(RefKind::Type, chain, None, NO_ARITY, None);
                                }
                                chain += 1;
                            }
                        } else {
                            self.refs.retain(|byte, _| refs_before.contains(byte));
                        }
                    }
                    self.parse_call_args(b'(', b')')?;
                    while allow_trailing && self.trailing_closure_ahead(true) {
                        self.parse_trailing_closure()?;
                    }
                    if via_nav
                        && !empty_args
                        && (self.punct_is(self.pos, b'.')
                            || self.op2_is(self.pos, b'?', b'.')
                            || self.punct_is(self.pos, b'['))
                    {
                        return Err(());
                    }
                    saw_paren_call = true;
                    segment = None;
                    callable = false;
                    continue;
                }
                if self.punct_is(past, b'.')
                    || self.op2_is(past, b'?', b'.')
                    || self.punct_is(past, b'[')
                {
                    return Err(());
                }
                break;
            }
            if self.punct_is(self.pos, b'.') || self.op2_is(self.pos, b'?', b'.') {
                if self.punct_is(self.pos, b'.') && self.punct_is(self.pos + 1, b'.') {
                    break;
                }
                if let Some(seg) = segment
                    && matches!(
                        self.text_of(seg),
                        "try" | "await" | "throw" | "return" | "yield" | "break" | "continue"
                    )
                {
                    return Err(());
                }
                let word_idx = if self.punct_is(self.pos, b'.') {
                    self.pos + 1
                } else {
                    self.pos + 2
                };
                if word_idx >= self.sig.len()
                    || self.tok(word_idx).kind != Tok::Word
                    || (is_decl_keyword(self.text_of(word_idx))
                        && !(self.text_of(word_idx) == "init" && self.punct_is(word_idx + 1, b'(')))
                {
                    return Err(());
                }
                dot_byte = Some(self.byte_of(self.pos));
                segment = Some(word_idx);
                via_nav = true;
                callable = true;
                saw_paren_call = false;
                self.pos = word_idx + 1;
                continue;
            }
            if self.punct_is(self.pos, b'[') && !self.gap_before(self.pos) {
                let (mut argc, labels) = self.parse_call_args(b'[', b']')?;
                let mut closures = 0u8;
                while allow_trailing && self.trailing_closure_ahead(false) {
                    self.parse_trailing_closure()?;
                    closures = closures.saturating_add(1).min(1);
                }
                if self.in_binding_value(atom) {
                    closures = 0;
                }
                argc = argc.saturating_add(closures).min(254);
                if callable {
                    self.emit_call_ref(segment, via_nav, chain_start, dot_byte, argc, &labels);
                }
                callable = false;
                continue;
            }
            if self.punct_is(self.pos, b'(') && !self.gap_before(self.pos) {
                let (mut argc, labels) = self.parse_call_args(b'(', b')')?;
                let mut closures = 0u8;
                while allow_trailing && self.trailing_closure_ahead(true) {
                    self.parse_trailing_closure()?;
                    closures = closures.saturating_add(1).min(254);
                }
                saw_paren_call = true;
                argc = argc.saturating_add(closures).min(254);
                if callable {
                    self.emit_call_ref(segment, via_nav, chain_start, dot_byte, argc, &labels);
                }
                callable = false;
                continue;
            }
            if allow_trailing
                && callable
                && segment.is_some()
                && self.trailing_closure_ahead(saw_paren_call)
            {
                let mut closures = 0u8;
                while self.trailing_closure_ahead(saw_paren_call) {
                    self.parse_trailing_closure()?;
                    closures = closures.saturating_add(1).min(254);
                }
                self.emit_call_ref(segment, via_nav, chain_start, dot_byte, closures, &[]);
                callable = false;
                continue;
            }
            if self.punct_is(self.pos, b'!') && !self.gap_before(self.pos) {
                self.pos += 1;
                continue;
            }
            break;
        }
        Ok(())
    }

    /// A call or subscript argument list at the opener: scans argument
    /// expressions and emits their value references. Returns the argument
    /// count and the per-argument labels (`_` when unlabeled).
    fn parse_call_args(&mut self, open: u8, close: u8) -> Bail<(u8, Vec<String>)> {
        if !self.punct_is(self.pos, open) {
            return Err(());
        }
        self.pos += 1;
        if self.punct_is(self.pos, close) {
            self.pos += 1;
            return Ok((0, Vec::new()));
        }
        let mut count = 0u8;
        let mut labels: Vec<String> = Vec::new();
        loop {
            let seg_start = self.pos;
            self.scan_steps(ScanMode::ArgList(close))?;
            let seg_end = self.pos;
            if seg_end == seg_start {
                return Err(());
            }
            labels.push(
                if self.tok(seg_start).kind == Tok::Word
                    && seg_start + 2 < seg_end
                    && self.punct_is(seg_start + 1, b':')
                    && !self.op2_is(seg_start + 1, b':', b':')
                {
                    self.text_of(seg_start).to_owned()
                } else {
                    "_".to_owned()
                },
            );
            self.value_ref_in_segment(seg_start, seg_end);
            count = count.saturating_add(1).min(254);
            if self.punct_is(self.pos, b',') {
                self.pos += 1;
                if self.punct_is(self.pos, close) {
                    return Err(());
                }
                continue;
            }
            if self.punct_is(self.pos, close) {
                self.pos += 1;
                break;
            }
            return Err(());
        }
        Ok((count, labels))
    }

    /// The value reference of one call argument segment, when the segment is
    /// exactly an identifier or a two-step navigation (`a`, `a.b`, `a?.b`).
    fn value_ref_in_segment(&mut self, start: usize, end: usize) {
        let mut value = start;
        if end - start >= 2
            && self.tok(start).kind == Tok::Word
            && self.punct_is(start + 1, b':')
            && !self.op2_is(start + 1, b':', b':')
        {
            value = start + 2;
        }
        let count = end - value;
        if count == 1 && self.tok(value).kind == Tok::Word && !is_nonident_word(self.text_of(value))
        {
            self.emit_ref(RefKind::Value, value, None, NO_ARITY, None);
        } else if count == 3
            && self.tok(value).kind == Tok::Word
            && !is_nonident_word(self.text_of(value))
            && self.tok(value + 2).kind == Tok::Word
            && (!is_nonident_word(self.text_of(value + 2)) || self.text_of(value + 2) == "self")
            && self.punct_is(value + 1, b'.')
        {
            let qualifier = self.text_of(value).to_owned();
            self.emit_ref(RefKind::Value, value + 2, Some(qualifier), NO_ARITY, None);
        } else if count == 4
            && self.tok(value).kind == Tok::Word
            && !is_nonident_word(self.text_of(value))
            && self.tok(value + 3).kind == Tok::Word
            && (!is_nonident_word(self.text_of(value + 3)) || self.text_of(value + 3) == "self")
            && self.op2_is(value + 1, b'?', b'.')
        {
            let qualifier = self.text_of(value).to_owned();
            self.emit_ref(RefKind::Value, value + 3, Some(qualifier), NO_ARITY, None);
        }
    }

    fn at_boundary(&self) -> bool {
        if self.pos == 0 {
            return true;
        }
        let prev = self.pos - 1;
        if self.tok(prev).kind == Tok::Punct
            && matches!(
                self.text.as_bytes().get(self.byte_of(prev)).copied(),
                Some(b'{' | b';')
            )
        {
            return true;
        }
        self.gap_before(self.pos)
    }

    /// Statements of a block up to (not consuming) its `}`. With
    /// `stop_at_case`, a boundary `case`/`default` also ends the run (switch
    /// bodies).
    fn parse_statements(&mut self, stop_at_case: bool) -> Bail<()> {
        let mut prev_operand = false;
        let mut prev_prefix = false;
        let mut prev_was_question = false;
        let mut last_operator = false;
        let mut fresh = true;
        let mut saw_question = false;
        let mut segment_steps = 0usize;
        let mut segment_fresh = true;
        let mut segment_start = 0usize;
        loop {
            if self.pos >= self.sig.len() || self.punct_is(self.pos, b'}') {
                if last_operator {
                    return Err(());
                }
                break;
            }
            if self.punct_is(self.pos, b';') {
                if prev_prefix || !prev_operand || self.gap_before(self.pos) {
                    return Err(());
                }
                self.pos += 1;
                if self.punct_is(self.pos, b'}') {
                    return Err(());
                }
                prev_operand = false;
                last_operator = false;
                fresh = true;
                saw_question = false;
                segment_steps = 0;
                segment_fresh = true;
                continue;
            }
            if self.skip_hash_directive()? {
                continue;
            }
            let boundary = self.at_boundary();
            if boundary {
                if last_operator {
                    return Err(());
                }
                prev_operand = false;
                prev_prefix = false;
                last_operator = false;
                fresh = true;
                saw_question = false;
                segment_steps = 0;
                segment_fresh = true;
                if stop_at_case
                    && (self.word_is(self.pos, "case") || self.word_is(self.pos, "default"))
                {
                    break;
                }
                if let Some(decl_idx) = self.decl_ahead(self.pos) {
                    let start = self.pos;
                    self.parse_decl(start, decl_idx, Ctx::Block)?;
                    prev_operand = true;
                    fresh = true;
                    continue;
                }
                if self.tok(self.pos).kind == Tok::Word && is_control_word(self.text_of(self.pos)) {
                    self.parse_control()?;
                    prev_operand = true;
                    fresh = true;
                    continue;
                }
                if self.word_is(self.pos, "else") || self.word_is(self.pos, "catch") {
                    return Err(());
                }
            } else if self.tok(self.pos).kind == Tok::Word
                && is_decl_keyword(self.text_of(self.pos))
            {
                return Err(());
            }
            if self.punct_is(self.pos, b'$')
                && !(self.closure_depth > 0
                    && self.pos + 1 < self.sig.len()
                    && self.tok(self.pos + 1).kind == Tok::Number
                    && self.byte_of(self.pos + 1) == self.end_of(self.pos))
            {
                return Err(());
            }
            if self.punct_is(self.pos, b'@') {
                return Err(());
            }
            if self.punct_is(self.pos, b'=')
                && !self.op2_is(self.pos, b'=', b'=')
                && self.pos >= 2
                && self.tok(self.pos - 1).kind == Tok::Number
                && self.punct_is(self.pos - 2, b'$')
            {
                return Err(());
            }
            if last_operator
                && self.tok(self.pos).kind == Tok::Punct
                && matches!(
                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                    Some(
                        b'+' | b'-'
                            | b'*'
                            | b'/'
                            | b'%'
                            | b'<'
                            | b'>'
                            | b'='
                            | b'&'
                            | b'|'
                            | b'^'
                            | b'~'
                            | b'?'
                            | b':'
                            | b'.'
                    )
                )
                && !matches!(
                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                    Some(b'-' | b'!' | b'~')
                )
                && !(self.pos > 0
                    && self.tok(self.pos - 1).kind == Tok::Punct
                    && self.byte_of(self.pos) == self.end_of(self.pos - 1)
                    && (self
                        .text
                        .as_bytes()
                        .get(self.byte_of(self.pos - 1))
                        .copied()
                        == self.text.as_bytes().get(self.byte_of(self.pos)).copied()
                        || (self.punct_is(self.pos, b'=')
                            && matches!(
                                self.text
                                    .as_bytes()
                                    .get(self.byte_of(self.pos - 1))
                                    .copied(),
                                Some(b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^')
                            ))))
            {
                return Err(());
            }
            if prev_prefix
                && self.tok(self.pos).kind == Tok::Punct
                && !matches!(
                    self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                    Some(b'-' | b'!' | b'~' | b'.' | b'$')
                )
            {
                return Err(());
            }
            if self.punct_is(self.pos, b'?')
                && !self.op2_is(self.pos, b'?', b'.')
                && !prev_prefix
                && !self.double_question_at(self.pos + 1)
                && !self.double_question_at(self.pos)
            {
                saw_question = true;
            }
            if self.punct_is(self.pos, b':') {
                let label_ok = segment_fresh
                    && segment_steps == 1
                    && self.pos == segment_start + 1
                    && self.tok(segment_start).kind == Tok::Word
                    && self.pos + 1 < self.sig.len()
                    && self.tok(self.pos + 1).kind == Tok::Word
                    && matches!(
                        self.text_of(self.pos + 1),
                        "for" | "while" | "repeat" | "switch"
                    );
                if !saw_question && !label_ok {
                    return Err(());
                }
                saw_question = false;
            }
            if fresh && self.punct_is(self.pos, b'(') && self.punct_is(self.pos + 1, b')') {
                return Err(());
            }
            if fresh && self.punct_is(self.pos, b'{') {
                return Err(());
            }
            if fresh
                && !self.step_is_operand_start()
                && !(self.tok(self.pos).kind == Tok::Punct
                    && matches!(
                        self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                        Some(b'-' | b'!' | b'~' | b'$')
                    ))
            {
                return Err(());
            }
            if segment_steps == 0 {
                segment_fresh = fresh;
                segment_start = self.pos;
            }
            segment_steps += 1;
            fresh = false;
            if (self.word_is(self.pos, "as") || self.word_is(self.pos, "is")) && !prev_operand {
                return Err(());
            }
            let operand_start = self.step_is_operand_start();
            if operand_start
                && prev_operand
                && !prev_prefix
                && !(prev_was_question && self.ternary_colon_ahead())
            {
                return Err(());
            }
            let step_start = self.pos;
            let word = if self.tok(self.pos).kind == Tok::Word {
                self.text_of(self.pos).to_owned()
            } else {
                String::new()
            };
            self.scan_expr_step(true)?;
            prev_prefix = operand_start
                && matches!(
                    word.as_str(),
                    "try" | "await" | "throw" | "return" | "yield" | "break" | "continue"
                )
                || (prev_prefix
                    && (self.punct_is(step_start, b'?') || self.punct_is(step_start, b'!')));
            prev_was_question = self.punct_is(step_start, b'?')
                && prev_operand
                && !self.double_question_at(step_start);
            prev_operand = operand_start
                || word == "as"
                || word == "is"
                || ((self.punct_is(step_start, b'?') || self.punct_is(step_start, b'!'))
                    && prev_operand
                    && !self.double_question_at(step_start));
            last_operator = self.tok(step_start).kind == Tok::Punct
                && matches!(
                    self.text.as_bytes().get(self.byte_of(step_start)).copied(),
                    Some(
                        b'+' | b'-'
                            | b'*'
                            | b'/'
                            | b'%'
                            | b'<'
                            | b'>'
                            | b'='
                            | b'&'
                            | b'|'
                            | b'^'
                            | b'~'
                            | b'?'
                            | b':'
                            | b'.'
                    )
                );
        }
        Ok(())
    }

    fn parse_braced_body(&mut self) -> Bail<()> {
        if !self.punct_is(self.pos, b'{') {
            return Err(());
        }
        self.pos += 1;
        self.parse_statements(false)?;
        if !self.punct_is(self.pos, b'}') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    /// A control header that must name a condition or subject.
    fn scan_header(&mut self) -> Bail<()> {
        let start = self.pos;
        self.scan_steps(ScanMode::UntilBrace)?;
        if self.pos == start {
            return Err(());
        }
        Ok(())
    }

    fn parse_else(&mut self) -> Bail<bool> {
        if !self.word_is(self.pos, "else") {
            return Ok(false);
        }
        self.pos += 1;
        if self.word_is(self.pos, "if") {
            self.pos += 1;
            self.scan_header()?;
            self.parse_braced_body()?;
        } else {
            self.parse_braced_body()?;
        }
        Ok(true)
    }

    fn parse_control(&mut self) -> Bail<()> {
        let word = self.text_of(self.pos).to_owned();
        match word.as_str() {
            "if" => {
                self.pos += 1;
                self.scan_header()?;
                self.parse_braced_body()?;
                self.parse_else()?;
                Ok(())
            }
            "guard" => {
                self.pos += 1;
                let mut prev_operand = false;
                let mut prev_prefix = false;
                let mut prev_was_question = false;
                let mut saw_step = false;
                let mut saw_question = false;
                let mut binding_pending = false;
                let mut binding_ready = false;
                let mut last_operator = false;
                loop {
                    if self.pos >= self.sig.len() || self.punct_is(self.pos, b'{') {
                        return Err(());
                    }
                    if self.word_is(self.pos, "else") {
                        if last_operator {
                            return Err(());
                        }
                        break;
                    }
                    if self.punct_is(self.pos, b';') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b'@') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b'$')
                        && !(self.closure_depth > 0
                            && self.pos + 1 < self.sig.len()
                            && self.tok(self.pos + 1).kind == Tok::Number
                            && self.byte_of(self.pos + 1) == self.end_of(self.pos))
                    {
                        return Err(());
                    }
                    if last_operator
                        && self.tok(self.pos).kind == Tok::Punct
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                            Some(
                                b'+' | b'-'
                                    | b'*'
                                    | b'/'
                                    | b'%'
                                    | b'<'
                                    | b'>'
                                    | b'='
                                    | b'&'
                                    | b'|'
                                    | b'^'
                                    | b'~'
                                    | b'?'
                                    | b':'
                                    | b'.'
                            )
                        )
                        && !matches!(
                            self.text.as_bytes().get(self.byte_of(self.pos)).copied(),
                            Some(b'-' | b'!' | b'~')
                        )
                        && !(self.pos > 0
                            && self.tok(self.pos - 1).kind == Tok::Punct
                            && self.byte_of(self.pos) == self.end_of(self.pos - 1)
                            && (self
                                .text
                                .as_bytes()
                                .get(self.byte_of(self.pos - 1))
                                .copied()
                                == self.text.as_bytes().get(self.byte_of(self.pos)).copied()
                                || (self.punct_is(self.pos, b'=')
                                    && matches!(
                                        self.text
                                            .as_bytes()
                                            .get(self.byte_of(self.pos - 1))
                                            .copied(),
                                        Some(b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^')
                                    ))))
                    {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b',') {
                        saw_question = false;
                        binding_pending = false;
                        binding_ready = false;
                    }
                    if self.punct_is(self.pos, b'?') && !self.op2_is(self.pos, b'?', b'.') {
                        saw_question = true;
                    }
                    if self.punct_is(self.pos, b':') {
                        if !saw_question {
                            return Err(());
                        }
                        saw_question = false;
                    }
                    if self.punct_is(self.pos, b'=')
                        && self.pos > 0
                        && self.punct_is(self.pos - 1, b'=')
                        && self.byte_of(self.pos) != self.end_of(self.pos - 1)
                    {
                        return Err(());
                    }
                    if binding_ready
                        && self.punct_is(self.pos, b'=')
                        && self.op2_is(self.pos, b'=', b'=')
                    {
                        return Err(());
                    }
                    if !binding_ready
                        && self.punct_is(self.pos, b'=')
                        && !self.op2_is(self.pos, b'=', b'=')
                    {
                        return Err(());
                    }
                    let operand_start = self.step_is_operand_start();
                    if binding_pending && !operand_start {
                        return Err(());
                    }
                    if operand_start
                        && prev_operand
                        && !prev_prefix
                        && !(prev_was_question && self.ternary_colon_ahead())
                    {
                        return Err(());
                    }
                    let step_start = self.pos;
                    let word = if self.tok(self.pos).kind == Tok::Word {
                        self.text_of(self.pos).to_owned()
                    } else {
                        String::new()
                    };
                    if !saw_step {
                        let first_ok = operand_start
                            || matches!(word.as_str(), "try" | "await" | "throw")
                            || (self.tok(step_start).kind == Tok::Punct
                                && matches!(
                                    self.text.as_bytes().get(self.byte_of(step_start)).copied(),
                                    Some(b'-' | b'!' | b'~')
                                ));
                        if !first_ok {
                            return Err(());
                        }
                    }
                    saw_step = true;
                    self.scan_expr_step(false)?;
                    prev_prefix = operand_start
                        && matches!(word.as_str(), "try" | "await" | "throw" | "let" | "case")
                        || (prev_prefix
                            && (self.punct_is(step_start, b'?')
                                || self.punct_is(step_start, b'!')));
                    if operand_start && binding_pending {
                        binding_ready = true;
                        binding_pending = false;
                    }
                    if word == "let" || word == "case" {
                        binding_pending = true;
                        binding_ready = false;
                    }
                    if self.punct_is(step_start, b'=') {
                        binding_ready = false;
                    }
                    if word == "as" {
                        binding_ready = false;
                    }
                    prev_was_question = self.punct_is(step_start, b'?')
                        && prev_operand
                        && !self.double_question_at(step_start);
                    prev_operand = operand_start
                        || word == "as"
                        || word == "is"
                        || ((self.punct_is(step_start, b'?') || self.punct_is(step_start, b'!'))
                            && prev_operand
                            && !self.double_question_at(step_start));
                    last_operator = self.tok(step_start).kind == Tok::Punct
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(step_start)).copied(),
                            Some(
                                b'+' | b'-'
                                    | b'*'
                                    | b'/'
                                    | b'%'
                                    | b'<'
                                    | b'>'
                                    | b'='
                                    | b'&'
                                    | b'|'
                                    | b'^'
                                    | b'~'
                                    | b'?'
                                    | b':'
                                    | b'.'
                            )
                        );
                }
                self.pos += 1;
                self.parse_braced_body()
            }
            "while" => {
                self.pos += 1;
                self.scan_header()?;
                self.parse_braced_body()
            }
            "for" => {
                self.pos += 1;
                if self.word_is(self.pos, "await") {
                    self.pos += 1;
                }
                let mut saw_pattern = false;
                let mut prev_operand = false;
                let mut prev_prefix = false;
                let mut prev_was_question = false;
                let mut last_operator = false;
                loop {
                    if self.pos >= self.sig.len()
                        || self.punct_is(self.pos, b'}')
                        || self.punct_is(self.pos, b';')
                        || self.punct_is(self.pos, b'{')
                    {
                        return Err(());
                    }
                    if self.word_is(self.pos, "in") {
                        if last_operator {
                            return Err(());
                        }
                        break;
                    }
                    if !saw_pattern && !self.step_is_operand_start() {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b'=') && !self.op2_is(self.pos, b'=', b'=') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b'@') {
                        return Err(());
                    }
                    if self.punct_is(self.pos, b'$')
                        && !(self.closure_depth > 0
                            && self.pos + 1 < self.sig.len()
                            && self.tok(self.pos + 1).kind == Tok::Number
                            && self.byte_of(self.pos + 1) == self.end_of(self.pos))
                    {
                        return Err(());
                    }
                    let operand_start = self.step_is_operand_start();
                    if operand_start
                        && prev_operand
                        && !prev_prefix
                        && !(prev_was_question && self.ternary_colon_ahead())
                    {
                        return Err(());
                    }
                    let step_start = self.pos;
                    let word = if self.tok(self.pos).kind == Tok::Word {
                        self.text_of(self.pos).to_owned()
                    } else {
                        String::new()
                    };
                    saw_pattern = true;
                    self.scan_expr_step(false)?;
                    prev_prefix = operand_start && matches!(word.as_str(), "let" | "case")
                        || (prev_prefix
                            && (self.punct_is(step_start, b'?')
                                || self.punct_is(step_start, b'!')));
                    prev_was_question = self.punct_is(step_start, b'?')
                        && prev_operand
                        && !self.double_question_at(step_start);
                    prev_operand = operand_start
                        || word == "as"
                        || word == "is"
                        || ((self.punct_is(step_start, b'?') || self.punct_is(step_start, b'!'))
                            && prev_operand
                            && !self.double_question_at(step_start));
                    last_operator = self.tok(step_start).kind == Tok::Punct
                        && matches!(
                            self.text.as_bytes().get(self.byte_of(step_start)).copied(),
                            Some(
                                b'+' | b'-'
                                    | b'*'
                                    | b'/'
                                    | b'%'
                                    | b'<'
                                    | b'>'
                                    | b'='
                                    | b'&'
                                    | b'|'
                                    | b'^'
                                    | b'~'
                                    | b'?'
                                    | b':'
                                    | b'.'
                            )
                        );
                }
                if !saw_pattern {
                    return Err(());
                }
                self.pos += 1;
                self.scan_header()?;
                self.parse_braced_body()
            }
            "switch" => {
                self.pos += 1;
                self.scan_header()?;
                if !self.punct_is(self.pos, b'{') {
                    return Err(());
                }
                self.pos += 1;
                self.parse_switch_body()?;
                if !self.punct_is(self.pos, b'}') {
                    return Err(());
                }
                self.pos += 1;
                Ok(())
            }
            "do" => {
                self.pos += 1;
                self.parse_braced_body()?;
                while self.word_is(self.pos, "catch") {
                    self.pos += 1;
                    self.scan_steps(ScanMode::UntilBrace)?;
                    self.parse_braced_body()?;
                }
                Ok(())
            }
            "repeat" => {
                self.pos += 1;
                self.parse_braced_body()?;
                if !self.word_is(self.pos, "while") {
                    return Err(());
                }
                self.pos += 1;
                self.scan_steps(ScanMode::UntilBoundary)
            }
            "defer" => {
                let byte = self.byte_of(self.pos);
                self.pos += 1;
                if !self.punct_is(self.pos, b'{') {
                    return Err(());
                }
                self.emit_named_ref(RefKind::Call, byte, "defer", None, 1);
                self.parse_braced_body()
            }
            _ => Err(()),
        }
    }

    fn parse_switch_body(&mut self) -> Bail<()> {
        let mut seen_case = false;
        loop {
            if self.pos >= self.sig.len() || self.punct_is(self.pos, b'}') {
                break;
            }
            if self.punct_is(self.pos, b';') {
                if !seen_case {
                    return Err(());
                }
                self.pos += 1;
                continue;
            }
            if self.skip_hash_directive()? {
                continue;
            }
            if !(self.word_is(self.pos, "case") || self.word_is(self.pos, "default")) {
                return Err(());
            }
            let is_case = self.word_is(self.pos, "case");
            self.pos += 1;
            let pattern_start = self.pos;
            self.scan_steps(ScanMode::UntilColon)?;
            if is_case && self.pos == pattern_start {
                return Err(());
            }
            if !self.punct_is(self.pos, b':') {
                return Err(());
            }
            self.pos += 1;
            self.parse_statements(true)?;
            seen_case = true;
        }
        Ok(())
    }
}

/// The engine's labeled identity (`name(label:...)`, `?` marking defaulted
/// parameters) for Swift declarations and calls.
fn swift_labeled_identity(
    name: &str,
    labels: &[String],
    defaulted: Option<&[bool]>,
) -> Option<String> {
    if labels.is_empty()
        || labels.iter().any(String::is_empty)
        || defaulted.is_some_and(|parameters| parameters.len() != labels.len())
    {
        return None;
    }
    let mut identity = String::with_capacity(name.len() + labels.len() * 2 + 2);
    identity.push_str(name);
    identity.push('(');
    for (index, label) in labels.iter().enumerate() {
        identity.push_str(label);
        if defaulted.is_some_and(|parameters| parameters[index]) {
            identity.push('?');
        }
        identity.push(':');
    }
    identity.push(')');
    Some(identity)
}

fn is_control_word(text: &str) -> bool {
    matches!(
        text,
        "if" | "guard" | "while" | "for" | "switch" | "do" | "repeat" | "defer"
    )
}

#[cfg(all(test, feature = "lang-swift"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::first_difference;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Swift file:
    /// grammar pack plus the SQL post-parse, before the shared tails both
    /// paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Swift, path, Some(source))
                .expect("Swift pack");
        let post_parse = Some(crate::extract::sql::post_parse as engine::PostParse);
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            post_parse,
        )
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Swift, path, Some(source))
                .expect("Swift pack");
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
        ("x.swift", ""),
        (
            "x.swift",
            "import Foundation\nimport ArgumentParser\n\npublic struct Config: ParsableArguments {\n    public var verbose: Bool = false\n    var name: String\n    let count: Int = 3\n    var computed: String { \"x\" }\n    public init() {}\n    func run() -> String { return name }\n}\n",
        ),
        (
            "x.swift",
            "protocol P {\n    func act() -> Int\n    var id: Int { get }\n}\n\nenum Color {\n    case red, green\n    case blue(Int)\n}\n\nextension Config {\n    func extra(label x: Int, _ y: String) -> Bool { return true }\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = compute(1, other)\n    let b = obj.method(\"x\", flag: yes)\n    let c = obj.items[0]\n    let d = make(Self.Thing.self)\n    sink(a)\n    sink(obj.field)\n    print(a)\n}\nfunc compute(_ x: Int, _ y: Bool) -> Bool { return true }\n",
        ),
        (
            "x.swift",
            "func f() {\n    var a: Int = 1\n    let b = Maker()\n    let c = build()\n    var d: Config? = nil\n    let e: [String] = []\n}\nstruct Maker {}\nfunc build() -> Int { return 0 }\n",
        ),
        (
            "x.swift",
            "@main\nstruct App: AppProtocol, Base {\n    @Published var title: String = \"\"\n}\nclass Sub: SuperClass, P1, P2 {}\nactor Worker {}\ntypealias Handler = (Int) -> String\n",
        ),
        (
            "x.swift",
            "func f(name: String) {\n    let s = \"hello \\(name) world\"\n    let t = \"\"\"\n        multi \\(name.uppercased())\n        \"\"\"\n    let u = #\"raw \\(name)\"#\n    let v = items.map { $0 + 1 }\n    let w = items.map { item in item + 1 }\n}\n",
        ),
        (
            "x.swift",
            "func f(xs: [Int]) -> Int {\n    var total = 0\n    for x in xs {\n        if let y = transform(x) {\n            total += y\n        }\n    }\n    guard total > 0 else { return 0 }\n    defer { cleanup() }\n    return total\n}\n",
        ),
        (
            "x.swift",
            "import XCTest\n\nclass FeatureTests: XCTestCase {\n    func testThing() { XCTAssertTrue(ok) }\n    func helper() {}\n}\n@Test func sampleTest() {}\nvar ok = true\n",
        ),
        (
            "x.swift",
            "struct Box<T: Equatable> {\n    var value: T\n    func unwrap() -> T? { return nil }\n}\nfunc id<T>(_ v: T) -> T where T: Sendable { return v }\nlet xs: Dictionary<String, Array<Int>> = [:]\n",
        ),
        (
            "x.swift",
            "struct Outer {\n    struct Inner { var x: Int = 0 }\n    enum Kind { case a }\n    static let shared = Outer()\n    private(set) var state: Int = 0\n    subscript(i: Int) -> Int { return i }\n    deinit {}\n}\n",
        ),
        (
            "x.swift",
            "// File doc line.\n// Second line.\n\n/// Doc for Thing.\n/// More detail here.\npublic class Thing {\n    /// Doc for field.\n    var field: Int = 0\n    // plain comment\n    var other = 1\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = Foo<Int>(x: 1)\n    let b = Array(repeating: 0, count: 3)\n    let c = try? risky()\n    let d = a?.name ?? fallback\n    result = obj?.run()\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    print(obj.field)\n    assert(ok)\n    sink(print)\n    sink(print(1))\n}\nfunc sink(_ x: Any) {}\nvar ok = true\n",
        ),
        (
            "x.swift",
            "func print(_ x: Int) {}\nfunc f() { print(3) }\n",
        ),
        (
            "x.swift",
            "@objc enum E: Int {\n    case a = 1\n    case b, c\n    indirect case rec\n}\nenum S: String {\n    case x = \"x\"\n}\n",
        ),
        (
            "x.swift",
            "class C {\n    var a: Int = 1\n    var b: String\n    var c = 2\n    private var d: Bool { true }\n}\nstruct S {\n    var e: Int = 3\n}\nactor A {\n    var f: Int = 4\n}\nenum En {\n    case a\n    var g: Int { 1 }\n}\n",
        ),
        (
            "x.swift",
            "import Foundation\nimport A.B.C\n@_exported import X\nimport class Foundation.NSObject\n",
        ),
        (
            "x.swift",
            "func f(a: Int?, b: (Int, String), c: Int = 3, d: Dictionary<String, Int>) -> (Int, String)? { return nil }\n",
        ),
        (
            "x.swift",
            "func f() {\n    defer { cleanup() }\n    guard ready else { return }\n}\n",
        ),
        (
            "x.swift",
            "struct S {\n    var a: Int = 1\n    let b: String\n    var c: Bool { true }\n}\n",
        ),
        (
            "x.swift",
            "protocol P {\n    var id: Int { get }\n    associatedtype Item\n}\n",
        ),
        (
            "x.swift",
            "enum E {\n    case a\n    case b, c, d\n    case e(Int)\n    case f(Int), g(String)\n    case h = \"x\"\n}\n",
        ),
        (
            "x.swift",
            "enum E {\n    case f(Maker), g(String), h\n    case x(Maker)\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "protocol P {\n    init(value: Int)\n    subscript(i: Int) -> String { get }\n}\n",
        ),
        (
            "x.swift",
            "struct V {\n    static func == (lhs: V, rhs: V) -> Bool { return true }\n    static prefix func ! (x: V) -> V { return x }\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = arr[idx]\n    let b = obj.items[key]\n    let c = arr[0]\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    a(1) { one() }\n    b { two() }\n    c(1, { three() })\n    d(1) { four() } e: { five() }\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    a.b.c()\n    a.b.c.d()\n    self.method()\n    sink(self.field)\n    sink(self)\n}\n",
        ),
        (
            "x.swift",
            "public var pubTop = 1\n@available(iOS 13, *)\ntypealias H = (Int) -> Maker\npublic typealias P = Maker\n",
        ),
        (
            "x.swift",
            "func f(a: Maker<Int>, b: Outer.Inner, c: Maker?, d: Maker!, e: Int..., f: inout Maker, g: (Maker) -> Maker) -> Maker? { return nil }\nstruct Maker<T> {}\nstruct Outer { struct Inner {} }\n",
        ),
        (
            "x.swift",
            "func outer() {\n    func inner() { sink() }\n    struct Local { var x: Maker = Maker() }\n    inner()\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f(x: Int) {\n    switch x {\n    case 1: one()\n    case 2: two()\n    default: break\n    }\n}\n",
        ),
        (
            "x.swift",
            "#if DEBUG\nstruct DebugOnly {}\n#endif\n#if canImport(Foo)\nstruct WithFoo {}\n#endif\n",
        ),
        (
            "x.swift",
            "struct S {\n    init?(value: Int) { self.v = value }\n    required init() {}\n    convenience init(other: S) { self.init() }\n    var v: Int = 0\n}\n",
        ),
        (
            "x.swift",
            "extension Array where Element == Maker {\n    func firstMaker() -> Maker? { return nil }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = Maker.self\n    let b = \\Maker.prop\n    let c = id<Int>(3)\n    let d = Maker.make()\n}\nstruct Maker { var prop: Int = 0; static func make() -> Maker { return Maker() } }\n",
        ),
        (
            "x.swift",
            "func f() {\n    x!.method()\n    obj!.run()\n    let y = maybe!\n}\n",
        ),
        (
            "x.swift",
            "func f(handler: @escaping (Int) -> Maker, plain: () -> Void) {}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "@available(macOS 12, *)\npublic func modern() {}\n@discardableResult func maybe() -> Maker { return Maker() }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    sink(Self.x)\n    sink(Self)\n    sink(a?.b)\n    sink(super.x)\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let g = { (x: Maker) in sink(x) }\n    let h = { (y: Maker, z: Int) -> Maker in return y }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "extension Outer {\n    struct Inner {}\n    func meth() {}\n}\nstruct Outer {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let xs = [a, b]\n    let ys = [Maker(), build()]\n    let d = [\"k\": v]\n}\nstruct Maker {}\nfunc build() -> Int { return 0 }\n",
        ),
        (
            "x.swift",
            "func f(x: Any) {\n    let a = x as? Maker\n    let b = x as! Maker\n    if x is Maker { sink() }\n    if #available(iOS 13, *) { modern() }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    items.map\n    { $0 + 1 }\n    items.map { $0 }\n}\n",
        ),
        (
            "x.swift",
            "func f(a: (Maker), b: Maker) -> Maker! { return a }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f(p: (x: Maker, y: Int), q: (Maker, Int)) { sink() }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    obj.foo<Int>(1)\n    obj.foo(2)\n}\n",
        ),
        ("x.swift", "func f() {\n    let a = map[key] { 1 }\n}\n"),
        (
            "x.swift",
            "func f() throws(Maker) -> Maker { throw Maker() }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() async {\n    for await x in stream { sink(x) }\n    do { try risky() } catch let e as Maker { handle(e) }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "@Foo<Maker> func f() {}\n@Bar(Maker.self) func g() {}\nstruct Maker {}\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.swift", "struct {\n"),
        ("x.swift", "func f() { let s = \"open\n}\n"),
        (
            "x.swift",
            "func f() { let a = Foo<Int>.make() }\nstruct Foo<T> { static func make() -> Foo<Int> { return Foo() } }\n",
        ),
        ("x.swift", "class C: {\n}\n"),
        ("x.swift", "func f(a: ) {}\n"),
        ("x.swift", "struct S<T> {\n"),
        ("x.swift", "func f() { let x = arr[\n}\n"),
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

    const SWIFT_AP_ROOT: &str = ".cache/corpus-snapshots/852915178368b536a6cd246c8f58e382659a7d238e0d11d2ed736cb689b143c2/source/source";

    fn corpus_swift_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "swift") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(SWIFT_AP_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_swift_files();
        if files.is_empty() {
            return Err(format!("no Swift corpus files under {SWIFT_AP_ROOT}"));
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
        let files = corpus_swift_files();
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
