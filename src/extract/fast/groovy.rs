//! Groovy without a syntax tree: a parser by recursive descent over the tokens, for scripts, classes,
//! Gradle and Jenkins files. The grammar behind `queries/groovy.scm` rejects most of the language
//! (closures with parameters, `?.`, `as`, parameters without a type), so the reader states what the
//! query asks for by the rules of the language. The oracle in this file proves it against the engine
//! wherever the grammar reads a file.

use super::groovy_tokens;
use super::lexer::{Tok, Token};
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY,
    NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

/// Nesting that the reader follows before it leaves the file to the engine.
const MAX_DEPTH: usize = 200;

type Bail<T> = Result<T, ()>;

/// Extracts Groovy facts without a syntax tree, or returns `None` (bail) for the engine path. It
/// takes the source as it is written: no statement needs a `;` in front of a line break.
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
    let mut toks = groovy_tokens::tokens(text);
    if let Some(bad) = toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|(index, _)| index)
        .collect();
    let closers = closers(text, &toks, &sig)?;
    let mut breaks = Vec::with_capacity(sig.len());
    let mut end = 0;
    let mut escaped = false;
    let mut broken = false;
    for token in &toks {
        // `\` in front of a line break joins the lines.
        let gap = source.get(end..token.start as usize).unwrap_or_default();
        escaped |= gap.contains(&b'\\');
        broken |= gap.contains(&b'\n') && !gap.contains(&b'\\');
        end = token.end as usize;
        if token.kind == Tok::BlockComment {
            broken |= source[token.start as usize..end].contains(&b'\n');
        } else if token.kind != Tok::LineComment {
            breaks.push(std::mem::take(&mut broken));
        }
    }
    if escaped {
        super::beyond_grammar();
    }
    // What stands behind the last token: a sign without text.
    toks.push(Token {
        kind: Tok::Punct,
        start: source.len() as u32,
        end: source.len() as u32,
        line: toks.last().map_or(1, |token| token.line),
        bad: false,
    });
    let mut line_starts: Vec<usize> = vec![0];
    line_starts.extend(memchr::memchr_iter(b'\n', source).map(|at| at + 1));
    let mut skim = Skim {
        furthest: 0,
        text,
        path,
        hooks,
        toks: &toks,
        sig,
        closers,
        breaks,
        pos: 0,
        line_starts,
        package: None,
        defs: Vec::new(),
        emitted: Vec::new(),
        bindings: Vec::new(),
        returns: Vec::new(),
        fields: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        newlines: true,
        arrowless: false,
        types: 0,
        depth: 0,
    };
    if skim.parse_file().is_err() {
        super::given_up(skim.tok(skim.pos.max(skim.furthest)).start);
        return None;
    }
    let total = skim.defs.len()
        + skim.emitted.len()
        + skim.bindings.len()
        + skim.returns.len()
        + skim.fields.len()
        + skim.imports.len();
    if total > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

/// For each opening bracket, and each part of a text that ends with `${`, the place of what closes
/// it. Nothing when they do not pair up.
fn closers(text: &str, toks: &[Token], sig: &[usize]) -> Option<Vec<usize>> {
    let mut closers = vec![usize::MAX; sig.len()];
    let mut open: Vec<(usize, u8)> = Vec::new();
    for (index, &token) in sig.iter().enumerate() {
        let token = &toks[token];
        let part = text
            .as_bytes()
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default();
        let (closes, opens) = match (token.kind, part) {
            (Tok::Punct, [b'(']) => (None, Some(b')')),
            (Tok::Punct, [b'[']) => (None, Some(b']')),
            (Tok::Punct, [b'{']) => (None, Some(b'}')),
            (Tok::Punct, [byte @ (b')' | b']' | b'}')]) => (Some(*byte), None),
            (Tok::Str, _) => (
                part.starts_with(b"}").then_some(b'$'),
                part.ends_with(b"${").then_some(b'$'),
            ),
            _ => continue,
        };
        if let Some(closes) = closes {
            super::given_up(token.start);
            let (from, expected) = open.pop()?;
            if expected != closes {
                return None;
            }
            closers[from] = index;
        }
        if let Some(opens) = opens {
            open.push((index, opens));
        }
    }
    open.is_empty().then_some(closers)
}

struct RawDef {
    start: usize,
    end: usize,
    name: usize,
    kind: SymKind,
    body: Option<usize>,
    doc: String,
}

struct RawRef<'a> {
    byte: usize,
    kind: RefKind,
    name: &'a str,
    qualifier: Option<String>,
    arity: u8,
}

struct RawBinding<'a> {
    position: usize,
    name: &'a str,
    type_name: String,
    declared: bool,
}

struct RawField<'a> {
    position: usize,
    name: &'a str,
    type_name: String,
}

struct Skim<'a> {
    /// The last token that a reading taken back has reached, for the report of a bail.
    furthest: usize,
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    sig: Vec<usize>,
    closers: Vec<usize>,
    /// Whether a line break stands in front of each token.
    breaks: Vec<bool>,
    /// The token that is read next, as an index into `sig`.
    pos: usize,
    line_starts: Vec<usize>,
    package: Option<String>,
    defs: Vec<RawDef>,
    /// References in reading order; `assemble` keeps the best one of each place.
    emitted: Vec<RawRef<'a>>,
    bindings: Vec<RawBinding<'a>>,
    /// Where a method starts and the type of its result.
    returns: Vec<(usize, String)>,
    fields: Vec<RawField<'a>>,
    /// Where a call reads the environment, and the name.
    envs: Vec<(usize, &'a str)>,
    imports: Vec<Import>,
    /// A line break can end a statement: not between parentheses and square brackets.
    newlines: bool,
    /// `a ->` is no function here: behind `case`.
    arrowless: bool,
    /// Bodies of types around the current place.
    types: usize,
    depth: usize,
}

/// Words that are never a name.
fn is_reserved(text: &str) -> bool {
    matches!(
        text,
        "abstract"
            | "as"
            | "assert"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "def"
            | "default"
            | "do"
            | "else"
            | "enum"
            | "extends"
            | "false"
            | "final"
            | "finally"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "in"
            | "instanceof"
            | "interface"
            | "native"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "true"
            | "try"
            | "void"
            | "volatile"
            | "while"
    ) || is_primitive(text)
}

fn is_primitive(text: &str) -> bool {
    matches!(
        text,
        "boolean" | "byte" | "char" | "double" | "float" | "int" | "long" | "short"
    )
}

const MEMBERS: &[&str] = &[".", "?.", "*.", "??.", ".@"];

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy)]
enum Shape {
    Name(usize),
    /// `object.name`: the name, the object if it is a name alone, and its last token.
    Member {
        name: usize,
        object: Option<usize>,
        end: usize,
    },
    /// `object[index]`
    Index,
    /// `make(..)` of a plain name.
    Call(usize),
    /// Any other call.
    Applied,
    /// `new Row(..)`, with its type.
    New(Span),
    /// A text without `${..}` alone.
    Text(usize),
    Other,
}

impl Shape {
    /// `=` and `+=` can follow.
    fn is_place(self) -> bool {
        matches!(self, Self::Name(_) | Self::Member { .. } | Self::Index)
    }

    /// A closure behind it is an argument.
    fn takes_closure(self) -> bool {
        matches!(
            self,
            Self::Name(_) | Self::Member { .. } | Self::Call(_) | Self::Applied
        )
    }
}

/// How an operator treats its sides.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    /// The query lists its sides as values.
    Binary,
    /// `a..b`, which binds stronger in the grammar than in the language.
    Range,
    /// A type follows.
    Typed,
}

#[derive(Clone, Copy)]
struct Operator {
    tokens: usize,
    /// A higher level binds stronger.
    level: u8,
    sign: Sign,
}

/// The bytes of a type.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

/// A type as it is written.
#[derive(Clone, Copy)]
struct Written {
    span: Span,
    first: usize,
    /// The last of its names, unless it is a basic type or an array.
    name: Option<usize>,
    /// The number of its type arguments.
    count: u8,
    /// `def` or `var`, which say nothing.
    open: bool,
    array: bool,
}

/// The values of a call.
#[derive(Clone, Copy)]
struct Items {
    count: u8,
    /// The first one, if it is a text.
    text: Option<usize>,
}

/// Where a declaration stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A script or a block.
    Code,
    /// The body of a class, trait, enum or record.
    Type,
    Interface,
    Annotation,
    /// The body of `new Row() { .. }` or of a constant.
    Anonymous,
}

/// Words and annotations in front of a declaration.
#[derive(Clone, Copy, Default)]
struct Modifiers {
    any: bool,
    fixed: bool,
    shared: bool,
}

/// Everything after an attempt that did not fit is taken back.
struct Mark {
    pos: usize,
    defs: usize,
    emitted: usize,
    bindings: usize,
    returns: usize,
    fields: usize,
    envs: usize,
    depth: usize,
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> &'a Token {
        let behind = self.toks.len() - 1;
        &self.toks[self.sig.get(index).copied().unwrap_or(behind)]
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

    /// The bytes from the token at `start` to the last one read.
    fn span(&self, start: usize) -> Span {
        Span {
            start: self.byte_of(start),
            end: self.end_of(self.pos.saturating_sub(1)),
        }
    }

