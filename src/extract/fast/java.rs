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
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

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
    "non-sealed",
];

/// Words the grammar reads as primitive types, never as `type_identifier` references.
const PRIMITIVES: &[&str] = &[
    "boolean", "byte", "short", "int", "long", "float", "double", "char", "void",
];

/// Words that never start a bare call name when followed by `(`.
const NO_CALL: &[&str] = &[
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "catch",
    "synchronized",
    "assert",
    "return",
    "throw",
    "throws",
    "new",
    "super",
    "this",
    "instanceof",
    "try",
    "finally",
    "class",
    "interface",
    "enum",
    "record",
    "package",
    "import",
    "extends",
    "implements",
    "permits",
    "void",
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
    name: String,
    qualifier: Option<String>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    ClassBody,
    AnnotationBody,
    EnumBody,
    IfaceBody,
    FnBody,
    Block,
    Init,
}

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
    let tokens: Vec<Token> = Lexer::new(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return None;
    }
    // Text blocks (`"""..."""`) are not representable by the base lexer.
    let bytes = text.as_bytes();
    if bytes.windows(3).any(|window| window == b"\"\"\"") {
        return None;
    }
    let mut sig: Vec<usize> = Vec::with_capacity(tokens.len());
    for (position, token) in tokens.iter().enumerate() {
        if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            sig.push(position);
        }
    }
    // The grammar errors on a file that ends right after a token with no newline
    // terminator (truncations); bail rather than complete.
    if let Some(&last) = sig.last() {
        let end = tokens[last].end as usize;
        if !text[end..].contains('\n') {
            return None;
        }
        if sig.len() > 1 {
            let tok = &tokens[last];
            let text_last = &text[tok.start as usize..tok.end as usize];
            if !(tok.kind == Tok::Punct && matches!(text_last, ";" | "}")) {
                return None;
            }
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
                let start = token.start as usize + 1;
                let end = (token.end as usize).saturating_sub(1);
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
        ranges: Vec::new(),
        type_ranges: Vec::new(),
        init_ranges: Vec::new(),
        decl_names: HashSet::default(),
        decl_braces: HashSet::default(),
        decl_class_closes: HashSet::default(),
        cast_closes: HashSet::default(),
        init_depth: 0,
        body_frames: HashMap::default(),
    };
    skim.scan().ok()?;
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
    /// Suppression ranges (sig index pairs): declaration parens, catch parens,
    /// annotation argument lists, record components.
    ranges: Vec<(usize, usize)>,
    /// Type-span ranges whose words are never value references.
    type_ranges: Vec<(usize, usize)>,
    /// Declarator initializer ranges (field-access values are refs there).
    init_ranges: Vec<(usize, usize)>,
    /// Sig indices of declaration name tokens (never value references).
    decl_names: HashSet<usize>,
    decl_braces: HashSet<usize>,
    /// Closing braces of class-like declaration bodies (local classes need
    /// no `;` after them, unlike anonymous-class expressions).
    decl_class_closes: HashSet<usize>,
    /// Closing parens of committed casts: a word after them is an operand.
    cast_closes: HashSet<usize>,
    /// Open array-initializer braces: values inside carry no references
    /// except standalone uppercase field accesses.
    init_depth: usize,
    body_frames: HashMap<usize, FrameKind>,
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

    fn opener(&self, index: usize) -> bool {
        self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{')
    }

    fn closer(&self, index: usize) -> bool {
        self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
    }

    fn prev_arrow(&self, index: usize) -> bool {
        index >= 2 && self.punct(index - 1, b'>') && self.punct(index - 2, b'-')
    }

    fn prev_cc(&self, index: usize) -> bool {
        index >= 2 && self.punct(index - 1, b':') && self.punct(index - 2, b':')
    }

    fn in_ranges(&self, index: usize) -> bool {
        self.ranges
            .iter()
            .any(|&(open, close)| index >= open && index <= close)
    }

    fn in_type_ranges(&self, index: usize) -> bool {
        self.type_ranges
            .iter()
            .any(|&(open, close)| index >= open && index <= close)
    }

    fn in_init_ranges(&self, index: usize) -> bool {
        self.init_ranges
            .iter()
            .any(|&(open, close)| index >= open && index <= close)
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
            lines.push(super::strip_comment(text));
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

    /// Sig index where a declaration starting at keyword `index` begins: modifiers
    /// and annotation groups immediately before it belong to the declaration node.
    fn decl_start(&self, index: usize) -> usize {
        let mut start = index;
        while start > 0 {
            let prev = start - 1;
            if self.tok(prev).kind == Tok::Word && MODIFIERS.contains(&self.txt(prev)) {
                start = prev;
                continue;
            }
            if self.punct(prev, b')')
                && let Ok(open) = self.match_at(prev)
                && open > 0
                && let Some(at) = self.annotation_before(open - 1)
            {
                start = at;
                continue;
            }
            if self.tok(prev).kind == Tok::Word
                && let Some(at) = self.annotation_before(prev)
            {
                start = at;
                continue;
            }
            break;
        }
        start
    }

    /// If the name chain ending at sig `end` (a word or the token before a `(`)
    /// is an annotation name, return the `@` sig index.
    fn annotation_before(&self, end: usize) -> Option<usize> {
        let mut cursor = end;
        if self.tok(cursor).kind != Tok::Word {
            return None;
        }
        while cursor >= 2 && self.punct(cursor - 1, b'.') && self.tok(cursor - 2).kind == Tok::Word
        {
            cursor -= 2;
        }
        if cursor > 0 && self.punct(cursor - 1, b'@') {
            Some(cursor - 1)
        } else {
            None
        }
    }

    /// Parses an annotation at the `@` token `*cursor`, advancing past its name
    /// chain and optional argument list. A single-segment name also emits the
    /// grammar's annotation type reference.
    fn parse_annotation(&mut self, cursor: &mut usize) -> Bail<()> {
        *cursor += 1;
        if self.at_end(*cursor) || self.tok(*cursor).kind != Tok::Word {
            return Err(());
        }
        let first = *cursor;
        if self.word_is(first, "interface") {
            return Err(());
        }
        let mut last = *cursor;
        *cursor += 1;
        while self.punct(*cursor, b'.') && self.tok(*cursor + 1).kind == Tok::Word {
            last = *cursor + 1;
            *cursor += 2;
        }
        if last == first {
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.txt(first).to_owned(),
                qualifier: None,
                byte: self.tok(first).start as usize,
                line: self.tok(first).line,
                arity: NO_ARITY,
            });
        }
        if self.punct(*cursor, b'(') {
            let close = self.match_at(*cursor)?;
            if self.tok(*cursor + 1).kind == Tok::Punct
                && matches!(
                    self.txt(*cursor + 1).as_bytes(),
                    b"=" | b"<"
                        | b">"
                        | b"*"
                        | b"/"
                        | b"%"
                        | b"&"
                        | b"|"
                        | b"^"
                        | b","
                        | b";"
                        | b":"
                        | b"?"
                )
            {
                return Err(());
            }
            // A `;` directly inside annotation arguments is invalid, as
            // are two operands in a row (`@Until(VERSION 2)`).
            let mut inner = *cursor + 1;
            let mut prev_operand = false;
            let mut prev_op = false;
            let mut prev_op_end: Option<usize> = None;
            let mut prev_op_char: Option<u8> = None;
            while inner < close {
                if self.opener(inner) {
                    inner = self.match_at(inner)?;
                    prev_operand = true;
                    prev_op = false;
                } else if self.punct(inner, b';')
                    || (matches!(
                        self.txt(inner).as_bytes(),
                        b"=" | b"<"
                            | b">"
                            | b"+"
                            | b"-"
                            | b"*"
                            | b"/"
                            | b"%"
                            | b"&"
                            | b"|"
                            | b"^"
                            | b"."
                    ) && (self.punct(inner + 1, b')')
                        || self.punct(inner + 1, b',')
                        || self.punct(inner + 1, b';')))
                {
                    return Err(());
                } else {
                    // An operator that cannot be unary cannot follow another
                    // operator (`VERSION + =2`, `VERSION +< 2`); adjacent
                    // pairs forming one operator (`<<`, `<=`, `->`) are fine.
                    let cur = self.txt(inner);
                    let op_start = (self.tok(inner).kind == Tok::Punct
                        && matches!(
                            cur.as_bytes(),
                            b"+" | b"-"
                                | b"*"
                                | b"/"
                                | b"%"
                                | b"&"
                                | b"|"
                                | b"^"
                                | b"<"
                                | b">"
                                | b"="
                                | b"!"
                                | b"~"
                        ))
                        || self.word_is(inner, "instanceof");
                    if op_start && prev_op {
                        let unary_capable = matches!(cur.as_bytes(), b"+" | b"-" | b"!" | b"~");
                        let combo = prev_op_end == Some(self.tok(inner).start as usize)
                            && matches!(
                                (prev_op_char, cur.as_bytes().first().copied()),
                                (Some(b'<'), Some(b'<'))
                                    | (Some(b'>'), Some(b'>'))
                                    | (Some(b'<'), Some(b'='))
                                    | (Some(b'>'), Some(b'='))
                                    | (Some(b'='), Some(b'='))
                                    | (Some(b'!'), Some(b'='))
                                    | (Some(b'&'), Some(b'&'))
                                    | (Some(b'|'), Some(b'|'))
                                    | (Some(b'-'), Some(b'>'))
                            );
                        if !unary_capable && !combo {
                            return Err(());
                        }
                    }
                    prev_op = op_start;
                    if op_start {
                        prev_op_end = Some(self.tok(inner).end as usize);
                        prev_op_char = cur.as_bytes().first().copied();
                    }
                    let operand = match self.tok(inner).kind {
                        Tok::Str | Tok::Rune | Tok::Number => true,
                        Tok::Word => {
                            let text = self.txt(inner);
                            (!KEYWORD_WORDS.contains(&text)
                                || matches!(text.as_bytes(), b"true" | b"false" | b"null"))
                                && text != "instanceof"
                        }
                        _ => false,
                    };
                    if operand && prev_operand {
                        return Err(());
                    }
                    prev_operand = operand;
                }
                inner += 1;
            }
            self.ranges.push((*cursor, close));
            // The scan jumps over annotation arguments; capture nested
            // annotations and standalone uppercase field accesses here.
            let mut inner = *cursor + 1;
            while inner < close {
                if self.punct(inner, b'@') {
                    self.parse_annotation(&mut inner)?;
                } else {
                    if self.word_is(inner, "class") && inner > 0 && self.punct(inner - 1, b'.') {
                        // The scan jumps over annotation arguments, so class
                        // literals here never reach the scan-side emitter.
                        self.emit_class_literal(inner)?;
                    } else if self.tok(inner).kind == Tok::Word {
                        self.maybe_field_access(inner);
                        // A binary operand inside annotation arguments is a
                        // value reference (`@Until(VERSION + 2)`); a bare
                        // argument identifier is not.
                        if !VALUE_SKIP.contains(&self.txt(inner))
                            && !(inner > 0
                                && (self.punct(inner - 1, b'.') || self.punct(inner - 1, b'@')))
                            && !self.punct(inner + 1, b'(')
                            && !self.punct(inner + 1, b'.')
                            && !(self.punct(inner + 1, b'-') && self.punct(inner + 2, b'>'))
                            && (self.binary_at(inner + 1) || self.prev_strict_binary(inner))
                        {
                            self.refs.push(RawRef {
                                kind: RefKind::Value,
                                name: self.txt(inner).to_owned(),
                                qualifier: None,
                                byte: self.tok(inner).start as usize,
                                line: self.tok(inner).line,
                                arity: NO_ARITY,
                            });
                        }
                    }
                    inner += 1;
                }
            }
            *cursor = close + 1;
        }
        if !self.at_end(*cursor) && self.tok(*cursor).kind != Tok::Word {
            // Only a word, `)`, `,`, `;`, `:`, `]`, `}` or `[` may follow a
            // complete annotation; operators and literals cannot.
            let follower = self.txt(*cursor);
            if !(self.tok(*cursor).kind == Tok::Punct
                && matches!(
                    follower.as_bytes(),
                    b")" | b"," | b";" | b":" | b"]" | b"}" | b"@" | b"["
                ))
            {
                return Err(());
            }
        }
        Ok(())
    }

    fn skip_annotations(&mut self, cursor: &mut usize) -> Bail<()> {
        while self.punct(*cursor, b'@') {
            self.parse_annotation(cursor)?;
        }
        Ok(())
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
        if self.at_end(*cursor) || self.tok(*cursor).kind != Tok::Word {
            return Err(());
        }
        let first = *cursor;
        if PRIMITIVES.contains(&self.txt(first)) {
            *cursor += 1;
            if dims {
                loop {
                    if self.punct(*cursor, b'@') {
                        self.parse_annotation(cursor)?;
                        continue;
                    }
                    if self.punct(*cursor, b'[') {
                        *cursor += 1;
                        self.skip_annotations(cursor)?;
                        if !self.punct(*cursor, b']') {
                            return Err(());
                        }
                        *cursor += 1;
                        continue;
                    }
                    break;
                }
            }
            return Ok((first, None));
        }
        let mut last = first;
        while self.punct(last + 1, b'.') && self.tok(last + 2).kind == Tok::Word {
            last += 2;
        }
        let qualifier = if last > first {
            let slice = self
                .src
                .get(self.tok(first).start as usize..self.tok(last - 2).end as usize)
                .unwrap_or_default()
                .to_owned();
            Some(slice)
        } else {
            None
        };
        // One type reference per segment: the nested scoped type `a.b`
        // contributes `a` (unqualified) and `b` with qualifier `a`, and so on.
        let mut segment = first;
        while segment <= last {
            let segment_qualifier = if segment == first {
                None
            } else {
                Some(self.slice(
                    self.tok(first).start as usize,
                    self.tok(segment - 2).end as usize,
                ))
            };
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.txt(segment).to_owned(),
                qualifier: segment_qualifier,
                byte: self.tok(segment).start as usize,
                line: self.tok(segment).line,
                arity: NO_ARITY,
            });
            segment += 2;
        }
        *cursor = last + 1;
        if self.punct(*cursor, b'<') {
            *cursor += 1;
            loop {
                self.parse_type(cursor, true)?;
                if self.punct(*cursor, b',') {
                    *cursor += 1;
                    continue;
                }
                if self.punct(*cursor, b'>') {
                    *cursor += 1;
                    break;
                }
                return Err(());
            }
        }
        if !dims {
            return Ok((last, qualifier));
        }
        loop {
            if self.punct(*cursor, b'@') {
                self.parse_annotation(cursor)?;
                continue;
            }
            if self.punct(*cursor, b'[') {
                *cursor += 1;
                self.skip_annotations(cursor)?;
                if !self.punct(*cursor, b']') {
                    return Err(());
                }
                *cursor += 1;
                continue;
            }
            break;
        }
        Ok((last, qualifier))
    }

    /// Parses a type span starting at `start`; records the span range and
    /// returns `(end, base info)`.
    fn parse_type_span(&mut self, start: usize) -> Bail<(usize, (usize, Option<String>))> {
        let mut cursor = start;
        let info = self.parse_type(&mut cursor, true)?;
        if cursor > start {
            self.type_ranges.push((start, cursor - 1));
        }
        Ok((cursor, info))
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

    /// Like [`Self::parse_type_span`] but the base type carries no array
    /// dimensions (array creations own their brackets).
    fn parse_type_span_nodims(&mut self, start: usize) -> Bail<(usize, (usize, Option<String>))> {
        let mut cursor = start;
        let info = self.parse_type(&mut cursor, false)?;
        if cursor > start {
            self.type_ranges.push((start, cursor - 1));
        }
        Ok((cursor, info))
    }

    /// Skips a declaration type-parameter list `<T extends Bound, ...>` at
    /// `cursor`; parameter names and bound types emit type references.
    fn skip_type_params(&mut self, cursor: &mut usize) -> Bail<()> {
        *cursor += 1;
        loop {
            self.skip_annotations(cursor)?;
            if self.at_end(*cursor) || self.tok(*cursor).kind != Tok::Word {
                return Err(());
            }
            self.decl_names.insert(*cursor);
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.txt(*cursor).to_owned(),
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

    /// True when sig token `index` opens a generic argument list in a
    /// declaration context: `<` right after a type name, `>` or `?`.
    fn angle_open(&self, index: usize) -> bool {
        self.punct(index, b'<')
            && index > 0
            && (self.tok(index - 1).kind == Tok::Word
                || self.punct(index - 1, b'>')
                || self.punct(index - 1, b'?'))
    }

    /// Splits the paren group at `open` into top-level comma segments and
    /// returns their `(start, end)` sig ranges (end exclusive).
    fn segments(&self, open: usize, close: usize) -> Bail<Vec<(usize, usize)>> {
        let mut out = Vec::new();
        let mut seg = open + 1;
        let mut cursor = seg;
        let mut angle = 0i32;
        while cursor < close {
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
            } else if self.angle_open(cursor) {
                angle += 1;
                cursor += 1;
            } else if self.punct(cursor, b'>') && angle > 0 {
                angle -= 1;
                cursor += 1;
            } else if self.punct(cursor, b',') && angle == 0 {
                out.push((seg, cursor));
                seg = cursor + 1;
                cursor += 1;
            } else {
                cursor += 1;
            }
        }
        if seg < close || !out.is_empty() {
            out.push((seg, close));
        }
        Ok(out)
    }

    /// Parses a parameter list at `open`, emitting bindings (except record
    /// components and receiver parameters) and type references. Returns the
    /// closing paren sig index.
    fn parse_params(&mut self, open: usize, mode: ParamMode) -> Bail<usize> {
        let close = self.match_at(open)?;
        self.ranges.push((open, close));
        if close == open + 1 {
            return Ok(close);
        }
        for (seg, seg_end) in self.segments(open, close)? {
            if seg >= seg_end {
                return Err(());
            }
            let mut cursor = seg;
            loop {
                if self.punct(cursor, b'@') {
                    self.parse_annotation(&mut cursor)?;
                } else if self.word_is(cursor, "final") {
                    cursor += 1;
                } else {
                    break;
                }
            }
            // Inferred lambda parameter: a lone identifier with no type.
            if mode == ParamMode::Lambda
                && self.tok(cursor).kind == Tok::Word
                && cursor + 1 >= seg_end
                && !matches!(self.txt(cursor), "final")
            {
                self.decl_names.insert(cursor);
                continue;
            }
            let type_start = cursor;
            let (type_end, _) = self.parse_type_span(cursor)?;
            if type_end > seg_end {
                return Err(());
            }
            cursor = type_end;
            let variadic = self.punct(cursor, b'.')
                && self.punct(cursor + 1, b'.')
                && self.punct(cursor + 2, b'.');
            if variadic {
                cursor += 3;
            }
            if cursor >= seg_end || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            let name_idx = cursor;
            cursor += 1;
            loop {
                if self.punct(cursor, b'@') {
                    self.parse_annotation(&mut cursor)?;
                } else if self.punct(cursor, b'[') {
                    cursor += 1;
                    self.skip_annotations(&mut cursor)?;
                    if !self.punct(cursor, b']') {
                        return Err(());
                    }
                    cursor += 1;
                } else {
                    break;
                }
            }
            if cursor != seg_end {
                return Err(());
            }
            self.decl_names.insert(name_idx);
            if variadic || self.txt(name_idx) == "this" {
                // Variadic parameters carry no binding in the engine.
                continue;
            }
            let raw = self
                .src
                .get(self.tok(type_start).start as usize..self.tok(type_end - 1).end as usize)
                .unwrap_or_default()
                .to_owned();
            self.bindings.push(RawBinding {
                position: self.tok(seg).start as usize,
                name: self.txt(name_idx).to_owned(),
                type_name: raw,
                line: self.tok(seg).line,
                declared: true,
            });
        }
        Ok(close)
    }

    /// Argument count of the paren group at `open`.
    fn count_args(&self, open: usize) -> Bail<u8> {
        let close = self.match_at(open)?;
        let mut count: u8 = 0;
        let mut cursor = open + 1;
        let mut separated = false;
        while cursor < close {
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
            } else if self.punct(cursor, b',') {
                separated = true;
                cursor += 1;
                if cursor < close {
                    count = count.saturating_add(1).min(254);
                }
            } else {
                cursor += 1;
            }
        }
        Ok(if cursor > open + 1 || separated {
            count.saturating_add(1).min(254)
        } else {
            0
        })
    }

    /// Start sig index of the receiver primary ending before the member dot at
    /// `dot` (or before the first `:` of a method-reference `::`).
    fn receiver_start(&self, dot: usize) -> Bail<usize> {
        if dot == 0 {
            return Err(());
        }
        let mut index = dot - 1;
        let mut start = index;
        let mut primary = true;
        let mut callee = false;
        loop {
            if self.punct(index, b'}') {
                return Err(());
            }
            if self.punct(index, b'{') {
                // A receiver primary starts after a block open; the walk
                // must not cross into the enclosing signature.
                break;
            }
            if self.opener(index) {
                // The walk consumed the primary inside an enclosing call
                // or group (`gson.fromJson(array.get(0), ...)`): the
                // receiver starts at the consumed word, not outside.
                break;
            }
            if self.punct(index, b')') && self.cast_closes.contains(&index) {
                // A cast receiver (`(T) allocateInstance.invoke(...)`): the
                // grammar qualifier is the operand inside the cast, and the
                // cast parens are not a chained call.
                break;
            }
            if self.punct(index, b')') || self.punct(index, b']') {
                let open = self.match_at(index)?;
                start = start.min(open);
                if open == 0 {
                    break;
                }
                index = open - 1;
                primary = false;
                callee = true;
                continue;
            }
            if matches!(
                self.tok(index).kind,
                Tok::Word | Tok::Str | Tok::Rune | Tok::Number
            ) {
                let word = self.tok(index).kind == Tok::Word;
                if word
                    && (primary
                        || callee
                        || self.txt(index) == "new"
                        || (index + 1 < self.sig.len() && self.punct(index + 1, b'.')))
                {
                    start = start.min(index);
                    if index == 0 {
                        break;
                    }
                    index -= 1;
                    primary = false;
                    callee = false;
                    continue;
                }
                if !word {
                    start = start.min(index);
                    if index == 0 {
                        break;
                    }
                    index -= 1;
                    primary = false;
                    callee = false;
                    continue;
                }
                break;
            }
            if self.punct(index, b'.')
                && !(index + 1 < self.sig.len() && self.punct(index + 1, b'.'))
            {
                if index == 0 {
                    break;
                }
                index -= 1;
                primary = true;
                callee = false;
                continue;
            }
            if self.punct(index, b':') && index > 0 && self.punct(index - 1, b':') {
                if index < 2 {
                    break;
                }
                index -= 2;
                primary = true;
                callee = false;
                continue;
            }
            break;
        }
        Ok(self.receiver_prefix_start(start))
    }

    /// Receiver qualifier start: drop leading statement keywords, which never
    /// belong to the receiver primary expression.
    fn receiver_prefix_start(&self, mut start: usize) -> usize {
        loop {
            if start >= self.sig.len() {
                return start;
            }
            if self.tok(start).kind == Tok::Word
                && matches!(
                    self.txt(start),
                    "return" | "throw" | "case" | "yield" | "assert"
                )
            {
                start += 1;
                continue;
            }
            return start;
        }
    }

    fn qualifier_text(&self, start: usize, end: usize) -> String {
        let slice = self
            .src
            .get(self.tok(start).start as usize..self.tok(end).end as usize)
            .unwrap_or_default();
        facts::clip_space(slice, facts::QUALIFIER_TEXT_BUDGET)
    }

    /// Advances past tokens until a stop punct at nesting depth 0 (opener
    /// groups jump over their match).
    fn skip_to(&self, mut cursor: usize, stops: &[u8]) -> Bail<usize> {
        loop {
            if self.at_end(cursor) {
                return Err(());
            }
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
                continue;
            }
            if stops.iter().any(|&byte| self.punct(cursor, byte)) {
                return Ok(cursor);
            }
            cursor += 1;
        }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.src.get(start..end).unwrap_or_default().to_owned()
    }

    fn parse_package(&mut self, index: usize) -> Bail<()> {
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
        self.type_ranges.push((index, cursor));
        let mut at = first;
        loop {
            self.decl_names.insert(at);
            if at == last {
                break;
            }
            at += 2;
        }
        let raw = self.slice(self.tok(first).start as usize, self.tok(last).end as usize);
        self.package = Some(facts::normalize_space(&raw));
        Ok(())
    }

    fn parse_import(&mut self, index: usize) -> Bail<()> {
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
        self.type_ranges.push((index, cursor));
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
        Ok(())
    }

    /// Class-like declaration at keyword `kw` (the `@` of `@interface` included
    /// when present immediately before it).
    fn parse_class_like(&mut self, kw: usize) -> Bail<()> {
        let keyword = self.txt(kw).to_owned();
        let at_interface = kw > 0 && self.punct(kw - 1, b'@');
        let start = if at_interface {
            self.decl_start(kw - 1)
        } else {
            self.decl_start(kw)
        };
        let (kind, frame) = match keyword.as_str() {
            "enum" => (SymKind::Enum, FrameKind::EnumBody),
            "interface" if at_interface => (SymKind::Iface, FrameKind::AnnotationBody),
            "interface" => (SymKind::Iface, FrameKind::IfaceBody),
            _ => (SymKind::Class, FrameKind::ClassBody),
        };
        let mut cursor = kw + 1;
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
            return Err(());
        }
        let name_idx = cursor;
        self.decl_names.insert(name_idx);
        cursor += 1;
        if self.punct(cursor, b'<') {
            self.skip_type_params(&mut cursor)?;
        }
        if keyword == "record" && self.punct(cursor, b'(') {
            let close = self.parse_params(cursor, ParamMode::Record)?;
            cursor = close + 1;
        }
        loop {
            if self.at_end(cursor) {
                return Err(());
            }
            if self.punct(cursor, b'{') {
                break;
            }
            if self.word_is(cursor, "extends") || self.word_is(cursor, "implements") {
                let ref_kind = if self.word_is(cursor, "extends") {
                    RefKind::Inherit
                } else {
                    RefKind::Implement
                };
                cursor += 1;
                loop {
                    let type_start = cursor;
                    let (end, info) = self.parse_type_span(cursor)?;
                    let arity = self.type_arg_count(type_start, end);
                    self.refs.push(RawRef {
                        kind: ref_kind,
                        name: self.txt(info.0).to_owned(),
                        qualifier: info.1,
                        byte: self.tok(info.0).start as usize,
                        line: self.tok(info.0).line,
                        arity,
                    });
                    cursor = end;
                    if self.punct(cursor, b',') {
                        cursor += 1;
                        continue;
                    }
                    break;
                }
            } else if self.word_is(cursor, "permits") {
                cursor += 1;
                loop {
                    let (end, _) = self.parse_type_span(cursor)?;
                    cursor = end;
                    if self.punct(cursor, b',') {
                        cursor += 1;
                        continue;
                    }
                    break;
                }
            } else {
                return Err(());
            }
        }
        let brace = cursor;
        let close = self.match_at(brace)?;
        self.body_frames.insert(brace, frame);
        self.decl_braces.insert(brace);
        self.decl_class_closes.insert(close);
        self.defs.push(RawDef {
            name: self.txt(name_idx).to_owned(),
            kind,
            start: self.tok(start).start as usize,
            end: self.tok(close).end as usize,
            name_start: self.tok(name_idx).start as usize,
            body_brace: Some(self.tok(brace).start as usize),
            doc: self.doc_for(start)?,
        });
        Ok(())
    }

    /// One enum constant at member `start` (annotations included).
    fn parse_enum_constant(&mut self, start: usize) -> Bail<()> {
        let mut cursor = start;
        while self.punct(cursor, b'@') {
            self.parse_annotation(&mut cursor)?;
        }
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
            return Err(());
        }
        let name_idx = cursor;
        self.decl_names.insert(name_idx);
        cursor += 1;
        let mut end = self.tok(name_idx).end as usize;
        let mut body = None;
        if self.punct(cursor, b'(') {
            let close = self.match_at(cursor)?;
            end = self.tok(close).end as usize;
            cursor = close + 1;
        }
        if self.punct(cursor, b'{') {
            let close = self.match_at(cursor)?;
            self.body_frames.insert(cursor, FrameKind::ClassBody);
            self.decl_braces.insert(cursor);
            body = Some(self.tok(cursor).start as usize);
            end = self.tok(close).end as usize;
            cursor = close + 1;
        }
        if self.at_end(cursor)
            || !(self.punct(cursor, b',') || self.punct(cursor, b';') || self.punct(cursor, b'}'))
        {
            // An enum constant ends at `,`, `;` or the body close.
            return Err(());
        }
        self.defs.push(RawDef {
            name: self.txt(name_idx).to_owned(),
            kind: SymKind::Const,
            start: self.tok(start).start as usize,
            end,
            name_start: self.tok(name_idx).start as usize,
            body_brace: body,
            doc: self.doc_for(start)?,
        });
        Ok(())
    }

    /// Member declaration at `start` inside a class-like body.
    fn parse_member(
        &mut self,
        start: usize,
        annotation_body: bool,
        in_interface: bool,
    ) -> Bail<()> {
        let mut cursor = start;
        let mut is_static = false;
        let mut is_final = false;
        loop {
            if self.punct(cursor, b'@') {
                if self.word_is(cursor + 1, "interface") {
                    return self.parse_class_like(cursor + 1);
                }
                self.parse_annotation(&mut cursor)?;
            } else if self.tok(cursor).kind == Tok::Word && MODIFIERS.contains(&self.txt(cursor)) {
                if self.word_is(cursor, "static") {
                    is_static = true;
                }
                if self.word_is(cursor, "final") {
                    is_final = true;
                }
                cursor += 1;
            } else {
                break;
            }
        }
        if self.punct(cursor, b'{') {
            self.body_frames.insert(cursor, FrameKind::Block);
            return Ok(());
        }
        if self.tok(cursor).kind == Tok::Word
            && matches!(self.txt(cursor), "class" | "interface" | "enum" | "record")
        {
            return self.parse_class_like(cursor);
        }
        let had_type_params = self.punct(cursor, b'<');
        if had_type_params {
            self.skip_type_params(&mut cursor)?;
        }
        // Discriminator: first `(`, `=`, `;` or `,` at angle depth 0.
        let mut d = cursor;
        let mut angle = 0i32;
        let disc = loop {
            if self.at_end(d) {
                return Err(());
            }
            if angle == 0
                && (self.punct(d, b'(')
                    || self.punct(d, b'=')
                    || self.punct(d, b';')
                    || self.punct(d, b','))
            {
                break d;
            }
            if angle == 0 && self.punct(d, b'{') {
                return Err(());
            }
            if self.opener(d) {
                d = self.match_at(d)? + 1;
                continue;
            }
            if self.angle_open(d) {
                angle += 1;
            } else if self.punct(d, b'>') && angle > 0 {
                angle -= 1;
            }
            d += 1;
        };
        if had_type_params && !self.punct(disc, b'(') {
            // Type parameters introduce a method or constructor, never a
            // field; the engine reports a parse error.
            return Err(());
        }
        if self.punct(disc, b'(') {
            if disc == 0 || self.tok(disc - 1).kind != Tok::Word {
                return Err(());
            }
            let name_idx = disc - 1;
            if MODIFIERS.contains(&self.txt(name_idx))
                || KEYWORD_WORDS.contains(&self.txt(name_idx))
            {
                return Err(());
            }
            let returns_before = self.returns.len();
            if cursor == name_idx && annotation_body {
                // An annotation element always carries a return type.
                return Err(());
            }
            if cursor < name_idx {
                let (type_end, _) = self.parse_type_span(cursor)?;
                if type_end != name_idx {
                    return Err(());
                }
                let raw = self.slice(
                    self.tok(cursor).start as usize,
                    self.tok(type_end - 1).end as usize,
                );
                let result = engine::result_type(self.path, &raw);
                self.returns.push((self.tok(start).start as usize, result));
            }
            let close = self.parse_params(disc, ParamMode::Decl)?;
            cursor = close + 1;
            if self.word_is(cursor, "throws") {
                cursor += 1;
                loop {
                    let (end, _) = self.parse_type_span(cursor)?;
                    cursor = end;
                    if self.punct(cursor, b',') {
                        cursor += 1;
                        continue;
                    }
                    break;
                }
            }
            if self.word_is(cursor, "default") && !annotation_body {
                // An annotation element default is only valid inside an
                // annotation type; the engine reports a parse error.
                return Err(());
            }
            if annotation_body && !self.punct(cursor, b';') && !self.word_is(cursor, "default") {
                // Only `;` or a `default` clause may follow the parameters
                // of an annotation element.
                return Err(());
            }
            if annotation_body || self.word_is(cursor, "default") {
                // Annotation type element (`String value() default "";`):
                // type references stand, but no definition or return binding.
                if self.word_is(cursor, "default") {
                    // A `default` clause needs a value: a literal,
                    // identifier, array or signed constant.
                    let next = cursor + 1;
                    let bad = self.at_end(next)
                        || match self.tok(next).kind {
                            Tok::Word | Tok::Str | Tok::Rune | Tok::Number => false,
                            Tok::Punct => {
                                !matches!(self.txt(next).as_bytes(), b"{" | b"-" | b"+" | b"@")
                            }
                            _ => true,
                        };
                    if bad {
                        return Err(());
                    }
                }
                self.returns.truncate(returns_before);
                self.decl_names.insert(name_idx);
                let _ = self.skip_to(cursor, b";")?;
                return Ok(());
            }
            let (end, body) = if self.punct(cursor, b'{') {
                let close = self.match_at(cursor)?;
                self.body_frames.insert(cursor, FrameKind::FnBody);
                self.decl_braces.insert(cursor);
                (
                    self.tok(close).end as usize,
                    Some(self.tok(cursor).start as usize),
                )
            } else if self.punct(cursor, b';') {
                (self.tok(cursor).end as usize, None)
            } else {
                return Err(());
            };
            self.decl_names.insert(name_idx);
            self.defs.push(RawDef {
                name: self.txt(name_idx).to_owned(),
                kind: SymKind::Method,
                start: self.tok(start).start as usize,
                end,
                name_start: self.tok(name_idx).start as usize,
                body_brace: body,
                doc: self.doc_for(start)?,
            });
            return Ok(());
        }
        // Field declaration.
        let type_start = cursor;
        let (type_end, _) = self.parse_type_span(cursor)?;
        let raw_type = self.slice(
            self.tok(type_start).start as usize,
            self.tok(type_end - 1).end as usize,
        );
        cursor = type_end;
        let mut declarators: Vec<usize> = Vec::new();
        let semi;
        loop {
            if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            let name_idx = cursor;
            cursor += 1;
            self.decl_names.insert(name_idx);
            declarators.push(name_idx);
            if !annotation_body && !in_interface {
                // Constants in an annotation type are not field facts, and
                // interface members are constant_declarations, which the
                // engine query does not capture at all.
                self.fields.push(RawField {
                    position: self.tok(name_idx).start as usize,
                    name: self.txt(name_idx).to_owned(),
                    type_name: raw_type.clone(),
                });
            }
            loop {
                if self.punct(cursor, b'@') {
                    self.parse_annotation(&mut cursor)?;
                } else if self.punct(cursor, b'[') {
                    cursor += 1;
                    self.skip_annotations(&mut cursor)?;
                    if !self.punct(cursor, b']') {
                        return Err(());
                    }
                    cursor += 1;
                } else {
                    break;
                }
            }
            if self.punct(cursor, b'=') {
                let init_start = cursor + 1;
                if self.punct(init_start, b'=')
                    || self.punct(init_start, b':')
                    || self.punct(init_start, b';')
                    || self.punct(init_start, b',')
                {
                    return Err(());
                }
                let init_end = self.skip_to(init_start, b",;")?;
                let mut k = init_start;
                while k < init_end {
                    if self.opener(k) {
                        k = self.match_at(k)? + 1;
                    } else if self.word_is(k, "default") {
                        // A bare `default` cannot appear in an initializer.
                        return Err(());
                    } else {
                        k += 1;
                    }
                }
                if init_end > init_start {
                    self.init_ranges.push((init_start, init_end - 1));
                }
                cursor = init_end;
            }
            if self.punct(cursor, b',') {
                cursor += 1;
                continue;
            }
            if self.punct(cursor, b';') {
                semi = cursor;
                break;
            }
            return Err(());
        }
        if is_static && is_final && !annotation_body && !in_interface {
            // The engine query matches once per declarator but collect keeps
            // one definition per declaration node: the last declarator wins.
            if let Some(&name_idx) = declarators.last() {
                self.defs.push(RawDef {
                    name: self.txt(name_idx).to_owned(),
                    kind: SymKind::Const,
                    start: self.tok(start).start as usize,
                    end: self.tok(semi).end as usize,
                    name_start: self.tok(name_idx).start as usize,
                    body_brace: None,
                    doc: self.doc_for(start)?,
                });
            }
        }
        Ok(())
    }

    /// Catch parameter list at `open`: union types plus the exception name.
    fn parse_catch(&mut self, open: usize) -> Bail<()> {
        let close = self.match_at(open)?;
        self.ranges.push((open, close));
        let mut cursor = open + 1;
        self.skip_annotations(&mut cursor)?;
        if self.word_is(cursor, "final") {
            cursor += 1;
            self.skip_annotations(&mut cursor)?;
        }
        loop {
            let (end, _) = self.parse_type_span(cursor)?;
            cursor = end;
            if self.punct(cursor, b'|') {
                cursor += 1;
                continue;
            }
            break;
        }
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word || cursor != close - 1 {
            // Name must end the list; a trailing name token pair is malformed.
            if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
        }
        self.decl_names.insert(cursor);
        cursor += 1;
        if cursor != close {
            return Err(());
        }
        Ok(())
    }

    /// `new` expression at `index`: a creation call reference (arrays have
    /// none) plus type references from the created type.
    fn parse_new(&mut self, index: usize) -> Bail<()> {
        let (mut end, info) = self.parse_type_span_nodims(index + 1)?;
        if self.punct(end, b'[') {
            let mut bad_empty = false;
            let mut last_empty: bool;
            loop {
                let close = self.match_at(end)?;
                let empty = close == end + 1;
                end = close + 1;
                last_empty = empty;
                if !self.punct(end, b'[') {
                    break;
                }
                if empty {
                    bad_empty = true;
                }
            }
            if bad_empty || (last_empty && !self.punct(end, b'{')) {
                // `new int[][4]` / `new int[];`: an empty dimension is
                // only valid as the last one before an initializer.
                return Err(());
            }
            return Ok(());
        }
        if !self.punct(end, b'(') {
            return Err(());
        }
        let arity = self.count_args(end)?;
        // The query captures creations of plain or generic plain types only;
        // a scoped created type yields type references but no call.
        if info.1.is_none() {
            self.refs.push(RawRef {
                kind: RefKind::Call,
                name: self.txt(info.0).to_owned(),
                qualifier: None,
                byte: self.tok(info.0).start as usize,
                line: self.tok(info.0).line,
                arity,
            });
        }
        let close = self.match_at(end)?;
        if self.punct(close + 1, b'{') {
            self.body_frames.insert(close + 1, FrameKind::ClassBody);
        }
        Ok(())
    }

    /// Matching `<` for the `>` at `gt` (explicit type arguments), if any.
    fn angle_backward(&self, gt: usize) -> Option<usize> {
        let mut depth = 0i32;
        let mut cursor = gt;
        loop {
            if self.punct(cursor, b'>') {
                depth += 1;
            } else if self.punct(cursor, b'<') {
                depth -= 1;
                if depth == 0 {
                    return Some(cursor);
                }
            }
            if cursor == 0 {
                return None;
            }
            cursor -= 1;
        }
    }

    /// True when the tokens between `<` at `lt` and its matching `>` at
    /// `gt` form a clean type-argument group (no statement boundaries or
    /// parens inside, bounded length).
    fn angle_group_clean(&self, lt: usize, gt: usize) -> bool {
        if gt <= lt + 1 || gt - lt > 512 {
            return false;
        }
        (lt + 1..gt).all(|k| {
            !matches!(self.tok(k).kind, Tok::Punct)
                || !matches!(self.txt(k).as_bytes(), b";" | b"{" | b"}" | b"(" | b")")
        })
    }

    /// Call reference for the name token at `index` followed by `(`.
    fn detect_call(&mut self, index: usize) -> Bail<()> {
        if self.decl_names.contains(&index)
            || self.in_type_ranges(index)
            || self.punct(index - 1, b'@')
            || self.word_is(index - 1, "new")
        {
            return Ok(());
        }
        let name = self.txt(index).to_owned();
        if NO_CALL.contains(&name.as_str()) {
            return Ok(());
        }
        let arity = self.count_args(index + 1)?;
        let (qualifier, byte) = if self.prev_cc(index) {
            let cc = index - 2;
            let start = self.receiver_start(cc)?;
            (
                Some(self.qualifier_text(start, cc - 1)),
                self.tok(index).start as usize,
            )
        } else if self.punct(index - 1, b'.') {
            let dot = index - 1;
            let start = self.receiver_start(dot)?;
            (
                Some(self.qualifier_text(start, dot - 1)),
                self.tok(index).start as usize,
            )
        } else if self.punct(index - 1, b'>')
            && let Some(lt) = self.angle_backward(index - 1)
            && lt > 0
            && self.punct(lt - 1, b'.')
        {
            let dot = lt - 1;
            let start = self.receiver_start(dot)?;
            (
                Some(self.qualifier_text(start, dot - 1)),
                self.tok(index).start as usize,
            )
        } else {
            (None, self.tok(index).start as usize)
        };
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name,
            qualifier,
            byte,
            line: self.tok(index).line,
            arity,
        });
        Ok(())
    }

    /// Method reference `receiver :: name` (checked at the second colon).
    fn parse_method_ref(&mut self, second: usize) -> Bail<()> {
        let mut name_idx = second + 1;
        if self.punct(name_idx, b'<') {
            let mut depth = 0i32;
            loop {
                if self.at_end(name_idx) {
                    return Err(());
                }
                if self.punct(name_idx, b'<') {
                    depth += 1;
                } else if self.punct(name_idx, b'>') {
                    depth -= 1;
                    if depth == 0 {
                        name_idx += 1;
                        break;
                    }
                }
                name_idx += 1;
            }
        }
        if self.at_end(name_idx) || self.tok(name_idx).kind != Tok::Word {
            return Err(());
        }
        if self.punct(name_idx + 1, b'=') && !self.punct(name_idx + 2, b'=') {
            // A method reference cannot be an assignment target
            // (`Foo::n=ew`).
            return Err(());
        }
        if self.txt(name_idx) == "new" {
            // `Foo::new` has no identifier member in the grammar query.
            return Ok(());
        }
        let start = self.receiver_start(second - 1)?;
        let qualifier = self.qualifier_text(start, second - 2);
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name: self.txt(name_idx).to_owned(),
            qualifier: Some(qualifier),
            byte: self.tok(name_idx).start as usize,
            line: self.tok(name_idx).line,
            arity: NO_ARITY,
        });
        Ok(())
    }

    /// Whether the operator starting at `op` is a binary operator (not a
    /// plain or compound assignment): `a += b`, `a <<= b` and `a = b` are
    /// assignments, `a == b`, `a <= b` and `a << b` are binary.
    fn binary_at(&self, op: usize) -> bool {
        if self.at_end(op) || self.tok(op).kind != Tok::Punct {
            return false;
        }
        let byte = self.txt(op).as_bytes().first().copied().unwrap_or(0);
        match byte {
            b'=' => self.punct(op + 1, b'=') && self.tok(op + 1).start == self.tok(op).end,
            b'<' => {
                if self.punct(op + 1, b'<') {
                    !self.punct(op + 2, b'=')
                } else {
                    true
                }
            }
            b'>' => {
                if self.punct(op + 1, b'>') {
                    if self.punct(op + 2, b'>') {
                        !self.punct(op + 3, b'=')
                    } else {
                        !self.punct(op + 2, b'=')
                    }
                } else {
                    true
                }
            }
            b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' => !self.punct(op + 1, b'='),
            b'!' => self.punct(op + 1, b'=') && self.tok(op + 1).start == self.tok(op).end,
            _ => false,
        }
    }

    fn binop_punct(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Punct
            && matches!(
                self.txt(index).as_bytes(),
                b"+" | b"-" | b"*" | b"/" | b"%" | b"&" | b"|" | b"^" | b"<" | b">" | b"="
            )
    }

    /// True when the token before `index` is a strict binary operator:
    /// a comparison, arithmetic or logical operator, including `==`, `!=`,
    /// `<=` and `>=`, but never a plain or compound assignment.
    fn prev_strict_binary(&self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        let prev = self.txt(index - 1);
        if prev.len() != 1 {
            return false;
        }
        match prev.as_bytes()[0] {
            b'=' => {
                if index < 2 || self.tok(index - 2).end != self.tok(index - 1).start {
                    return false;
                }
                match self.txt(index - 2).as_bytes() {
                    b"=" | b"!" => true,
                    b"<" => {
                        !(index >= 3
                            && self.punct(index - 3, b'<')
                            && self.tok(index - 3).end == self.tok(index - 2).start)
                    }
                    b">" => {
                        !(index >= 3
                            && self.punct(index - 3, b'>')
                            && self.tok(index - 3).end == self.tok(index - 2).start)
                    }
                    _ => false,
                }
            }
            b'+' | b'-' => {
                index >= 2
                    && (matches!(self.tok(index - 2).kind, Tok::Str | Tok::Rune | Tok::Number)
                        || (self.tok(index - 2).kind == Tok::Word
                            && !KEYWORD_WORDS.contains(&self.txt(index - 2)))
                        || self.punct(index - 2, b')')
                        || self.punct(index - 2, b']'))
            }
            b'<' => true,
            b'>' => {
                !(index >= 2
                    && self.punct(index - 2, b'-')
                    && self.tok(index - 2).end == self.tok(index - 1).start)
            }
            b'*' | b'/' | b'%' | b'&' | b'|' | b'^' => true,
            _ => false,
        }
    }

    /// True when scanning back from `from` reaches a `(` directly in front
    /// of `try` before any block open (bounded backward scan).
    /// True when scanning back from `from` reaches an unmatched `<` before
    /// any statement boundary (bounded backward scan).
    fn in_angle_before(&self, from: usize) -> bool {
        let mut depth = 0i32;
        let mut j = from;
        while j > 0 && from - j < 128 {
            j -= 1;
            if self.punct(j, b'>') {
                depth += 1;
            } else if self.punct(j, b'<') {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            } else if depth == 0 && (self.punct(j, b';') || self.punct(j, b'{')) {
                return false;
            }
        }
        false
    }

    fn enclosing_open_is_try(&self, from: usize) -> bool {
        let mut depth = 0i32;
        let mut j = from;
        while j > 0 && from - j < 128 {
            j -= 1;
            if self.punct(j, b')') {
                depth += 1;
            } else if self.punct(j, b'(') {
                if depth == 0 {
                    return j > 0 && self.word_is(j - 1, "try");
                }
                depth -= 1;
            } else if depth == 0 && self.punct(j, b'{') {
                return false;
            }
        }
        false
    }

    /// Value reference for a bare identifier at `index` in a context the query
    /// captures (direct argument, assignment or declarator value, return,
    /// binary operand).
    fn maybe_value(&mut self, index: usize) {
        if self.init_depth > 0 {
            return;
        }
        if index == 0
            || self.decl_names.contains(&index)
            || self.in_type_ranges(index)
            || self.in_ranges(index)
            || self.prev_arrow(index)
            || self.prev_cc(index)
            || self.punct(index - 1, b'.')
            || self.punct(index - 1, b'@')
        {
            return;
        }
        let word = self.txt(index);
        if VALUE_SKIP.contains(&word) {
            return;
        }
        if self.punct(index + 1, b'(') {
            return;
        }
        if self.punct(index + 1, b'=') && !self.punct(index + 2, b'=') {
            // Left-hand side of a plain assignment, never a value.
            return;
        }
        let compound_assign = match self.txt(index + 1).as_bytes() {
            b"+" | b"-" | b"*" | b"/" | b"%" | b"&" | b"|" | b"^" => self.punct(index + 2, b'='),
            b"<" => self.punct(index + 2, b'<') && self.punct(index + 3, b'='),
            b">" => {
                self.punct(index + 2, b'>')
                    && (self.punct(index + 3, b'=')
                        || (self.punct(index + 3, b'>') && self.punct(index + 4, b'=')))
            }
            _ => false,
        };
        if compound_assign {
            // Left-hand side of a compound assignment, never a value.
            return;
        }
        // An update operand (`x++`, `++x`) is an update_expression in the
        // grammar, never an identifier value.
        if (self.punct(index + 1, b'+') && self.punct(index + 2, b'+'))
            || (self.punct(index + 1, b'-') && self.punct(index + 2, b'-'))
            || (index >= 2
                && ((self.punct(index - 1, b'+') && self.punct(index - 2, b'+'))
                    || (self.punct(index - 1, b'-') && self.punct(index - 2, b'-'))))
        {
            return;
        }
        if self.punct(index + 1, b'-') && self.punct(index + 2, b'>') {
            return;
        }
        if self.punct(index + 1, b':') && self.punct(index + 2, b':') {
            // Receiver of a method reference, not a value.
            return;
        }
        // A `(` only introduces a value context when it opens an argument
        // list: the token before it is a call name, a chained `)` or an
        // explicit-generic `>`, never a control keyword like `switch`.
        let paren_arg = self.punct(index - 1, b'(')
            && index >= 2
            && (self.punct(index - 2, b')')
                || self.punct(index - 2, b'>')
                || self.word_is(index - 2, "super")
                || self.word_is(index - 2, "this")
                || (self.tok(index - 2).kind == Tok::Word
                    && !KEYWORD_WORDS.contains(&self.txt(index - 2))));
        // A `+`/`-` before the identifier is binary only with an operand
        // before it; otherwise it is a unary operator whose operand the
        // query does not capture.
        let prev_binop = if self.punct(index - 1, b'+') || self.punct(index - 1, b'-') {
            index >= 2
                && (matches!(self.tok(index - 2).kind, Tok::Str | Tok::Rune | Tok::Number)
                    || (self.tok(index - 2).kind == Tok::Word
                        && !KEYWORD_WORDS.contains(&self.txt(index - 2)))
                    || self.punct(index - 2, b')')
                    || self.punct(index - 2, b']'))
        } else {
            self.binop_punct(index - 1)
        };
        let prev_ok = paren_arg
            || self.punct(index - 1, b',')
            || self.punct(index - 1, b'=')
            || self.word_is(index - 1, "return")
            || prev_binop;
        let next_ok = self.punct(index + 1, b')')
            || self.punct(index + 1, b',')
            || self.punct(index + 1, b';')
            || self.punct(index + 1, b':')
            || self.punct(index + 1, b']')
            || self.punct(index + 1, b'}')
            || self.binop_punct(index + 1)
            || (self.punct(index + 1, b'!') && self.punct(index + 2, b'='));
        let binary_left = self.binary_at(index + 1)
            && !self.word_is(index + 1, "instanceof")
            && !(self.punct(index - 1, b')') && self.cast_closes.contains(&(index - 1)));
        if (prev_ok && next_ok)
            || binary_left
            || (self.prev_strict_binary(index) && self.word_is(index + 1, "instanceof"))
        {
            self.refs.push(RawRef {
                kind: RefKind::Value,
                name: word.to_owned(),
                qualifier: None,
                byte: self.tok(index).start as usize,
                line: self.tok(index).line,
                arity: NO_ARITY,
            });
        }
    }

    /// Value reference for a field access `obj.field` starting at `index`.
    fn maybe_field_access(&mut self, index: usize) {
        if matches!(self.txt(index), "this" | "super") {
            // `this`/`super` are not identifier objects in the grammar.
            return;
        }
        if index == 0
            || self.in_type_ranges(index)
            || self.punct(index - 1, b'.')
            || !self.punct(index + 1, b'.')
            || self.tok(index + 2).kind != Tok::Word
            || matches!(
                self.txt(index + 2).as_bytes(),
                b"class" | b"this" | b"super"
            )
            || self.punct(index + 3, b'(')
        {
            return;
        }
        let upper_qualifier = self
            .txt(index)
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase());
        if self.in_ranges(index) && !upper_qualifier {
            // Annotation argument ranges suppress ordinary contexts, but
            // the standalone uppercase-qualifier pattern still applies.
            return;
        }
        let second = index + 2;
        // Query contexts: direct argument, binary operand (either side,
        // excluding a plain assignment `=`), declarator value; plus the
        // standalone uppercase-qualifier field access anywhere.
        let arg_ctx = (self.punct(index - 1, b'(')
            && index >= 2
            && (self.punct(index - 2, b')')
                || self.punct(index - 2, b'>')
                || (self.tok(index - 2).kind == Tok::Word
                    && !KEYWORD_WORDS.contains(&self.txt(index - 2)))))
            || self.punct(index - 1, b',');
        let prev_binary = (self.binop_punct(index - 1)
            && !self.punct(index - 1, b'=')
            && !(self.punct(index - 1, b'>')
                && index >= 2
                && self.punct(index - 2, b'-')
                && self.tok(index - 1).start == self.tok(index - 2).end))
            && !(self.punct(index - 1, b'+') || self.punct(index - 1, b'-'))
            || (index >= 2
                && (self.punct(index - 1, b'+') || self.punct(index - 1, b'-'))
                && (matches!(self.tok(index - 2).kind, Tok::Str | Tok::Rune | Tok::Number)
                    || (self.tok(index - 2).kind == Tok::Word
                        && !KEYWORD_WORDS.contains(&self.txt(index - 2)))
                    || self.punct(index - 2, b')')
                    || self.punct(index - 2, b']')))
            || (self.punct(index - 1, b'=')
                && index >= 2
                && matches!(self.txt(index - 2).as_bytes(), b"<" | b">" | b"!" | b"="));
        let next_binary = self.binary_at(second + 1)
            // `obj.field++` is an update operand, not a binary operand.
            && !(self.punct(second + 1, b'+') && self.punct(second + 2, b'+'))
            && !(self.punct(second + 1, b'-') && self.punct(second + 2, b'-'))
            && !(self.punct(index - 1, b')') && self.cast_closes.contains(&(index - 1)));
        let next_ok = self.punct(second + 1, b')')
            || self.punct(second + 1, b',')
            || self.punct(second + 1, b';')
            || self.punct(second + 1, b']')
            || self.binop_punct(second + 1);
        let upper = self
            .txt(index)
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
            && !self.punct(index - 1, b'.');
        // A field access before a plain `=` is an assignment target: only
        // the standalone uppercase pattern captures it.
        let plain_assign = (self.punct(second + 1, b'=') && !self.punct(second + 2, b'='))
            || match self.txt(second + 1).as_bytes() {
                b"+" | b"-" | b"*" | b"/" | b"%" | b"&" | b"|" | b"^" => {
                    self.punct(second + 2, b'=')
                }
                b"<" => self.punct(second + 2, b'<') && self.punct(second + 3, b'='),
                b">" => {
                    self.punct(second + 2, b'>')
                        && (self.punct(second + 3, b'=')
                            || (self.punct(second + 3, b'>') && self.punct(second + 4, b'=')))
                }
                _ => false,
            };
        let direct_init = self.init_ranges.iter().any(|&(start, _)| start == index);
        if (self.init_depth == 0
            && !plain_assign
            && ((arg_ctx || prev_binary || next_binary || direct_init) && next_ok
                || (self.prev_strict_binary(index)
                    && self.word_is(second + 1, "instanceof"))))
            // The standalone uppercase-qualifier pattern has no context
            // restriction in the query; the guards above already exclude
            // type spans, calls and class literals.
            || upper
        {
            self.refs.push(RawRef {
                kind: RefKind::Value,
                name: self.txt(second).to_owned(),
                qualifier: Some(self.txt(index).to_owned()),
                byte: self.tok(second).start as usize,
                line: self.tok(second).line,
                arity: NO_ARITY,
            });
        }
    }

    /// Speculative cast at the `(` token `open`: commits type references only
    /// when the group parses exactly as a type and an operand follows.
    fn try_cast(&mut self, open: usize) -> Bail<()> {
        // A `(` right after a call name or a chained `)` opens arguments,
        // never a cast.
        if open > 0
            && ((self.tok(open - 1).kind == Tok::Word
                && !KEYWORD_WORDS.contains(&self.txt(open - 1)))
                || self.punct(open - 1, b')'))
        {
            return Ok(());
        }
        let Ok(close) = self.match_at(open) else {
            return Ok(());
        };
        let snap = (self.refs.len(), self.type_ranges.len(), self.ranges.len());
        let parsed = self
            .parse_type_span(open + 1)
            .ok()
            .filter(|(end, _)| *end == close && !self.at_end(close + 1));
        let operand = parsed.is_some() && {
            let next = close + 1;
            match self.tok(next).kind {
                Tok::Word => !matches!(
                    self.txt(next),
                    "else"
                        | "case"
                        | "default"
                        | "catch"
                        | "finally"
                        | "instanceof"
                        | "throws"
                        | "extends"
                        | "implements"
                        | "permits"
                        | "class"
                        | "interface"
                        | "enum"
                        | "record"
                        | "package"
                        | "import"
                ),
                Tok::Str | Tok::Rune | Tok::Number => true,
                Tok::Punct => {
                    matches!(self.txt(next).as_bytes(), b"(" | b"!" | b"~" | b"+")
                        || (self.punct(next, b'-')
                            && !(self.punct(next + 1, b'>')
                                && self.tok(next + 1).start == self.tok(next).end))
                }
                _ => false,
            }
        };
        if operand {
            self.cast_closes.insert(close);
            Ok(())
        } else {
            self.refs.truncate(snap.0);
            self.type_ranges.truncate(snap.1);
            self.ranges.truncate(snap.2);
            // A primitive type in parentheses without an operand cannot be
            // a parenthesized expression; the engine reports parse errors.
            if parsed.is_some()
                && matches!(
                    self.txt(open + 1),
                    "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double"
                )
            {
                Err(())
            } else {
                Ok(())
            }
        }
    }

    /// Speculative local declaration at `at`: commits bindings and type
    /// references when the tokens form a declaration, rolls back otherwise.
    /// Returns whether a declaration was committed.
    fn parse_local(&mut self, at: usize) -> Bail<bool> {
        let snap = (
            self.refs.len(),
            self.bindings.len(),
            self.type_ranges.len(),
            self.ranges.len(),
            self.init_ranges.len(),
        );
        let mut inserted: Vec<usize> = Vec::new();
        let committed = self.parse_local_inner(at, &mut inserted);
        match committed {
            Ok(true) => Ok(true),
            Ok(false) => {
                self.refs.truncate(snap.0);
                self.bindings.truncate(snap.1);
                self.type_ranges.truncate(snap.2);
                self.ranges.truncate(snap.3);
                self.init_ranges.truncate(snap.4);
                for name in inserted {
                    self.decl_names.remove(&name);
                }
                Ok(false)
            }
            Err(()) => Err(()),
        }
    }

    /// Type reference for a class literal `a.b.Type.class` (checked at the
    /// `class` word, whose previous token is `.`).
    fn emit_class_literal(&mut self, index: usize) -> Bail<()> {
        if index < 2 || self.tok(index - 2).kind != Tok::Word {
            return Err(());
        }
        let last = index - 2;
        if PRIMITIVES.contains(&self.txt(last)) {
            return Ok(());
        }
        let mut first = last;
        while first >= 2 && self.punct(first - 1, b'.') && self.tok(first - 2).kind == Tok::Word {
            first -= 2;
        }
        let mut segment = first;
        while segment <= last {
            let qualifier = if segment == first {
                None
            } else {
                Some(self.slice(
                    self.tok(first).start as usize,
                    self.tok(segment - 2).end as usize,
                ))
            };
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.txt(segment).to_owned(),
                qualifier,
                byte: self.tok(segment).start as usize,
                line: self.tok(segment).line,
                arity: NO_ARITY,
            });
            segment += 2;
        }
        Ok(())
    }

    /// Whether sig index `at` sits directly inside a `for (` header paren.
    fn in_for_header(&self, at: usize) -> bool {
        let mut j = at;
        while j > 0 {
            j -= 1;
            if self.opener(j) {
                return self.punct(j, b'(') && j > 0 && self.word_is(j - 1, "for");
            }
            if self.closer(j) {
                match self.match_at(j) {
                    Ok(open) if open > 0 => j = open,
                    _ => return false,
                }
            }
        }
        false
    }

    fn parse_local_inner(&mut self, at: usize, inserted: &mut Vec<usize>) -> Bail<bool> {
        // Binding position: the enhanced-for statement starts at `for`, a
        // plain declaration at its first token.
        let decl_idx = if at >= 2 && self.punct(at - 1, b'(') && self.word_is(at - 2, "for") {
            at - 2
        } else {
            at
        };
        // Try-with-resources declarations use a different grammar node and
        // carry no binding in the engine.
        let try_res = at >= 2 && self.punct(at - 1, b'(') && self.word_is(at - 2, "try");
        let decl_byte = self.tok(decl_idx).start as usize;
        let decl_line = self.tok(decl_idx).line;
        let mut cursor = at;
        loop {
            if self.punct(cursor, b'@') {
                if self.parse_annotation(&mut cursor).is_err() {
                    return Ok(false);
                }
            } else if self.word_is(cursor, "final") {
                cursor += 1;
            } else {
                break;
            }
        }
        let type_start = cursor;
        let Ok((type_end, _)) = self.parse_type_span(cursor) else {
            if self.in_for_header(at) {
                return Err(());
            }
            return Ok(false);
        };
        if type_end == cursor {
            return Ok(false);
        }
        cursor = type_end;
        if self.tok(cursor).kind != Tok::Word {
            if PRIMITIVES.contains(&self.txt(type_start))
                && (self.punct(cursor, b'=')
                    || self.punct(cursor, b';')
                    || self.punct(cursor, b':')
                    || self.punct(cursor, b',')
                    || self.punct(cursor, b'<'))
            {
                // A primitive type cannot start an expression statement.
                return Err(());
            }
            if (self.punct(cursor, b':') || self.punct(cursor, b'=')) && self.in_for_header(at) {
                // A `:`/`=` right after a type inside a `for (` header is a
                // declaration missing its variable name.
                return Err(());
            }
            return Ok(false);
        }
        let next = cursor + 1;
        if self.punct(next, b'(') {
            // `Type name (` cannot start a local declaration or statement.
            return Err(());
        }
        if !(self.punct(next, b'=')
            || self.punct(next, b';')
            || self.punct(next, b',')
            || self.punct(next, b'[')
            || self.punct(next, b':')
            || self.punct(next, b')'))
        {
            return Ok(false);
        }
        let raw_type = self.slice(
            self.tok(type_start).start as usize,
            self.tok(type_end - 1).end as usize,
        );
        let is_var = {
            let mut words = type_start;
            let mut only_var = true;
            while words < type_end {
                if self.tok(words).kind == Tok::Word {
                    if self.txt(words) != "var" {
                        only_var = false;
                    }
                    words += 1;
                } else {
                    words += 1;
                }
            }
            only_var && self.tok(type_start).kind == Tok::Word && self.txt(type_start) == "var"
        };
        // The engine query matches once per declarator but collect keeps one
        // binding per declaration node: the last declarator wins.
        let mut pending: Option<RawBinding> = None;
        loop {
            if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            let name_idx = cursor;
            cursor += 1;
            if !self.decl_names.contains(&name_idx) {
                inserted.push(name_idx);
            }
            self.decl_names.insert(name_idx);
            loop {
                if self.punct(cursor, b'@') {
                    self.parse_annotation(&mut cursor)?;
                } else if self.punct(cursor, b'[') {
                    cursor += 1;
                    self.skip_annotations(&mut cursor)?;
                    if !self.punct(cursor, b']') {
                        return Err(());
                    }
                    cursor += 1;
                } else {
                    break;
                }
            }
            if self.punct(cursor, b'=') {
                let init_start = cursor + 1;
                if self.punct(init_start, b'=')
                    || self.punct(init_start, b':')
                    || self.punct(init_start, b';')
                    || self.punct(init_start, b',')
                {
                    return Err(());
                }
                let init_end = self.skip_to(init_start, b",;)")?;
                if init_end > init_start {
                    self.init_ranges.push((init_start, init_end - 1));
                }
                if is_var {
                    if init_end > init_start && self.word_is(init_start, "new") {
                        let refs_snap = self.refs.len();
                        let (created_end, _) = self.parse_type_span_nodims(init_start + 1)?;
                        let raw_created = self.slice(
                            self.tok(init_start + 1).start as usize,
                            self.tok(created_end - 1).end as usize,
                        );
                        self.refs.truncate(refs_snap);
                        pending = Some(RawBinding {
                            position: decl_byte,
                            name: self.txt(name_idx).to_owned(),
                            type_name: raw_created,
                            line: decl_line,
                            declared: true,
                        });
                    } else if init_end > init_start
                        && self.tok(init_start).kind == Tok::Word
                        && self.punct(init_start + 1, b'(')
                        && self.match_of[init_start + 1] >= 0
                        && (self.match_of[init_start + 1] as usize) == init_end - 1
                    {
                        // The grammar binds only the callee name; the engine
                        // appends empty parens to it (`compute()`).
                        pending = Some(RawBinding {
                            position: decl_byte,
                            name: self.txt(name_idx).to_owned(),
                            type_name: format!("{}()", self.txt(init_start)),
                            line: decl_line,
                            declared: false,
                        });
                    }
                } else {
                    pending = Some(RawBinding {
                        position: decl_byte,
                        name: self.txt(name_idx).to_owned(),
                        type_name: raw_type.clone(),
                        line: decl_line,
                        declared: true,
                    });
                }
                cursor = init_end;
            } else if is_var {
                if !self.punct(cursor, b':') {
                    return Err(());
                }
            } else {
                pending = Some(RawBinding {
                    position: decl_byte,
                    name: self.txt(name_idx).to_owned(),
                    type_name: raw_type.clone(),
                    line: decl_line,
                    declared: true,
                });
            }
            if self.punct(cursor, b',') {
                cursor += 1;
                continue;
            }
            if self.punct(cursor, b';') || self.punct(cursor, b':') || self.punct(cursor, b')') {
                if self.punct(cursor, b':')
                    && (self.punct(cursor + 1, b';')
                        || self.punct(cursor + 1, b')')
                        || self.punct(cursor + 1, b','))
                {
                    // Enhanced-for without an iterable expression.
                    return Err(());
                }
                if decl_idx == at && self.punct(cursor, b':') {
                    // An enhanced-for `:` outside a `for (` header.
                    return Err(());
                }
                if !try_res && let Some(binding) = pending.take() {
                    self.bindings.push(binding);
                }
                return Ok(true);
            }
            return Err(());
        }
    }
}

