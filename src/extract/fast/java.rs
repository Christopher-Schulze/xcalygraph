//! Java fast extractor (TASK 248): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/java.scm` plus engine assembly and the Java
//! pack hooks), or bails so the engine runs unchanged. Fact identity is the contract: the
//! differential oracle in `tests` proves it over fixtures here and over the gson corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts;
use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE,
    Ref, RefKind, SymKind, Symbol,
};
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

/// Modifiers that may precede a declaration and belong to the declaration node.
const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "static",
    "abstract",
    "final",
    "volatile",
    "transient",
    "synchronized",
    "native",
    "strictfp",
    "sealed",
    "default",
];

/// Words the grammar reads as primitive types, never as `type_identifier` references.
const PRIMITIVES: &[&str] = &[
    "boolean", "byte", "short", "int", "long", "float", "double", "char", "void",
];

struct RawDef {
    name: String,
    kind: SymKind,
    start: usize,
    end: usize,
    name_start: usize,
    body_brace: Option<usize>,
    doc: String,
}

struct RawRef {
    kind: RefKind,
    name: crate::domain::name::Name,
    qualifier: Option<crate::domain::name::Name>,
    byte: usize,
    line: u32,
    arity: u8,
}

struct RawBinding {
    position: usize,
    name: String,
    type_name: String,
    line: u32,
    declared: bool,
}

struct RawField {
    position: usize,
    name: String,
    type_name: String,
}

struct RawEnv {
    text: String,
    byte: usize,
    line: u32,
}

type Bail<T> = Result<T, ()>;

/// Extracts Java facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let tokens: Vec<Token> = Lexer::new_java(source).collect();
    if tokens.iter().any(|token| {
        token.bad
            || token.kind == Tok::Number
                && !number_valid(
                    &source[token.start as usize..],
                    (token.end - token.start) as usize,
                )
    }) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut sig: Vec<usize> = Vec::with_capacity(tokens.len());
    for (position, token) in tokens.iter().enumerate() {
        if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            sig.push(position);
        }
    }
    if sig.is_empty() {
        return None;
    }
    let match_of = brackets(&tokens, &sig, bytes)?;
    let literals: Vec<(usize, &str)> = if capture_sql {
        tokens
            .iter()
            .filter(|token| matches!(token.kind, Tok::Str | Tok::Rune))
            .filter_map(|token| {
                // A text block has three quotes.
                let quotes = if text[token.start as usize..].starts_with("\"\"\"") {
                    3
                } else {
                    1
                };
                let start = token.start as usize + quotes;
                let end = (token.end as usize).saturating_sub(quotes);
                text.get(start..end).map(|inner| (start, inner))
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut skim = Skim {
        src: text,
        path,
        hooks,
        tokens,
        sig,
        match_of,
        defs: Vec::new(),
        refs: Vec::new(),
        bindings: Vec::new(),
        fields: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        returns: Vec::new(),
        package: None,
        pos: 0,
        opening: 0,
        depth: 0,
    };
    if skim.file().is_err() {
        super::given_up(skim.tok(skim.pos).start);
        return None;
    }
    if skim.defs.len()
        + skim.refs.len()
        + skim.bindings.len()
        + skim.fields.len()
        + skim.envs.len()
        + skim.imports.len()
        + skim.returns.len()
        > MAX_MATCHES
    {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

/// `0x1F`, `1_000L`, `.5e-3f`; the lexer also takes `0x` and `1abc` for numbers.
fn number_valid(source: &[u8], length: usize) -> bool {
    let (text, next) = source.split_at(length);
    let digits = |part: &[u8], digit: fn(&u8) -> bool| {
        part.first().is_some_and(digit)
            && part.last().is_some_and(digit)
            && part.iter().all(|byte| digit(byte) || *byte == b'_')
    };
    let without = |text: &'_ [u8], suffixes: &[u8]| {
        text.len() - usize::from(text.last().is_some_and(|byte| suffixes.contains(byte)))
    };
    // `1.5e3` and `0x1.8p1`: digits around the point and a power, whose sign and digits can be
    // the next tokens.
    let real = |text: &[u8], digit: fn(&u8) -> bool, marks: [u8; 2]| {
        let power = text.iter().position(|byte| marks.contains(byte));
        let mantissa = &text[..power.unwrap_or(text.len())];
        let mut parts = mantissa.splitn(2, |byte| *byte == b'.');
        let some = mantissa.iter().any(digit);
        let signed = matches!(next, [b'+' | b'-', b'0'..=b'9', ..]);
        some && parts.all(|part| part.is_empty() || digits(part, digit))
            && power.is_none_or(|at| {
                let exponent = &text[at + 1..];
                exponent.is_empty() && signed || digits(exponent, u8::is_ascii_digit)
            })
    };
    match text {
        [b'0', b'b' | b'B', rest @ ..] => digits(&rest[..without(rest, b"lL")], |byte| {
            matches!(byte, b'0' | b'1')
        }),
        [b'0', b'x' | b'X', rest @ ..] if rest.iter().any(|byte| matches!(byte, b'p' | b'P')) => {
            real(
                &rest[..without(rest, b"fFdD")],
                u8::is_ascii_hexdigit,
                *b"pP",
            )
        }
        [b'0', b'x' | b'X', rest @ ..] => {
            digits(&rest[..without(rest, b"lL")], u8::is_ascii_hexdigit)
        }
        [rest @ .., b'l' | b'L'] => digits(rest, u8::is_ascii_digit),
        _ => real(&text[..without(text, b"fFdD")], u8::is_ascii_digit, *b"eE"),
    }
}

/// Matching sig index for every bracket token (`(`/`[`/`{` and closers), `-1` otherwise.
fn brackets(tokens: &[Token], sig: &[usize], bytes: &[u8]) -> Option<Vec<i32>> {
    let mut matching = vec![-1i32; sig.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (position, &full) in sig.iter().enumerate() {
        let token = &tokens[full];
        if token.kind != Tok::Punct {
            continue;
        }
        match bytes[token.start as usize] {
            b'(' | b'[' | b'{' => stack.push(position),
            b')' | b']' | b'}' => {
                let open = stack.pop()?;
                let pair = (
                    bytes[tokens[sig[open]].start as usize],
                    bytes[token.start as usize],
                );
                if !matches!(pair, (b'(', b')') | (b'[', b']') | (b'{', b'}')) {
                    return None;
                }
                matching[open] = i32::try_from(position).ok()?;
                matching[position] = i32::try_from(open).ok()?;
            }
            _ => {}
        }
    }
    if stack.is_empty() {
        Some(matching)
    } else {
        None
    }
}

struct Skim<'a> {
    src: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    tokens: Vec<Token>,
    sig: Vec<usize>,
    match_of: Vec<i32>,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    bindings: Vec<RawBinding>,
    fields: Vec<RawField>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    returns: Vec<(usize, String)>,
    package: Option<String>,
    /// The token that is read next, as an index into `sig`.
    pos: usize,
    /// The first token of the last block.
    opening: usize,
    depth: usize,
}

impl Skim<'_> {
    fn tok(&self, index: usize) -> Token {
        match self.sig.get(index) {
            Some(&full) => self.tokens[full],
            None => Token {
                kind: Tok::Punct,
                start: u32::MAX,
                end: u32::MAX,
                line: 0,
                bad: true,
            },
        }
    }

    fn txt(&self, index: usize) -> &str {
        let token = self.tok(index);
        self.src
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.tok(index).kind == Tok::Word && self.txt(index) == word
    }

    fn punct(&self, index: usize, byte: u8) -> bool {
        let token = self.tok(index);
        token.kind == Tok::Punct
            && self
                .src
                .as_bytes()
                .get(token.start as usize)
                .copied()
                .unwrap_or(0)
                == byte
    }

    fn at_end(&self, index: usize) -> bool {
        index >= self.sig.len()
    }

    fn match_at(&self, index: usize) -> Bail<usize> {
        match self.match_of.get(index).copied() {
            Some(value) if value >= 0 => usize::try_from(value).map_err(|_| ()),
            _ => Err(()),
        }
    }

    /// Doc text for a definition starting at sig `start`: the engine's comment chain
    /// over the full token stream, line-adjacent.
    fn doc_for(&self, start: usize) -> Bail<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut expected = self.tok(start).line;
        let mut full = self.sig[start];
        while full > 0 {
            full -= 1;
            let token = &self.tokens[full];
            let text = self
                .src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if token.kind == Tok::Punct && text == ";" {
                // Stray semicolons are anonymous in the grammar and do not
                // break the comment chain.
                continue;
            }
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            let end_line = token.line + text.bytes().filter(|&b| b == b'\n').count() as u32;
            if end_line + 1 < expected {
                break;
            }
            let start = token.start as usize;
            if !crate::extract::engine::trails_code(self.src.as_bytes(), start, end_line, expected)
            {
                lines.push(super::strip_comment(text));
            }
            expected = token.line;
        }
        lines.reverse();
        Ok(facts::first_sentence(&lines.join(" ")))
    }

    fn file_doc(&self) -> String {
        // Mirror of the engine: the leading comment children of the root,
        // regardless of stray punctuation before the first declaration.
        let mut lines: Vec<String> = Vec::new();
        for token in &self.tokens {
            let text = self
                .src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            match token.kind {
                Tok::LineComment | Tok::BlockComment => {
                    if text.starts_with("#!") {
                        continue;
                    }
                    let text = text.trim_start_matches("//!").trim_start_matches("/*!");
                    lines.push(super::strip_comment(text));
                }
                // Anonymous stray semicolons are not named children.
                Tok::Punct if text == ";" => continue,
                _ => break,
            }
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    fn skip_annotations(&mut self, cursor: &mut usize) -> Bail<()> {
        self.pos = *cursor;
        self.annotations()?;
        *cursor = self.pos;
        Ok(())
    }

    /// `[]` pairs behind a type. Annotations without a pair belong to what follows.
    fn array_marks(&mut self, cursor: &mut usize) -> Bail<()> {
        loop {
            let (mark, before) = (self.mark(), *cursor);
            self.skip_annotations(cursor)?;
            if !self.punct(*cursor, b'[') || !self.punct(*cursor + 1, b']') {
                self.back(&mark);
                *cursor = before;
                return Ok(());
            }
            *cursor += 2;
        }
    }

    /// Parses one Java type at `*cursor`, emitting a type reference per named
    /// segment. Returns the base type's last segment and its qualifier text.
    fn parse_type(&mut self, cursor: &mut usize, dims: bool) -> Bail<(usize, Option<String>)> {
        self.skip_annotations(cursor)?;
        if self.punct(*cursor, b'?') {
            *cursor += 1;
            if self.word_is(*cursor, "extends") || self.word_is(*cursor, "super") {
                *cursor += 1;
                let info = self.parse_type(cursor, true)?;
                while self.punct(*cursor, b'&') {
                    *cursor += 1;
                    self.parse_type(cursor, true)?;
                }
                return Ok(info);
            }
            return Ok((cursor.saturating_sub(1), None));
        }
        let first = *cursor;
        if PRIMITIVES.contains(&self.txt(first)) {
            *cursor += 1;
            if dims {
                self.array_marks(cursor)?;
            }
            return Ok((first, None));
        }
        if !self.is_name(first) {
            return Err(());
        }
        // `a.b.Box<Row>.Part`: each name is a use of its own, qualified by what stands before it.
        let start = self.tok(first).start as usize;
        let mut last = first;
        let mut qualifier = None;
        loop {
            self.emit(RefKind::Type, last, qualifier.clone(), NO_ARITY);
            *cursor = last + 1;
            if self.punct(*cursor, b'<') {
                self.pos = *cursor;
                self.type_arguments()?;
                *cursor = self.pos;
            }
            // `java.util.@Nullable Optional`
            let marked = self.punct(*cursor + 1, b'@');
            if !self.punct(*cursor, b'.') || !marked && !self.is_name(*cursor + 1) {
                break;
            }
            let end = self.tok(*cursor - 1).end as usize;
            *cursor += 1;
            self.skip_annotations(cursor)?;
            if !self.is_name(*cursor) {
                return Err(());
            }
            last = *cursor;
            qualifier = Some(self.slice(start, end));
        }
        if dims {
            self.array_marks(cursor)?;
        }
        Ok((last, qualifier))
    }

    /// Number of top-level type arguments in the outermost `<...>` group of
    /// the type span `start..end` (0 without generics), mirroring the engine
    /// `type_argument_count` for base-list references.
    fn type_arg_count(&self, start: usize, end: usize) -> u8 {
        let mut cursor = start;
        while cursor < end && !self.punct(cursor, b'<') {
            cursor += 1;
        }
        if cursor >= end {
            return 0;
        }
        let mut depth = 0i32;
        let mut count = 0u32;
        let mut segment_has_token = false;
        while cursor < end {
            if self.punct(cursor, b'<') {
                depth += 1;
                if depth == 1 {
                    segment_has_token = false;
                }
            } else if self.punct(cursor, b'>') {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                if depth == 1 {
                    segment_has_token = true;
                }
            } else if depth == 1 && self.punct(cursor, b',') {
                if segment_has_token {
                    count += 1;
                }
                segment_has_token = false;
                cursor += 1;
                continue;
            } else if depth == 1 {
                segment_has_token = true;
            }
            cursor += 1;
        }
        if segment_has_token {
            count += 1;
        }
        u8::try_from(count).unwrap_or(NO_ARITY - 1)
    }

    /// Skips a declaration type-parameter list `<T extends Bound, ...>` at
    /// `cursor`; parameter names and bound types emit type references.
    fn skip_type_params(&mut self, cursor: &mut usize) -> Bail<()> {
        *cursor += 1;
        loop {
            self.skip_annotations(cursor)?;
            if !self.is_name(*cursor) {
                return Err(());
            }
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.txt(*cursor).into(),
                qualifier: None,
                byte: self.tok(*cursor).start as usize,
                line: self.tok(*cursor).line,
                arity: NO_ARITY,
            });
            *cursor += 1;
            if self.word_is(*cursor, "extends") {
                *cursor += 1;
                self.parse_type(cursor, true)?;
                while self.punct(*cursor, b'&') {
                    *cursor += 1;
                    self.parse_type(cursor, true)?;
                }
            }
            if self.punct(*cursor, b',') {
                *cursor += 1;
                continue;
            }
            if self.punct(*cursor, b'>') {
                *cursor += 1;
                return Ok(());
            }
            return Err(());
        }
    }

    fn qualifier_text(&self, start: usize, end: usize) -> String {
        let slice = self
            .src
            .get(self.tok(start).start as usize..self.tok(end).end as usize)
            .unwrap_or_default();
        facts::clip_receiver(slice, facts::QUALIFIER_TEXT_BUDGET)
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.src.get(start..end).unwrap_or_default().to_owned()
    }

    fn parse_package(&mut self, index: usize) -> Bail<usize> {
        let mut cursor = index + 1;
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
            return Err(());
        }
        let first = cursor;
        let mut last = cursor;
        cursor += 1;
        while self.punct(cursor, b'.') && self.tok(cursor + 1).kind == Tok::Word {
            last = cursor + 1;
            cursor += 2;
        }
        if !self.punct(cursor, b';') {
            return Err(());
        }
        let raw = self.slice(self.tok(first).start as usize, self.tok(last).end as usize);
        self.package = Some(facts::normalize_space(&raw));
        Ok(cursor + 1)
    }

    fn parse_import(&mut self, index: usize) -> Bail<usize> {
        let mut cursor = index + 1;
        if self.word_is(cursor, "static") {
            cursor += 1;
        }
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
            return Err(());
        }
        cursor += 1;
        loop {
            if !self.punct(cursor, b'.') {
                break;
            }
            if self.punct(cursor + 1, b'*') {
                cursor += 2;
                break;
            }
            if self.tok(cursor + 1).kind != Tok::Word {
                return Err(());
            }
            cursor += 2;
        }
        if !self.punct(cursor, b';') {
            return Err(());
        }
        let text = self.slice(
            self.tok(index).start as usize,
            self.tok(cursor).end as usize,
        );
        let line = self.tok(index).line;
        match self.hooks.expand_import {
            ImportExpansion::Text(expand) => {
                self.imports.extend(expand(&text, line, false));
            }
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            ImportExpansion::Tree(_) => return Err(()),
        }
        Ok(cursor + 1)
    }
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A plain name.
    Name(usize),
    /// `object.field` of a plain name.
    Field(usize, usize),
    /// Another expression that can be assigned to.
    Place,
    /// `compute(..)` without a receiver.
    Call(usize),
    /// `new T(..)` with the span of its type.
    New(usize, usize),
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    Class,
    Enum,
    Interface,
    Annotation,
}