    fn source(&self, span: Span) -> &'a str {
        self.text.get(span.start..span.end).unwrap_or_default()
    }

    fn is(&self, index: usize, text: &str) -> bool {
        self.text_of(index) == text
    }

    fn any_of(&self, index: usize, texts: &[&str]) -> bool {
        texts.contains(&self.text_of(index))
    }

    fn at(&self, text: &str) -> bool {
        self.is(self.pos, text)
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = self.at(text);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, text: &str) -> Bail<()> {
        self.eat(text).then_some(()).ok_or(())
    }

    /// Nothing stands between the token at `index` and the one in front of it.
    fn glued(&self, index: usize) -> bool {
        index > 0 && self.end_of(index - 1) == self.byte_of(index)
    }

    fn is_word(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Word
    }

    fn is_name(&self, index: usize) -> bool {
        self.is_word(index) && !is_reserved(self.text_of(index))
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    fn is_upper(&self, index: usize) -> bool {
        self.text_of(index).starts_with(char::is_uppercase)
    }

    /// Where the source goes on behind the bracket that opens at `index`.
    fn after(&self, index: usize) -> usize {
        match self.closers.get(index) {
            Some(&close) if close != usize::MAX => close + 1,
            _ => self.sig.len(),
        }
    }

    /// The token is the first of its line.
    fn starts_line(&self, index: usize) -> bool {
        self.breaks.get(index).copied().unwrap_or(true)
    }

    /// A text starts at `index`, no next part of one that is open.
    fn starts_text(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::RawStr => true,
            Tok::Str => !self.text_of(index).starts_with('}'),
            _ => false,
        }
    }

    fn is_next_part(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Str && self.text_of(index).starts_with('}')
    }

    /// A line break in front of the token ends the expression. An operator there goes on with it,
    /// but `+`, `-` and brackets start a statement.
    fn stops(&self) -> bool {
        const GOES_ON: &[&str] = &[
            ".",
            "?.",
            "*.",
            "??.",
            ".@",
            ".&",
            "::",
            "&&",
            "||",
            "?",
            "?:",
            "==",
            "!=",
            "===",
            "!==",
            "<=>",
            "=~",
            "==~",
            "<",
            "<=",
            ">",
            "<<",
            "..",
            "..<",
            "<..",
            "<..<",
            "&",
            "|",
            "^",
            "*",
            "/",
            "%",
            "**",
            "=",
            "+=",
            "-=",
            "*=",
            "/=",
            "%=",
            "**=",
            "<<=",
            "&=",
            "|=",
            "^=",
            "?=",
            "as",
            "in",
            "instanceof",
        ];
        self.newlines && self.starts_line(self.pos) && !self.any_of(self.pos, GOES_ON)
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            defs: self.defs.len(),
            emitted: self.emitted.len(),
            bindings: self.bindings.len(),
            returns: self.returns.len(),
            fields: self.fields.len(),
            envs: self.envs.len(),
            depth: self.depth,
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.furthest = self.furthest.max(self.pos);
        self.pos = mark.pos;
        self.defs.truncate(mark.defs);
        self.emitted.truncate(mark.emitted);
        self.bindings.truncate(mark.bindings);
        self.returns.truncate(mark.returns);
        self.fields.truncate(mark.fields);
        self.envs.truncate(mark.envs);
        self.depth = mark.depth;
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

    fn with_lines<T>(
        &mut self,
        newlines: bool,
        read: impl FnOnce(&mut Self) -> Bail<T>,
    ) -> Bail<T> {
        let newlines = std::mem::replace(&mut self.newlines, newlines);
        let arrowless = std::mem::replace(&mut self.arrowless, false);
        let result = read(self);
        self.newlines = newlines;
        self.arrowless = arrowless;
        result
    }

    /// Reads what stands in parentheses or square brackets, where line breaks mean nothing.
    fn enclosed<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        self.with_lines(false, read)
    }

    // ---- facts ----

    fn emit(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
        self.emitted.push(RawRef {
            byte: self.byte_of(index),
            kind,
            name: self.text_of(index),
            qualifier,
            arity,
        });
    }

    /// The text from the token at `start` to the one at `end` as a receiver.
    fn qualifier(&self, start: usize, end: usize) -> String {
        let object = self.source(Span {
            start: self.byte_of(start),
            end: self.end_of(end),
        });
        if self.path.ends_with(".groovy") {
            facts::clip_receiver(object, facts::QUALIFIER_TEXT_BUDGET)
        } else {
            facts::clip_space(object, facts::QUALIFIER_TEXT_BUDGET)
        }
    }

    /// A name, or a member of a name, that is read as a value.
    fn emit_value(&mut self, shape: Shape) {
        match shape {
            Shape::Name(name) => self.emit(RefKind::Value, name, None, NO_ARITY),
            Shape::Member {
                name,
                object: Some(object),
                ..
            } if self.is_word(name) => {
                let qualifier = self.qualifier(object, object);
                self.emit(RefKind::Value, name, Some(qualifier), NO_ARITY);
            }
            _ => {}
        }
    }

    /// Adds the definition from the token at `start` to the last one read, unless its name is a
    /// text, as of a test of Spock.
    fn define(&mut self, start: usize, name: usize, kind: SymKind, body: Option<usize>) {
        if !self.is_word(name) {
            return;
        }
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end_of(self.pos - 1),
            name,
            kind,
            body: body.map(|body| self.byte_of(body)),
            doc: self.doc_for(start),
        });
    }

    /// `Row row`: what the name holds, unless the type is `def` or `var`.
    fn bind(&mut self, start: usize, name: usize, written: Written) {
        if !written.open {
            self.bind_type(start, name, written.span);
        }
    }

    fn bind_type(&mut self, start: usize, name: usize, span: Span) {
        let type_name = engine::declared_type(self.path, self.source(span))
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned());
        self.bindings.push(RawBinding {
            position: self.byte_of(start),
            name: self.text_of(name),
            type_name,
            declared: true,
        });
    }

    /// The comments directly above the token at `index`, as the engine reads them.
    fn doc_for(&self, index: usize) -> String {
        let mut expected = self.line_at(self.byte_of(index));
        let from = match index.checked_sub(1) {
            Some(before) => self.sig[before] + 1,
            None => 0,
        };
        let mut comments: Vec<String> = Vec::new();
        for token in self.toks[from..self.sig[index]].iter().rev() {
            let (start, end) = (token.start as usize, token.end as usize);
            let end_line = self.line_at(end.saturating_sub(1).max(start));
            let text = self.text.get(start..end).unwrap_or_default();
            if end_line + 1 < expected
                || ["#!", "//!", "/*!"]
                    .iter()
                    .any(|mark| text.starts_with(mark))
            {
                break;
            }
            if !engine::trails_code(self.text.as_bytes(), start, end_line, expected) {
                comments.push(super::strip_comment(text));
            }
            expected = self.line_at(start);
        }
        comments.reverse();
        facts::first_sentence(&comments.join(" "))
    }

    /// The comments in front of the first code. A `#!` line is code for the engine.
    fn file_doc(&self) -> String {
        let end = self.sig.first().copied().unwrap_or(self.toks.len() - 1);
        let mut lines: Vec<String> = Vec::new();
        for token in &self.toks[..end] {
            let text = self
                .text
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if text.starts_with("#!") {
                break;
            }
            lines.push(super::strip_comment(
                text.trim_start_matches("//!").trim_start_matches("/*!"),
            ));
        }
        facts::clip_space(&lines.join(" "), 400)
    }
}

// ---- types and annotations ----

impl<'a> Skim<'a> {
    /// `int`, `a.Row<A, ? extends B>[]`, `def`
    fn a_type(&mut self) -> Bail<Written> {
        let first = self.pos;
        let mut written = self.deeper(Self::plain_type)?;
        while self.at("[") && self.is(self.pos + 1, "]") {
            self.pos += 2;
            written.array = true;
        }
        written.span = self.span(first);
        if written.array {
            written.name = None;
        }
        Ok(written)
    }

    /// A type without `[]`
    fn plain_type(&mut self) -> Bail<Written> {
        let first = self.pos;
        let mut written = Written {
            span: self.span(first),
            first,
            name: None,
            count: 0,
            open: self.any_of(first, &["def", "var"]) && !self.is(first + 1, "."),
            array: false,
        };
        if written.open || self.at("void") || is_primitive(self.text_of(first)) {
            self.pos += 1;
        } else {
            loop {
                let name = self.name()?;
                let qualifier = (name > first).then(|| self.qualifier(first, name - 2));
                self.emit(RefKind::Type, name, qualifier, NO_ARITY);
                written.name = Some(name);
                if self.at("<") {
                    written.count = self.type_arguments()?;
                }
                if !self.at(".") || !self.is_name(self.pos + 1) {
                    break;
                }
                self.pos += 1;
                written.count = 0;
            }
        }
        written.span = self.span(first);
        Ok(written)
    }

    /// `<A, ? super B>` or `<>`
    fn type_arguments(&mut self) -> Bail<u8> {
        self.expect("<")?;
        let mut count = 0usize;
        while !self.eat(">") {
            self.annotations()?;
            if self.eat("?") {
                if self.eat("extends") || self.eat("super") {
                    self.a_type()?;
                }
            } else {
                self.a_type()?;
            }
            count += 1;
            if !self.eat(",") {
                self.expect(">")?;
                break;
            }
        }
        Ok(u8::try_from(count).unwrap_or(NO_ARITY - 1))
    }

    /// `<A extends B & C, D>` of a declaration; the query takes the names for types.
    fn type_parameters(&mut self) -> Bail<()> {
        self.expect("<")?;
        loop {
            self.annotations()?;
            let name = self.name()?;
            self.emit(RefKind::Type, name, None, NO_ARITY);
            if self.eat("extends") {
                self.a_type()?;
                while self.eat("&") {
                    self.a_type()?;
                }
            }
            if !self.eat(",") {
                return self.expect(">");
            }
        }
    }

    /// Where the source goes on behind a type at `index`, if one stands there.
    /// Behind `def` comes a type or another modifier instead of a name.
    fn defines_typed(&self, index: usize) -> bool {
        if self.starts_line(index) {
            return false;
        }
        let modifies = [
            "static",
            "final",
            "public",
            "protected",
            "private",
            "synchronized",
        ];
        self.is(index, "<")
            || self.any_of(index, &modifies)
            || self.after_type(index).is_some_and(|name| {
                (self.is_name(name) || self.starts_text(name)) && !self.starts_line(name)
            })
    }

    fn after_type(&self, index: usize) -> Option<usize> {
        let mut at = index;
        if self.any_of(at, &["def", "void"]) || is_primitive(self.text_of(at)) {
            at += 1;
        } else {
            loop {
                if !self.is_name(at) {
                    return None;
                }
                at += 1;
                if self.is(at, "<") {
                    at = self.after_angles(at)?;
                }
                if !self.is(at, ".") {
                    break;
                }
                at += 1;
            }
        }
        while self.is(at, "[") && self.is(at + 1, "]") {
            at += 2;
        }
        Some(at)
    }

    /// Where the source goes on behind the `>` that closes the `<` at `index`, when what stands
    /// between them can be types.
    fn after_angles(&self, index: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut at = index;
        loop {
            match self.text_of(at) {
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                "." | "," | "?" | "&" | "[" | "]" | "extends" | "super" => {}
                text if self.is_name(at) || is_primitive(text) => {}
                _ => return None,
            }
            at += 1;
        }
    }

    /// A type can start with a small letter only when it is a basic one or its form tells.
    fn names_type(&self, index: usize, after: usize) -> bool {
        let last = after.saturating_sub(1);
        self.any_of(index, &["def", "void"])
            || is_primitive(self.text_of(index))
            || self.any_of(last, &[">", "]"])
            || self.is_upper(last)
    }

    fn annotations(&mut self) -> Bail<bool> {
        let start = self.pos;
        while self.at("@") && !self.is(self.pos + 1, "interface") {
            self.annotation()?;
        }
        Ok(self.pos > start)
    }