/// Words that never start a local declaration or a call in the scan loop.
const KEYWORD_WORDS: &[&str] = &[
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "default",
    "return",
    "throw",
    "throws",
    "try",
    "catch",
    "finally",
    "synchronized",
    "assert",
    "yield",
    "break",
    "continue",
    "new",
    "this",
    "super",
    "instanceof",
    "void",
    "true",
    "false",
    "null",
];

/// Words that legitimately follow an operand-end token with no operator
/// between (`void m() throws E`, `class A extends B`, `value() default 0`).
const BOUNDARY_OK: &[&str] = &["throws", "extends", "implements", "permits", "default"];

/// Words that are never bare-identifier value references.
const VALUE_SKIP: &[&str] = &[
    "true",
    "false",
    "null",
    "this",
    "super",
    "new",
    "instanceof",
    "return",
    "throw",
    "throws",
    "case",
    "yield",
    "void",
    "class",
    "interface",
    "enum",
    "record",
    "extends",
    "implements",
    "permits",
    "package",
    "import",
    "static",
    "final",
    "abstract",
    "public",
    "private",
    "protected",
    "synchronized",
    "transient",
    "volatile",
    "native",
    "strictfp",
    "goto",
    "const",
    "default",
    "do",
    "else",
    "finally",
    "if",
    "for",
    "while",
    "switch",
    "try",
    "catch",
    "assert",
    "break",
    "continue",
];