/// Nesting that the reader follows before it leaves the file to the engine.
const MAX_DEPTH: usize = 256;

/// Words that are never a name.
const KEYWORDS: &[&str] = &[
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "for",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "true",
    "try",
    "void",
    "volatile",
    "while",
];

/// Binary operators, longest first, with their precedence.
const BINARY: &[(&str, u8)] = &[
    (">>>", 8),
    ("||", 1),
    ("&&", 2),
    ("==", 6),
    ("!=", 6),
    ("<=", 7),
    (">=", 7),
    ("<<", 8),
    (">>", 8),
    ("|", 3),
    ("^", 4),
    ("&", 5),
    ("<", 7),
    (">", 7),
    ("+", 9),
    ("-", 9),
    ("*", 10),
    ("/", 10),
    ("%", 10),
];

const INSTANCEOF: u8 = 7;

/// Everything after an attempt that did not fit is taken back.
struct Mark {
    pos: usize,
    refs: usize,
    bindings: usize,
}

impl Skim<'_> {
    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            refs: self.refs.len(),
            bindings: self.bindings.len(),
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.refs.truncate(mark.refs);
        self.bindings.truncate(mark.bindings);
    }

    fn at(&self, byte: u8) -> bool {
        self.punct(self.pos, byte)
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

    fn is_name(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Word && !KEYWORDS.contains(&self.txt(index))
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// The operator of these bytes stands at `index` without a gap.
    fn glued(&self, index: usize, operator: &str) -> bool {
        let start = self.tok(index).start as usize;
        operator.bytes().enumerate().all(|(offset, byte)| {
            self.punct(index + offset, byte)
                && self.tok(index + offset).start as usize == start + offset
        })
    }

    fn eat_glued(&mut self, operator: &str) -> bool {
        let found = self.glued(self.pos, operator);
        self.pos += if found { operator.len() } else { 0 };
        found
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

    fn emit(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
        self.refs.push(RawRef {
            kind,
            name: self.txt(index).into(),
            qualifier: qualifier.map(Into::into),
            byte: self.tok(index).start as usize,
            line: self.tok(index).line,
            arity,
        });
    }

    /// The value of a plain name, or of `object.field` where the query asks for it.
    fn value(&mut self, shape: Shape, fields: bool) {
        match shape {
            Shape::Name(index) => self.emit(RefKind::Value, index, None, NO_ARITY),
            Shape::Field(object, field) if fields => {
                let qualifier = Some(self.txt(object).to_owned());
                self.emit(RefKind::Value, field, qualifier, NO_ARITY);
            }
            _ => {}
        }
    }

    /// Reads a type and gives its last name with the qualifier, and its span.
    fn a_type(&mut self, dims: bool) -> Bail<(usize, (usize, Option<String>))> {
        let mut cursor = self.pos;
        let info = self.parse_type(&mut cursor, dims)?;
        self.pos = cursor;
        Ok((cursor, info))
    }

    fn type_text(&self, start: usize, end: usize) -> String {
        self.slice(
            self.tok(start).start as usize,
            self.tok(end - 1).end as usize,
        )
    }

    fn annotations(&mut self) -> Bail<()> {
        while self.at(b'@') && !self.word_is(self.pos + 1, "interface") {
            self.annotation()?;
        }
        Ok(())
    }

    /// `@Name`, `@a.b.Name(value)`, `@Name(key = value, ..)`
    fn annotation(&mut self) -> Bail<()> {
        self.expect(b'@')?;
        let first = self.name()?;
        let mut plain = true;
        while self.at(b'.') && self.is_name(self.pos + 1) {
            self.pos += 2;
            plain = false;
        }
        if plain {
            self.emit(RefKind::Type, first, None, NO_ARITY);
        }
        if !self.eat(b'(') {
            return Ok(());
        }
        if self.eat(b')') {
            return Ok(());
        }
        // One value alone, or pairs.
        let pair = |skim: &Self| {
            skim.is_name(skim.pos)
                && skim.punct(skim.pos + 1, b'=')
                && !skim.glued(skim.pos + 1, "==")
        };
        if !pair(self) {
            self.element_value()?;
            return self.expect(b')');
        }
        loop {
            pair(self).then_some(()).ok_or(())?;
            self.pos += 2;
            self.element_value()?;
            if self.eat(b',') {
                continue;
            }
            return self.expect(b')');
        }
    }

    fn element_value(&mut self) -> Bail<()> {
        if self.at(b'@') {
            return self.annotation();
        }
        if self.eat(b'{') {
            while !self.eat(b'}') {
                self.deeper(Self::element_value)?;
                if !self.eat(b',') {
                    return self.expect(b'}');
                }
            }
            return Ok(());
        }
        self.ternary().map(|_| ())
    }

    /// `[]` pairs behind a name.
    fn dims(&mut self) -> Bail<()> {
        while self.at(b'[') || self.at(b'@') {
            self.annotations()?;
            self.expect(b'[')?;
            self.expect(b']')?;
        }
        Ok(())
    }

    fn file(&mut self) -> Bail<()> {
        while !self.at_end(self.pos) {
            if self.eat(b';') {
                continue;
            }
            if self.at_word("import") {
                self.pos = self.parse_import(self.pos)?;
                continue;
            }
            let start = self.pos;
            self.modifiers()?;
            if self.at_word("package") {
                self.pos = self.parse_package(self.pos)?;
                continue;
            }
            if self.at_word("module") || self.at_word("open") {
                self.module()?;
                continue;
            }
            if !self.class_ahead() {
                return Err(());
            }
            self.class_like(start)?;
        }
        Ok(())
    }

    /// `open module a.b { requires transitive c.d; exports e to f, g; }` names no code.
    fn module(&mut self) -> Bail<()> {
        self.eat_word("open");
        self.eat_word("module").then_some(()).ok_or(())?;
        self.path()?;
        self.expect(b'{')?;
        while !self.eat(b'}') {
            let directive = self.name()?;
            match self.txt(directive) {
                "requires" => {
                    while self.at_word("static")
                        || self.at_word("transitive") && self.is_name(self.pos + 1)
                    {
                        self.pos += 1;
                    }
                    if self.at_word("transitive") {
                        return Err(());
                    }
                    self.path()?;
                }
                "exports" | "opens" => {
                    self.path()?;
                    if self.eat_word("to") {
                        self.paths()?;
                    }
                }
                "uses" => self.path()?,
                "provides" => {
                    self.path()?;
                    self.eat_word("with").then_some(()).ok_or(())?;
                    self.paths()?;
                }
                _ => return Err(()),
            }
            self.expect(b';')?;
        }
        Ok(())
    }

    fn path(&mut self) -> Bail<()> {
        self.name()?;
        while self.eat(b'.') {
            self.name()?;
        }
        Ok(())
    }

    fn paths(&mut self) -> Bail<()> {
        loop {
            self.path()?;
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }

    fn modifiers(&mut self) -> Bail<()> {
        loop {
            if self.at(b'@') && !self.word_is(self.pos + 1, "interface") {
                self.annotation()?;
            } else if self.at_word("non")
                && self.glued(self.pos + 1, "-")
                && self.word_is(self.pos + 2, "sealed")
            {
                self.pos += 3;
            } else if self.tok(self.pos).kind == Tok::Word
                && MODIFIERS.contains(&self.txt(self.pos))
                && !(self.at_word("sealed") && !self.modifier_ahead())
            {
                self.pos += 1;
            } else {
                return Ok(());
            }
        }
    }

    /// `sealed` is a modifier in front of a declaration and a name elsewhere.
    fn modifier_ahead(&self) -> bool {
        self.tok(self.pos + 1).kind == Tok::Word
            && matches!(
                self.txt(self.pos + 1),
                "class" | "interface" | "abstract" | "public" | "private" | "protected" | "static"
            )
    }

    fn class_ahead(&self) -> bool {
        self.at(b'@')
            || self.at_word("class")
            || self.at_word("interface")
            || self.at_word("enum")
            || self.at_word("record")
                && self.is_name(self.pos + 1)
                && (self.punct(self.pos + 2, b'(') || self.punct(self.pos + 2, b'<'))
    }

    /// `class`, `interface`, `@interface`, `enum` or `record` behind its modifiers.
    fn class_like(&mut self, start: usize) -> Bail<()> {
        let annotation = self.eat(b'@');
        let keyword = self.txt(self.pos).to_owned();
        self.pos += 1;
        let (kind, body) = match keyword.as_str() {
            "enum" => (SymKind::Enum, Body::Enum),
            "interface" if annotation => (SymKind::Iface, Body::Annotation),
            "interface" => (SymKind::Iface, Body::Interface),
            _ => (SymKind::Class, Body::Class),
        };
        let name = self.name()?;
        if self.at(b'<') {
            self.type_parameters()?;
        }
        if keyword == "record" {
            let first = self.bindings.len();
            self.parameters()?;
            // The components of a record are its fields.
            for component in &self.bindings[first..] {
                self.fields.push(RawField {
                    position: component.position,
                    name: component.name.clone(),
                    type_name: component.type_name.clone(),
                });
            }
        }
        loop {
            let kind = if self.eat_word("extends") {
                Some(RefKind::Inherit)
            } else if self.eat_word("implements") {
                Some(RefKind::Implement)
            } else if self.eat_word("permits") {
                None
            } else {
                break;
            };
            loop {
                let (end, info) = self.a_type(true)?;
                if let Some(kind) = kind {
                    let arity = self.type_arg_count(info.0, end);
                    self.emit(kind, info.0, info.1, arity);
                }
                if !self.eat(b',') {
                    break;
                }
            }
        }
        let brace = self.pos;
        self.body(body)?;
        self.define(start, name, kind, Some(brace))
    }

    /// Adds the definition that ends in front of the current token.
    fn define(
        &mut self,
        start: usize,
        name: usize,
        kind: SymKind,
        brace: Option<usize>,
    ) -> Bail<()> {
        self.defs.push(RawDef {
            name: self.txt(name).to_owned(),
            kind,
            start: self.tok(start).start as usize,
            end: self.tok(self.pos - 1).end as usize,
            name_start: self.tok(name).start as usize,
            body_brace: brace.map(|brace| self.tok(brace).start as usize),
            doc: self.doc_for(start)?,
        });
        Ok(())
    }

    fn type_parameters(&mut self) -> Bail<()> {
        let mut cursor = self.pos;
        self.skip_type_params(&mut cursor)?;
        self.pos = cursor;
        Ok(())
    }

    fn body(&mut self, body: Body) -> Bail<()> {
        self.deeper(|skim| {
            skim.expect(b'{')?;
            if body == Body::Enum {
                skim.constants()?;
            }
            while !skim.eat(b'}') {
                if !skim.eat(b';') {
                    skim.member(body)?;
                }
            }
            Ok(())
        })
    }

    /// The constants of an enum up to their `;` or the end of the body.
    fn constants(&mut self) -> Bail<()> {
        while !self.at(b'}') && !self.eat(b';') {
            let start = self.pos;
            self.modifiers()?;
            let name = self.name()?;
            if self.at(b'(') {
                self.arguments(false)?;
            }
            let brace = self.at(b'{').then_some(self.pos);
            if brace.is_some() {
                self.body(Body::Class)?;
            }
            self.define(start, name, SymKind::Const, brace)?;
            if !self.eat(b',') && !self.at(b'}') && !self.at(b';') {
                return Err(());
            }
        }
        Ok(())
    }

    fn member(&mut self, body: Body) -> Bail<()> {
        let start = self.pos;
        self.modifiers()?;
        let modifiers = (self.pos > start).then(|| self.type_text(start, self.pos));
        if self.at(b'{') {
            // `{ .. }` or `static { .. }` of a class.
            let plain = modifiers.is_none_or(|modifiers| modifiers == "static");
            return if plain && matches!(body, Body::Class | Body::Enum) {
                self.block()
            } else {
                Err(())
            };
        }
        if self.class_ahead() {
            return self.class_like(start);
        }
        let generic = self.at(b'<');
        if generic {
            self.type_parameters()?;
            self.annotations()?;
        }
        // A constructor, or the short one of a record.
        if self.is_name(self.pos)
            && (self.punct(self.pos + 1, b'(') || self.punct(self.pos + 1, b'{'))
        {
            if matches!(body, Body::Interface | Body::Annotation) {
                return Err(());
            }
            let name = self.name()?;
            if self.at(b'{') {
                return self.block();
            }
            let defined = self.defs.len();
            self.method(start, name, body)?;
            // A constructor has a body.
            let whole = self.defs[defined..].iter().any(|def| {
                def.name_start == self.tok(name).start as usize && def.body_brace.is_some()
            });
            return whole.then_some(()).ok_or(());
        }
        let from = self.pos;
        let (end, _) = self.a_type(true)?;
        let written = self.type_text(from, end);
        let name = self.name()?;
        if self.at(b'(') {
            let result = engine::result_type(self.path, &written);
            self.returns.push((self.tok(start).start as usize, result));
            return self.method(start, name, body);
        }
        if generic {
            return Err(());
        }
        let mut last = name;
        loop {
            // The constants of an interface or annotation type are no fields.
            if matches!(body, Body::Class | Body::Enum) {
                self.fields.push(RawField {
                    position: self.tok(last).start as usize,
                    name: self.txt(last).to_owned(),
                    type_name: written.clone(),
                });
            }
            self.dims()?;
            if self.eat(b'=') {
                self.initializer()?;
            }
            if !self.eat(b',') {
                break;
            }
            last = self.name()?;
        }
        self.expect(b';')?;
        let fixed = modifiers
            .is_some_and(|modifiers| modifiers.contains("static") && modifiers.contains("final"));
        if fixed || matches!(body, Body::Interface | Body::Annotation) {
            // One definition per declaration: the last declarator names it.
            self.define(start, last, SymKind::Const, None)?;
        }
        Ok(())
    }

    /// A method or constructor from its parameters on.
    fn method(&mut self, start: usize, name: usize, body: Body) -> Bail<()> {
        self.parameters()?;
        self.dims()?;
        if self.eat_word("throws") {
            loop {
                self.a_type(true)?;
                if !self.eat(b',') {
                    break;
                }
            }
        }
        let mut brace = None;
        if body == Body::Annotation && self.eat_word("default") {
            self.element_value()?;
            self.expect(b';')?;
        } else if self.at(b'{') {
            brace = Some(self.pos);
            self.block()?;
        } else {
            self.expect(b';')?;
        }
        self.define(start, name, SymKind::Method, brace)
    }

    /// `(final Row row, String... names)` with the types of its names.
    fn parameters(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        if self.eat(b')') {
            return Ok(());
        }
        loop {
            let start = self.pos;
            self.modifiers()?;
            let from = self.pos;
            let (end, _) = self.a_type(true)?;
            if self.at(b'@') {
                // `Object @Nullable ... names`
                super::beyond_grammar();
                self.annotations()?;
            }
            let variadic = self.eat_glued("...");
            if variadic {
                self.annotations()?;
            }
            // `Row this` states the type of the receiver.
            let receiver = self.eat_word("this");
            let name = if receiver { self.pos - 1 } else { self.name()? };
            self.dims()?;
            if !variadic && !receiver {
                self.bind(start, name, self.type_text(from, end), true);
            }
            if self.eat(b',') {
                continue;
            }
            return self.expect(b')');
        }
    }

    fn bind(&mut self, start: usize, name: usize, type_name: String, declared: bool) {
        self.bindings.push(RawBinding {
            position: self.tok(start).start as usize,
            name: self.txt(name).to_owned(),
            type_name,
            line: self.tok(start).line,
            declared,
        });
    }

    /// The value behind the `=` of a declarator.
    fn initializer(&mut self) -> Bail<Shape> {
        if self.at(b'{') {
            self.array_values()?;
            return Ok(Shape::Other);
        }
        let shape = self.expression()?;
        self.value(shape, true);
        Ok(shape)
    }

    /// `{1, {2, 3},}`
    fn array_values(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.expect(b'{')?;
            while !skim.eat(b'}') {
                if skim.at(b'{') {
                    skim.array_values()?;
                } else {
                    skim.expression()?;
                }
                if !skim.eat(b',') {
                    return skim.expect(b'}');
                }
            }
            Ok(())
        })
    }

    fn block(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        // `super(..)`, `outer.super(..)` and `this(..)` stand first in a constructor.
        self.opening = self.pos;
        if (self.at_word("this") || self.at_word("super")) && self.punct(self.pos + 1, b'(') {
            self.pos += 1;
            self.arguments(false)?;
            self.expect(b';')?;
        }
        while !self.eat(b'}') {
            self.statement()?;
        }
        Ok(())
    }

    fn condition(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        self.expression()?;
        self.expect(b')')
    }

    fn statement(&mut self) -> Bail<()> {
        self.deeper(Self::one_statement)
    }

    fn one_statement(&mut self) -> Bail<()> {
        if self.at(b'{') {
            return self.block();
        }
        if self.eat(b';') {
            return Ok(());
        }
        let start = self.pos;
        if self.tok(start).kind == Tok::Word {
            match self.txt(start) {
                "if" => {
                    self.pos += 1;
                    self.condition()?;
                    self.statement()?;
                    if self.eat_word("else") {
                        self.statement()?;
                    }
                    return Ok(());
                }
                "while" => {
                    self.pos += 1;
                    self.condition()?;
                    return self.statement();
                }
                "do" => {
                    self.pos += 1;
                    self.statement()?;
                    self.eat_word("while").then_some(()).ok_or(())?;
                    self.condition()?;
                    return self.expect(b';');
                }
                "for" => return self.for_statement(),
                "switch" => return self.switch(),
                "return" => {
                    self.pos += 1;
                    if !self.at(b';') {
                        let shape = self.expression()?;
                        self.value(shape, false);
                    }
                    return self.expect(b';');
                }
                "throw" => {
                    self.pos += 1;
                    self.expression()?;
                    return self.expect(b';');
                }
                "yield" if !self.punct(start + 1, b'=') && !self.punct(start + 1, b'.') => {
                    self.pos += 1;
                    self.expression()?;
                    return self.expect(b';');
                }
                "break" | "continue" => {
                    self.pos += 1;
                    if !self.at(b';') {
                        self.name()?;
                    }
                    return self.expect(b';');
                }
                "assert" => {
                    self.pos += 1;
                    self.expression()?;
                    if self.eat(b':') {
                        self.expression()?;
                    }
                    return self.expect(b';');
                }
                "synchronized" if self.punct(start + 1, b'(') => {
                    self.pos += 1;
                    self.condition()?;
                    return self.block();
                }
                "try" => return self.try_statement(),
                _ => {}
            }
            if self.is_name(start) && self.punct(start + 1, b':') && !self.glued(start + 1, "::") {
                self.pos += 2;
                return self.statement();
            }
        }
        self.modifiers()?;
        if self.class_ahead() {
            return self.class_like(start);
        }
        if self.local(start)? {
            return self.expect(b';');
        }
        if self.pos > start {
            return Err(());
        }
        self.expression()?;
        self.expect(b';')
    }

    /// A type and a name in front of `=`, `,`, `;`, `:` or `[]`: a declaration.
    fn typed_name(&mut self) -> Option<(usize, usize, usize)> {
        let mark = self.mark();
        let from = self.pos;
        if let Ok((end, _)) = self.a_type(true)
            && self.is_name(self.pos)
        {
            let name = self.pos;
            let next = name + 1;
            if b"=,;:[".iter().any(|&byte| self.punct(next, byte)) {
                self.pos = next;
                return Some((from, end, name));
            }
        }
        self.back(&mark);
        None
    }

    /// The declaration of local variables up to its `;`, behind its modifiers.
    fn local(&mut self, start: usize) -> Bail<bool> {
        let Some((from, end, mut name)) = self.typed_name() else {
            return Ok(false);
        };
        let written = self.type_text(from, end);
        let inferred = written == "var";
        // One binding per declaration: the last declarator names it.
        let mut bound: Option<(usize, String, bool)> = None;
        loop {
            self.dims()?;
            let mut shape = Shape::Other;
            if self.eat(b'=') {
                shape = self.initializer()?;
            } else if inferred {
                return Err(());
            }
            match shape {
                _ if !inferred => bound = Some((name, written.clone(), true)),
                Shape::New(first, last) => {
                    bound = Some((name, self.type_text(first, last), true));
                }
                Shape::Call(callee) => {
                    bound = Some((name, format!("{}()", self.txt(callee)), false));
                }
                _ => {}
            }
            if !self.eat(b',') {
                break;
            }
            name = self.name()?;
        }
        if let Some((name, type_name, declared)) = bound {
            self.bind(start, name, type_name, declared);
        }
        Ok(true)
    }

    fn for_statement(&mut self) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        self.expect(b'(')?;
        let first = self.pos;
        self.modifiers()?;
        let mark = self.mark();
        if let Some((from, end, name)) = self.typed_name() {
            self.dims()?;
            if self.eat(b':') {
                let written = self.type_text(from, end);
                self.bind(start, name, written, true);
                self.expression()?;
                self.expect(b')')?;
                return self.statement();
            }
            self.back(&mark);
            self.local(first)?;
        } else if self.pos > first {
            return Err(());
        } else if !self.at(b';') {
            self.expressions()?;
        }
        self.expect(b';')?;
        if !self.at(b';') {
            self.expression()?;
        }
        self.expect(b';')?;
        if !self.at(b')') {
            self.expressions()?;
        }
        self.expect(b')')?;
        self.statement()
    }

    fn expressions(&mut self) -> Bail<()> {
        loop {
            self.expression()?;
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }

    fn try_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        let resources = self.eat(b'(');
        if resources {
            loop {
                let start = self.pos;
                self.modifiers()?;
                if self.typed_name().is_some() {
                    self.expect(b'=')?;
                    self.expression()?;
                } else if self.pos > start
                    || !matches!(
                        self.expression()?,
                        Shape::Name(_) | Shape::Field(..) | Shape::Place
                    )
                {
                    return Err(());
                }
                if self.eat(b';') && !self.at(b')') {
                    continue;
                }
                self.expect(b')')?;
                break;
            }
        }
        self.block()?;
        let mut handled = resources;
        while self.eat_word("catch") {
            handled = true;
            self.expect(b'(')?;
            self.modifiers()?;
            loop {
                self.a_type(true)?;
                if !self.eat(b'|') {
                    break;
                }
            }
            self.name()?;
            self.expect(b')')?;
            self.block()?;
        }
        if self.eat_word("finally") {
            handled = true;
            self.block()?;
        }
        handled.then_some(()).ok_or(())
    }

    /// `switch` with `case A:` groups or `case A ->` rules, as a statement or a value.
    fn switch(&mut self) -> Bail<()> {
        self.pos += 1;
        self.condition()?;
        self.expect(b'{')?;
        let mut arrows = None;
        while !self.eat(b'}') {
            if !self.eat_word("default") {
                self.eat_word("case").then_some(()).ok_or(())?;
                loop {
                    self.label()?;
                    if !self.eat(b',') {
                        break;
                    }
                }
            }
            let arrow = self.eat_glued("->");
            if !arrow {
                self.expect(b':')?;
            }
            if *arrows.get_or_insert(arrow) != arrow {
                return Err(());
            }
            if !arrow {
                while !self.at(b'}') && !self.at_word("case") && !self.at_word("default") {
                    self.statement()?;
                }
            } else if self.at(b'{') {
                self.block()?;
            } else if self.at_word("throw") {
                self.statement()?;
            } else {
                self.expression()?;
                self.expect(b';')?;
            }
        }
        Ok(())
    }

    /// `1`, `Kind.A`, `null`, `default`, `Circle circle when circle.big()`
    fn label(&mut self) -> Bail<()> {
        if self.eat_word("default") {
            return Ok(());
        }
        let mark = self.mark();
        if self.a_type(true).is_ok()
            && self.is_name(self.pos)
            && (self.glued(self.pos + 1, "->")
                || self.punct(self.pos + 1, b':')
                || self.word_is(self.pos + 1, "when"))
        {
            self.pos += 1;
            if self.eat_word("when") {
                self.ternary()?;
            }
            return Ok(());
        }
        self.back(&mark);
        if self.record_pattern().is_ok()
            && (self.glued(self.pos, "->")
                || self.at(b':')
                || self.at(b',')
                || self.at_word("when"))
        {
            if self.eat_word("when") {
                self.ternary()?;
            }
            return Ok(());
        }
        self.back(&mark);
        self.ternary().map(|_| ())
    }

    /// `Pair(int a, Line(var from, _))`
    fn record_pattern(&mut self) -> Bail<()> {
        self.deeper(Self::record_parts)
    }

    fn record_parts(&mut self) -> Bail<()> {
        self.a_type(false)?;
        self.expect(b'(')?;
        while !self.eat(b')') {
            let mark = self.mark();
            if !self.eat_word("_") && self.record_pattern().is_err() {
                self.back(&mark);
                self.a_type(true)?;
                self.is_name(self.pos).then_some(()).ok_or(())?;
                self.pos += 1;
            }
            if !self.eat(b',') {
                return self.expect(b')');
            }
            if self.at(b')') {
                return Err(());
            }
        }
        Ok(())
    }

    /// A lambda starts here: `row ->` or `(..) ->`.
    fn lambda_ahead(&self) -> bool {
        if self.is_name(self.pos) {
            return self.glued(self.pos + 1, "->");
        }
        self.at(b'(')
            && self
                .match_at(self.pos)
                .is_ok_and(|close| self.glued(close + 1, "->"))
    }

    fn lambda(&mut self) -> Bail<()> {
        if self.is_name(self.pos) {
            self.pos += 1;
        } else if self.is_name(self.pos + 1)
            && (self.punct(self.pos + 2, b',') || self.punct(self.pos + 2, b')'))
        {
            self.pos += 1;
            loop {
                self.name()?;
                if !self.eat(b',') {
                    break;
                }
            }
            self.expect(b')')?;
        } else {
            self.parameters()?;
        }
        self.eat_glued("->").then_some(()).ok_or(())?;
        if self.at(b'{') {
            self.deeper(Self::block)
        } else {
            self.expression().map(|_| ())
        }
    }

    fn expression(&mut self) -> Bail<Shape> {
        self.deeper(|skim| {
            if skim.lambda_ahead() {
                skim.lambda()?;
                return Ok(Shape::Other);
            }
            let left = skim.ternary()?;
            let length = skim.assignment();
            if length == 0 {
                return Ok(left);
            }
            if !matches!(left, Shape::Name(_) | Shape::Field(..) | Shape::Place) {
                return Err(());
            }
            skim.pos += length;
            let right = skim.expression()?;
            skim.value(right, false);
            Ok(Shape::Other)
        })
    }

    /// Length of the assignment operator here: `=`, `+=`, `>>>=`.
    fn assignment(&self) -> usize {
        if self.at(b'=') {
            return usize::from(!self.glued(self.pos, "=="));
        }
        const COMPOUND: [&str; 11] = [
            ">>>=", ">>=", "<<=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
        ];
        COMPOUND
            .iter()
            .find(|operator| self.glued(self.pos, operator))
            .map_or(0, |operator| operator.len())
    }

    fn ternary(&mut self) -> Bail<Shape> {
        let shape = self.binary()?;
        if !self.eat(b'?') {
            return Ok(shape);
        }
        self.expression()?;
        self.expect(b':')?;
        if self.lambda_ahead() {
            self.lambda()?;
        } else {
            self.deeper(Self::ternary)?;
        }
        Ok(Shape::Other)
    }

    fn operator(&self) -> Option<(usize, u8)> {
        if self.tok(self.pos).kind != Tok::Punct || self.assignment() > 0 {
            return None;
        }
        if self.glued(self.pos, "->") {
            return None;
        }
        BINARY
            .iter()
            .find(|(operator, _)| self.glued(self.pos, operator))
            .map(|(operator, level)| (operator.len(), *level))
    }

    /// Operands of binary operators are values. Which operators bind first matters only in front
    /// of `instanceof`: `a && b instanceof C` tests `b` and reads `a`.
    fn binary(&mut self) -> Bail<Shape> {
        let mut shape = self.unary()?;
        let mut before: Option<u8> = None;
        loop {
            if self.at_word("instanceof") {
                if before.is_some_and(|level| level >= INSTANCEOF) {
                    self.value(shape, true);
                    before = None;
                }
                self.pos += 1;
                self.eat_word("final");
                let mark = self.mark();
                self.a_type(true)?;
                if self.at(b'(') {
                    self.back(&mark);
                    self.record_pattern()?;
                } else if self.is_name(self.pos) {
                    self.pos += 1;
                }
                shape = Shape::Other;
                continue;
            }
            let Some((length, level)) = self.operator() else {
                if before.is_some() {
                    self.value(shape, true);
                    return Ok(Shape::Other);
                }
                return Ok(shape);
            };
            self.value(shape, true);
            self.pos += length;
            before = Some(level);
            shape = self.unary()?;
        }
    }

    fn unary(&mut self) -> Bail<Shape> {
        let update = self.glued(self.pos, "++") || self.glued(self.pos, "--");
        if update || b"+-!~".iter().any(|&sign| self.at(sign)) {
            self.pos += if update { 2 } else { 1 };
            self.deeper(Self::unary)?;
            return Ok(Shape::Other);
        }
        if self.at(b'(') && self.cast()? {
            return Ok(Shape::Other);
        }
        self.postfix()
    }

    /// `(Row) value`, `(A & B) value`, `(int) -1`: a type in parentheses in front of an operand.
    fn cast(&mut self) -> Bail<bool> {
        let mark = self.mark();
        self.pos += 1;
        let primitive = PRIMITIVES.contains(&self.txt(self.pos));
        let mut typed = self.a_type(true).is_ok();
        let several = typed && self.at(b'&');
        while typed && self.eat(b'&') {
            typed = self.a_type(true).is_ok();
        }
        if !typed || !self.eat(b')') {
            self.back(&mark);
            return Ok(false);
        }
        let next = self.tok(self.pos);
        let operand = match next.kind {
            Tok::Word => {
                self.is_name(self.pos)
                    || matches!(
                        self.txt(self.pos),
                        "this" | "super" | "new" | "true" | "false" | "null" | "switch"
                    )
                    || PRIMITIVES.contains(&self.txt(self.pos))
            }
            Tok::Str | Tok::Rune | Tok::Number => true,
            Tok::Punct => {
                self.at(b'(') || !several && (self.at(b'~') || self.at(b'!') && !self.glued(self.pos, "!="))
                    // `(count) - 1` subtracts, `(int) -1` casts.
                    || primitive
                        && (self.at(b'+') || self.at(b'-'))
                        && self.assignment() == 0
                        && !self.glued(self.pos, "->")
            }
            _ => false,
        };
        if !operand {
            self.back(&mark);
            // `(int)` alone is no expression.
            return if primitive { Err(()) } else { Ok(false) };
        }
        if self.lambda_ahead() {
            self.lambda()?;
        } else {
            self.deeper(Self::unary)?;
        }
        Ok(true)
    }

    fn postfix(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let mut shape = self.primary()?;
        loop {
            let object_end = self.pos - 1;
            if self.glued(self.pos, "::") {
                self.pos += 2;
                self.reference(start, object_end)?;
                shape = Shape::Other;
            } else if self.eat(b'.') {
                if self.eat_word("new") {
                    shape = self.creation()?;
                    continue;
                }
                if self.eat_word("this") {
                    shape = Shape::Place;
                    continue;
                }
                if self.eat_word("super") {
                    if self.glued(self.pos, "::") {
                        shape = Shape::Other;
                        continue;
                    }
                    // `outer.super(..)` constructs the part of an inner class.
                    if self.at(b'(') {
                        if start != self.opening {
                            return Err(());
                        }
                        self.arguments(false)?;
                        shape = Shape::Other;
                        continue;
                    }
                    // `Base.super.run()` calls on `Base`.
                    self.expect(b'.')?;
                    if !self.punct(self.pos + 1, b'(') {
                        return Err(());
                    }
                }
                let generic = self.at(b'<');
                if generic {
                    self.type_arguments()?;
                }
                let name = self.name()?;
                if self.at(b'(') {
                    let qualifier = Some(self.qualifier_text(start, object_end));
                    let system = self.txt(name) == "getenv"
                        && matches!(shape, Shape::Name(object) if self.txt(object) == "System");
                    let arity = self.arguments(system)?;
                    self.emit(RefKind::Call, name, qualifier, arity);
                    shape = Shape::Other;
                } else if generic {
                    return Err(());
                } else if let Shape::Name(object) = shape {
                    shape = Shape::Field(object, name);
                    if self
                        .txt(object)
                        .starts_with(|first: char| first.is_ascii_uppercase())
                    {
                        self.value(shape, true);
                    }
                } else {
                    shape = Shape::Place;
                }
            } else if self.eat(b'[') {
                self.expression()?;
                self.expect(b']')?;
                shape = Shape::Place;
            } else if self.glued(self.pos, "++") || self.glued(self.pos, "--") {
                self.pos += 2;
                return Ok(Shape::Other);
            } else {
                return Ok(shape);
            }
        }
    }

    /// The method behind `::`; `Row::new` names none.
    fn reference(&mut self, start: usize, object_end: usize) -> Bail<()> {
        if self.at(b'<') {
            self.type_arguments()?;
        }
        if self.eat_word("new") {
            return Ok(());
        }
        let name = self.name()?;
        let qualifier = Some(self.qualifier_text(start, object_end));
        self.emit(RefKind::Call, name, qualifier, NO_ARITY);
        Ok(())
    }

    fn type_arguments(&mut self) -> Bail<()> {
        self.deeper(Self::written_arguments)
    }

    fn written_arguments(&mut self) -> Bail<()> {
        self.expect(b'<')?;
        if self.eat(b'>') {
            return Ok(());
        }
        loop {
            self.a_type(true)?;
            if self.eat(b',') {
                continue;
            }
            return self.expect(b'>');
        }
    }

    /// Arguments in parentheses and their count; `getenv("NAME")` reads the environment.
    fn arguments(&mut self, environment: bool) -> Bail<u8> {
        self.expect(b'(')?;
        let mut count = 0u8;
        if self.eat(b')') {
            return Ok(0);
        }
        loop {
            let start = self.pos;
            let shape = self.expression()?;
            self.value(shape, true);
            if environment
                && count == 0
                && self.pos == start + 1
                && self.tok(start).kind == Tok::Str
            {
                self.envs.push(RawEnv {
                    text: engine::unquote(self.txt(start)).to_owned(),
                    byte: self.tok(start).start as usize,
                    line: self.tok(start).line,
                });
            }
            count = count.saturating_add(1).min(NO_ARITY - 1);
            if self.eat(b',') {
                continue;
            }
            self.expect(b')')?;
            return Ok(count);
        }
    }

    /// The object or array behind `new`.
    fn creation(&mut self) -> Bail<Shape> {
        if self.at(b'<') {
            self.type_arguments()?;
        }
        self.annotations()?;
        let from = self.pos;
        let (end, info) = self.a_type(false)?;
        if self.at(b'(') {
            let arity = self.arguments(false)?;
            // `new a.b.Row()` uses the type and names no constructor.
            if info.1.is_none() && !PRIMITIVES.contains(&self.txt(info.0)) {
                self.emit(RefKind::Call, info.0, None, arity);
            }
            if self.at(b'{') {
                self.body(Body::Class)?;
            }
            return Ok(Shape::New(from, end));
        }
        if self.punct(self.pos + 1, b']') {
            self.dims()?;
            self.array_values()?;
            return Ok(Shape::Other);
        }
        let mut sized = false;
        while self.at(b'[') && !self.punct(self.pos + 1, b']') {
            self.pos += 1;
            self.expression()?;
            self.expect(b']')?;
            sized = true;
        }
        if !sized {
            return Err(());
        }
        self.dims()?;
        Ok(Shape::Other)
    }

    /// A type stands here and not a value: `int[].class`, `a.b.Row.class`, `Row[]::new`,
    /// `List<Row>::new`.
    fn type_ahead(&mut self) -> bool {
        let mut index = self.pos;
        if PRIMITIVES.contains(&self.txt(index)) {
            return true;
        }
        while self.is_name(index) && self.punct(index + 1, b'.') {
            index += 2;
        }
        if self.word_is(index, "class") {
            return true;
        }
        if self.punct(index + 1, b'[') {
            return self.punct(index + 2, b']');
        }
        if !self.punct(index + 1, b'<') {
            return false;
        }
        let mark = self.mark();
        let typed = self.a_type(true).is_ok() && self.glued(self.pos, "::");
        self.back(&mark);
        typed
    }

    fn primary(&mut self) -> Bail<Shape> {
        let index = self.pos;
        match self.tok(index).kind {
            Tok::Number | Tok::Str | Tok::Rune => {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            Tok::Punct if self.eat(b'(') => {
                self.expression()?;
                self.expect(b')')?;
                return Ok(Shape::Other);
            }
            Tok::Word => {}
            _ => return Err(()),
        }
        match self.txt(index) {
            "true" | "false" | "null" | "this" => {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            "super" => {
                self.pos += 1;
                return if self.at(b'.') || self.glued(self.pos, "::") {
                    Ok(Shape::Other)
                } else {
                    Err(())
                };
            }
            "new" => {
                self.pos += 1;
                return self.creation();
            }
            "switch" => {
                self.switch()?;
                return Ok(Shape::Other);
            }
            _ => {}
        }
        if self.type_ahead() {
            self.a_type(true)?;
            if self.glued(self.pos, "::") {
                return Ok(Shape::Other);
            }
            self.expect(b'.')?;
            self.eat_word("class").then_some(()).ok_or(())?;
            return Ok(Shape::Other);
        }
        let name = self.name()?;
        if self.at(b'(') {
            let arity = self.arguments(false)?;
            self.emit(RefKind::Call, name, None, arity);
            return Ok(Shape::Call(name));
        }
        Ok(Shape::Name(name))
    }
}

impl Skim<'_> {
    fn assemble(mut self) -> Parsed {
        let path = self.path;
        let hooks = self.hooks;
        let doc = self.file_doc();
        let src = self.src;
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let defs = std::mem::take(&mut self.defs);
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let mut parents: Vec<Option<usize>> = vec![None; defs.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            parents[index] = stack.last().copied();
            stack.push(index);
        }
        let scope_of = |position: usize| -> Option<usize> {
            let after = ranges.partition_point(|range| range.0 <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                    return Some(candidate);
                }
                candidate = parents[candidate]?;
            }
        };
        let context = FileContext {
            path,
            package: self.package.as_deref(),
        };
        let mut line_starts: Vec<usize> = vec![0];
        for (index, &byte) in src.as_bytes().iter().enumerate() {
            if byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        let line_at =
            |position: usize| line_starts.partition_point(|&start| start <= position) as u32;
        let mut def_name_starts: Vec<usize> = defs.iter().map(|def| def.name_start).collect();
        def_name_starts.sort_unstable();
        def_name_starts.dedup();
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut kinds: Vec<SymKind> = Vec::with_capacity(defs.len());
        for (index, def) in defs.into_iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            let owner: String = parent
                .filter(|&p| kind == SymKind::Method && kinds[p].is_type())
                .map_or_else(String::new, |p| symbols[p].name.to_string());
            let node_text = src.get(def.start..def.end).unwrap_or_default();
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
            let exported = (hooks.exported)(&definition);
            let flags = (hooks.flags)(&definition, &context) | inherited;
            let prefix = (hooks.signature_prefix)(kind, node_text);
            let header = {
                let raw = match def.body_brace {
                    Some(brace) => src.get(def.start..brace).unwrap_or_default(),
                    None => engine::first_header(node_text),
                };
                let raw = engine::without_comments(raw);
                let text = engine::tidy_brackets(&facts::normalize_space(&raw));
                text.trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                    .trim_end_matches(" =")
                    .to_owned()
            };
            let joined;
            let signature_input: &str = if prefix.is_empty() {
                &header
            } else {
                joined = format!("{prefix}{header}");
                &joined
            };
            let signature =
                facts::clip(&engine::compact_types(signature_input, &def.name, 160), 160);
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: line_at(def.start),
                end_line: line_at(
                    if def.end > def.start && src.as_bytes().get(def.end - 1) == Some(&b'\n') {
                        def.end
                    } else {
                        def.end.saturating_sub(1).max(def.start)
                    },
                ),
                signature: signature.into(),
                doc: def.doc.into(),
                terms: String::new().into(),
                exported,
                flags,
            });
            kinds.push(kind);
        }
        fn priority(kind: RefKind) -> u8 {
            match kind {
                RefKind::Inherit | RefKind::Implement => 3,
                RefKind::Call => 2,
                RefKind::Value => 0,
                _ => 1,
            }
        }
        let mut refs = std::mem::take(&mut self.refs);
        refs.sort_by_key(|raw| raw.byte);
        let mut folded: Vec<RawRef> = Vec::with_capacity(refs.len());
        for raw in refs {
            match folded.last_mut() {
                Some(existing) if existing.byte == raw.byte => {
                    if priority(raw.kind) >= priority(existing.kind) {
                        existing.kind = raw.kind;
                        existing.name = raw.name;
                        existing.arity = raw.arity;
                        existing.line = raw.line;
                        if raw.qualifier.is_some() {
                            existing.qualifier = raw.qualifier;
                        }
                    }
                }
                _ => folded.push(raw),
            }
        }
        let local_functions: crate::domain::hash::FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut rows: Vec<(Ref, usize)> = Vec::with_capacity(folded.len());
        for raw in folded {
            if def_name_starts.binary_search(&raw.byte).is_ok() {
                continue;
            }
            if raw.qualifier.is_none()
                && (hooks.builtin)(&raw.name)
                && !local_functions.contains(raw.name.as_str())
            {
                continue;
            }
            let scope = scope_of(raw.byte).and_then(|s| u32::try_from(s).ok());
            rows.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope,
                    line: raw.line,
                    byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                },
                raw.byte,
            ));
        }
        rows.sort_by(|a, b| {
            (
                a.0.line,
                &a.0.name,
                a.0.kind,
                &a.0.qualifier,
                a.0.scope,
                a.1,
            )
                .cmp(&(
                    b.0.line,
                    &b.0.name,
                    b.0.kind,
                    &b.0.qualifier,
                    b.0.scope,
                    b.1,
                ))
        });
        let facts_refs: Vec<Ref> = rows.into_iter().map(|(reference, _)| reference).collect();
        self.imports.sort_by(|a, b| {
            (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
                b.line,
                &b.spec,
                &b.names,
                &b.alias,
                b.reexport,
                b.type_only,
            ))
        });
        let mut facts_bindings: Vec<Binding> =
            Vec::with_capacity(self.bindings.len() + self.returns.len());
        for (position, type_name) in &self.returns {
            if let Some(scope) = scope_of(*position)
                && let Ok(scope_u32) = u32::try_from(scope)
            {
                facts_bindings.push(Binding {
                    scope: Some(scope_u32),
                    name: String::new().into(),
                    type_name: type_name.clone().into(),
                    line: symbols[scope].line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: true,
                });
            }
        }
        for binding in &self.bindings {
            if binding.type_name.is_empty() {
                continue;
            }
            let type_name: String = if binding.declared {
                engine::declared_type(path, &binding.type_name)
                    .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
            } else {
                facts::normalize_space(&binding.type_name)
            };
            if type_name.is_empty() {
                continue;
            }
            facts_bindings.push(Binding {
                scope: scope_of(binding.position).and_then(|s| u32::try_from(s).ok()),
                name: binding.name.clone().into(),
                type_name: type_name.into(),
                line: binding.line,
                visibility: None,
                value_byte: u32::try_from(binding.position).unwrap_or(NO_BYTE),
                declared: binding.declared,
            });
        }
        facts_bindings.sort_by(|a, b| {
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
        facts_bindings.dedup();
        let mut grouped: Vec<Fields> = Vec::new();
        self.fields.sort_by_key(|field| field.position);
        for field in &self.fields {
            let Some(mut owner) = scope_of(field.position) else {
                continue;
            };
            while !kinds[owner].is_type() {
                match parents[owner] {
                    Some(parent) => owner = parent,
                    None => break,
                }
            }
            if !kinds[owner].is_type() {
                continue;
            }
            let owner_u32 = owner as u32;
            let type_name = engine::declared_type(path, &field.type_name).unwrap_or_default();
            match grouped.iter_mut().find(|group| group.owner == owner_u32) {
                Some(group) => {
                    group.names.push(FieldName::Text(field.name.clone()));
                    group.types.push(type_name);
                }
                None => grouped.push(Fields {
                    owner: owner_u32,
                    names: vec![FieldName::Text(field.name.clone())],
                    types: vec![type_name],
                }),
            }
        }
        let mut facts_envs: Vec<EnvRead> = Vec::new();
        for env in &self.envs {
            if env.text.is_empty() {
                continue;
            }
            facts_envs.push(EnvRead {
                name: env.text.clone(),
                scope: scope_of(env.byte).and_then(|s| u32::try_from(s).ok()),
                line: env.line,
                access: EnvAccess::Read,
            });
        }
        facts_envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        Parsed {
            facts: Facts {
                doc,
                package: self.package,
                symbols,
                imports: std::mem::take(&mut self.imports),
                refs: facts_refs,
                bindings: facts_bindings,
                fields: grouped,
                envs: facts_envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-java"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Java file:
    /// grammar pack plus the SQL post-parse, before the shared tails both
    /// paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Java, path, Some(source))
                .expect("Java pack");
        let post_parse = [crate::extract::sql::post_parse as engine::PostParse];
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        )
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Java, path, Some(source))
                .expect("Java pack");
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
            "module-info.java",
            "open module a.b { requires transitive c.d; exports e.f to g, h.i; provides j.K with l.M; uses n.O; }\n",
        ),
        (
            "types.java",
            "class A extends Red<B>.Orange<C> implements Map.Entry<K, V> {\n  double a = .75f + 0x1.0p31 + 0x1p-3 + 1e-3d + 0b10L;\n  java.util.@Mark Set<Graph<?>.Edge> set;\n  void f(@Mark Object @Mark [] a, Box<K>.Part p) { X.<K, V>of(X::<K, V>make); }\n  A(B b) { b.super(1); }\n  boolean g() { return (mask & bits) != 0 && (a) - 1 > (int) -b; }\n}\n",
        ),
        (
            "forms.java",
            "package a.b;\n\npublic class X {\n  @A(value = \"x\", b = {1, 2}) @B void f() { }\n  void f(@A(\"x\") String a, @B(b = 1) int c) {}\n  Object f() { return new Box<Object, String>() { @Override public String c(Object v) { return null; } }; }\n  Object o = new Object() {};\n  void f() { a[i][j] = b[k++] + 1; a[i].g(); }\n  int[] a = {1, 2}; String[][] b = new String[][] {{\"a\"}, {\"b\"}};\n  void f(@Nullable Object[] args, final int... b) throws Throwable { }\n  String[] f() { return new String[] {\"a\", b}; }\n  void f() { assert a : \"x\"; }\n  void f() { List<A> a = (List<A>) (List<?>) b; }\n  boolean equals(Object o) { HostPort p = (HostPort) o; return host.equals(p.host) && port == p.port; }\n}\n",
        ),
        (
            "forms.java",
            "package a.b;\n\npublic class X {\n  long f() { return (long) a * (int) b; }\n  char c = '\\n'; long l = 0xFFL; double d = 1e-3;\n  void f() { g(A.class, int[].class, String[].class); }\n  void f() { a(); } // end\n  void f() { x = a ? b : c -> d; }\n  private X() {}\n  void f() { g(new Box<>()); }\n  void f() { this.a = new Box<>(); a = new Box<>(1); }\n  static final Box<Object> I = new Box<>();\n  void f() { Box<Object> i = new Box<>(); }\n  Box<A> f() { return new Box<>(a); }\n}\n",
        ),
        (
            "forms.java",
            "package a.b;\n\npublic class X {\n  void f() { final int a = 1; final String b; b = \"x\"; }\n  void f() { for (String s : list) { g(s); } for (Map.Entry<String, A> e : m.entrySet()) g(e); }\n  void f() { for (int i = 0, j = 1; i < n; i++, j--) { } }\n  void f() { Collections.<String>emptyList(); this.<A>g(); }\n  public <K, V extends Comparable<V>> Map<K, V> f(Map<? super K, ? extends V> m) { return m; }\n  void f() { if (a) return; else if (b) { c(); } else d(); }\n  interface I<T> extends J, K { int A = 1; void f(); default void g() { } }\n  enum E { A, B(1) { void g() {} }; E(int... x) {} }\n  boolean f(Object o) { return o instanceof X x && x.a == 1; }\n  boolean f() { return a < b && c > d; }\n  /** a {@link B} */ void f() {}\n}\n",
        ),
        (
            "forms.java",
            "package a.b;\n\npublic class X {\n  void f() { outer: for (;;) { break outer; } }\n  void f() { run(() -> { a(); return; }); run((a, b) -> a + b); run((int a) -> { }); }\n  static <T> T same(T t) { return O.of(t).map(v -> O.of(v).get()).orElseThrow(() -> new E(\"u\")); }\n  void f() { a.map(String::valueOf).map(X::new).toArray(String[]::new); }\n  private int a, b = 2; String[] c, d[];\n  void f() { int a = -1; b = !c; d = ~e; g(-1, +2); }\n  void f() { byte[] b = new byte[1024]; int[] c = new int[n + 1]; }\n  @Nullable static Object g(Class<?> c) { return null; }\n  int a = 0755, b = 1_000;\n  @Deprecated\n  @Override public String toString() { return a; }\n  void f() { a.new B(); new A.B<C>(); new a.b.C(); }\n}\n",
        ),
        (
            "forms.java",
            "package a.b;\n\npublic class X {\n  record P(int a, String b) { P { } }\n  int f() { return a << 2 | b >> 1 ^ c >>> 3; }\n  X(String h) { String[] parts = h.split(\":\"); host = parts[0]; port = Integer.parseInt(parts[1]); }\n  static { a = 1; }\n  String t() { return \"{\"\n + \" id:\" + id\n + \" }\"; }\n  void f() { switch (s) { case \"a\": case \"b\": return; } }\n  X(String c) { super(\"a: \" + c, 127); }\n  void f() { super.f(); X.super.g(); X.this.h(); }\n  int f() { return switch (k) { case A, B -> 1; default -> { yield 2; } }; }\n  void f() { switch (k) { case 1: a(); break; default: b(); } }\n  void f() { synchronized (this) { a(); } }\n}\n",
        ),
        (
            "forms.java",
            "package a.b;\n\npublic class X {\n  int f() { return a > b ? a : -b; }\n  String s = \"\"\"\n a\n \"\"\";\n  X() { this(1, 2); }\n  void f() { throw new A(b.c()); }\n  void f() throws A, b.C { }\n  void f() { try { g(); } catch (IOException | E e) { throw new R(\"x\", e); } finally { h(); } }\n  void f() { try (Reader r = open(); W w = o()) { r.read(); } }\n  void f() { int x = (int) -a; Object o = (Object) \"s\"; }\n  void f() { var a = new X(); final var b = g(); }\n  void f() { while ((n = r.read(b)) != -1) { o.write(b, 0, n); } do { a(); } while (x); }\n  Converter<?, String> c(Type t, Annotation[] a) { return null; }\n}\n",
        ),
        (
            "x.java",
            "package com.example;\nclass Repo extends Base implements Worker {\n  public String find(int id) { return load(id); }\n}\n",
        ),
        ("x.java", "class A extends a.b.C {}\n"),
        (
            "x.java",
            "class A extends Base<String> implements Comparable<A> {}\n",
        ),
        ("x.java", "interface A extends B, C {}\n"),
        (
            "x.java",
            "interface I {\n  I X = new I() {\n    public String s() { return \"x\"; }\n  };\n  String Y = \"y\";\n  static final long Z = 3;\n  int w;\n}\nclass C {\n  static final long Z2 = 3;\n  int w2;\n}\n",
        ),
        (
            "x.java",
            "@Since(VERSION)\n@Until(VERSION + 2)\nclass C {\n  @Since(VERSION)\n  int f;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  public C(int x) { this.x = x; }\n  private int x;\n  public String name() { return \"x\"; }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  private int a = 1, b = 2;\n  static final int MAX = 3, MIN = 4;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() {\n    foo(1);\n    obj.bar(2);\n    baz.qux();\n    this.step();\n    super.init();\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  Object make() { return new Foo(1); }\n  Object anon() { return new Bar() { void m() {} }; }\n}\n",
        ),
        (
            "x.java",
            "enum E {\n  A(1), B { void m() {} }, C;\n  void m() {}\n}\n",
        ),
        ("x.java", "record Point(int x, String y) {}\n"),
        (
            "x.java",
            "class C {\n  boolean f(Object o) { return o instanceof Pair(int a, Line(var b, _)) && a > b.size(); }\n  int g(Shape s) {\n    return switch (s) {\n      case Pair(int a, Row b) when a > 1 -> load(b);\n      case Box<Row>(Row row) -> 2;\n      default -> 0;\n    };\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  @Override public String toString() { return \"c\"; }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  @Deprecated void old() {}\n  @SuppressWarnings(\"raw\") void m() {}\n}\n",
        ),
        (
            "x.java",
            "class C {\n  java.util.Map<String, java.util.List<Integer>> m;\n  java.util.List<? extends Number> w;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() {\n    var a = new Foo();\n    var b = compute();\n    var c = obj.compute();\n    var d = 5;\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run(java.util.List<String> xs) {\n    for (String s : xs) { use(s); }\n    try { risky(); } catch (RuntimeException | IllegalStateException e) { report(e); }\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  int run(int a, int b) {\n    int r = a + b;\n    boolean ok = r == b;\n    z = w;\n    return r;\n  }\n  int z;\n  int w;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() {\n    f(obj.field);\n    f(Foo.BAR);\n    int n = obj.count;\n    x = obj.f;\n  }\n  int x;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  Class<?> a = String.class;\n  Class<?> b = int.class;\n  Class<?> c = Outer.Inner.class;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  java.util.function.Supplier<String> s = Foo::new;\n  java.util.function.Function<String, String> f = String::valueOf;\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run(Object obj) {\n    String s = (String) obj;\n    boolean b = obj instanceof String;\n    int n = (int) obj;\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() {\n    java.util.function.Function<String, Integer> f = (String s) -> s.length();\n    Runnable r = () -> tick();\n    java.util.function.Consumer<Integer> c = x -> use(x);\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  int run(int k) {\n    switch (k) {\n      case 1: return 10;\n      default: return 0;\n    }\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  String home() { return System.getenv(\"HOME\"); }\n}\n",
        ),
        (
            "x.java",
            "import java.util.List;\nimport static java.lang.Math.max;\nimport java.util.*;\nclass C { void m(List<String> xs) { int r = max(1, 2); } }\n",
        ),
        (
            "x.java",
            "class Outer {\n  static class Inner { void m() {} }\n  void run() { class Local { void n() {} } }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  <T> T id(T t) throws IllegalStateException { return t; }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run(String[] args) { int[][] m = new int[3][4]; log(args); }\n  void log(String... rest) {}\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() throws Exception {\n    try (var in = new java.io.FileInputStream(\"f\")) { use(in); }\n  }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() throws Exception {\n    var in = new java.io.FileInputStream(\"f\");\n    use(in);\n  }\n}\n",
        ),
        (
            "x.java",
            "@interface A {\n  String value() default \"\";\n  int count();\n}\n",
        ),
        (
            "x.java",
            "sealed class A permits B, C {}\nfinal class B extends A {}\nfinal class C extends A {}\n",
        ),
        (
            "x.java",
            "/** The repo. */\nclass Repo {\n  /** Finds one. */\n  String find() { return \"\"; }\n}\n",
        ),
        (
            "x.java",
            "class C {\n  void run() {\n    int total = 0;\n    total += compute();\n    String label = total == 0 ? \"none\" : \"some\";\n  }\n}\n",
        ),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes())? {
                true => {}
                false => return Err(format!("skim bailed on matching fixture:\n{source}")),
            }
        }

        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<", check)
    }

    const GSON_ROOT: &str = ".cache/corpus-snapshots/98f3fc8622a47f1f6cb4a9c0ab052566f3ec47d1ee2c5203f0e33857da088459/source/source";

    fn corpus_java_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "java") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(GSON_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_java_files();
        if files.is_empty() {
            return Err(format!("no Java corpus files under {GSON_ROOT}"));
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
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("java", check);
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        let files = corpus_java_files();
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