    /// `@Row`, `@a.Row(id = 1, names = ["a"])`
    fn annotation(&mut self) -> Bail<()> {
        self.expect("@")?;
        let name = self.name()?;
        let mut plain = true;
        while self.at(".") && self.is_name(self.pos + 1) {
            self.pos += 2;
            plain = false;
        }
        if plain {
            self.emit(RefKind::Type, name, None, NO_ARITY);
        }
        if !self.at("(") || self.starts_line(self.pos) {
            return Ok(());
        }
        self.pos += 1;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                if skim.is_word(skim.pos) && skim.is(skim.pos + 1, "=") {
                    skim.pos += 2;
                }
                skim.annotation_value()?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    fn annotation_value(&mut self) -> Bail<()> {
        if self.at("@") {
            return self.deeper(Self::annotation);
        }
        if self.at("[") && self.is(self.pos + 1, "@") {
            self.pos += 1;
            while !self.eat("]") {
                self.annotation_value()?;
                if !self.eat(",") {
                    return self.expect("]");
                }
            }
            return Ok(());
        }
        self.expression(false).map(|_| ())
    }

    /// `@Row private static final`
    fn modifiers(&mut self) -> Bail<Modifiers> {
        let mut found = Modifiers::default();
        loop {
            let next = self.pos + 1;
            if self.annotations()? {
                found.any = true;
                continue;
            }
            match self.text_of(self.pos) {
                // `def Row row`, `def <T> T load()`, `def static open()`
                "def" if self.defines_typed(next) => {}
                "static" => found.shared = true,
                "final" => found.fixed = true,
                "synchronized" if self.is(next, "(") => return Ok(found),
                "default" if self.any_of(next, &[":", "->"]) => return Ok(found),
                "public" | "protected" | "private" | "abstract" | "strictfp" | "synchronized"
                | "native" | "transient" | "volatile" | "default" => {}
                "sealed" if self.is_word(next) => {}
                "non" if self.is(next, "-") && self.is(next + 1, "sealed") => self.pos += 2,
                _ => return Ok(found),
            }
            found.any = true;
            self.pos += 1;
        }
    }
}

// ---- declarations ----

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        self.statements()?;
        (self.pos >= self.sig.len()).then_some(()).ok_or(())
    }

    fn package(&mut self) -> Bail<()> {
        self.pos += 1;
        let start = self.pos;
        self.dotted_name()?;
        if self.package.is_none() {
            self.package = Some(engine::unquote(self.source(self.span(start))).to_owned());
        }
        Ok(())
    }

    fn dotted_name(&mut self) -> Bail<()> {
        self.name()?;
        while self.at(".") && self.is_word(self.pos + 1) {
            self.pos += 2;
        }
        Ok(())
    }

    /// `import static a.B.*`, `import a.B as C`; `start` is at its annotations.
    fn import(&mut self, start: usize) -> Bail<()> {
        let word = self.pos;
        self.pos += 1;
        self.eat("static");
        self.dotted_name()?;
        if self.eat(".") {
            self.expect("*")?;
        }
        if self.eat("as") {
            self.name()?;
        }
        if self.sig[self.pos - 1] - self.sig[word] >= self.pos - word {
            // The engine reads the words of a comment as names.
            super::beyond_grammar();
        }
        let mut text = String::new();
        for index in word..self.pos {
            if index > word && !self.glued(index) {
                text.push(' ');
            }
            text.push_str(self.text_of(index));
        }
        let line = self.line_at(self.byte_of(start));
        let found = match self.hooks.expand_import {
            ImportExpansion::Text(expand) => expand(&text, line, false),
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            ImportExpansion::Tree(_) => return Err(()),
        };
        self.imports.extend(found);
        Ok(())
    }

    /// The keyword of a type stands at `index`.
    fn starts_type_declaration(&self, index: usize) -> bool {
        let next = index + 1;
        match self.text_of(index) {
            "class" | "interface" | "enum" => self.is_name(next),
            "@" => self.is(next, "interface"),
            "trait" => {
                self.is_name(next) && self.any_of(next + 1, &["{", "<", "extends", "implements"])
            }
            "record" => {
                self.is_name(next) && self.any_of(next + 1, &["(", "<"]) && {
                    let list = if self.is(next + 1, "<") {
                        self.after_angles(next + 1).unwrap_or(next)
                    } else {
                        next + 1
                    };
                    self.is(list, "(") && self.any_of(self.after(list), &["{", "implements"])
                }
            }
            _ => false,
        }
    }

    /// A class, interface, trait, enum, record or annotation from its keyword on.
    fn type_declaration(&mut self, start: usize) -> Bail<()> {
        let word = self.text_of(self.pos);
        self.pos += if word == "@" { 2 } else { 1 };
        let name = self.name()?;
        if self.at("<") {
            self.type_parameters()?;
        }
        if word == "record" {
            self.parameters()?;
        }
        if self.eat("extends") {
            loop {
                let written = self.a_type()?;
                self.supertype(RefKind::Inherit, written, word == "interface");
                if word != "interface" || !self.eat(",") {
                    break;
                }
            }
        }
        if self.eat("implements") {
            loop {
                let written = self.a_type()?;
                self.supertype(RefKind::Implement, written, false);
                if !self.eat(",") {
                    break;
                }
            }
        }
        if self.eat("permits") {
            self.a_type()?;
            while self.eat(",") {
                self.a_type()?;
            }
        }
        let body = self.pos;
        let (kind, place) = match word {
            "interface" => (SymKind::Iface, Place::Interface),
            "@" => (SymKind::Iface, Place::Annotation),
            "trait" => (SymKind::Trait, Place::Type),
            "enum" => (SymKind::Enum, Place::Type),
            _ => (SymKind::Class, Place::Type),
        };
        self.type_body(place, word == "enum")?;
        self.define(start, name, kind, Some(body));
        Ok(())
    }

    /// The query lists `a.Row` as a class or interface that is extended or implemented, but
    /// neither `a.Row<A>` behind `extends` nor any `a.Row` of an interface (`plain`).
    fn supertype(&mut self, kind: RefKind, written: Written, plain: bool) {
        let Some(name) = written.name else { return };
        let scoped = name > written.first && !self.is(written.first + 1, "<");
        let listed = if scoped {
            !plain && (kind == RefKind::Implement || written.count == 0)
        } else {
            name == written.first
        };
        if listed {
            let qualifier = scoped.then(|| self.qualifier(written.first, name - 2));
            self.emit(kind, name, qualifier, written.count);
        }
    }

    fn type_body(&mut self, place: Place, constants: bool) -> Bail<()> {
        self.expect("{")?;
        self.types += 1;
        let read = self.deeper(|skim| {
            skim.with_lines(true, |skim| {
                if constants {
                    skim.constants()?;
                }
                while !skim.eat("}") {
                    if skim.at(";") {
                        skim.empty_statement(true);
                        continue;
                    }
                    skim.member(place)?;
                }
                Ok(())
            })
        });
        self.types -= 1;
        read
    }

    /// `SMALL(1), @Old BIG { .. };`
    fn constants(&mut self) -> Bail<()> {
        while !self.any_of(self.pos, &[";", "}"]) {
            let start = self.pos;
            self.annotations()?;
            let name = self.name()?;
            if self.at("(") {
                self.items()?;
            }
            let body = self.at("{").then_some(self.pos);
            if body.is_some() {
                self.type_body(Place::Anonymous, false)?;
            }
            self.define(start, name, SymKind::Const, body);
            if !self.eat(",") {
                break;
            }
        }
        (self.any_of(self.pos, &[";", "}"]) || self.starts_line(self.pos))
            .then_some(())
            .ok_or(())
    }

    fn member(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        if self.at("{") || self.at("static") && self.is(self.pos + 1, "{") {
            self.eat("static");
            return self.block();
        }
        let modifiers = self.modifiers()?;
        if self.starts_type_declaration(self.pos) {
            return self.type_declaration(start);
        }
        if self.at("<") {
            self.type_parameters()?;
        }
        if self.is_name(self.pos) && self.is(self.pos + 1, "{") {
            // The short constructor of a record, which the query does not list.
            self.pos += 1;
            return self.block();
        }
        let next = self.pos + 1;
        let named =
            self.is(next, "(") || modifiers.any && self.is_name(self.pos) && self.ends_name(next);
        let written = if named { None } else { Some(self.a_type()?) };
        if self.is(self.pos + 1, "(") {
            return self.method(start, place, written);
        }
        self.variables(start, place, modifiers, written)?;
        self.ends_member()
    }

    /// What stands behind the name of a variable.
    fn ends_name(&self, index: usize) -> bool {
        self.any_of(index, &["=", ";", ",", "}", ""]) || self.starts_line(index)
    }

    fn ends_member(&self) -> Bail<()> {
        (self.is(self.pos - 1, ";") || self.at("}") || self.starts_line(self.pos))
            .then_some(())
            .ok_or(())
    }

    /// A method or constructor from its name on.
    fn method(&mut self, start: usize, place: Place, written: Option<Written>) -> Bail<()> {
        let name = self.pos;
        if self.starts_text(name) {
            self.text_parts()?;
        } else {
            self.name()?;
        }
        self.parameters()?;
        if place == Place::Annotation {
            if self.eat("default") {
                self.annotation_value()?;
            }
            self.eat(";");
            return self.ends_member();
        }
        while self.at("[") && self.is(self.pos + 1, "]") {
            self.pos += 2;
        }
        if self.eat("throws") {
            self.a_type()?;
            while self.eat(",") {
                self.a_type()?;
            }
        }
        let body = self.at("{").then_some(self.pos);
        if body.is_some() {
            self.block()?;
        } else {
            self.eat(";");
            self.ends_member()?;
        }
        let kind = if place == Place::Code {
            SymKind::Fn
        } else {
            SymKind::Method
        };
        self.define(start, name, kind, body);
        if let Some(written) = written.filter(|written| !written.open && self.is_word(name)) {
            let type_name = engine::result_type(self.path, self.source(written.span));
            self.returns.push((self.byte_of(start), type_name));
        }
        Ok(())
    }

    /// `(final Row row, int size = 1, String... names)`
    fn parameters(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                skim.parameter()?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    fn parameter(&mut self) -> Bail<()> {
        const ENDS: &[&str] = &[",", ")", "=", "->"];
        let start = self.pos;
        self.modifiers()?;
        let mut written = None;
        if !(self.is_name(self.pos) && self.any_of(self.pos + 1, ENDS)) {
            written = Some(self.a_type()?);
        }
        let variable = self.eat("...");
        let name = self.name()?;
        while self.at("[") && self.is(self.pos + 1, "]") {
            self.pos += 2;
        }
        // The query has no pattern for `Row... rows`.
        if let Some(written) = written.filter(|_| !variable) {
            self.bind(start, name, written);
        }
        if self.eat("=") {
            self.expression(false)?;
        }
        Ok(())
    }

    /// `a = 1, b` from the first name on: variables of a block or fields.
    fn variables(
        &mut self,
        start: usize,
        place: Place,
        modifiers: Modifiers,
        written: Option<Written>,
    ) -> Bail<()> {
        let mut found: Vec<(usize, Shape, usize)> = Vec::new();
        loop {
            let name = self.name()?;
            while self.at("[") && self.is(self.pos + 1, "]") {
                self.pos += 2;
            }
            let mut value = Shape::Other;
            if self.eat("=") {
                let list = self.at("{") && written.is_some_and(|written| written.array);
                if list {
                    self.array_values()?;
                } else {
                    value = self.expression(true)?;
                    self.emit_value(value);
                }
            } else if place == Place::Code
                && self.types == 0
                && written.is_some_and(|written| !written.open)
            {
                // The grammar takes `Row row` in a script for a call of `Row`.
                super::beyond_grammar();
            }
            found.push((name, value, self.pos));
            if !self.eat(",") {
                break;
            }
        }
        if found.len() > 1 {
            // The query keeps only the last name.
            super::beyond_grammar();
        }
        if place != Place::Code {
            self.eat(";");
        }
        let behind = self.pos;
        let last = found.len() - 1;
        for (index, (name, value, end)) in found.into_iter().enumerate() {
            match place {
                Place::Code => self.bind_variable(start, name, written, value),
                Place::Type | Place::Anonymous => {
                    if modifiers.shared && modifiers.fixed {
                        // Each of several constants ends at its own value.
                        let from = if index == 0 { start } else { name };
                        self.pos = if index == last { behind } else { end };
                        self.define(from, name, SymKind::Const, None);
                        self.pos = behind;
                    }
                    if let Some(written) =
                        written.filter(|written| !written.open && place == Place::Type)
                    {
                        self.fields.push(RawField {
                            position: self.byte_of(start),
                            name: self.text_of(name),
                            type_name: engine::field_type(self.path, self.source(written.span)),
                        });
                    }
                }
                Place::Interface | Place::Annotation => {}
            }
        }
        Ok(())
    }

    /// `Row row = ..` or `var row = new Row()`. What `def` holds comes from `lang::groovy`.
    fn bind_variable(&mut self, start: usize, name: usize, written: Option<Written>, value: Shape) {
        let Some(written) = written else { return };
        if !written.open {
            self.bind(start, name, written);
            return;
        }
        if !self.is(written.first, "var") {
            return;
        }
        match value {
            Shape::New(span) => self.bind_type(start, name, span),
            Shape::Call(callee) => self.bindings.push(RawBinding {
                position: self.byte_of(start),
                name: self.text_of(name),
                type_name: format!("{}()", self.text_of(callee)),
                declared: false,
            }),
            _ => {}
        }
    }

    /// `{1, {2, 3}}` of an array
    fn array_values(&mut self) -> Bail<()> {
        self.expect("{")?;
        self.enclosed(|skim| {
            while !skim.eat("}") {
                if skim.at("{") {
                    skim.deeper(Self::array_values)?;
                } else {
                    skim.expression(false)?;
                }
                if !skim.eat(",") {
                    return skim.expect("}");
                }
            }
            Ok(())
        })
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    /// Nothing more of a list of statements stands here.
    fn block_ends(&self) -> bool {
        matches!(self.text_of(self.pos), "" | "}" | "case")
            || self.at("default") && self.any_of(self.pos + 1, &[":", "->"])
            || self.is_next_part(self.pos)
    }

    /// `;` without a statement in front of it, which the grammar rejects or gives the comment of
    /// the next one.
    fn empty_statement(&mut self, ended: bool) {
        let before = self.pos.checked_sub(1);
        let comment = before.is_some_and(|before| self.sig[self.pos] > self.sig[before] + 1);
        if !ended || comment || before.is_none_or(|before| self.any_of(before, &[";", "{", "}"])) {
            super::beyond_grammar();
        }
        self.pos += 1;
    }

    fn statements(&mut self) -> Bail<()> {
        let mut ended = false;
        loop {
            while self.at(";") {
                self.empty_statement(ended);
            }
            if self.block_ends() {
                return Ok(());
            }
            let closed = self.deeper(Self::statement)?;
            ended = true;
            let separated =
                closed || self.at(";") || self.block_ends() || self.starts_line(self.pos);
            separated.then_some(()).ok_or(())?;
        }
    }

    fn block(&mut self) -> Bail<()> {
        self.expect("{")?;
        self.with_lines(true, Self::statements)?;
        self.expect("}")
    }

    /// The statement behind `if (..)`, `else` and the like.
    fn body(&mut self) -> Bail<bool> {
        if self.at(";") {
            return Ok(false);
        }
        if self.at("{") {
            return self.block().map(|()| true);
        }
        self.deeper(Self::statement)
    }

    /// `(value)`
    fn subject(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            // `if (text.contains "a")`
            skim.expression(true)?;
            skim.expect(")")
        })
    }

    /// Returns whether it ends without `;` or a line break.
    fn statement(&mut self) -> Bail<bool> {
        let start = self.pos;
        let next = start + 1;
        match self.text_of(start) {
            "{" => {
                self.expression(true)?;
                return Ok(self.is(self.pos - 1, "}"));
            }
            "if" => {
                self.pos += 1;
                self.subject()?;
                let mut closed = self.body()?;
                if self.at(";") && self.is(self.pos + 1, "else") {
                    self.pos += 1;
                }
                if self.eat("else") {
                    closed = self.body()?;
                }
                return Ok(closed);
            }
            "while" => {
                self.pos += 1;
                self.subject()?;
                return self.body();
            }
            "do" => {
                self.pos += 1;
                self.body()?;
                self.eat(";");
                self.expect("while")?;
                self.subject()?;
                return Ok(false);
            }
            "for" => {
                self.for_head()?;
                return self.body();
            }
            "switch" => {
                self.switch()?;
                return Ok(true);
            }
            "try" => return self.try_block().map(|()| true),
            "synchronized" if self.is(next, "(") => {
                self.pos += 1;
                self.subject()?;
                self.block()?;
                return Ok(true);
            }
            "return" => {
                self.pos += 1;
                if !self.starts_line(self.pos) && !self.at(";") && !self.block_ends() {
                    let value = self.expression(true)?;
                    if let Shape::Name(_) = value {
                        self.emit_value(value);
                    }
                }
                return Ok(false);
            }
            "throw" => {
                self.pos += 1;
                self.expression(true)?;
                return Ok(false);
            }
            "yield" if !self.starts_line(next) && self.starts_argument(next) => {
                self.pos += 1;
                self.expression(true)?;
                return Ok(false);
            }
            "break" | "continue" => {
                self.pos += 1;
                if self.is_name(self.pos) && !self.starts_line(self.pos) {
                    self.pos += 1;
                }
                return Ok(false);
            }
            "assert" => {
                self.pos += 1;
                self.expression(false)?;
                if self.eat(":") || self.eat(",") {
                    self.expression(false)?;
                }
                return Ok(false);
            }
            "import" => return self.import(start).map(|()| false),
            "package" => return self.package().map(|()| false),
            _ if self.is(next, ":") && self.is_name(start) => {
                self.pos += 2;
                return Ok(true);
            }
            _ => {}
        }
        if self.declaration(start)? {
            return Ok(self.is(self.pos - 1, "}"));
        }
        self.expression(true)?;
        Ok(false)
    }

    /// A type, method or variable, if one starts here.
    fn declaration(&mut self, start: usize) -> Bail<bool> {
        let modifiers = self.modifiers()?;
        if self.starts_type_declaration(self.pos) {
            self.type_declaration(start)?;
            return Ok(true);
        }
        if self.at("import") {
            self.import(start)?;
            return Ok(true);
        }
        if self.at("package") {
            self.package()?;
            return Ok(true);
        }
        if self.at("<") && modifiers.any {
            self.type_parameters()?;
        }
        let next = self.pos + 1;
        if self.at("def") && self.is(next, "(")
            || self.at("var") && self.is(next, "(") && self.is(self.after(next), "=")
        {
            self.pos += 1;
            self.many_variables(start)?;
            return Ok(true);
        }
        if self.names_method(self.pos) && modifiers.any {
            self.method(start, Place::Code, None)?;
            return Ok(true);
        }
        let open = self.at("def") || self.at("var") && self.is_word(next);
        let after = if open {
            Some(next)
        } else {
            self.after_type(self.pos)
        };
        if let Some(after) = after.filter(|&after| !self.starts_line(after)) {
            if self.names_method(after) {
                let written = self.a_type()?;
                self.method(start, Place::Code, Some(written))?;
                return Ok(true);
            }
            let named = self.is_name(after)
                && (self.ends_name(after + 1) || self.is(after + 1, "["))
                && (open || modifiers.any || self.names_type(self.pos, after));
            if named {
                let written = self.a_type()?;
                self.variables(start, Place::Code, modifiers, Some(written))?;
                return Ok(true);
            }
        }
        if modifiers.any {
            // `final a = 1`
            self.variables(start, Place::Code, modifiers, None)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `name(..) {` or `"name"(..) {` stands at `index`.
    fn names_method(&self, index: usize) -> bool {
        (self.is_name(index) || self.starts_text(index) && !self.text_of(index).ends_with("${"))
            && self.is(index + 1, "(")
            && !self.starts_line(index + 1)
            // `task load(type: Copy) { .. }` passes values.
            && !self.is(index + 3, ":")
            && !self.starts_text(index + 2)
            && self.any_of(self.after(index + 1), &["{", "throws"])
    }

    /// `(a, Row b) = make()` behind `def`
    fn many_variables(&mut self, start: usize) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            loop {
                let mut written = None;
                if !(skim.is_name(skim.pos) && skim.any_of(skim.pos + 1, &[",", ")"])) {
                    written = Some(skim.a_type()?);
                }
                let name = skim.name()?;
                if let Some(written) = written {
                    skim.bind(start, name, written);
                }
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
        })?;
        self.expect("=")?;
        self.expression(true).map(|_| ())
    }

    /// `for (Row row in rows)`, `for (int i = 0; i < 3; i++)`
    fn for_head(&mut self) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        self.expect("(")?;
        self.enclosed(|skim| {
            let mark = skim.mark();
            skim.modifiers()?;
            let mut first = skim.pos;
            // `for (int i, Row row : rows)` counts along.
            if let Some(index) = skim
                .after_type(first)
                .filter(|&index| skim.is_name(index) && skim.is(index + 1, ","))
            {
                super::beyond_grammar();
                let written = skim.a_type()?;
                skim.bind(start, index, written);
                skim.pos = index + 2;
                skim.modifiers()?;
                first = skim.pos;
            }
            let untyped = skim.is_name(first) && skim.any_of(first + 1, &["in", ":"]);
            let after = if untyped {
                Some(first)
            } else {
                skim.after_type(first)
            };
            if let Some(name) =
                after.filter(|&name| skim.is_name(name) && skim.any_of(name + 1, &["in", ":"]))
            {
                if !untyped {
                    let written = skim.a_type()?;
                    skim.bind(start, name, written);
                }
                skim.pos = name + 2;
                skim.expression(false)?;
                return skim.expect(")");
            }
            skim.back(&mark);
            let first = skim.pos;
            if !skim.at(";") && !skim.declaration(first)? {
                skim.expression(false)?;
                while skim.eat(",") {
                    skim.expression(false)?;
                }
            }
            skim.expect(";")?;
            if !skim.at(";") {
                skim.expression(false)?;
            }
            skim.expect(";")?;
            while !skim.eat(")") {
                skim.expression(false)?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// `switch (a) { case 1: b(); break; case 2 -> c(); default: d() }`
    fn switch(&mut self) -> Bail<()> {
        self.pos += 1;
        self.subject()?;
        self.expect("{")?;
        self.with_lines(true, |skim| {
            while !skim.eat("}") {
                if !skim.eat("default") {
                    skim.expect("case")?;
                    skim.arrowless = true;
                    skim.expression(false)?;
                    while skim.eat(",") {
                        skim.expression(false)?;
                    }
                    skim.arrowless = false;
                }
                if !skim.eat(":") {
                    skim.expect("->")?;
                }
                skim.statements()?;
            }
            Ok(())
        })
    }

    fn try_block(&mut self) -> Bail<()> {
        self.pos += 1;
        let mut handled = false;
        if self.eat("(") {
            self.enclosed(|skim| {
                while !skim.eat(")") {
                    let start = skim.pos;
                    if !skim.declaration(start)? {
                        skim.expression(false)?;
                    }
                    if !skim.eat(";") {
                        return skim.expect(")");
                    }
                }
                Ok(())
            })?;
            handled = true;
        }
        self.block()?;
        while self.eat("catch") {
            self.expect("(")?;
            self.enclosed(|skim| {
                skim.modifiers()?;
                if !(skim.is_name(skim.pos) && skim.is(skim.pos + 1, ")")) {
                    skim.a_type()?;
                    while skim.eat("|") {
                        skim.a_type()?;
                    }
                }
                skim.name()?;
                skim.expect(")")
            })?;
            self.block()?;
            handled = true;
        }
        if self.eat("finally") {
            self.block()?;
            handled = true;
        }
        handled.then_some(()).ok_or(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// `command`: the values of a call can stand without parentheses, `println row`.
    fn expression(&mut self, command: bool) -> Bail<Shape> {
        self.deeper(|skim| skim.one_expression(command))
    }

    fn one_expression(&mut self, command: bool) -> Bail<Shape> {
        if self.starts_function() {
            return self.function().map(|()| Shape::Other);
        }
        let mut shape = self.operation(command)?;
        if shape.is_place()
            && !self.stops()
            && let Some(length) = self.assignment()
        {
            self.pos += length;
            let value = self.expression(command)?;
            if let Shape::Name(_) = value {
                self.emit_value(value);
            }
            return Ok(Shape::Other);
        }
        if self.at("?:") {
            self.pos += 1;
            self.expression(false)?;
            shape = Shape::Other;
        } else if self.at("?") {
            self.pos += 1;
            self.expression(false)?;
            self.expect(":")?;
            self.expression(false)?;
            shape = Shape::Other;
        }
        Ok(shape)
    }

    /// `a -> ..` or `(a, b) -> ..`
    fn starts_function(&self) -> bool {
        let arrow = if self.at("(") {
            self.after(self.pos)
        } else if self.is_name(self.pos) {
            self.pos + 1
        } else {
            return false;
        };
        !self.arrowless && self.is(arrow, "->")
    }

    fn function(&mut self) -> Bail<()> {
        if self.at("(") {
            self.parameters()?;
        } else {
            self.name()?;
        }
        self.expect("->")?;
        if self.at("{") {
            return self.block();
        }
        self.expression(false).map(|_| ())
    }

    /// The number of tokens of `=`, `+=` or `>>=`.
    fn assignment(&self) -> Option<usize> {
        match self.text_of(self.pos) {
            "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "<<=" | "&=" | "|=" | "^=" | "?=" => {
                Some(1)
            }
            ">" => match self.angles() {
                (count, true) if count > 1 => Some(count + 1),
                _ => None,
            },
            _ => None,
        }
    }

    /// The `>` that stand together here, at most three, and whether `=` follows at once. The
    /// second `=` of `>==` belongs to no sign.
    fn angles(&self) -> (usize, bool) {
        let mut count = 0;
        while count < 3
            && self.is(self.pos + count, ">")
            && (count == 0 || self.glued(self.pos + count))
        {
            count += 1;
        }
        let equals = self.is(self.pos + count, "=") && self.glued(self.pos + count);
        (count, equals)
    }

    fn operator(&self) -> Option<Operator> {
        if self.stops() {
            return None;
        }
        let one = |level: u8, sign: Sign| {
            Some(Operator {
                tokens: 1,
                level,
                sign,
            })
        };
        match self.text_of(self.pos) {
            "**" => one(14, Sign::Binary),
            "*" | "/" | "%" => one(13, Sign::Binary),
            "+" | "-" => one(12, Sign::Binary),
            "<<" => one(11, Sign::Binary),
            ".." | "..<" | "<.." | "<..<" => one(11, Sign::Range),
            "<" | "<=" | "in" => one(10, Sign::Binary),
            "as" => {
                super::beyond_grammar();
                one(10, Sign::Typed)
            }
            "instanceof" => one(10, Sign::Typed),
            "==" | "!=" | "<=>" | "===" | "!==" | "=~" | "==~" => one(9, Sign::Binary),
            "&" => one(8, Sign::Binary),
            "^" => one(7, Sign::Binary),
            "|" => one(6, Sign::Binary),
            "&&" => one(5, Sign::Binary),
            "||" => one(4, Sign::Binary),
            ">" => {
                let (count, equals) = self.angles();
                if count > 1 && equals {
                    return None;
                }
                Some(Operator {
                    tokens: count + usize::from(equals),
                    level: if count > 1 { 11 } else { 10 },
                    sign: Sign::Binary,
                })
            }
            "!" if self.glued(self.pos + 1) && self.any_of(self.pos + 1, &["in", "instanceof"]) => {
                Some(Operator {
                    tokens: 2,
                    level: 10,
                    sign: if self.is(self.pos + 1, "in") {
                        Sign::Binary
                    } else {
                        Sign::Typed
                    },
                })
            }
            _ => None,
        }
    }

    /// Operands and the operators between them.
    fn operation(&mut self, command: bool) -> Bail<Shape> {
        let mut operand = self.operand(command)?;
        let mut left: Option<Operator> = None;
        loop {
            let right = self.operator();
            self.settle(operand, left, right);
            let Some(right) = right else {
                return Ok(if left.is_some() {
                    Shape::Other
                } else {
                    operand
                });
            };
            self.pos += right.tokens;
            operand = if right.sign == Sign::Typed {
                let tests = self.is(self.pos - 1, "instanceof");
                let written = self.a_type()?;
                if tests && self.is_name(self.pos) && !self.starts_line(self.pos) {
                    // `value instanceof Row row`
                    super::beyond_grammar();
                    let name = self.name()?;
                    self.bind_type(name, name, written.span);
                }
                Shape::Other
            } else {
                self.deeper(|skim| skim.operand(false))?
            };
            left = Some(right);
        }
    }

    /// The side of a binary operator is a value: of the operator that binds it stronger.
    fn settle(&mut self, operand: Shape, left: Option<Operator>, right: Option<Operator>) {
        let binds = match (left, right) {
            (Some(left), Some(right)) if right.level > left.level => Some(right),
            (Some(left), _) => Some(left),
            (None, right) => right,
        };
        let ranges = [left, right]
            .iter()
            .flatten()
            .any(|operator| operator.sign == Sign::Range);
        if let (true, Shape::Name(name) | Shape::Member { name, .. }) = (ranges, operand) {
            super::beyond_grammar_at(self.byte_of(name));
        }
        if binds.is_some_and(|operator| operator.sign == Sign::Binary) {
            self.emit_value(operand);
        }
    }

    fn operand(&mut self, command: bool) -> Bail<Shape> {
        if self.any_of(self.pos, &["-", "+", "!", "~", "++", "--"]) {
            self.pos += 1;
            let mut value = self.deeper(|skim| skim.operand(false))?;
            // `-a ** b` is `-(a ** b)`.
            while self.at("**") && !self.stops() {
                self.emit_value(value);
                self.pos += 1;
                value = self.deeper(|skim| skim.operand(false))?;
                self.emit_value(value);
            }
            return Ok(Shape::Other);
        }
        if self.casts() {
            self.pos += 1;
            self.a_type()?;
            self.expect(")")?;
            self.deeper(|skim| skim.operand(false))?;
            return Ok(Shape::Other);
        }
        let start = self.pos;
        let shape = self.primary()?;
        let shape = self.selectors(start, shape)?;
        if command {
            return self.commands(start, shape);
        }
        Ok(shape)
    }

    /// `(Row) row`, `(int) size`, but not `(row) - 1`.
    fn casts(&self) -> bool {
        let first = self.pos + 1;
        if !self.at("(") {
            return false;
        }
        let Some(close) = self.after_type(first).filter(|&close| self.is(close, ")")) else {
            return false;
        };
        let value = close + 1;
        let basic = is_primitive(self.text_of(first));
        self.names_type(first, close)
            && !self.starts_line(value)
            && (self.starts_argument(value)
                || self.any_of(value, &["(", "[", "{", "~", "!"])
                || basic && self.any_of(value, &["-", "+"]))
    }

    fn assigns_names(&self) -> bool {
        let end = self.after(self.pos);
        self.is(end, "=")
            && self.is(self.pos + 2, ",")
            && (self.pos + 1..end - 1).all(|index| self.is_word(index) || self.is(index, ","))
    }

    fn primary(&mut self) -> Bail<Shape> {
        let first = self.pos;
        match self.tok(first).kind {
            Tok::Number => self.pos += 1,
            Tok::Str | Tok::RawStr => {
                self.text_parts()?;
                let whole = self.pos == first + 1;
                return Ok(if whole {
                    Shape::Text(first)
                } else {
                    Shape::Other
                });
            }
            Tok::Word => match self.text_of(first) {
                "true" | "false" | "null" | "this" | "super" => self.pos += 1,
                "new" => return self.creation(),
                "switch" => self.switch()?,
                // `int.class`, `int[].class`
                text if is_primitive(text) || text == "void" => {
                    self.a_type()?;
                    if !self.at(".") {
                        // `[Integer, int]`: the class itself.
                        super::beyond_grammar();
                    }
                }
                _ => return self.name().map(Shape::Name),
            },
            Tok::Punct => match self.text_of(first) {
                "(" if self.assigns_names() => {
                    // `(a, b) = pair`
                    super::beyond_grammar();
                    self.pos = self.after(first);
                    return Ok(Shape::Index);
                }
                "(" => self.subject()?,
                "[" => self.list()?,
                "{" => self.closure()?,
                _ => return Err(()),
            },
            _ => return Err(()),
        }
        Ok(Shape::Other)
    }

    /// Members, calls and indexes behind a value that starts at `start`.
    fn selectors(&mut self, start: usize, shape: Shape) -> Bail<Shape> {
        let mut shape = shape;
        // Only names with dots between them, so far.
        let mut names = matches!(shape, Shape::Name(_));
        loop {
            let end = self.pos.saturating_sub(1);
            let text = self.text_of(self.pos);
            match text {
                _ if self.stops() => return Ok(shape),
                // `Map<String, Row>.of()`
                "<" if names
                    && self.is_upper(end)
                    && self
                        .after_angles(self.pos)
                        .is_some_and(|behind| self.is(behind, ".")) =>
                {
                    super::beyond_grammar();
                    self.type_arguments()?;
                }
                _ if MEMBERS.contains(&text) => {
                    self.pos += 1;
                    self.eat("@");
                    if text == "." && self.at("new") {
                        // `outer.new Inner()`
                        self.creation()?;
                        (shape, names) = (Shape::Other, false);
                        continue;
                    }
                    if self.at("<") {
                        self.type_arguments()?;
                    }
                    names &= text == ".";
                    if text == "." && self.eat("class") {
                        if names {
                            self.class_literal(start, end);
                        }
                        (shape, names) = (Shape::Other, false);
                        continue;
                    }
                    let object = match shape {
                        Shape::Name(object) => Some(object),
                        _ => None,
                    };
                    let name = self.pos;
                    if self.is_word(name) {
                        self.pos += 1;
                    } else if self.at("(") {
                        self.subject()?;
                    } else if self.at("{") {
                        self.closure()?;
                    } else {
                        self.text_parts()?;
                    }
                    shape = Shape::Member { name, object, end };
                    names &= self.is_name(name);
                    let class = object.is_some_and(|object| {
                        self.text_of(object)
                            .starts_with(|ch: char| ch.is_ascii_uppercase())
                    });
                    if class {
                        self.emit_value(shape);
                    }
                }
                ".&" | "::" => {
                    self.pos += 1;
                    if !self.eat("new") {
                        let name = self.pos;
                        if self.is_word(name) {
                            self.pos += 1;
                            let qualifier = self.qualifier(start, end);
                            self.emit(RefKind::Call, name, Some(qualifier), NO_ARITY);
                        } else {
                            self.text_parts()?;
                        }
                    }
                    (shape, names) = (Shape::Other, false);
                }
                "[" => {
                    if !self.glued(self.pos) {
                        // `rows [a]` passes a list for the grammar.
                        super::beyond_grammar();
                    }
                    self.list()?;
                    (shape, names) = (Shape::Index, false);
                }
                "?" if self.is_safe_index() => {
                    self.pos += 1;
                    self.list()?;
                    (shape, names) = (Shape::Index, false);
                }
                "(" => {
                    let items = self.items()?;
                    shape = self.called(start, shape, items)?;
                    names = false;
                }
                "{" if shape.takes_closure() && !self.starts_line(self.pos) => {
                    let items = Items {
                        count: 0,
                        text: None,
                    };
                    shape = self.called(start, shape, items)?;
                    names = false;
                }
                "++" | "--" => {
                    self.pos += 1;
                    return Ok(Shape::Other);
                }
                _ => return Ok(shape),
            }
        }
    }

    /// `rows?[0]`, but not `a ?[0] : b`.
    fn is_safe_index(&self) -> bool {
        let open = self.pos + 1;
        self.is(open, "[")
            && self.glued(self.pos)
            && self.glued(open)
            && !self.is(self.after(open), ":")
    }

    /// `a.Row.class` names a type, `row.class` asks a value for its own.
    fn class_literal(&mut self, start: usize, end: usize) {
        let typed = self.is_upper(end);
        for name in (start..=end).step_by(2) {
            if typed {
                let qualifier = (name > start).then(|| self.qualifier(start, name - 2));
                self.emit(RefKind::Type, name, qualifier, NO_ARITY);
            } else {
                super::beyond_grammar_at(self.byte_of(name));
            }
        }
    }

    /// Reads the closures behind a call and states it. Each is one more value.
    fn called(&mut self, start: usize, callee: Shape, items: Items) -> Bail<Shape> {
        let mut count = items.count;
        while self.at("{") && !self.starts_line(self.pos) {
            self.closure()?;
            if count < NO_ARITY - 1 {
                count += 1;
            }
        }
        Ok(match callee {
            Shape::Name(name) => {
                self.emit(RefKind::Call, name, None, count);
                Shape::Call(name)
            }
            Shape::Member { name, object, end } => {
                if self.is_word(name) {
                    let qualifier = self.qualifier(start, end);
                    self.emit(RefKind::Call, name, Some(qualifier), count);
                    let reads = object.is_some_and(|object| self.is(object, "System"))
                        && self.is(name, "getenv");
                    if let Some(text) = items.text.filter(|_| reads) {
                        let variable = engine::unquote(self.text_of(text));
                        self.envs.push((self.byte_of(start), variable));
                    }
                }
                Shape::Applied
            }
            _ => Shape::Applied,
        })
    }

    /// The first value of a call without parentheses can start with the token.
    fn starts_argument(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Number => true,
            Tok::Str | Tok::RawStr => self.starts_text(index),
            Tok::Word => {
                self.is_name(index)
                    || self.any_of(index, &["new", "this", "super", "true", "false", "null"])
                    || is_primitive(self.text_of(index)) && self.is(index + 1, ".")
            }
            _ => {
                self.any_of(index, &["!", "~"])
                    && self.glued(index + 1)
                    && !self.any_of(index + 1, &["in", "instanceof"])
            }
        }
    }

    /// `println row`, `compile group: 'a', name: 'b'`, `move row to 3`
    fn commands(&mut self, start: usize, shape: Shape) -> Bail<Shape> {
        let named = match shape {
            Shape::Name(_) => true,
            Shape::Member { name, .. } => self.is_word(name),
            _ => false,
        };
        if self.starts_line(self.pos) {
            return Ok(shape);
        }
        if !named {
            let next = self.pos + 1;
            let calls = self.is_name(self.pos)
                && !self.starts_line(next)
                && (self.is(next, "(") || self.starts_argument(next));
            if !calls || matches!(shape, Shape::Name(_) | Shape::Member { .. }) {
                return Ok(shape);
            }
            // `3 closeTo(2, 1)`, `(rows) load id`
            super::beyond_grammar();
            let end = self.pos - 1;
            let name = self.name()?;
            let shape = Shape::Member {
                name,
                object: None,
                end,
            };
            let shape = self.selectors(start, shape)?;
            return self.commands(start, shape);
        }
        if !self.starts_argument(self.pos) {
            return Ok(shape);
        }
        if self.types > 0 {
            // The grammar takes `println row` in a class for a declaration.
            super::beyond_grammar();
        }
        let mut shape = shape;
        loop {
            // A command that passes a call, a member or a block is something else for the grammar.
            super::beyond_grammar_at(self.byte_of(self.pos));
            if self.is_word(self.pos) {
                // `println row` declares a variable for the grammar.
                super::beyond_grammar();
            }
            let items = self.with_lines(true, |skim| skim.values(None))?;
            self.called(start, shape, items)?;
            let end = self.pos - 1;
            if self.starts_line(self.pos) || !self.is_name(self.pos) {
                return Ok(Shape::Applied);
            }
            let name = self.name()?;
            shape = Shape::Member {
                name,
                object: None,
                end,
            };
            if self.starts_line(self.pos) || !self.starts_argument(self.pos) {
                // `take 3 rows` ends with a property, `take 3 of(rows)` with a call.
                return self.selectors(start, shape);
            }
        }
    }

    /// `(1, row, *rows, size: 2)`
    fn items(&mut self) -> Bail<Items> {
        self.expect("(")?;
        self.enclosed(|skim| skim.values(Some(")")))
    }

    /// Values up to `close`, or as long as commas follow. All with a name are one map.
    fn values(&mut self, close: Option<&str>) -> Bail<Items> {
        let mut count = 0usize;
        let mut mapped = false;
        let mut spread = false;
        let mut text = None;
        loop {
            if close.is_some_and(|close| self.eat(close)) {
                break;
            }
            if self.eat_key()? {
                self.expression(false)?;
                mapped = true;
            } else {
                spread |= self.eat("*");
                let value = self.expression(false)?;
                self.emit_value(value);
                if self.eat(":") {
                    // `[[]: 1]`, any value as a key.
                    super::beyond_grammar();
                    self.expression(false)?;
                    mapped = true;
                    if self.eat(",") {
                        continue;
                    }
                    if let Some(close) = close {
                        self.expect(close)?;
                    }
                    break;
                }
                if let (Shape::Text(first), 0, false) = (value, count, mapped) {
                    text = Some(first);
                }
                count += 1;
            }
            if self.eat(",") {
                continue;
            }
            if let Some(close) = close {
                self.expect(close)?;
            }
            break;
        }
        count += usize::from(mapped);
        Ok(Items {
            count: if spread {
                NO_ARITY
            } else {
                u8::try_from(count).unwrap_or(NO_ARITY - 1)
            },
            text,
        })
    }

    /// `name:`, `"text":`, `(value):` or `*:` in front of a value
    fn eat_key(&mut self) -> Bail<bool> {
        let next = self.pos + 1;
        let kind = self.tok(self.pos).kind;
        if self.is(next, ":")
            && (matches!(kind, Tok::Word | Tok::Number | Tok::RawStr) || self.at("*"))
        {
            self.pos += 2;
            return Ok(true);
        }
        let behind = match kind {
            Tok::Str if self.starts_text(self.pos) => self.after_text(self.pos),
            Tok::Punct if self.at("(") || self.at("[") => self.after(self.pos),
            _ => return Ok(false),
        };
        if !self.is(behind, ":") {
            return Ok(false);
        }
        if kind == Tok::Str {
            self.text_parts()?;
        } else if self.at("[") {
            // `[[a, b]: c]`
            super::beyond_grammar();
            self.list()?;
        } else {
            self.subject()?;
        }
        self.expect(":")?;
        Ok(true)
    }

    /// Where the source goes on behind the text that starts at `index`.
    fn after_text(&self, index: usize) -> usize {
        let mut at = index;
        while self.tok(at).kind == Tok::Str && self.text_of(at).ends_with("${") {
            at = self.after(at) - 1;
        }
        at + 1
    }

    /// `[1, *rows]`, `[a: 1, (b): 2]`, `[:]`, or an index
    fn list(&mut self) -> Bail<()> {
        self.expect("[")?;
        self.enclosed(|skim| {
            if skim.at(":") && skim.is(skim.pos + 1, "]") {
                skim.pos += 2;
                return Ok(());
            }
            while !skim.eat("]") {
                if !skim.eat_key()? {
                    skim.eat("*");
                }
                skim.expression(false)?;
                if !skim.eat(",") {
                    return skim.expect("]");
                }
            }
            Ok(())
        })
    }

    /// `{ a, Row b = c -> .. }`
    fn closure(&mut self) -> Bail<()> {
        self.expect("{")?;
        self.with_lines(true, |skim| {
            if skim.has_parameters() {
                skim.closure_parameters();
            }
            skim.deeper(Self::statements)
        })?;
        self.expect("}")
    }

    /// An arrow follows on the first line of a closure, outside of brackets.
    fn has_parameters(&self) -> bool {
        let mut at = self.pos;
        loop {
            match self.text_of(at) {
                "->" => return true,
                "" | "}" | ";" | "case" | "default" | "return" | "if" => return false,
                "(" | "[" | "{" => at = self.after(at),
                _ if self.is_next_part(at) => return false,
                _ => at += 1,
            }
            if at > self.pos && self.starts_line(at) && !self.is(at - 1, ",") && !self.is(at, "->")
            {
                return false;
            }
        }
    }

    /// Takes nothing when the arrow belongs to a function inside: `{ x = a -> b }`.
    fn closure_parameters(&mut self) {
        let mark = self.mark();
        let read = self.enclosed(|skim| {
            while !skim.eat("->") {
                skim.parameter()?;
                if !skim.eat(",") {
                    return skim.expect("->");
                }
            }
            Ok(())
        });
        if read.is_err() {
            self.back(&mark);
        }
    }

    /// `new Row<A>(1) { .. }`, `new int[3]`, `new Row[] {a, b}`
    fn creation(&mut self) -> Bail<Shape> {
        self.pos += 1;
        self.annotations()?;
        let written = self.plain_type()?;
        if self.at("[") {
            let mut empty = false;
            while self.at("[") && !self.starts_line(self.pos) {
                empty |= self.is(self.pos + 1, "]");
                self.list()?;
            }
            let nothing = self.at("{") && self.is(self.pos + 1, "}");
            if self.at("{") && empty || nothing && !self.starts_line(self.pos) {
                self.array_values()?;
            }
            return Ok(Shape::Other);
        }
        let items = self.items()?;
        if let Some(name) = written.name.filter(|&name| name == written.first) {
            self.emit(RefKind::Call, name, None, items.count);
        }
        if self.at("{") && !self.starts_line(self.pos) {
            self.type_body(Place::Anonymous, false)?;
        }
        Ok(Shape::New(written.span))
    }

    /// One text with its `${..}` parts, whose content the grammar does not know.
    fn text_parts(&mut self) -> Bail<()> {
        self.starts_text(self.pos).then_some(()).ok_or(())?;
        loop {
            let open =
                self.tok(self.pos).kind == Tok::Str && self.text_of(self.pos).ends_with("${");
            self.pos += 1;
            if !open {
                return Ok(());
            }
            let start = self.pos;
            self.eat("->");
            self.with_lines(true, |skim| skim.deeper(Self::statements))?;
            for index in start..self.pos {
                super::beyond_grammar_at(self.byte_of(index));
                if self.tok(index).kind == Tok::Str {
                    super::beyond_grammar();
                }
            }
            self.is_next_part(self.pos).then_some(()).ok_or(())?;
        }
    }
}

// ---- the result ----

impl<'a> Skim<'a> {
    /// The strongest kind wins when several forms name the same place.
    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    /// One line up to the body, as the engine cuts it.
    fn signature(&self, def: &RawDef, kind: SymKind) -> String {
        let whole = self.text.get(def.start..def.end).unwrap_or_default();
        let raw = match def.body {
            Some(body) => self.text.get(def.start..body).unwrap_or_default(),
            None => whole.split(['{', '\n']).next().unwrap_or_default(),
        };
        let header = engine::tidy_brackets(&facts::normalize_space(raw));
        let header = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        let prefix = (self.hooks.signature_prefix)(kind, whole);
        let written = format!("{prefix}{header}");
        let compact = engine::compact_parameters(&written, self.text_of(def.name), 160);
        facts::clip(&compact, 160)
    }

    fn assemble(mut self) -> Parsed {
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let mut parents: Vec<Option<usize>> = Vec::with_capacity(defs.len());
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            parents.push(stack.last().copied());
            stack.push(index);
        }
        let scope_of = |position: usize| -> Option<u32> {
            let after = ranges.partition_point(|&(start, _)| start <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if position < ranges[candidate].1 {
                    return u32::try_from(candidate).ok();
                }
                candidate = parents[candidate]?;
            }
        };
        let context = FileContext {
            path: self.path,
            package: self.package.as_deref(),
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        for (index, def) in defs.iter().enumerate() {
            let parent = parents[index];
            let in_type = parent.is_some_and(|parent| symbols[parent].kind().is_type());
            let kind = if def.kind == SymKind::Fn && in_type {
                SymKind::Method
            } else {
                def.kind
            };
            let owner = match parent {
                Some(parent) if kind == SymKind::Method && in_type => symbols[parent].name,
                _ => Name::default(),
            };
            let name = self.text_of(def.name);
            let inherited = parent.map_or(0, |parent| symbols[parent].flags & facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name,
                text: self.text.get(def.start..def.end).unwrap_or_default(),
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|parent| (symbols[parent].kind(), symbols[parent].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            symbols.push(Symbol {
                kind: Some(kind),
                name: name.into(),
                parent: parent.and_then(|parent| u32::try_from(parent).ok()),
                owner,
                line: self.line_at(def.start),
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.signature(def, kind).into(),
                doc: def.doc.as_str().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let functions: HashSet<&str> = defs
            .iter()
            .zip(&symbols)
            .filter(|(_, symbol)| symbol.kind == Some(SymKind::Fn))
            .map(|(def, _)| self.text_of(def.name))
            .collect();
        let mut emitted = std::mem::take(&mut self.emitted);
        emitted.sort_by_key(|raw| raw.byte);
        let mut best: Vec<RawRef<'a>> = Vec::with_capacity(emitted.len());
        for raw in emitted {
            match best.last_mut() {
                Some(known) if known.byte == raw.byte => {
                    if Self::priority(raw.kind) >= Self::priority(known.kind) {
                        *known = raw;
                    }
                }
                _ => best.push(raw),
            }
        }
        let mut refs: Vec<Ref> = best
            .into_iter()
            .filter(|raw| {
                raw.qualifier.is_some()
                    || !(self.hooks.builtin)(raw.name)
                    || functions.contains(raw.name)
            })
            .map(|raw| Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope: scope_of(raw.byte),
                line: self.line_at(raw.byte),
                byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                arity: raw.arity,
            })
            .collect();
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
        let mut bindings: Vec<Binding> =
            Vec::with_capacity(self.bindings.len() + self.returns.len());
        for raw in std::mem::take(&mut self.bindings) {
            if raw.type_name.is_empty() {
                continue;
            }
            bindings.push(Binding {
                scope: scope_of(raw.position),
                name: raw.name.into(),
                type_name: raw.type_name.into(),
                line: self.line_at(raw.position),
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: raw.declared,
            });
        }
        for (position, type_name) in std::mem::take(&mut self.returns) {
            // A result without a type name stays, unlike a variable without one.
            let Some(scope) = scope_of(position) else {
                continue;
            };
            bindings.push(Binding {
                scope: Some(scope),
                name: Name::default(),
                type_name: type_name.into(),
                line: symbols[scope as usize].line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
        bindings.sort_by(|a, b| {
            (
                a.line,
                &a.name,
                &a.type_name,
                a.scope,
                a.value_byte,
                a.declared,
            )
                .cmp(&(
                    b.line,
                    &b.name,
                    &b.type_name,
                    b.scope,
                    b.value_byte,
                    b.declared,
                ))
        });
        bindings.dedup();
        let mut raw_fields = std::mem::take(&mut self.fields);
        raw_fields.sort_by_key(|field| field.position);
        let mut fields: Vec<Fields> = Vec::new();
        for field in raw_fields {
            // A constant is a definition of its own inside of its owner.
            let mut owner = scope_of(field.position);
            while let Some(inner) = owner
                && !symbols[inner as usize].kind().is_type()
            {
                owner = symbols[inner as usize].parent;
            }
            let Some(owner) = owner else { continue };
            let name = FieldName::Text(field.name.to_owned());
            match fields.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(name);
                    group.types.push(field.type_name);
                }
                None => fields.push(Fields {
                    owner,
                    names: vec![name],
                    types: vec![field.type_name],
                }),
            }
        }
        let mut envs: Vec<EnvRead> = std::mem::take(&mut self.envs)
            .into_iter()
            .filter(|(_, name)| !name.is_empty())
            .map(|(position, name)| EnvRead {
                name: name.to_owned(),
                scope: scope_of(position),
                line: self.line_at(position),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                package: self.package.take(),
                symbols,
                imports,
                refs,
                bindings,
                envs,
                fields,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-groovy"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::{Coverage, RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use crate::extract::lang::groovy::terminate_statements;
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Groovy file: grammar pack plus
    /// the SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Groovy, path, Some(source))
                .expect("Groovy pack");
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

    fn reader_parsed(path: &str, source: &[u8]) -> Option<Parsed> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Groovy, path, Some(source))
                .expect("Groovy pack");
        super::extract(path, source, false, true, &pack.hooks)
    }

    /// Both sides read the source with the `;` that the grammar needs. Ok(true) when they state
    /// the same facts. Ok(false) when the reader gives up or the grammar rejects the source, which
    /// says nothing: it knows only a small part of the language.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let source = terminate_statements(source);
        let Some(fast) = reader_parsed(path, &source) else {
            return Ok(false);
        };
        let mut engine = engine_parsed(path, &source);
        if engine.facts.coverage != Coverage::Complete {
            return Ok(false);
        }
        // `int add() { .. }` of a script is a function; the grammar has one node for it and methods.
        let mut fast = fast;
        for symbol in fast
            .facts
            .symbols
            .iter_mut()
            .chain(&mut engine.facts.symbols)
        {
            if symbol.kind == Some(SymKind::Method) && symbol.parent.is_none() {
                symbol.kind = Some(SymKind::Fn);
            }
        }
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    /// Like `check`, but only a file that the reader gives up is Ok(false).
    fn check_reading(path: &str, source: &[u8]) -> Result<bool, String> {
        let compared = check(path, source);
        let read = reader_parsed(path, source).is_some();
        compared.map(|_| read)
    }

    /// One area each, and short: the mutation test costs the square of the length. The grammar
    /// has to accept every one.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("x.groovy", ""),
        (
            "imports.groovy",
            "// Rows.\npackage a.b\n\nimport c.D\nimport static e.F.g\nimport h.*\nimport i.J as K\n\n/** A row. */\nclass Row {}\n",
        ),
        (
            "classes.groovy",
            "@A(b = C.D) abstract class Row<T extends B> extends Base<T> implements C, p.D, E<F> {\n  // Most.\n  static final int MOST = 3;\n  private String name = other;\n  a.b.C kind;\n\n  Row(int id) {\n    this.id = id;\n  }\n\n  /** Loads. */\n  @Override def load(final Row row, List<T> rows) throws I {\n    return row;\n  }\n\n  static { start(); }\n}\n",
        ),
        (
            "kinds.groovy",
            "interface I extends J, K<L> {\n  int X = 1;\n  void f();\n}\n@interface N {\n  String value() default \"x\";\n}\nenum E {\n  /** Small. */\n  A, B(c), @D F { void g() {} };\n  int h;\n}\nrecord R(int a, B b) {}\n",
        ),
        (
            "functions.groovy",
            "/* Adds. */\nint add(int a, B b) {\n  return a;\n}\n\ndef run() {\n  add(1, c);\n}\n\nstatic void main(String[] args) {\n  run();\n}\n",
        ),
        (
            "calls.groovy",
            "load(a, b.c, d: e, f: 1);\na.b(1).c(d) { e(f); };\nx = g(1) { h(it); };\nthis.i();\nnew Row(j).k();\nnew p.Q(l);\nm({ n(o); }, q);\nr.s.t(\"u\");\nv(w::x, Y.class, Z.a);\n",
        ),
        (
            "commands.groovy",
            "println row;\napply plugin: 'java';\nload 'a', b;\nrows.each { println it; };\na.b 'c', d;\n",
        ),
        (
            "locals.groovy",
            "class A {\n  void f() {\n    Row a = b;\n    def c = new Row(1);\n    var d = new Box<Row>(e);\n    var g = load(1);\n    final int h = i.j;\n    int[] k = new int[3];\n    l = m;\n    n += o;\n    p[q] = r[0];\n  }\n}\n",
        ),
        (
            "operators.groovy",
            "a = b + c * D.e - (f);\ng = !h && i.j || k == l;\nm = n ? o : p;\nq = (Row) r;\ns = t instanceof Row && u;\nv << w;\nx = y >>> z;\na = b in c;\nd++;\ne = -f ** g;\n",
        ),
        (
            "control.groovy",
            "class A {\n  void f() {\n    if (a > 0) { b(a); } else if (c) d(); else { e(); }\n    while (g) { h(); }\n    for (int i = 0; i < 3; i++) { j(i); }\n    for (Row k : l) { m(k); }\n    for (n in o) { p(n); }\n    switch (q) { case 1: r(s); break; default: t(); }\n    try { u(); } catch (E | F e) { throw new G(e); } finally { v(); }\n    assert w == x : y;\n    synchronized (z) { a(); }\n  }\n}\n",
        ),
        (
            "values.groovy",
            "a = [b, c.d];\ne = [f: g, 'h': 1];\ni = { j(k); l };\nm = 'n' + \"o\" + \"\"\"p \"q\" r\"\"\";\ns = System.getenv(\"HOME\");\nt = System.getenv('PATH');\nu = 1..3;\nreturn v;\n",
        ),
        (
            "anonymous.groovy",
            "class A {\n  B b = new B(c) {\n    int d = 1;\n    void e() { f(); }\n  };\n}\n",
        ),
        (
            "src/test/groovy/RowSpec.groovy",
            "#!/usr/bin/env groovy\n// A row.\nclass RowSpec extends Specification {\n  @Test void reads() { query(\"select id from users\"); }\n}\n",
        ),
        (
            "build.gradle",
            "apply plugin: 'java';\nversion = '1';\nrepositories.maven { url 'a'; };\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.groovy", "def f() { a = ; }\n"),
        ("x.groovy", "a(b,, c)\n"),
        ("x.groovy", "class A { def b = 1 def c = 2 }\n"),
        ("x.groovy", "class { }\n"),
        ("x.groovy", "a = 'open\n"),
        ("x.groovy", "if a { b }\n"),
        ("x.groovy", "a = (b]\n"),
        ("x.groovy", "try { a } b\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        let mut failures = Vec::new();
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => failures.push(format!("given up or rejected: {path}")),
                Err(difference) => failures.push(format!("{path}: {difference}")),
            }
        }
        for (path, source) in BAIL_FIXTURES {
            if reader_parsed(path, source.as_bytes()).is_some() {
                failures.push(format!("read, but no Groovy: {source}"));
            }
        }
        if failures.is_empty() {
            return Ok(());
        }
        Err(failures.join("\n"))
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.`$@:", check)
    }

    /// The facts of a file without their places in bytes.
    fn facts_of(parsed: &Parsed) -> Vec<String> {
        let facts = &parsed.facts;
        let symbols = facts.symbols.iter().map(|symbol| {
            let ends = (symbol.line, symbol.end_line, symbol.parent);
            format!(
                "{:?} {} {} {ends:?}",
                symbol.kind, symbol.name, symbol.signature
            )
        });
        let refs = facts.refs.iter().map(|reference| {
            let values = (reference.arity, reference.scope, reference.line);
            format!("{:?} {} {values:?}", reference.kind, reference.name)
        });
        let bindings = facts
            .bindings
            .iter()
            .map(|binding| format!("{} {} {}", binding.name, binding.type_name, binding.line));
        let imports = facts.imports.iter().map(|import| format!("{import:?}"));
        let fields = facts.fields.iter().map(|field| format!("{field:?}"));
        symbols
            .chain(refs)
            .chain(bindings)
            .chain(imports)
            .chain(fields)
            .collect()
    }

    /// Without the `;` in front of its line breaks, a source states the same facts.
    #[test]
    fn line_breaks_end_statements() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            let bare = source.replace(";\n", "\n");
            let given_up = || format!("given up: {path}");
            let with = reader_parsed(path, source.as_bytes()).ok_or_else(given_up)?;
            let without = reader_parsed(path, bare.as_bytes()).ok_or_else(given_up)?;
            assert_eq!(facts_of(&with), facts_of(&without), "{path}");
        }
        Ok(())
    }

    fn parsed(source: &str) -> Result<Parsed, String> {
        reader_parsed("a.groovy", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))
    }

    type Call = (String, Option<String>, u8);

    /// Name, qualifier and number of values of each call.
    fn calls(source: &str) -> Result<Vec<Call>, String> {
        Ok(parsed(source)?
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| {
                (
                    reference.name.to_string(),
                    reference.qualifier.map(|name| name.to_string()),
                    reference.arity,
                )
            })
            .collect())
    }

    fn call(name: &str, qualifier: Option<&str>, arity: u8) -> Call {
        (name.to_owned(), qualifier.map(str::to_owned), arity)
    }

    #[test]
    fn closures_have_parameters() -> Result<(), String> {
        let source = "rows.each { Row row, int at = 0 ->\n  load(row)\n}\nmap { a, b -> a }\n";
        assert_eq!(
            calls(source)?,
            [
                call("each", Some("rows"), 1),
                call("load", None, 1),
                call("map", None, 1)
            ]
        );
        let bindings = parsed(source)?.facts.bindings;
        let names: Vec<&str> = bindings
            .iter()
            .map(|binding| binding.type_name.as_str())
            .collect();
        assert_eq!(names, ["int", "Row"]);
        Ok(())
    }

    #[test]
    fn members_can_be_safe_spread_or_pointers() -> Result<(), String> {
        assert_eq!(
            calls("a?.b(1)\nc*.d()\ne = f.&g\nh = i ?: j(k as L)\nm?[0].n()\n")?,
            [
                call("b", Some("a"), 1),
                call("d", Some("c"), 0),
                call("g", Some("f"), u8::MAX),
                call("j", None, 1),
                call("n", Some("m?[0]"), 0)
            ]
        );
        Ok(())
    }

    /// A closure is one more value, and all values with a name are one map.
    #[test]
    fn calls_count_what_the_language_passes() -> Result<(), String> {
        assert_eq!(
            calls("a(1, b: 2, c: 3) { d }\ne 'f', g: 1\nh { }\ni(*j)\n")?,
            [
                call("a", None, 3),
                call("e", None, 2),
                call("h", None, 1),
                call("i", None, u8::MAX)
            ]
        );
        Ok(())
    }

    #[test]
    fn a_command_chain_calls_each_second_name() -> Result<(), String> {
        assert_eq!(
            calls("move row to 3\n")?,
            [call("move", None, 1), call("to", Some("move row"), 1)]
        );
        Ok(())
    }

    #[test]
    fn a_build_file_is_read() -> Result<(), String> {
        let source = "plugins {\n  id 'java'\n}\n\ntask load(type: Copy) {\n  from \"${root}/a\"\n  into dir\n}\n\ndependencies {\n  implementation 'a:b:1', { exclude group: 'c' }\n  test project(':d')\n}\n";
        let found: Vec<String> = calls(source)?.into_iter().map(|call| call.0).collect();
        assert_eq!(
            found,
            [
                "plugins",
                "id",
                "load",
                "task",
                "from",
                "into",
                "dependencies",
                "exclude",
                "implementation",
                "project",
                "test"
            ]
        );
        Ok(())
    }

    #[test]
    fn a_pipeline_is_read() -> Result<(), String> {
        let source = "@Library('a') _\npipeline {\n  agent any\n  environment { A = 'b' }\n  stages {\n    stage('c') {\n      when { branch 'd' }\n      steps {\n        sh \"\"\"e ${f(g)}\"\"\"\n        script { if (h) { i() } }\n      }\n    }\n  }\n}\n";
        let found: Vec<String> = calls(source)?.into_iter().map(|call| call.0).collect();
        for name in ["pipeline", "agent", "stage", "branch", "sh", "f", "i"] {
            assert!(found.iter().any(|found| found == name), "{name}");
        }
        Ok(())
    }

    /// A test of Spock has a text for a name; its calls belong to the class.
    #[test]
    fn a_specification_is_read() -> Result<(), String> {
        let source = "class RowSpec extends Specification {\n  def \"adds #a\"() {\n    given:\n    def row = new Row(a)\n    expect: 'more'\n    row.size() == b\n    where:\n    a | b || c\n    1 | 2 || 3\n  }\n}\n";
        let facts = parsed(source)?.facts;
        assert_eq!(facts.symbols.len(), 1);
        assert_eq!(
            calls(source)?,
            [call("Row", None, 1), call("size", Some("row"), 0)]
        );
        assert!(
            facts
                .refs
                .iter()
                .all(|reference| reference.scope == Some(0))
        );
        Ok(())
    }

    #[test]
    fn texts_between_slashes_are_no_divisions() -> Result<(), String> {
        assert_eq!(
            calls("a = b =~ /c(d)\\/${e(f)}/\ng = $/h(i)/$\nj = k(l) / 2 / m(n)\n")?,
            [call("e", None, 1), call("k", None, 1), call("m", None, 1)]
        );
        Ok(())
    }

    /// `def` is no type of a result, a field or a parameter.
    #[test]
    fn def_is_no_type() -> Result<(), String> {
        let facts = parsed("trait A {\n  def b = 1\n  def c(def d, e) { f }\n}\n")?.facts;
        assert_eq!(facts.symbols[0].kind, Some(SymKind::Trait));
        assert!(facts.bindings.is_empty());
        assert!(facts.fields.is_empty());
        Ok(())
    }

    const SPEC_ROOT: &str = ".cache/corpus-snapshots/75f9eea694e8e8c8161a9164686478f055c30eecae95516d80614df28f15fc33/source/source";

    /// Every file is read, also with the `;` that the grammar needs, and states the facts of the
    /// engine wherever the grammar takes it.
    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        let mut pending = vec![PathBuf::from(SPEC_ROOT)];
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path
                .extension()
                .is_some_and(|extension| extension == "groovy" || extension == "gradle")
            {
                files.push(path);
            }
        }
        files.sort();
        if files.is_empty() {
            return Err(format!("no Groovy corpus files under {SPEC_ROOT}"));
        }
        let mut failures = Vec::new();
        for path in &files {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            match check_reading(&display, &source) {
                Ok(true) => {}
                Ok(false) => failures.push(format!("given up: {display}")),
                Err(diff) => failures.push(format!("{display}: {diff}")),
            }
        }
        if failures.is_empty() {
            return Ok(());
        }
        Err(failures.join("\n"))
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        for extension in ["groovy", "gradle"] {
            crate::extract::fast::support::probe(extension, check_reading);
        }
    }
}