impl Skim<'_> {
    fn scan(&mut self) -> Bail<()> {
        let mut frames: Vec<FrameKind> = Vec::new();
        let mut semi: Vec<bool> = Vec::new();
        let mut ann_end: Option<usize> = None;
        let mut ann_start: Option<usize> = None;
        // Per open paren: `(is_for_header, is_enhanced_for)`. Only classic
        // `for` headers may contain `;`. Bracket depth guards `[]` likewise.
        let mut paren_for: Vec<(bool, bool)> = Vec::new();
        let mut bracket_depth = 0usize;
        // Closing braces of type bodies (anonymous classes, enum constants):
        // a statement ending there still needs its `;`.
        let mut type_closes: HashSet<usize> = HashSet::default();
        // Closing braces of array initializers: a `,`/`:` may follow them.
        let mut init_closes: HashSet<usize> = HashSet::default();
        let mut i = 0usize;
        while i < self.sig.len() {
            let token = self.tok(i);
            match token.kind {
                Tok::Punct => {
                    let mark = self.txt(i).to_owned();
                    if mark == "?" {
                        // A ternary `?` needs an operand before it; a
                        // wildcard `?` inside `<...>` does not.
                        let wildcard = self.in_angle_before(i)
                            && (self.punct(i + 1, b'>')
                                || self.punct(i + 1, b',')
                                || self.word_is(i + 1, "extends")
                                || self.word_is(i + 1, "super"));
                        let bad_prev = i == 0
                            || match self.tok(i - 1).kind {
                                Tok::Punct => matches!(
                                    self.txt(i - 1).as_bytes(),
                                    b"=" | b"+"
                                        | b"-"
                                        | b"*"
                                        | b"/"
                                        | b"%"
                                        | b"&"
                                        | b"|"
                                        | b"^"
                                        | b"<"
                                        | b">"
                                        | b"!"
                                        | b"~"
                                        | b"?"
                                        | b","
                                        | b"("
                                        | b"["
                                        | b"{"
                                        | b";"
                                        | b":"
                                        | b"."
                                ),
                                Tok::Word => {
                                    KEYWORD_WORDS.contains(&self.txt(i - 1))
                                        && !matches!(
                                            self.txt(i - 1),
                                            "true" | "false" | "null" | "this" | "super"
                                        )
                                }
                                _ => false,
                            };
                        if !wildcard && bad_prev {
                            return Err(());
                        }
                    }
                    if mark == ","
                        && paren_for.is_empty()
                        && bracket_depth == 0
                        && !self.in_angle_before(i)
                        && matches!(frames.last(), Some(FrameKind::FnBody | FrameKind::Block))
                        && !(i > 0
                            && self.tok(i - 1).kind == Tok::Word
                            && self.decl_names.contains(&(i - 1)))
                        && !self.in_init_ranges(i)
                    {
                        // No comma operator exists at statement level.
                        return Err(());
                    }
                    if matches!(mark.as_str(), "," | ":") {
                        let bad = i == 0
                            || (mark == ","
                                && ((i > 0 && self.punct(i - 1, b'(')) || self.punct(i + 1, b')')))
                            || (self.tok(i - 1).kind == Tok::Punct
                                && matches!(self.txt(i - 1).as_bytes(), b"{" | b";" | b"}")
                                && !(self.punct(i - 1, b'}')
                                    && (type_closes.contains(&(i - 1))
                                        || init_closes.contains(&(i - 1)))));
                        if bad {
                            // A separator at statement start has no left operand.
                            return Err(());
                        }
                    }
                    if mark == "."
                        && !self.in_type_ranges(i)
                        && !(i > 0 && self.punct(i - 1, b'.'))
                        && (self.tok(i + 1).kind != Tok::Word
                            && !(self.punct(i + 1, b'.') && self.punct(i + 2, b'.'))
                            || i == 0
                            || (!matches!(
                                self.tok(i - 1).kind,
                                Tok::Word | Tok::Str | Tok::Rune | Tok::Number
                            ) && !self.punct(i - 1, b')')
                                && !self.punct(i - 1, b']')
                                && !self.punct(i - 1, b'>')))
                    {
                        // A dangling member dot (varargs `...` exempted).
                        return Err(());
                    }
                    // A closing token right after an operator has no right
                    // operand: an engine parse error (postfix `++`/`--` end
                    // in operand position and stay exempt).
                    if matches!(mark.as_str(), ")" | "," | ";" | "]")
                        && i > 0
                        && !self.in_type_ranges(i)
                    {
                        let prev = i - 1;
                        if self.tok(prev).kind == Tok::Punct {
                            let inc = prev > 0
                                && (self.punct(prev, b'+') && self.punct(prev - 1, b'+')
                                    || self.punct(prev, b'-') && self.punct(prev - 1, b'-'));
                            let is_op = !inc
                                && matches!(
                                    self.txt(prev).as_bytes(),
                                    b"=" | b"+"
                                        | b"-"
                                        | b"*"
                                        | b"/"
                                        | b"%"
                                        | b"&"
                                        | b"|"
                                        | b"^"
                                        | b"<"
                                        | b">"
                                        | b"."
                                        | b"?"
                                        | b"!"
                                        | b"~"
                                );
                            if is_op {
                                return Err(());
                            }
                        }
                    }
                    match mark.as_str() {
                        "(" => {
                            if i >= 2
                                && matches!(
                                    frames.last(),
                                    Some(FrameKind::FnBody | FrameKind::Block)
                                )
                                && self.tok(i - 1).kind == Tok::Word
                                && self.decl_names.contains(&(i - 1))
                                && ((self.tok(i - 2).kind == Tok::Word
                                    && !self.decl_names.contains(&(i - 2))
                                    && !MODIFIERS.contains(&self.txt(i - 2)))
                                    || self.punct(i - 2, b'>'))
                            {
                                // A declarator name cannot open a call or
                                // lambda parameter list (`Type f (x) -> ...`).
                                return Err(());
                            }
                            if i == 0
                                || (i > 0 && (self.punct(i - 1, b';') || self.punct(i - 1, b'}')))
                            {
                                // An orphaned paren group at statement start
                                // (after `;`/`}` or at file start) is invalid.
                                return Err(());
                            }
                            if i > 0
                                && self.punct(i - 1, b'{')
                                && matches!(
                                    frames.last(),
                                    Some(
                                        FrameKind::EnumBody
                                            | FrameKind::ClassBody
                                            | FrameKind::AnnotationBody
                                            | FrameKind::IfaceBody
                                    )
                                )
                            {
                                // A type body cannot start a member with `(`.
                                return Err(());
                            }
                            if self.punct(i + 1, b')')
                                && i > 0
                                && !(self.punct(i + 2, b'-') && self.punct(i + 3, b'>'))
                            {
                                // Empty parens are valid only as call or
                                // declaration lists (lambda handled above).
                                let ok = self.punct(i - 1, b')')
                                    || (self.tok(i - 1).kind == Tok::Word
                                        && (!KEYWORD_WORDS.contains(&self.txt(i - 1))
                                            || matches!(self.txt(i - 1), "this" | "super")));
                                if !ok {
                                    return Err(());
                                }
                            }
                            paren_for.push((i > 0 && self.word_is(i - 1, "for"), false));
                            if !self.in_type_ranges(i) && !self.in_ranges(i) {
                                self.try_cast(i)?;
                            }
                            if !self.in_type_ranges(i) {
                                let close = self.match_at(i)?;
                                if self.punct(close + 1, b'-') && self.punct(close + 2, b'>') {
                                    self.parse_params(i, ParamMode::Lambda)?;
                                } else if self.punct(close + 1, b'>') || self.punct(close + 1, b'-')
                                {
                                    let mut start = i + 1;
                                    if self.word_is(start, "final") {
                                        start += 1;
                                    }
                                    if self.tok(start).kind == Tok::Word
                                        && self.tok(start + 1).kind == Tok::Word
                                        && start + 1 == close - 1
                                    {
                                        // `(Type name) -`/`>` is a parameter
                                        // list missing its arrow.
                                        return Err(());
                                    }
                                }
                                // A parenthesized expression cannot hold a
                                // top-level comma (`max=(1, 2)`); call and
                                // parameter lists are exempt by context.
                                let callish = i > 0
                                    && ((self.tok(i - 1).kind == Tok::Word
                                        && !KEYWORD_WORDS.contains(&self.txt(i - 1)))
                                        || self.punct(i - 1, b')')
                                        || self.punct(i - 1, b'>'));
                                let is_for = matches!(paren_for.last(), Some((true, _)));
                                let arrow =
                                    self.punct(close + 1, b'-') && self.punct(close + 2, b'>');
                                if !callish && !is_for && !arrow {
                                    let mut depth = 0i32;
                                    let mut angle = 0i32;
                                    let mut k = i + 1;
                                    while k < close {
                                        if self.opener(k) {
                                            depth += 1;
                                        } else if self.closer(k) {
                                            depth -= 1;
                                        } else if self.angle_open(k) {
                                            angle += 1;
                                        } else if self.punct(k, b'>') && angle > 0 {
                                            angle -= 1;
                                        } else if depth == 0 && angle == 0 && self.punct(k, b',') {
                                            return Err(());
                                        }
                                        k += 1;
                                    }
                                }
                            }
                        }
                        "{" => {
                            let mut kind = self
                                .body_frames
                                .get(&i)
                                .copied()
                                .unwrap_or(FrameKind::Block);
                            if kind == FrameKind::Block
                                && (matches!(frames.last(), Some(FrameKind::Init))
                                    || (i > 0
                                        && (self.punct(i - 1, b']')
                                            || self.word_is(i - 1, "default")
                                            || (self.punct(i - 1, b'=')
                                                && self
                                                    .init_ranges
                                                    .iter()
                                                    .any(|&(start, _)| start == i))
                                            || (self.punct(i - 1, b'(') && self.in_ranges(i)))))
                            {
                                kind = FrameKind::Init;
                            }
                            if kind == FrameKind::Block
                                && i > 0
                                && self.tok(i - 1).kind == Tok::Word
                                && !KEYWORD_WORDS.contains(&self.txt(i - 1))
                                && !MODIFIERS.contains(&self.txt(i - 1))
                            {
                                // A block cannot follow a bare identifier
                                // (`ry { ... }` from a deleted `try`).
                                return Err(());
                            }
                            if kind == FrameKind::Block
                                && i > 0
                                && self.punct(i - 1, b'=')
                                && matches!(
                                    frames.last(),
                                    Some(FrameKind::FnBody | FrameKind::Block)
                                )
                            {
                                // A bare initializer after an assignment `=`
                                // (only declarators may open one directly).
                                return Err(());
                            }
                            if kind == FrameKind::Block
                                && matches!(
                                    frames.last(),
                                    Some(
                                        FrameKind::ClassBody
                                            | FrameKind::AnnotationBody
                                            | FrameKind::EnumBody
                                            | FrameKind::IfaceBody
                                    )
                                )
                                && i > 0
                                && self.punct(i - 1, b';')
                            {
                                // A bare block cannot follow a member `;`.
                                return Err(());
                            }
                            if kind == FrameKind::Block && i > 0 && self.punct(i - 1, b')') {
                                // A block after `)` needs a control header
                                // (`if`/`for`/`while`/`switch`/`catch`/
                                // `synchronized`/`try`); anything else is an
                                // orphaned body or a missing `;`.
                                let control_ok = self.match_at(i - 1).is_ok_and(|open| {
                                    open > 0
                                        && matches!(
                                            self.txt(open - 1),
                                            "if" | "for"
                                                | "while"
                                                | "switch"
                                                | "catch"
                                                | "synchronized"
                                                | "try"
                                        )
                                });
                                if !control_ok {
                                    return Err(());
                                }
                            }
                            if kind == FrameKind::Init {
                                self.init_depth += 1;
                            }
                            if (kind == FrameKind::ClassBody || kind == FrameKind::IfaceBody)
                                && let Ok(close) = self.match_at(i)
                            {
                                type_closes.insert(close);
                            }
                            if kind == FrameKind::Init
                                && let Ok(close) = self.match_at(i)
                            {
                                init_closes.insert(close);
                            }
                            frames.push(kind);
                            semi.push(false);
                        }
                        "}" => {
                            let top = frames.last().copied();
                            if i > 0
                                && matches!(top, Some(FrameKind::FnBody | FrameKind::Block))
                                && type_closes.contains(&(i - 1))
                                && !self.decl_class_closes.contains(&(i - 1))
                            {
                                // Statement ended at a type body without `;`.
                                return Err(());
                            }
                            if i > 0 && !matches!(top, Some(FrameKind::EnumBody | FrameKind::Init))
                            {
                                // An operand right before `}` means a missing
                                // `;` (engine parse errors bail to the engine).
                                let prev = i - 1;
                                let bad = match self.tok(prev).kind {
                                    Tok::Word | Tok::Str | Tok::Rune | Tok::Number => true,
                                    Tok::Punct => self.punct(prev, b')') || self.punct(prev, b']'),
                                    _ => false,
                                };
                                if bad {
                                    return Err(());
                                }
                            }
                            match frames.pop() {
                                Some(FrameKind::Init) => {
                                    self.init_depth = self.init_depth.saturating_sub(1);
                                }
                                Some(_) => {}
                                None => return Err(()),
                            }
                            semi.pop();
                        }
                        ")" => {
                            paren_for.pop();
                        }
                        "[" => {
                            if i == 0
                                || (self.tok(i - 1).kind == Tok::Punct
                                    && matches!(
                                        self.txt(i - 1).as_bytes(),
                                        b";" | b"{"
                                            | b"}"
                                            | b","
                                            | b"("
                                            | b":"
                                            | b"="
                                            | b"?"
                                            | b"!"
                                            | b"~"
                                            | b"+"
                                            | b"-"
                                            | b"*"
                                            | b"/"
                                            | b"%"
                                            | b"&"
                                            | b"|"
                                            | b"^"
                                            | b"<"
                                            | b">"
                                    ))
                            {
                                // An orphaned `[` has no array or index base.
                                return Err(());
                            }
                            bracket_depth += 1;
                        }
                        "]" => {
                            bracket_depth = bracket_depth.saturating_sub(1);
                        }
                        ";" => {
                            if ann_end == Some(i) {
                                // An annotation must precede a declaration.
                                return Err(());
                            }
                            if i > 0
                                && self.tok(i - 1).kind == Tok::Word
                                && matches!(
                                    self.txt(i - 1),
                                    "try"
                                        | "if"
                                        | "for"
                                        | "while"
                                        | "switch"
                                        | "catch"
                                        | "synchronized"
                                        | "assert"
                                        | "throw"
                                        | "case"
                                        | "yield"
                                )
                            {
                                // A control keyword cannot end at `;`.
                                return Err(());
                            }
                            if i > 0
                                && self.tok(i - 1).kind == Tok::Word
                                && MODIFIERS.contains(&self.txt(i - 1))
                            {
                                // A modifier cannot end at `;`.
                                return Err(());
                            }
                            if i > 0
                                && self.punct(i - 1, b')')
                                && self.match_at(i - 1).is_ok_and(|open| {
                                    open > 0
                                        && matches!(
                                            self.txt(open - 1),
                                            "catch" | "synchronized" | "try" | "switch"
                                        )
                                })
                            {
                                // `catch (...)`/`synchronized (...)`/`switch (...)`
                                // need a block.
                                return Err(());
                            }
                            if i >= 2
                                && self.punct(i - 1, b'{')
                                && self.punct(i - 2, b')')
                                && self
                                    .match_at(i - 2)
                                    .is_ok_and(|open| open > 0 && self.txt(open - 1) == "switch")
                            {
                                // A switch block cannot start with `;`.
                                return Err(());
                            }
                            if i > 0 && self.punct(i - 1, b':') {
                                // A ternary `:` cannot end at `;` (`a ? b :; c`).
                                let mut j = i - 1;
                                while j > 0 {
                                    j -= 1;
                                    if self.punct(j, b'?') {
                                        return Err(());
                                    }
                                    if self.punct(j, b';') || self.opener(j) {
                                        break;
                                    }
                                    if self.closer(j) {
                                        match self.match_at(j) {
                                            Ok(open) if open > 0 => j = open,
                                            _ => break,
                                        }
                                    }
                                }
                            }
                            if bracket_depth > 0
                                || matches!(paren_for.last(), Some((false, _)))
                                || matches!(paren_for.last(), Some((_, true)))
                            {
                                return Err(());
                            }
                            if let Some(top) = semi.last_mut() {
                                *top = true;
                            }
                        }
                        ":" => {
                            if let Some((is_for, enhanced)) = paren_for.last_mut()
                                && *is_for
                            {
                                *enhanced = true;
                            }
                            if self.punct(i + 1, b':') {
                                if i > 0
                                    && (self.punct(i - 1, b'<')
                                        || (self.punct(i - 1, b'=')
                                            && !(i >= 2
                                                && self.punct(i - 2, b'=')
                                                && self.tok(i - 1).start == self.tok(i - 2).end)))
                                {
                                    // An operator directly before `::` has
                                    // no operand (`Foo=::new`, `Foo<::new`).
                                    return Err(());
                                }
                                self.parse_method_ref(i + 1)?;
                            } else if i > 0 && self.punct(i - 1, b':') {
                                // Second half of a `::` method reference;
                                // handled at the first colon.
                            } else {
                                // A single `:` needs a for-header, a ternary
                                // `?`, a case/default label or a statement
                                // label before it.
                                let mut ok = matches!(paren_for.last(), Some((true, _)));
                                if !ok && i > 0 && self.tok(i - 1).kind == Tok::Word {
                                    ok = i >= 2
                                        && (self.punct(i - 2, b'{')
                                            || self.punct(i - 2, b';')
                                            || self.punct(i - 2, b':')
                                            || self.punct(i - 2, b'}'));
                                }
                                if !ok {
                                    let mut j = i;
                                    while j > 0 {
                                        j -= 1;
                                        if self.punct(j, b'?') {
                                            ok = true;
                                            break;
                                        }
                                        if self.word_is(j, "case")
                                            && (j == 0
                                                || self.punct(j - 1, b'{')
                                                || self.punct(j - 1, b';')
                                                || self.punct(j - 1, b'}')
                                                || self.punct(j - 1, b':'))
                                        {
                                            // A `case <expr>:` label.
                                            ok = true;
                                            break;
                                        }
                                        if self.punct(j, b';') || self.opener(j) {
                                            break;
                                        }
                                        if self.closer(j) {
                                            match self.match_at(j) {
                                                Ok(open) if open > 0 => j = open,
                                                _ => break,
                                            }
                                        }
                                    }
                                }
                                if !ok {
                                    let mut j = i;
                                    while j > 0 {
                                        j -= 1;
                                        if self.tok(j).kind != Tok::Word {
                                            break;
                                        }
                                        if j == 0 || !self.punct(j - 1, b'.') {
                                            ok = matches!(self.txt(j), "case" | "default");
                                            break;
                                        }
                                        j -= 1;
                                    }
                                }
                                if !ok {
                                    return Err(());
                                }
                            }
                        }
                        "<" => {
                            // A generic method starts at its type parameters.
                            let top = frames.last().copied();
                            let prev_start = i == 0
                                || self.punct(i - 1, b'{')
                                || self.punct(i - 1, b';')
                                || self.punct(i - 1, b'}')
                                || ann_end == Some(i);
                            let in_member = matches!(
                                top,
                                Some(
                                    FrameKind::ClassBody
                                        | FrameKind::AnnotationBody
                                        | FrameKind::IfaceBody
                                )
                            ) || (top == Some(FrameKind::EnumBody)
                                && semi.last().copied().unwrap_or(false));
                            if prev_start && in_member {
                                if i > 0
                                    && self.punct(i - 1, b'}')
                                    && type_closes.contains(&(i - 1))
                                    && !self.decl_class_closes.contains(&(i - 1))
                                {
                                    // A member after an anonymous-class
                                    // initializer needs its `;` first.
                                    return Err(());
                                }
                                let decl_at = if ann_end == Some(i) {
                                    ann_start.unwrap_or(i)
                                } else {
                                    i
                                };
                                self.parse_member(
                                    decl_at,
                                    top == Some(FrameKind::AnnotationBody),
                                    top == Some(FrameKind::IfaceBody),
                                )?;
                            } else {
                                let bad = i == 0 || self.punct(i + 1, b':') || {
                                    let prev = i - 1;
                                    match self.tok(prev).kind {
                                        Tok::Punct => {
                                            matches!(
                                                self.txt(prev).as_bytes(),
                                                b"{" | b";"
                                                    | b"}"
                                                    | b","
                                                    | b":"
                                                    | b"("
                                                    | b"["
                                                    | b"="
                                                    | b"?"
                                                    | b"+"
                                                    | b"-"
                                                    | b"*"
                                                    | b"/"
                                                    | b"%"
                                                    | b"&"
                                                    | b"|"
                                                    | b"^"
                                                    | b"!"
                                                    | b"~"
                                                    | b">"
                                            ) || ((self.punct(prev, b'<')
                                                || self.punct(prev, b'>'))
                                                && self.tok(i).start != self.tok(prev).end)
                                                || (self.punct(prev, b')')
                                                    && self.match_at(prev).is_ok_and(|open| {
                                                        open > 0
                                                            && matches!(
                                                                self.txt(open - 1),
                                                                "if" | "for"
                                                                    | "while"
                                                                    | "switch"
                                                                    | "catch"
                                                                    | "synchronized"
                                                                    | "try"
                                                            )
                                                    }))
                                        }
                                        Tok::Word => {
                                            matches!(
                                                self.txt(prev),
                                                "return"
                                                    | "throw"
                                                    | "case"
                                                    | "yield"
                                                    | "try"
                                                    | "if"
                                                    | "for"
                                                    | "while"
                                                    | "switch"
                                                    | "catch"
                                                    | "synchronized"
                                                    | "assert"
                                                    | "else"
                                                    | "do"
                                                    | "finally"
                                            ) || (MODIFIERS.contains(&self.txt(prev))
                                                && matches!(
                                                    self.txt(i + 1),
                                                    "class" | "interface" | "enum" | "record"
                                                ))
                                                || (prev >= 1
                                                    && self.punct(prev - 1, b'>')
                                                    && !self.decl_names.contains(&prev))
                                        }
                                        _ => false,
                                    }
                                };
                                if bad {
                                    return Err(());
                                }
                            }
                        }
                        "@" => {
                            if self.word_is(i + 1, "interface") {
                                self.parse_class_like(i + 1)?;
                            } else if !self.in_ranges(i) {
                                // Consecutive annotations (comments between
                                // them are not significant tokens) belong to
                                // one declaration node: keep the earliest start.
                                if ann_end != Some(i) {
                                    ann_start = Some(i);
                                }
                                self.parse_annotation(&mut i)?;
                                ann_end = Some(i);
                                continue;
                            }
                        }
                        "=" => {
                            // An assignment without a left-hand side (or a
                            // stray second `=`) is an engine parse error.
                            let bad = if i == 0 {
                                true
                            } else {
                                let prev = i - 1;
                                match self.tok(prev).kind {
                                    Tok::Word => {
                                        KEYWORD_WORDS.contains(&self.txt(prev))
                                            || MODIFIERS.contains(&self.txt(prev))
                                    }
                                    Tok::Str | Tok::Rune | Tok::Number => true,
                                    Tok::Punct => {
                                        if self.punct(prev, b')')
                                            && !(self.punct(i + 1, b'=')
                                                && self.tok(i + 1).start == self.tok(i).end)
                                        {
                                            // `)` cannot be an assignment target
                                            // (only the first `=` of `==` may follow).
                                            true
                                        } else if self.punct(prev, b'>')
                                            && prev >= 1
                                            && self.punct(prev - 1, b'-')
                                            && self.tok(prev).start == self.tok(prev - 1).end
                                        {
                                            // `->=` is an arrow followed by a
                                            // stray `=`.
                                            true
                                        } else if matches!(
                                            self.txt(prev).as_bytes(),
                                            b"+" | b"-" | b"*" | b"/" | b"%" | b"&" | b"|" | b"^"
                                        ) && self.tok(i).start == self.tok(prev).end
                                            && prev >= 1
                                            && self.tok(prev - 1).kind == Tok::Punct
                                            && !matches!(self.txt(prev - 1).as_bytes(), b")" | b"]")
                                        {
                                            // `total; += x` / `total= += x`:
                                            // a compound assignment with no
                                            // left operand.
                                            true
                                        } else if matches!(
                                            self.txt(prev).as_bytes(),
                                            b"+" | b"-" | b"*" | b"/" | b"%" | b"&" | b"|" | b"^"
                                        ) && self.tok(i).start != self.tok(prev).end
                                        {
                                            // Spaced compound assignment
                                            // (`a + = b`) is two tokens.
                                            true
                                        } else if (self.punct(prev, b'<')
                                            || self.punct(prev, b'>')
                                            || self.punct(prev, b'!'))
                                            && self.tok(i).start != self.tok(prev).end
                                        {
                                            // Spaced `<=`/`>=`/`!=` are two
                                            // separate tokens to the grammar.
                                            true
                                        } else if self.punct(prev, b'>')
                                            && self.tok(i).start == self.tok(prev).end
                                            && let Some(lt) = self.angle_backward(prev)
                                            && lt > 0
                                            && self.tok(lt - 1).kind == Tok::Word
                                            && self.angle_group_clean(lt, prev)
                                        {
                                            // `Foo<String> = f`: `=` right
                                            // after a type-argument close
                                            // instead of the declarator name.
                                            true
                                        } else if self.punct(prev, b'=') {
                                            // Second char of `==` needs an operand before it.
                                            let operand_before = prev >= 1
                                                && (match self.tok(prev - 1).kind {
                                                    Tok::Word => {
                                                        !KEYWORD_WORDS.contains(&self.txt(prev - 1))
                                                    }
                                                    Tok::Str | Tok::Rune | Tok::Number => true,
                                                    Tok::Punct => {
                                                        self.punct(prev - 1, b')')
                                                            || self.punct(prev - 1, b']')
                                                    }
                                                    _ => false,
                                                });
                                            !(operand_before
                                                && self.tok(i).start == self.tok(i - 1).end)
                                        } else {
                                            matches!(
                                                self.txt(prev).as_bytes(),
                                                b"{" | b";"
                                                    | b"}"
                                                    | b","
                                                    | b":"
                                                    | b"("
                                                    | b"["
                                                    | b"?"
                                            )
                                        }
                                    }
                                    _ => false,
                                }
                            };
                            if bad {
                                return Err(());
                            }
                        }
                        _ => {
                            // Binary-only operators at an operand-start
                            // position (after `;`, `{`, `,`, ...) are engine
                            // parse errors the skim cannot mirror.
                            if (matches!(
                                mark.as_bytes(),
                                b"*" | b"/" | b"%" | b"&" | b"|" | b"^" | b">"
                            ) || mark == ".")
                                && !self.in_type_ranges(i)
                                && !(mark == ">"
                                    && i > 0
                                    && (self.punct(i - 1, b'?')
                                        || (self.punct(i - 1, b'-')
                                            && self.tok(i).start == self.tok(i - 1).end
                                            && i >= 2
                                            && (self.punct(i - 2, b')')
                                                || (self.tok(i - 2).kind == Tok::Word
                                                    && !KEYWORD_WORDS
                                                        .contains(&self.txt(i - 2)))))))
                            {
                                // A `>` right after `?` closes a bare
                                // wildcard type argument (`Class<?>`); a `>`
                                // right after an adjacent `-` is a lambda
                                // arrow.
                                let bad = i == 0 || {
                                    let prev = i - 1;
                                    match self.tok(prev).kind {
                                        Tok::Punct => {
                                            matches!(
                                                self.txt(prev).as_bytes(),
                                                b"{" | b";"
                                                    | b"}"
                                                    | b","
                                                    | b":"
                                                    | b"("
                                                    | b"["
                                                    | b"="
                                                    | b"?"
                                                    | b"+"
                                                    | b"-"
                                                    | b"*"
                                                    | b"/"
                                                    | b"%"
                                                    | b"&"
                                                    | b"|"
                                                    | b"^"
                                                    | b"!"
                                                    | b"~"
                                            ) || ((self.punct(prev, b'<')
                                                || self.punct(prev, b'>'))
                                                && self.tok(i).start != self.tok(prev).end)
                                        }
                                        Tok::Word => matches!(
                                            self.txt(prev),
                                            "return"
                                                | "throw"
                                                | "case"
                                                | "yield"
                                                | "try"
                                                | "if"
                                                | "for"
                                                | "while"
                                                | "switch"
                                                | "catch"
                                                | "synchronized"
                                                | "assert"
                                                | "else"
                                                | "do"
                                                | "finally"
                                        ),
                                        _ => false,
                                    }
                                };
                                if bad {
                                    return Err(());
                                }
                            }
                        }
                    }
                }
                Tok::Word => {
                    let word = self.txt(i).to_owned();
                    let prev_dot = i > 0 && self.punct(i - 1, b'.');
                    if matches!(word.as_str(), "catch" | "finally")
                        && !(i > 0 && self.punct(i - 1, b'}'))
                    {
                        // `catch`/`finally` must follow a try block close.
                        return Err(());
                    }
                    if word != "default"
                        && self.punct(i + 1, b':')
                        && (word.starts_with("case") || word.starts_with("default"))
                    {
                        // A switch label needs `case` plus an expression or
                        // a bare `default`; anything else is a parse error.
                        return Err(());
                    }
                    if word == "default"
                        && matches!(frames.last(), Some(FrameKind::Block))
                        && i > 0
                        && (self.punct(i - 1, b'{')
                            || self.punct(i - 1, b';')
                            || self.punct(i - 1, b'}')
                            || self.punct(i - 1, b':'))
                        && !self.punct(i + 1, b':')
                        && !(self.punct(i + 1, b'-') && self.punct(i + 2, b'>'))
                    {
                        // A switch `default` needs its `:` (or `->`).
                        return Err(());
                    }
                    if self.punct(i + 1, b'=')
                        && !self.punct(i + 2, b'=')
                        && i > 0
                        && (self.punct(i - 1, b';') || self.punct(i - 1, b'('))
                        && self.enclosing_open_is_try(i)
                    {
                        // A try-with-resources resource cannot be an
                        // assignment; the engine reports a parse error.
                        return Err(());
                    }
                    if self.punct(i + 1, b'<') {
                        // A type head at a resource start with an unclosed
                        // `<` before the declarator is a parse error.
                        let mut head = i;
                        while head >= 2
                            && self.punct(head - 1, b'.')
                            && self.tok(head - 2).kind == Tok::Word
                        {
                            head -= 2;
                        }
                        let resource_start = head >= 2
                            && ((self.punct(head - 1, b'(') && self.word_is(head - 2, "try"))
                                || (self.punct(head - 1, b';')
                                    && self.enclosing_open_is_try(head)));
                        if resource_start {
                            let mut depth = 1i32;
                            let mut k = i + 2;
                            while k < self.sig.len() && k - i < 128 {
                                if self.punct(k, b'<') {
                                    depth += 1;
                                } else if self.punct(k, b'>') {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                } else if self.punct(k, b'=')
                                    || self.punct(k, b';')
                                    || self.punct(k, b')')
                                    || self.punct(k, b'(')
                                {
                                    return Err(());
                                }
                                k += 1;
                            }
                            if depth > 0 {
                                return Err(());
                            }
                        }
                    }
                    if prev_dot && word == "class" {
                        self.emit_class_literal(i)?;
                    } else if word == "package" && frames.is_empty() {
                        self.parse_package(i)?;
                    } else if word == "import" && frames.is_empty() {
                        self.parse_import(i)?;
                    } else if matches!(word.as_str(), "class" | "interface" | "enum" | "record")
                        && !prev_dot
                        && !(i > 0 && self.punct(i - 1, b'@'))
                    {
                        // Inside a type body parse_member already consumed a
                        // nested class after modifiers; anywhere else (top
                        // level, method body) the keyword starts it here.
                        let member_ctx = matches!(
                            frames.last(),
                            Some(
                                FrameKind::ClassBody
                                    | FrameKind::AnnotationBody
                                    | FrameKind::EnumBody
                                    | FrameKind::IfaceBody
                            )
                        );
                        let after_modifier = i > 0
                            && self.tok(i - 1).kind == Tok::Word
                            && MODIFIERS.contains(&self.txt(i - 1));
                        if !(member_ctx && after_modifier) {
                            self.parse_class_like(i)?;
                        }
                    } else if word == "new"
                        // Only a method reference (`Foo::new`) is no creation;
                        // ternary, switch-label and enhanced-for colons are.
                        && !(i >= 2 && self.punct(i - 1, b':') && self.punct(i - 2, b':'))
                    {
                        if i > 0 {
                            let prev = i - 1;
                            let bad = match self.tok(prev).kind {
                                Tok::Word => !KEYWORD_WORDS.contains(&self.txt(prev)),
                                Tok::Str | Tok::Rune | Tok::Number => true,
                                Tok::Punct => {
                                    (self.punct(prev, b')') && !self.cast_closes.contains(&prev))
                                        || self.punct(prev, b']')
                                }
                                _ => false,
                            };
                            if bad {
                                return Err(());
                            }
                        }
                        self.parse_new(i)?;
                    } else if word == "catch" && self.punct(i + 1, b'(') {
                        self.parse_catch(i + 1)?;
                    } else if word == "instanceof"
                        && i + 1 < self.sig.len()
                        && self.tok(i + 1).kind == Tok::Word
                    {
                        // Without a left operand the engine reads the word
                        // as a declaration type name; the skim bails.
                        let operand_end = i > 0
                            && match self.tok(i - 1).kind {
                                Tok::Word => {
                                    !KEYWORD_WORDS.contains(&self.txt(i - 1))
                                        || matches!(
                                            self.txt(i - 1),
                                            "true" | "false" | "null" | "this" | "super"
                                        )
                                }
                                Tok::Str | Tok::Rune | Tok::Number => true,
                                Tok::Punct => self.punct(i - 1, b')') || self.punct(i - 1, b']'),
                                _ => false,
                            };
                        if !operand_end {
                            return Err(());
                        }
                        let (end, _) = self.parse_type_span(i + 1)?;
                        if self.punct(end, b'=') && !self.punct(end + 1, b'=') {
                            // A plain `=` after the type operand is a parse
                            // error in the engine.
                            return Err(());
                        }
                        i = end;
                        continue;
                    } else {
                        let top = frames.last().copied();
                        let prev_start = i == 0
                            || self.punct(i - 1, b'{')
                            || self.punct(i - 1, b';')
                            || self.punct(i - 1, b'}')
                            || ann_end == Some(i);
                        if top == Some(FrameKind::EnumBody)
                            && !semi.last().copied().unwrap_or(false)
                            && i > 0
                            && self.punct(i - 1, b'}')
                        {
                            // Enum constants need a comma after a class-body
                            // constant before the next constant.
                            return Err(());
                        }
                        if frames.is_empty() && prev_start && !MODIFIERS.contains(&word.as_str()) {
                            // A member-shaped token outside every body: the
                            // engine tolerates it, the skim cannot mirror it.
                            return Err(());
                        }
                        // A declaration right after an annotation starts at
                        // the `@` so signatures and positions include it; the
                        // duplicate annotation reference folds away later.
                        let decl_at = if ann_end == Some(i) {
                            ann_start.unwrap_or(i)
                        } else {
                            i
                        };
                        match top {
                            Some(
                                FrameKind::ClassBody
                                | FrameKind::AnnotationBody
                                | FrameKind::IfaceBody,
                            ) if prev_start => {
                                if i > 0
                                    && self.punct(i - 1, b'}')
                                    && type_closes.contains(&(i - 1))
                                    && !self.decl_class_closes.contains(&(i - 1))
                                {
                                    // A member after an anonymous-class
                                    // initializer needs its `;` first.
                                    return Err(());
                                }
                                self.parse_member(
                                    decl_at,
                                    top == Some(FrameKind::AnnotationBody),
                                    top == Some(FrameKind::IfaceBody),
                                )?;
                            }
                            Some(FrameKind::EnumBody) => {
                                let done = semi.last().copied().unwrap_or(false);
                                if done && prev_start {
                                    self.parse_member(decl_at, false, false)?;
                                } else if !done
                                    && (prev_start || (i > 0 && self.punct(i - 1, b',')))
                                {
                                    self.parse_enum_constant(decl_at)?;
                                }
                            }
                            Some(FrameKind::FnBody | FrameKind::Block) => {
                                // A catch parameter (`catch (IOException e)`)
                                // is a catch_formal_parameter in the grammar,
                                // which the engine never binds.
                                let in_catch = i >= 2
                                    && self.punct(i - 1, b'(')
                                    && self.word_is(i - 2, "catch");
                                let local_ctx = !in_catch
                                    && (prev_start
                                        || (i > 0 && self.punct(i - 1, b'('))
                                        || (i > 0 && self.punct(i - 1, b':')));
                                if local_ctx && !KEYWORD_WORDS.contains(&word.as_str()) {
                                    let _ = self.parse_local(decl_at)?;
                                }
                            }
                            _ => {}
                        }
                        if word == "default" && i > 0 {
                            // A switch `default:` label cannot follow an
                            // operand with no `;` between; the annotation
                            // element form follows the parameter `)`.
                            let prev = i - 1;
                            let operand_end = match self.tok(prev).kind {
                                Tok::Word => {
                                    !KEYWORD_WORDS.contains(&self.txt(prev))
                                        && !MODIFIERS.contains(&self.txt(prev))
                                        && !BOUNDARY_OK.contains(&self.txt(prev))
                                }
                                Tok::Str | Tok::Rune | Tok::Number => true,
                                Tok::Punct => {
                                    (self.punct(prev, b')')
                                        && !self.cast_closes.contains(&prev)
                                        && top != Some(FrameKind::AnnotationBody))
                                        || self.punct(prev, b']')
                                }
                                _ => false,
                            };
                            if operand_end {
                                return Err(());
                            }
                        }
                        if i > 0
                            && self.punct(i - 1, b'>')
                            && !(i >= 2
                                && self.punct(i - 2, b'-')
                                && self.tok(i - 1).start == self.tok(i - 2).end)
                            && !self.decl_names.contains(&i)
                            && !self.punct(i + 1, b'(')
                        {
                            // `j = ava.Foo<String> f` / `j<Foo<String> f`: a
                            // bare name after a type-argument close is a
                            // declaration missing its start when the
                            // statement already holds an `=` or an unmatched
                            // `<`. Explicit-generic calls (`foo.<T>bar()`)
                            // are exempt via the `(` check.
                            let mut depth = 1i32;
                            let mut j = i - 1;
                            let mut found = false;
                            while j > 0 && i - j < 512 {
                                j -= 1;
                                if self.punct(j, b'>') {
                                    depth += 1;
                                } else if depth >= 1 && self.punct(j, b';') {
                                    // `Foo<String,; Integer> f`: `;` inside
                                    // the type-argument group.
                                    found = true;
                                    break;
                                } else if depth >= 1 && self.punct(j, b'=') {
                                    // `Foo<=String> f`: `=` inside the
                                    // type-argument group.
                                    found = true;
                                    break;
                                } else if self.punct(j, b'<') {
                                    if depth == 0 {
                                        found = !(j > 0 && self.punct(j - 1, b'.'));
                                        break;
                                    }
                                    depth -= 1;
                                } else if depth == 0 && self.punct(j, b'=') {
                                    found = true;
                                    break;
                                } else if depth == 0
                                    && (self.punct(j, b';')
                                        || self.punct(j, b'{')
                                        || self.punct(j, b'}')
                                        || self.punct(j, b'('))
                                {
                                    break;
                                }
                            }
                            if found {
                                return Err(());
                            }
                        }
                        // Two operands in a row with no operator between
                        // them mean a missing `;` or keyword: the engine
                        // reports parse errors here, so bail out.
                        if i > 0
                            && matches!(
                                top,
                                Some(
                                    FrameKind::FnBody
                                        | FrameKind::Block
                                        | FrameKind::ClassBody
                                        | FrameKind::AnnotationBody
                                        | FrameKind::EnumBody
                                        | FrameKind::IfaceBody
                                )
                            )
                            && !BOUNDARY_OK.contains(&word.as_str())
                            && !self.decl_names.contains(&i)
                            && ann_end != Some(i)
                        {
                            let prev = i - 1;
                            let prev_operand_end = match self.tok(prev).kind {
                                Tok::Word => {
                                    !KEYWORD_WORDS.contains(&self.txt(prev))
                                        && !MODIFIERS.contains(&self.txt(prev))
                                        && !BOUNDARY_OK.contains(&self.txt(prev))
                                }
                                Tok::Str | Tok::Rune | Tok::Number => true,
                                Tok::Punct => {
                                    (self.punct(prev, b')') && !self.cast_closes.contains(&prev))
                                        || self.punct(prev, b']')
                                }
                                _ => false,
                            };
                            if prev_operand_end {
                                return Err(());
                            }
                        }
                        if self.punct(i + 1, b'(') && !KEYWORD_WORDS.contains(&word.as_str()) {
                            self.detect_call(i)?;
                        }
                        if PRIMITIVES.contains(&word.as_str())
                            && self.punct(i + 1, b'.')
                            && !(i > 0 && self.punct(i - 1, b'.'))
                            && !self.word_is(i + 2, "class")
                        {
                            // A primitive type keyword cannot be a
                            // field-access object (`int.lass`); only
                            // `.class` literals may follow it.
                            return Err(());
                        }
                        self.maybe_value(i);
                        self.maybe_field_access(i);
                    }
                    if ann_end == Some(i) {
                        ann_end = None;
                        ann_start = None;
                    }
                }
                Tok::Str | Tok::Number | Tok::Rune => {
                    // A literal at member position (`class C { int w; 2; }`)
                    // is an engine parse error.
                    if matches!(
                        frames.last(),
                        Some(
                            FrameKind::ClassBody
                                | FrameKind::AnnotationBody
                                | FrameKind::IfaceBody
                                | FrameKind::EnumBody
                        )
                    ) && (i == 0
                        || self.punct(i - 1, b'{')
                        || self.punct(i - 1, b';')
                        || self.punct(i - 1, b'}'))
                    {
                        return Err(());
                    }
                    // A literal right after an operand (no operator) is an
                    // engine parse error; keywords like `return`/`case`
                    // legitimately precede literals.
                    if i > 0 {
                        let prev = i - 1;
                        let bad = match self.tok(prev).kind {
                            Tok::Word => !KEYWORD_WORDS.contains(&self.txt(prev)),
                            Tok::Str | Tok::Rune | Tok::Number => true,
                            _ => false,
                        };
                        if bad {
                            return Err(());
                        }
                    }
                    if token.kind == Tok::Str
                        && i >= 4
                        && self.punct(i - 1, b'(')
                        && self.word_is(i - 2, "getenv")
                        && self.punct(i - 3, b'.')
                        && self.word_is(i - 4, "System")
                    {
                        let text = engine::unquote(self.txt(i)).to_owned();
                        let token = self.tok(i);
                        self.envs.push(RawEnv {
                            text,
                            byte: token.start as usize,
                            line: token.line,
                        });
                    }
                }
                Tok::RawStr => return Err(()),
                _ => {}
            }
            i += 1;
        }
        if !frames.is_empty() {
            return Err(());
        }
        Ok(())
    }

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
                    None => {
                        let text = src.get(def.start..def.end).unwrap_or_default();
                        let upto = text
                            .as_bytes()
                            .iter()
                            .position(|&byte| byte == b'{' || byte == b'\n')
                            .unwrap_or(text.len());
                        &text[..upto]
                    }
                };
                let text = engine::tidy_brackets(&facts::normalize_space(raw));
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
            let signature = facts::clip(
                &engine::compact_parameters(signature_input, &def.name, 160),
                160,
            );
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
                    name: raw.name.into(),
                    qualifier: raw.qualifier.map(crate::domain::name::Name::from),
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
        let mut seen_values: crate::domain::hash::FastSet<(&str, Option<&str>, Option<u32>)> =
            crate::domain::hash::FastSet::default();
        let mut keep: Vec<bool> = vec![true; rows.len()];
        for (index, (reference, _)) in rows.iter().enumerate() {
            if reference.kind == RefKind::Value
                && !seen_values.insert((
                    reference.name.as_ref(),
                    reference.qualifier.as_ref().map(|q| q.as_ref()),
                    reference.scope,
                ))
            {
                keep[index] = false;
            }
        }
        let mut facts_refs: Vec<Ref> = Vec::with_capacity(rows.len());
        for ((reference, _), keep_row) in rows.into_iter().zip(keep) {
            if keep_row {
                facts_refs.push(reference);
            }
        }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParamMode {
    Decl,
    Lambda,
    Record,
}

#[cfg(all(test, feature = "lang-java"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::first_difference;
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

    const BAIL_FIXTURES: &[(&str, &str)] = &[(
        "x.java",
        "class C {\n  String s = \"\"\"\n  hello\n  \"\"\";\n}\n",
    )];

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
                for &insert in b"{}[]()'\";=<" {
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
