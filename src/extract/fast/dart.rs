//! Dart without a syntax tree: a parser by recursive descent over the tokens. It states the
//! facts of the tree-sitter engine (`queries/dart.scm`) or gives up; where the grammar is wrong,
//! it follows the language. The oracle in this file proves both over fixtures, mutations and the
//! shelf corpus.

use super::dart_tokens;
use super::lexer::{Tok, Token};
use crate::domain::facts::{
    self, Binding, Coverage, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE, Ref, RefKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

/// Nesting that the reader follows before it leaves the file to the engine.
const MAX_DEPTH: usize = 200;

type Bail<T> = Result<T, ()>;

/// Extracts Dart facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let mut toks = dart_tokens::tokens(source);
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
        text,
        path,
        hooks,
        toks: &toks,
        sig,
        closers,
        pos: 0,
        line_starts,
        defs: Vec::new(),
        emitted: Vec::new(),
        bindings: Vec::new(),
        returns: Vec::new(),
        fields: Vec::new(),
        imports: Vec::new(),
        bare: false,
        questions: 0,
        depth: 0,
    };
    if skim.parse_file().is_err() {
        super::given_up(skim.tok(skim.pos).start);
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
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    sig: Vec<usize>,
    closers: Vec<usize>,
    /// The token that is read next, as an index into `sig`.
    pos: usize,
    line_starts: Vec<usize>,
    defs: Vec<RawDef>,
    /// References in reading order; `assemble` keeps the best one of each place.
    emitted: Vec<RawRef<'a>>,
    bindings: Vec<RawBinding<'a>>,
    /// Where a function starts and the type of its result.
    returns: Vec<(usize, String)>,
    fields: Vec<RawField<'a>>,
    imports: Vec<Import>,
    /// `(a) {` and `(a) =>` are no function here: behind `:` of a constructor and behind `when`.
    bare: bool,
    /// Conditions `a ? b : c` around the current place whose `:` is still to come.
    questions: usize,
    depth: usize,
}

/// Words that are never a name.
fn is_reserved(text: &str) -> bool {
    matches!(
        text,
        "assert"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "else"
            | "enum"
            | "extends"
            | "false"
            | "final"
            | "finally"
            | "for"
            | "if"
            | "in"
            | "is"
            | "new"
            | "null"
            | "rethrow"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "var"
            | "void"
            | "while"
            | "with"
    )
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Name(usize),
    /// `object.name`: the name and the last token of the object.
    Member(usize, usize),
    /// `object[index]`
    Index,
    /// `make(..)` of a plain name.
    Call(usize),
    This,
    Other,
}

impl Shape {
    /// `=`, `+=` and `++` can follow.
    fn is_place(self) -> bool {
        matches!(self, Self::Name(_) | Self::Member(..) | Self::Index)
    }
}

/// The bytes of a type.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

/// The values between two parentheses.
#[derive(Clone, Copy)]
struct Items {
    count: u8,
    /// `this` is one of them.
    this: bool,
}

/// Where a declaration stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    File,
    /// The body of a class, mixin, extension or enum.
    Body,
}

/// Words in front of a function or variable.
#[derive(Clone, Copy, Default)]
struct Modifiers {
    external: bool,
    shared: bool,
    unfinished: bool,
    covariant: bool,
    late: bool,
    fixed: bool,
    constant: bool,
    var: bool,
}

/// Where a declaration starts.
#[derive(Clone, Copy)]
struct Start {
    /// At its annotations.
    whole: usize,
    /// Behind its annotations.
    plain: usize,
}

/// The name and type of a field.
type Field = Option<(usize, Span)>;

/// Everything after an attempt that did not fit is taken back.
struct Mark {
    pos: usize,
    defs: usize,
    emitted: usize,
    bindings: usize,
    returns: usize,
    depth: usize,
}

/// What follows the name of a declared variable.
const NAME_ENDS: &[&str] = &["=", ";", ","];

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
            end: self.end_of(self.pos - 1),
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

    /// The name of a constructor behind its class: `named` or `new`, which names none.
    fn constructor_name(&mut self) -> Bail<Option<usize>> {
        if self.eat("new") {
            return Ok(None);
        }
        self.name().map(Some)
    }

    /// Where the source goes on behind the bracket that opens at `index`.
    fn after(&self, index: usize) -> usize {
        match self.closers.get(index) {
            Some(&close) if close != usize::MAX => close + 1,
            _ => self.sig.len(),
        }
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
                "(" => {
                    at = self.after(at);
                    continue;
                }
                "." | "," | "?" | "@" | "void" | "extends" | "in" => {}
                _ if self.is_name(at) => {}
                _ => return None,
            }
            at += 1;
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            defs: self.defs.len(),
            emitted: self.emitted.len(),
            bindings: self.bindings.len(),
            returns: self.returns.len(),
            depth: self.depth,
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.defs.truncate(mark.defs);
        self.emitted.truncate(mark.emitted);
        self.bindings.truncate(mark.bindings);
        self.returns.truncate(mark.returns);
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

    /// Reads what stands in brackets, where nothing of the expression around it is open.
    fn enclosed<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let bare = std::mem::replace(&mut self.bare, false);
        let questions = std::mem::replace(&mut self.questions, 0);
        let result = read(self);
        self.bare = bare;
        self.questions = questions;
        result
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

    fn emit_call(&mut self, index: usize, qualifier: Option<String>, items: Items) {
        if items.this {
            // `this` is no node of its own in the tree, so the engine does not count it.
            super::beyond_grammar_at(self.byte_of(index));
        }
        self.emit(RefKind::Call, index, qualifier, items.count);
    }

    /// Adds the definition from the token at `start` to the last one read. `doc` is the token that
    /// its comment stands in front of.
    fn define(
        &mut self,
        start: usize,
        doc: usize,
        name: usize,
        kind: SymKind,
        body: Option<usize>,
    ) {
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end_of(self.pos - 1),
            name,
            kind,
            body: body.map(|body| self.byte_of(body)),
            doc: self.doc_for(doc),
        });
    }

    fn bind(&mut self, start: usize, name: usize, span: Span) {
        let type_name = engine::declared_type(self.path, self.source(span))
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned());
        self.bindings.push(RawBinding {
            position: self.byte_of(start),
            name: self.text_of(name),
            type_name,
            declared: true,
        });
    }

    /// `Row row = ..`: a call says what the name holds, before the written type does.
    fn bind_value(&mut self, start: usize, name: usize, typed: Option<Span>, value: Option<Shape>) {
        if let Some(Shape::Call(callee)) = value {
            let callee = self.text_of(callee);
            let first = callee.as_bytes().first().copied().unwrap_or_default();
            let class = first.is_ascii_uppercase();
            if class || first.is_ascii_lowercase() || first == b'_' {
                self.bindings.push(RawBinding {
                    position: self.byte_of(start),
                    name: self.text_of(name),
                    type_name: if class {
                        engine::type_name(callee)
                    } else {
                        format!("{callee}()")
                    },
                    declared: class,
                });
                return;
            }
        }
        if let Some(span) = typed {
            self.bind(start, name, span);
        }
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

// ---- types, annotations and parameters ----

impl<'a> Skim<'a> {
    /// `a.Row<int>?`, `(int, {Row row})`, `void Function(int size)?`
    fn a_type(&mut self) -> Bail<Span> {
        let start = self.pos;
        self.deeper(Self::bare_type)?;
        if !self.is(self.pos - 1, "void") {
            self.eat("?");
        }
        Ok(self.span(start))
    }

    /// A type that holds a value.
    fn value_type(&mut self) -> Bail<Span> {
        let start = self.pos;
        self.a_type()?;
        // `void Function()` is one, `void` alone is not.
        if self.pos == start + 1 && self.is(start, "void") {
            return Err(());
        }
        Ok(self.span(start))
    }

    /// A type without its last `?`.
    fn bare_type(&mut self) -> Bail<()> {
        if self.at("(") {
            self.record_type()?;
        } else if self.at("Function") {
            // Without a result: the loop below reads its parameters.
            if !self.any_of(self.pos + 1, &["(", "<"]) {
                self.pos += 1;
            }
        } else if !self.eat("void") {
            self.type_name()?;
        }
        loop {
            let tail = self.pos + usize::from(self.at("?"));
            if !self.is(tail, "Function") || !self.any_of(tail + 1, &["(", "<"]) {
                return Ok(());
            }
            self.pos = tail + 1;
            if self.at("<") {
                self.type_parameters()?;
            }
            self.parameter_types()?;
        }
    }

    /// `Row`, `a.Row<int>`: its first name and the number of its arguments.
    fn type_name(&mut self) -> Bail<(usize, u8)> {
        let first = self.name()?;
        self.emit(RefKind::Type, first, None, NO_ARITY);
        if self.at(".") && self.is_name(self.pos + 1) {
            let upper = |index: usize| self.text_of(index).starts_with(char::is_uppercase);
            if upper(first) && !upper(self.pos + 1) {
                // `const Row.named()`: a constructor, which the grammar can take for a type.
                super::beyond_grammar_at(self.byte_of(self.pos + 1));
            } else {
                self.emit(RefKind::Type, self.pos + 1, None, NO_ARITY);
            }
            self.pos += 2;
        }
        let count = if self.at("<") {
            self.type_arguments()?
        } else {
            0
        };
        Ok((first, count))
    }

    fn type_arguments(&mut self) -> Bail<u8> {
        self.expect("<")?;
        let mut count = 0usize;
        loop {
            self.a_type()?;
            count += 1;
            if !self.eat(",") {
                self.expect(">")?;
                return Ok(u8::try_from(count).unwrap_or(NO_ARITY - 1));
            }
        }
    }

    /// `<T extends Row, out R>` of a declaration.
    fn type_parameters(&mut self) -> Bail<()> {
        self.expect("<")?;
        loop {
            self.metadata()?;
            if self.at("in")
                || self.any_of(self.pos, &["out", "inout"]) && self.is_name(self.pos + 1)
            {
                self.pos += 1;
            }
            self.name()?;
            if self.eat("extends") {
                self.value_type()?;
            }
            if !self.eat(",") {
                return self.expect(">");
            }
        }
    }

    /// `(int, String name, {Row row})`
    fn record_type(&mut self) -> Bail<()> {
        self.expect("(")?;
        while !self.eat(")") {
            if self.eat("{") {
                self.named_types()?;
                return self.expect(")");
            }
            self.metadata()?;
            self.a_type()?;
            if self.is_name(self.pos) {
                self.pos += 1;
            }
            if !self.eat(",") {
                return self.expect(")");
            }
        }
        Ok(())
    }

    /// `required int size, Row row}`
    fn named_types(&mut self) -> Bail<()> {
        loop {
            self.metadata()?;
            // `{required size}` has a type of this name.
            if self.at("required")
                && !(self.is_name(self.pos + 1) && self.any_of(self.pos + 2, &[",", "}"]))
            {
                self.pos += 1;
            }
            self.a_type()?;
            self.name()?;
            let more = self.eat(",");
            if self.eat("}") {
                return Ok(());
            }
            more.then_some(()).ok_or(())?;
        }
    }

    /// The parameters of a function type.
    fn parameter_types(&mut self) -> Bail<()> {
        self.expect("(")?;
        while !self.eat(")") {
            if self.eat("{") {
                self.named_types()?;
                return self.expect(")");
            }
            let optional = self.eat("[");
            loop {
                self.metadata()?;
                self.a_type()?;
                if self.is_name(self.pos) {
                    self.pos += 1;
                }
                let more = self.eat(",");
                if !optional {
                    if !more {
                        return self.expect(")");
                    }
                    break;
                }
                if self.eat("]") {
                    return self.expect(")");
                }
                more.then_some(()).ok_or(())?;
            }
        }
        Ok(())
    }

    /// `@override @JsonKey(name: 'id')`
    fn metadata(&mut self) -> Bail<()> {
        while self.eat("@") {
            self.name()?;
            for _ in 0..2 {
                if self.at(".") {
                    self.pos += 1;
                    self.constructor_name()?;
                }
            }
            let typed = self.at("<");
            if typed {
                self.type_arguments()?;
                if self.eat(".") {
                    self.constructor_name()?;
                }
            }
            // `@mark (int, int) pair()`: behind a gap starts a type.
            if self.at("(") && self.glued(self.pos) {
                self.items(false)?;
            } else if typed {
                return Err(());
            }
        }
        Ok(())
    }

    /// `(int a, [Row? b, int c = 1])`
    fn formal_parameters(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                if skim.any_of(skim.pos, &["[", "{"]) {
                    skim.optional_parameters()?;
                    return skim.expect(")");
                }
                skim.parameter(false)?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// `[int a = 1]` or `{required int a, Row? b}`
    fn optional_parameters(&mut self) -> Bail<()> {
        let named = self.at("{");
        let close = if named { "}" } else { "]" };
        self.pos += 1;
        loop {
            self.parameter(named)?;
            if self.eat("=") || named && self.eat(":") {
                self.expression()?;
            }
            let more = self.eat(",");
            if self.eat(close) {
                return Ok(());
            }
            more.then_some(()).ok_or(())?;
        }
    }

    /// One parameter without its default value. It starts behind `required`.
    fn parameter(&mut self, named: bool) -> Bail<()> {
        let mut start = self.pos;
        if self.at("@") && self.is(self.pos + 1, "required") {
            // The grammar takes the word for the keyword.
            super::beyond_grammar();
        }
        self.metadata()?;
        if named && self.at("required") && !self.names_parameter(self.pos) {
            self.pos += 1;
            start = self.pos;
            self.metadata()?;
        }
        if self.at("covariant") && !self.names_parameter(self.pos) {
            self.pos += 1;
        }
        if !self.eat("final") {
            self.eat("var");
        }
        let typed = if self.names_parameter(self.pos) || self.any_of(self.pos, &["this", "super"]) {
            None
        } else {
            Some(self.a_type()?)
        };
        if self.eat("this") || self.eat("super") {
            self.expect(".")?;
            self.name()?;
        } else {
            let name = self.name()?;
            if let Some(span) = typed {
                self.bind(start, name, span);
            }
        }
        // `int compare(Row a, Row b)` as a parameter.
        if self.at("<") {
            self.type_parameters()?;
            self.at("(").then_some(()).ok_or(())?;
        }
        if self.at("(") {
            self.formal_parameters()?;
            self.eat("?");
        }
        Ok(())
    }

    /// The word at `index` is the name of a parameter and no type or modifier in front of it.
    fn names_parameter(&self, index: usize) -> bool {
        if !self.is_name(index) {
            return false;
        }
        let next = index + 1;
        match self.text_of(next) {
            "," | ")" | "]" | "}" | "=" | ":" => true,
            "(" => {
                let after = self.after(next);
                !self.is(index, "Function")
                    && !self.is_name(after + usize::from(self.is(after, "?")))
                    && !self.any_of(after, &["this", "super"])
            }
            "<" => {
                !self.is(index, "Function")
                    && self
                        .after_angles(next)
                        .is_some_and(|after| self.is(after, "("))
            }
            _ => false,
        }
    }
}

// ---- files and types ----

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        let mut last = 0;
        while self.pos < self.sig.len() {
            let start = self.pos;
            let mark = self.mark();
            self.metadata()?;
            let Some(order) = self.directive_order() else {
                self.back(&mark);
                break;
            };
            if order < last || order == 1 && last == 1 {
                return Err(());
            }
            last = order;
            self.directive(start)?;
        }
        if self.at("part") && self.is(self.pos + 1, "of") {
            return Err(());
        }
        while self.pos < self.sig.len() {
            self.declaration()?;
        }
        Ok(())
    }

    /// `library`, `import` and `export`, `part` and `part of` stand in this order.
    fn directive_order(&self) -> Option<u8> {
        let next = self.pos + 1;
        match self.text_of(self.pos) {
            "library"
                if self.any_of(next, &[";", "augment"])
                    || self.is_name(next) && self.any_of(next + 1, &[".", ";"]) =>
            {
                Some(1)
            }
            "import" | "export" if self.starts_text(next) => Some(2),
            "part" if self.starts_text(next) => Some(3),
            "part"
                if self.is(next, "of")
                    && !self.is(next + 1, "=")
                    && (self.starts_text(next + 1)
                        || self.is_name(next + 1) && self.any_of(next + 2, &[".", ";"])) =>
            {
                Some(4)
            }
            _ => None,
        }
    }

    fn directive(&mut self, start: usize) -> Bail<()> {
        let word = self.text_of(self.pos);
        self.pos += 1;
        if word == "library" {
            if self.eat("augment") {
                self.strings()?;
            } else if !self.at(";") {
                self.dotted_name()?;
            }
            return self.expect(";");
        }
        if self.eat("of") && !self.starts_text(self.pos) {
            self.dotted_name()?;
            return self.expect(";");
        }
        let of = word == "part" && self.is(self.pos - 1, "of");
        let address = self.pos;
        self.strings()?;
        let spec = engine::unquote(self.source(self.span(address)));
        let mut alias = None;
        if word != "part" {
            let chosen = self.at("if");
            while self.eat("if") {
                self.expect("(")?;
                self.dotted_name()?;
                if self.eat("==") {
                    self.strings()?;
                }
                self.expect(")")?;
                self.strings()?;
            }
            if word == "import" {
                let deferred = self.eat("deferred");
                if deferred && !chosen {
                    // The query does not reach the form that the grammar has for it.
                    super::beyond_grammar();
                }
                if self.eat("as") {
                    alias = Some(self.name()?);
                } else if deferred {
                    return Err(());
                }
            }
            while self.eat("show") || self.eat("hide") {
                self.name()?;
                while self.eat(",") {
                    self.name()?;
                }
            }
        }
        self.imports.push(Import {
            spec: spec.into(),
            alias: alias.map(|alias| self.text_of(alias).into()),
            names: Vec::new(),
            line: self.line_at(self.byte_of(start)),
            reexport: word != "import" && !of,
            type_only: false,
        });
        self.expect(";")
    }

    fn dotted_name(&mut self) -> Bail<()> {
        self.name()?;
        while self.eat(".") {
            self.name()?;
        }
        Ok(())
    }

    fn declaration(&mut self) -> Bail<()> {
        let start = self.pos;
        let mark = self.mark();
        self.metadata()?;
        let augmented = self.at("augment") && self.is_word(self.pos + 1);
        self.pos += usize::from(augmented);
        let next = self.pos + 1;
        match self.text_of(self.pos) {
            "enum" => self.enumeration(start),
            "typedef" if self.is_word(next) || self.is(next, "(") => self.alias(start),
            "extension"
                if self.is(next, "type")
                    && (self.is(next + 1, "const")
                        || self.is_name(next + 1) && !self.is(next + 1, "on")) =>
            {
                self.pos += 2;
                self.extension_type(start)
            }
            "extension"
                if (self.is_name(next) || self.is(next, "<"))
                    && !self.any_of(next + 1, &["=", ";", ","]) =>
            {
                self.extension(start, augmented)
            }
            _ if self.at_class() => self.class(start),
            _ if self.at_mixin() => self.mixin(start),
            _ => {
                self.back(&mark);
                self.member(Place::File).map(|_| ())
            }
        }
    }

    /// `abstract interface class`
    fn at_class(&self) -> bool {
        const MODIFIERS: &[&str] = &[
            "abstract",
            "base",
            "final",
            "inline",
            "interface",
            "mixin",
            "sealed",
        ];
        let mut index = self.pos;
        while self.any_of(index, MODIFIERS) {
            index += 1;
        }
        self.is(index, "class")
    }

    fn at_mixin(&self) -> bool {
        let word = self.pos + usize::from(self.at("base"));
        self.is(word, "mixin")
            && self.is_name(word + 1)
            && self.any_of(word + 2, &["{", "<", "on", "implements", ";"])
    }

    fn class(&mut self, start: usize) -> Bail<()> {
        while !self.eat("class") {
            self.pos += 1;
        }
        let constant = self.eat("const");
        let name = self.name()?;
        if self.at("<") {
            self.type_parameters()?;
        }
        if !constant && self.eat("=") {
            // `class Row = Base with Face;` is no class of the query.
            self.value_type()?;
            self.at("with").then_some(()).ok_or(())?;
            self.supertypes("with")?;
            self.supertypes("implements")?;
            return self.expect(";");
        }
        self.primary_constructor(constant)?;
        if self.eat("extends") {
            self.supertype(RefKind::Inherit)?;
        }
        self.supertypes("with")?;
        self.supertypes("implements")?;
        let body = self.type_body(true)?;
        self.define(start, start, name, SymKind::Class, body);
        Ok(())
    }

    /// `.named(this.id, final int size)` behind the name of a class.
    fn primary_constructor(&mut self, required: bool) -> Bail<()> {
        let named = self.eat(".");
        if named {
            self.constructor_name()?;
        }
        if self.at("(") {
            return self.formal_parameters();
        }
        (!named && !required).then_some(()).ok_or(())
    }

    /// `with A, B<int>` or `implements A`, when it stands here.
    fn supertypes(&mut self, word: &str) -> Bail<()> {
        if self.eat(word) {
            self.supertype(RefKind::Implement)?;
            while self.eat(",") {
                self.supertype(RefKind::Implement)?;
            }
        }
        Ok(())
    }

    fn supertype(&mut self, kind: RefKind) -> Bail<()> {
        if self.is_name(self.pos) && !self.at("Function") {
            let (first, count) = self.type_name()?;
            self.emit(kind, first, None, count);
            return Ok(());
        }
        self.value_type().map(|_| ())
    }

    /// The body of a type, or `;` for none.
    fn type_body(&mut self, fields: bool) -> Bail<Option<usize>> {
        let body = self.pos;
        if self.eat(";") {
            return Ok(None);
        }
        self.expect("{")?;
        self.members(body, fields)?;
        Ok(Some(body))
    }

    /// Members up to the closing brace. The query keeps the last typed field of a class body; the
    /// others come from `dart_values`.
    fn members(&mut self, body: usize, fields: bool) -> Bail<()> {
        let mut last: Field = None;
        self.enclosed(|skim| {
            while !skim.eat("}") {
                last = skim.member(Place::Body)?.or(last);
            }
            Ok(())
        })?;
        if let Some((name, span)) = last.filter(|_| fields) {
            self.fields.push(RawField {
                position: self.byte_of(body),
                name: self.text_of(name),
                type_name: engine::field_type(self.path, self.source(span)),
            });
        }
        Ok(())
    }

    fn mixin(&mut self, start: usize) -> Bail<()> {
        self.eat("base");
        self.expect("mixin")?;
        let name = self.name()?;
        if self.at("<") {
            self.type_parameters()?;
        }
        if self.eat("on") {
            self.value_type()?;
            while self.eat(",") {
                self.value_type()?;
            }
        }
        self.supertypes("implements")?;
        let body = self.type_body(true)?;
        self.define(start, start, name, SymKind::Trait, body);
        Ok(())
    }

    fn extension(&mut self, start: usize, augmented: bool) -> Bail<()> {
        self.pos += 1;
        let unnamed = self.at("<") || self.at("on") && !self.any_of(self.pos + 1, &["on", "<"]);
        let name = if unnamed { None } else { Some(self.name()?) };
        if self.at("<") {
            self.type_parameters()?;
        }
        if self.eat("on") {
            self.a_type()?;
        } else if !augmented {
            return Err(());
        }
        let body = self.type_body(false)?;
        if let Some(name) = name {
            self.define(start, start, name, SymKind::Class, body);
        }
        Ok(())
    }

    /// `extension type Id<T>.named(int value) implements int { .. }`
    fn extension_type(&mut self, start: usize) -> Bail<()> {
        self.eat("const");
        let name = self.name()?;
        if self.at("<") {
            self.type_parameters()?;
        }
        if self.eat(".") {
            self.constructor_name()?;
        }
        self.expect("(")?;
        if self.any_of(self.pos, &["[", "{"]) {
            self.enclosed(Self::optional_parameters)?;
        } else {
            self.metadata()?;
            self.eat("final");
            if !self.names_parameter(self.pos) {
                self.a_type()?;
            }
            self.name()?;
            self.eat(",");
        }
        self.expect(")")?;
        self.supertypes("implements")?;
        let body = self.type_body(true)?;
        self.define(start, start, name, SymKind::Class, body);
        Ok(())
    }

    fn enumeration(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        let constant = self.eat("const");
        let name = self.name()?;
        if self.at("<") {
            self.type_parameters()?;
        }
        self.primary_constructor(constant)?;
        self.supertypes("with")?;
        self.supertypes("implements")?;
        let mut body = None;
        if !self.eat(";") {
            body = Some(self.pos);
            self.expect("{")?;
            self.enum_entries()?;
            if self.eat(";") {
                self.members(self.pos, false)?;
            } else {
                self.expect("}")?;
            }
        }
        self.define(start, start, name, SymKind::Enum, body);
        Ok(())
    }

    /// `small(1), @old big<int>.of(2),`
    fn enum_entries(&mut self) -> Bail<()> {
        while !self.any_of(self.pos, &[";", "}"]) {
            let start = self.pos;
            self.metadata()?;
            let name = self.name()?;
            let typed = self.at("<");
            if typed {
                self.type_arguments()?;
            }
            let named = self.eat(".");
            if named {
                self.constructor_name()?;
            }
            if typed || named || self.at("(") {
                self.items(true)?;
            }
            self.define(start, start, name, SymKind::Const, None);
            if !self.eat(",") {
                return Ok(());
            }
        }
        Ok(())
    }

    /// `typedef Load<T> = T Function(int id);` or `typedef int Compare(Row a, Row b);`
    fn alias(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        let next = self.pos + 1;
        let after = if self.is(next, "<") {
            self.after_angles(next)
        } else {
            Some(next)
        };
        let named = self.is_name(self.pos)
            && after.is_some_and(|after| self.any_of(after, &["=", "("]))
            && !self.at("Function");
        if !named {
            self.a_type()?;
        }
        let name = self.name()?;
        if self.at("<") {
            self.type_parameters()?;
        }
        if named && self.eat("=") {
            self.a_type()?;
        } else {
            self.formal_parameters()?;
        }
        self.expect(";")?;
        self.define(start, start, name, SymKind::Alias, None);
        Ok(())
    }
}

// ---- functions, constructors and variables ----

impl<'a> Skim<'a> {
    /// A word in front of a declaration that can also be a name: more of the declaration follows.
    fn modifies(&self, index: usize) -> bool {
        let next = index + 1;
        self.is_word(next) && !self.any_of(next, &["is", "in"])
            || self.is(next, "(") && {
                let after = self.after(next);
                self.is_name(after + usize::from(self.is(after, "?")))
                    && !self.any_of(after, &["async", "sync"])
            }
    }

    fn modifiers(&mut self, place: Place) -> Bail<Modifiers> {
        let mut found = Modifiers::default();
        loop {
            let flag = match self.text_of(self.pos) {
                "final" => &mut found.fixed,
                "const" => &mut found.constant,
                "var" => &mut found.var,
                _ if !self.modifies(self.pos) => return Ok(found),
                "external" => &mut found.external,
                "late" => &mut found.late,
                "static" if place == Place::Body => &mut found.shared,
                "abstract" if place == Place::Body => &mut found.unfinished,
                "covariant" if place == Place::Body => &mut found.covariant,
                _ => return Ok(found),
            };
            if std::mem::replace(flag, true) {
                return Err(());
            }
            self.pos += 1;
        }
    }

    /// `get size => ..` or `set size(int value) ..`: whether it is one and reads.
    fn accessor(&self) -> Option<bool> {
        let name = self.pos + 1;
        let getter = self.at("get");
        if !getter && !self.at("set") || !self.is_name(name) {
            return None;
        }
        let ends: &[&str] = if getter {
            &["=>", "{", ";", "async", "sync", "native"]
        } else {
            &["("]
        };
        self.any_of(name + 1, ends).then_some(getter)
    }

    fn at_operator(&self) -> bool {
        let next = self.pos + 1;
        self.at("operator")
            && self.tok(next).kind == Tok::Punct
            && !self.any_of(next, &["(", "=", ";", ",", "."])
            && (!self.is(next, "<") || self.is(next + 1, "("))
    }

    /// The word is the name of a function or variable and no type.
    fn names_member(&self) -> bool {
        let next = self.pos + 1;
        self.is_name(self.pos)
            && match self.text_of(next) {
                "=" | ";" | "," => true,
                // `Function(int)? handler`
                "(" => !self.at("Function"),
                "<" => {
                    !self.at("Function")
                        && self
                            .after_angles(next)
                            .is_some_and(|after| self.is(after, "("))
                }
                _ => false,
            }
    }

    /// A function, accessor, operator, constructor or variable. Returns the field that the query
    /// takes from it.
    fn member(&mut self, place: Place) -> Bail<Field> {
        let whole = self.pos;
        self.metadata()?;
        if self.at("augment") && self.modifies(self.pos) {
            self.pos += 1;
        }
        let start = Start {
            whole,
            plain: self.pos,
        };
        let modifiers = self.modifiers(place)?;
        let next = self.pos + 1;
        if place == Place::Body {
            if self.at("factory")
                && (self.any_of(next, &["(", "new"])
                    || self.is_name(next) && self.any_of(next + 1, &["(", "."]))
            {
                self.factory(start, modifiers)?;
                return Ok(None);
            }
            if self.at("this") && self.any_of(next, &[":", ";", "{", "=>", "async", "sync"]) {
                // The body of a constructor whose parameters stand behind the name of the class.
                self.pos += 1;
                self.initializers()?;
                self.body_or_end()?;
                return Ok(None);
            }
            if self.eat("new") {
                let name = self.is_name(self.pos).then_some(self.pos);
                self.pos += usize::from(name.is_some());
                self.function(start, place, modifiers, name, None)?;
                return Ok(None);
            }
            if self.is_name(self.pos)
                && self.is(next, ".")
                && (self.is_name(next + 1) || self.is(next + 1, "new"))
                && self.is(next + 2, "(")
            {
                let class = self.pos;
                self.pos += 2;
                let name = self.constructor_name()?.unwrap_or(class);
                self.function(start, place, modifiers, Some(name), None)?;
                return Ok(None);
            }
        }
        let special = self.accessor().is_some() || place == Place::Body && self.at_operator();
        let typed = if special || self.names_member() {
            None
        } else {
            Some(self.a_type()?)
        };
        if let Some(getter) = self.accessor() {
            self.pos += 1;
            let name = self.name()?;
            modifiers.fit_function().then_some(()).ok_or(())?;
            if !getter {
                self.formal_parameters()?;
            }
            // Without a body it is none of the query, and in a file neither.
            if let Some(body) = self.body_or_end()? {
                (!modifiers.external).then_some(()).ok_or(())?;
                if place == Place::Body {
                    self.define(start.whole, start.whole, name, SymKind::Method, Some(body));
                }
            }
            return Ok(None);
        }
        if place == Place::Body && self.at_operator() {
            self.pos += 1;
            self.operator_name()?;
            self.formal_parameters()?;
            self.body_or_end()?;
            return Ok(None);
        }
        let name = self.name()?;
        if self.any_of(self.pos, &["(", "<"]) {
            self.function(start, place, modifiers, Some(name), typed)?;
            return Ok(None);
        }
        self.pos = name;
        self.member_variables(start, place, modifiers, typed)
    }

    /// The parameters and body of a function or constructor whose name has been read.
    fn function(
        &mut self,
        start: Start,
        place: Place,
        modifiers: Modifiers,
        name: Option<usize>,
        typed: Option<Span>,
    ) -> Bail<()> {
        let constructs = place == Place::Body && typed.is_none();
        (modifiers.fit_function() || constructs && modifiers.fit_constructor())
            .then_some(())
            .ok_or(())?;
        if self.at("<") {
            self.type_parameters()?;
        }
        self.formal_parameters()?;
        let redirects = constructs && self.initializers()?;
        if self.at(";") && place == Place::File {
            // `external int load(int id);`
            self.pos += 1;
            if let Some(name) = name {
                self.define(start.whole, start.whole, name, SymKind::Fn, None);
                self.returns(start.whole, typed);
            }
            return Ok(());
        }
        if self.at(";") {
            if place == Place::Body
                && let Some(name) = name
            {
                self.define_without_body(start, name);
            }
            self.pos += 1;
            return Ok(());
        }
        if redirects || modifiers.constant || modifiers.external {
            return Err(());
        }
        let body = self.function_body(false)?;
        let Some(name) = name else { return Ok(()) };
        let kind = match place {
            Place::File => SymKind::Fn,
            Place::Body => SymKind::Method,
        };
        self.define(start.whole, start.whole, name, kind, Some(body));
        self.returns(start.whole, typed);
        Ok(())
    }

    /// `Row(this.id);`, `const Row.named();`, `factory Row() = Other;`
    fn define_without_body(&mut self, start: Start, name: usize) {
        // With annotations, the comment above them belongs to nothing for the engine.
        let annotated = self.is(start.whole, "@");
        let doc = if annotated { start.plain } else { start.whole };
        self.define(start.plain, doc, name, SymKind::Method, None);
    }

    /// The result type that the function at `start` declares.
    fn returns(&mut self, start: usize, typed: Option<Span>) {
        if let Some(span) = typed {
            let type_name = engine::result_type(self.path, self.source(span));
            self.returns.push((self.byte_of(start), type_name));
        }
    }

    /// `factory Row.of(int id) => ..` or `const factory Row() = Other<int>.made;`
    fn factory(&mut self, start: Start, modifiers: Modifiers) -> Bail<()> {
        modifiers.fit_constructor().then_some(()).ok_or(())?;
        self.pos += 1;
        let mut name = None;
        if self.eat("new") {
            if self.is_name(self.pos) {
                self.pos += 1;
            }
        } else if !self.at("(") {
            let class = self.name()?;
            name = Some(class);
            if self.eat(".") {
                name = self.constructor_name()?.or(name);
            }
        }
        self.formal_parameters()?;
        if self.eat("=") {
            self.value_type()?;
            if self.eat(".") {
                self.constructor_name()?;
            }
            if let Some(name) = name {
                self.define_without_body(start, name);
            }
            return self.expect(";");
        }
        if modifiers.external {
            return self.expect(";");
        }
        (!modifiers.constant).then_some(()).ok_or(())?;
        let body = self.function_body(false)?;
        if let Some(name) = name {
            self.define(start.whole, start.whole, name, SymKind::Method, Some(body));
        }
        Ok(())
    }

    /// `: id = 1, assert(id > 0), super(id)` or `: this.named(1)`. Returns whether it redirects.
    fn initializers(&mut self) -> Bail<bool> {
        if !self.eat(":") {
            return Ok(false);
        }
        let first = self.pos;
        loop {
            let entry = self.pos;
            if self.at("assert") {
                self.assertion()?;
            } else if self.eat("super") || self.at("this") && !self.this_field() && self.eat("this")
            {
                if self.eat(".") {
                    self.constructor_name()?;
                }
                self.items(true)?;
                if self.is(entry, "this") {
                    // It is the only one.
                    return (entry == first && !self.at(",")).then_some(true).ok_or(());
                }
            } else {
                if self.eat("this") {
                    self.expect(".")?;
                }
                self.name()?;
                self.expect("=")?;
                let bare = std::mem::replace(&mut self.bare, true);
                let value = self.expression();
                self.bare = bare;
                value?;
            }
            if !self.eat(",") {
                return Ok(false);
            }
        }
    }

    /// `this.id = ..`
    fn this_field(&self) -> bool {
        self.is(self.pos + 1, ".") && self.is(self.pos + 3, "=")
    }

    /// The body of a function, or `;` for none.
    fn body_or_end(&mut self) -> Bail<Option<usize>> {
        if self.eat(";") {
            return Ok(None);
        }
        self.function_body(false).map(Some)
    }

    /// `async { .. }`, `=> value;`; the one of a closure ends without `;`.
    fn function_body(&mut self, closure: bool) -> Bail<usize> {
        let start = self.pos;
        let mut generates = false;
        if self.eat("async") || self.eat("sync") {
            generates = self.at("*");
            if generates {
                if !self.glued(self.pos) {
                    // The grammar knows `async*` only as one word.
                    super::beyond_grammar();
                }
                self.pos += 1;
            } else if self.is(start, "sync") {
                return Err(());
            }
        }
        if self.at("{") {
            self.block()?;
            return Ok(start);
        }
        if generates {
            return Err(());
        }
        if self.eat("=>") {
            if closure {
                self.expression()?;
                return Ok(start);
            }
            self.enclosed(Self::expression)?;
        } else if !closure && self.pos == start && self.eat("native") {
            if self.starts_text(self.pos) {
                self.strings()?;
            }
        } else {
            return Err(());
        }
        self.expect(";")?;
        Ok(start)
    }

    /// `int a = 1, b;` of a file or type, from its first name on.
    fn member_variables(
        &mut self,
        start: Start,
        place: Place,
        modifiers: Modifiers,
        typed: Option<Span>,
    ) -> Bail<Field> {
        let Modifiers {
            external,
            shared,
            unfinished,
            covariant,
            late,
            fixed,
            constant,
            var,
        } = modifiers;
        let one = u8::from(fixed) + u8::from(constant) + u8::from(var);
        if one > 1 || one == 0 && typed.is_none() && !(external || unfinished || covariant) {
            return Err(());
        }
        let mut name;
        loop {
            name = self.name()?;
            if self.eat("=") {
                if external || unfinished {
                    return Err(());
                }
                self.enclosed(Self::expression)?;
            }
            if !self.eat(",") {
                break;
            }
        }
        self.at(";").then_some(()).ok_or(())?;
        // One definition for the whole declaration, by its last name, as the query has it.
        let kind = if (fixed || constant) && !late {
            SymKind::Const
        } else {
            SymKind::Var
        };
        match place {
            Place::File => {
                self.pos += 1;
                if !external {
                    self.define(start.whole, start.whole, name, kind, None);
                }
                return Ok(None);
            }
            Place::Body => {
                if shared && !external {
                    let annotated = self.is(start.whole, "@");
                    let doc = if annotated { start.plain } else { start.whole };
                    self.define(start.plain, doc, name, kind, None);
                }
                self.pos += 1;
            }
        }
        let listed = !(constant
            || external
            || unfinished
            || shared && fixed && !late
            || covariant && late && fixed);
        Ok(typed.filter(|_| listed).map(|span| (name, span)))
    }

    /// The sign behind `operator` or `#`.
    fn operator_name(&mut self) -> Bail<()> {
        let length = match self.text_of(self.pos) {
            "~" | "*" | "/" | "%" | "~/" | "+" | "-" | "<<" | "<" | "<=" | "==" | "|" | "^"
            | "&" => 1,
            ">" => {
                let (count, equals) = self.angles();
                if count > 1 && equals {
                    return Err(());
                }
                count + usize::from(equals)
            }
            "[" if self.is(self.pos + 1, "]") => {
                let equals = self.is(self.pos + 2, "=") && self.glued(self.pos + 2);
                2 + usize::from(equals)
            }
            _ => return Err(()),
        };
        self.pos += length;
        Ok(())
    }

    /// The `>` that stand together here, at most three, and whether `=` follows at once.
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
}

impl Modifiers {
    fn fit_function(self) -> bool {
        !(self.unfinished || self.covariant || self.late || self.fixed || self.constant || self.var)
    }

    fn fit_constructor(self) -> bool {
        Self {
            constant: false,
            ..self
        }
        .fit_function()
            && !self.shared
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    fn block(&mut self) -> Bail<()> {
        self.expect("{")?;
        self.enclosed(|skim| {
            while !skim.eat("}") {
                skim.statement()?;
            }
            Ok(())
        })
    }

    fn statement(&mut self) -> Bail<()> {
        self.deeper(Self::one_statement)
    }

    fn one_statement(&mut self) -> Bail<()> {
        let next = self.pos + 1;
        match self.text_of(self.pos) {
            ";" => {
                self.pos += 1;
                Ok(())
            }
            // `{'id': var id} = row;` assigns.
            "{" if !self.is(self.after(self.pos), "=") => self.block(),
            "if" => {
                self.pos += 1;
                self.condition()?;
                self.statement()?;
                if self.eat("else") {
                    self.statement()?;
                }
                Ok(())
            }
            "for" => {
                self.loop_head()?;
                self.statement()
            }
            "await" if self.is(next, "for") => {
                self.pos += 1;
                self.loop_head()?;
                self.statement()
            }
            "while" => {
                self.pos += 1;
                self.subject()?;
                self.statement()
            }
            "do" => {
                self.pos += 1;
                self.statement()?;
                self.expect("while")?;
                self.subject()?;
                self.expect(";")
            }
            "switch" if self.at_switch_statement() => self.switch_statement(),
            "try" => self.try_statement(),
            "return" => {
                self.pos += 1;
                if !self.at(";") {
                    self.expression()?;
                }
                self.expect(";")
            }
            "break" | "continue" => {
                self.pos += 1;
                self.pos += usize::from(self.is_name(self.pos));
                self.expect(";")
            }
            "rethrow" => {
                self.pos += 1;
                self.expect(";")
            }
            "assert" => {
                self.assertion()?;
                self.expect(";")
            }
            "yield" if self.is(next, "*") || self.is(next, "throw") || self.takes_operand() => {
                self.pos += 1;
                self.eat("*");
                self.expression()?;
                self.expect(";")
            }
            _ if self.is_name(self.pos) && self.is(next, ":") => {
                self.pos += 2;
                self.statement()
            }
            _ => self.local(),
        }
    }

    /// `(value)` behind `while` and `switch`
    fn subject(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(Self::expression)?;
        self.expect(")")
    }

    /// `(value)` or `(value case pattern when test)` behind `if`
    fn condition(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            skim.expression()?;
            if skim.eat("case") {
                skim.guarded_pattern(false)?;
            }
            skim.expect(")")
        })
    }

    /// `assert(test, message)`
    fn assertion(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expect("(")?;
        self.enclosed(|skim| {
            skim.expression()?;
            if skim.eat(",") && !skim.at(")") {
                skim.expression()?;
                skim.eat(",");
            }
            skim.expect(")")
        })
    }

    fn try_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        self.block()?;
        let mut handled = false;
        loop {
            let typed = self.at("on") && self.starts_type(self.pos + 1);
            if typed {
                self.pos += 1;
                self.value_type()?;
            }
            if self.eat("catch") {
                self.expect("(")?;
                self.name()?;
                if self.eat(",") {
                    self.name()?;
                }
                self.expect(")")?;
            } else if !typed {
                break;
            }
            self.block()?;
            handled = true;
        }
        if self.eat("finally") {
            self.block()?;
            handled = true;
        }
        handled.then_some(()).ok_or(())
    }

    /// The cases of a statement stand behind `{`, not the patterns of an expression.
    fn at_switch_statement(&self) -> bool {
        let body = self.after(self.pos + 1);
        self.is(body, "{") && (self.is(body + 1, "}") || self.at_case(body + 1))
    }

    /// `case` or `default` behind any labels
    fn at_case(&self, mut index: usize) -> bool {
        while self.is_name(index) && self.is(index + 1, ":") {
            index += 2;
        }
        self.any_of(index, &["case", "default"])
    }

    fn switch_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        self.subject()?;
        self.expect("{")?;
        self.enclosed(|skim| {
            while !skim.eat("}") {
                while skim.eat_label() {}
                let last = skim.eat("default");
                if !last {
                    skim.expect("case")?;
                    skim.guarded_pattern(false)?;
                }
                skim.expect(":")?;
                while !skim.at("}") && !skim.at_case(skim.pos) {
                    skim.statement()?;
                }
                if last {
                    return skim.expect("}");
                }
            }
            Ok(())
        })
    }

    /// `name:` in front of a value, pattern or statement
    fn eat_label(&mut self) -> bool {
        let found = self.is_name(self.pos) && self.is(self.pos + 1, ":");
        self.pos += if found { 2 } else { 0 };
        found
    }

    /// A type can start at `index`.
    fn starts_type(&self, index: usize) -> bool {
        self.is_name(index) || self.any_of(index, &["(", "void"])
    }

    /// A type and a name can start here. Says no to most expressions without reading them.
    fn starts_variable(&self) -> bool {
        let next = self.pos + 1;
        if self.at("void") {
            return true;
        }
        if self.at("(") {
            let after = self.after(self.pos);
            return self.is_name(after + usize::from(self.is(after, "?")));
        }
        self.is_name(self.pos)
            && match self.text_of(next) {
                "<" => self.after_angles(next).is_some(),
                "." => {
                    self.is_name(next + 1)
                        && (self.is_name(next + 2) || self.any_of(next + 2, &["<", "?"]))
                }
                "?" => self.is_name(next + 1),
                "(" => self.at("Function"),
                _ => self.is_name(next),
            }
    }

    /// `Row row` when one of `ends` follows; the name alone counts behind `final`, `var` and
    /// `const` (`untyped`).
    fn variable(&mut self, untyped: bool, ends: &[&str]) -> Option<(Option<Span>, usize)> {
        let name = self.pos;
        if untyped && self.is_name(name) && self.any_of(name + 1, ends) {
            self.pos += 1;
            return Some((None, name));
        }
        if !self.starts_variable() {
            return None;
        }
        let mark = self.mark();
        if let Ok(span) = self.a_type() {
            let name = self.pos;
            if self.is_name(name) && self.any_of(name + 1, ends) {
                self.pos += 1;
                return Some((Some(span), name));
            }
        }
        self.back(&mark);
        None
    }

    /// The rest of `Row a = .., b = ..;` behind the first name. `start` is the first word.
    fn variables(&mut self, start: usize, typed: Option<Span>, name: usize) -> Bail<()> {
        let value = if self.eat("=") {
            Some(self.expression()?)
        } else {
            None
        };
        self.bind_value(start, name, typed, value);
        while self.eat(",") {
            self.name()?;
            if self.eat("=") {
                self.expression()?;
            }
        }
        self.expect(";")
    }

    /// `(id: var id, :name) = row` behind `final` and `var`
    fn pattern_variables(&mut self) -> Bail<()> {
        self.primary_pattern(true)?;
        self.expect("=")?;
        self.expression()?;
        self.expect(";")
    }

    /// Parameters start at `index` and a body follows them.
    fn takes_body(&self, index: usize) -> bool {
        let open = match self.text_of(index) {
            "(" => index,
            "<" => match self.after_angles(index) {
                Some(open) if self.is(open, "(") => open,
                _ => return false,
            },
            _ => return false,
        };
        self.starts_body(self.after(open))
    }

    fn starts_body(&self, index: usize) -> bool {
        self.any_of(index, &["=>", "{"])
            || self.any_of(index, &["async", "sync"]) && self.any_of(index + 1, &["=>", "{", "*"])
    }

    /// A variable, a function of its own or an expression.
    fn local(&mut self) -> Bail<()> {
        let start = self.pos;
        self.metadata()?;
        let plain = self.pos;
        let mark = self.mark();
        if self.at("late") {
            self.pos += 1;
            let word = self.any_of(self.pos, &["final", "var"]);
            self.pos += usize::from(word);
            if let Some((typed, name)) = self.variable(word, NAME_ENDS) {
                return self.variables(plain, typed, name);
            }
            self.back(&mark);
        }
        if self.eat("final") || self.eat("var") {
            return match self.variable(true, NAME_ENDS) {
                Some((typed, name)) => self.variables(plain, typed, name),
                None => self.pattern_variables(),
            };
        }
        if self.eat("const") {
            if let Some((typed, name)) = self.variable(true, NAME_ENDS) {
                return self.variables(plain, typed, name);
            }
            self.back(&mark);
        } else if !(self.at("await") && self.takes_operand()) {
            let untyped = self.is_name(plain) && self.takes_body(plain + 1);
            let typed = if untyped || !self.starts_variable() {
                None
            } else {
                self.a_type().ok()
            };
            let name = self.pos;
            if (untyped || typed.is_some()) && self.is_name(name) {
                self.pos += 1;
                if self.takes_body(self.pos) {
                    return self.local_function(start, name, typed);
                }
                if self.any_of(self.pos, NAME_ENDS) {
                    let read = self.variables(plain, typed, name);
                    // `a ? b = 1 : c;` starts like `Row? row = 1`.
                    if read.is_ok() || !self.is(name - 1, "?") {
                        return read;
                    }
                }
            }
            self.back(&mark);
        }
        if plain > start {
            return Err(());
        }
        self.expression()?;
        self.expect(";")
    }

    fn local_function(&mut self, start: usize, name: usize, typed: Option<Span>) -> Bail<()> {
        if self.at("<") {
            self.type_parameters()?;
        }
        self.formal_parameters()?;
        let body = self.function_body(false)?;
        self.define(start, start, name, SymKind::Fn, Some(body));
        self.returns(start, typed);
        Ok(())
    }

    /// `for (final row in rows)`, `for (var i = 0; i < 3; i++)`, `for (final (a, b) in pairs)`
    fn loop_head(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expect("(")?;
        self.enclosed(Self::loop_parts)
    }

    fn loop_parts(&mut self) -> Bail<()> {
        const ENDS: &[&str] = &["in", "=", ";", ","];
        self.metadata()?;
        let start = self.pos;
        if self.at("late") && self.any_of(self.pos + 1, &["final", "var"]) {
            self.pos += 1;
        }
        let changes = self.eat("final") || self.eat("var");
        let word = changes || self.eat("const");
        let awaits = self.at("await") && self.takes_operand();
        if !awaits && let Some((typed, name)) = self.variable(word, ENDS) {
            if self.at("in") {
                return self.loop_values();
            }
            self.variables(start, typed, name)?;
        } else if changes {
            self.primary_pattern(true)?;
            if self.at("in") {
                return self.loop_values();
            }
            self.expect("=")?;
            self.expression()?;
            self.expect(";")?;
        } else if word {
            return Err(());
        } else if self.is_name(self.pos) && self.is(self.pos + 1, "in") {
            self.pos += 1;
            return self.loop_values();
        } else {
            if !self.at(";") {
                self.expression()?;
                while self.eat(",") {
                    self.expression()?;
                }
            }
            self.expect(";")?;
        }
        if !self.at(";") {
            self.expression()?;
        }
        self.expect(";")?;
        while !self.eat(")") {
            self.expression()?;
            if !self.eat(",") {
                return self.expect(")");
            }
        }
        Ok(())
    }

    /// `in rows)`
    fn loop_values(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expression()?;
        self.expect(")")
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    fn expression(&mut self) -> Bail<Shape> {
        self.deeper(|skim| skim.one_expression(true))
    }

    /// An expression that leaves a following `..` to the one around it.
    fn part(&mut self) -> Bail<Shape> {
        self.deeper(|skim| skim.one_expression(false))
    }

    fn one_expression(&mut self, cascades: bool) -> Bail<Shape> {
        if self.assigns_pattern() {
            if !cascades {
                super::beyond_grammar();
            }
            self.primary_pattern(false)?;
            self.expect("=")?;
            self.deeper(|skim| skim.one_expression(cascades))?;
            return Ok(Shape::Other);
        }
        if self.eat("throw") {
            self.deeper(|skim| skim.one_expression(cascades))?;
            return Ok(Shape::Other);
        }
        let mut shape = self.operand()?;
        if shape.is_place()
            && let Some(length) = self.assignment()
        {
            self.pos += length;
            self.deeper(|skim| skim.one_expression(cascades))?;
            return Ok(Shape::Other);
        }
        if self.operators(false)? {
            shape = Shape::Other;
        }
        if self.eat("?") {
            self.questions += 1;
            let read = self.part();
            self.questions -= 1;
            read?;
            self.expect(":")?;
            self.part()?;
            shape = Shape::Other;
        }
        while cascades && self.any_of(self.pos, &["..", "?.."]) {
            self.cascade()?;
            shape = Shape::Other;
        }
        Ok(shape)
    }

    /// `(a, b) = ..`, `[a, ...] = ..`, `Row(:id) = ..`
    fn assigns_pattern(&self) -> bool {
        let mut at = self.pos;
        match self.text_of(at) {
            "(" | "[" | "{" => {}
            "<" => match self.after_angles(at) {
                Some(after) if self.any_of(after, &["[", "{"]) => at = after,
                _ => return false,
            },
            _ if self.is_name(at) => {
                at += 1;
                if self.is(at, ".") && self.is_name(at + 1) {
                    at += 2;
                }
                if self.is(at, "<") {
                    at = self.after_angles(at).unwrap_or(at);
                }
                if !self.is(at, "(") {
                    return false;
                }
            }
            _ => return false,
        }
        self.is(self.after(at), "=")
    }

    /// The number of tokens of `=`, `+=` or `>>=`.
    fn assignment(&self) -> Option<usize> {
        match self.text_of(self.pos) {
            "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "~/=" | "<<=" | "&=" | "|=" | "^=" | "??=" => {
                Some(1)
            }
            ">" => match self.angles() {
                (count, true) if count > 1 => Some(count + 1),
                _ => None,
            },
            _ => None,
        }
    }

    /// Operators and their right sides; how they bind says nothing about any fact. A pattern stops
    /// in front of what compares (`tight`). Returns whether there are any.
    fn operators(&mut self, tight: bool) -> Bail<bool> {
        let mut any = false;
        // Behind `is Row` and `as Row`, where no `*` can follow.
        let mut tested = false;
        loop {
            let length = match self.text_of(self.pos) {
                "+" | "-" | "<<" | "&" | "|" | "^" => 1,
                "*" | "/" | "%" | "~/" if !tested => 1,
                "&&" | "||" | "??" | "==" | "!=" | "<" | "<=" if !tight => 1,
                ">" => {
                    let (count, equals) = self.angles();
                    if count == 1 && tight || count > 1 && equals {
                        return Ok(any);
                    }
                    count + usize::from(equals)
                }
                "is" | "as" if !tight => {
                    self.pos += 1;
                    if self.is(self.pos - 1, "is") {
                        self.eat("!");
                    }
                    self.tested_type()?;
                    (any, tested) = (true, true);
                    continue;
                }
                _ => return Ok(any),
            };
            self.pos += length;
            self.deeper(Self::operand)?;
            (any, tested) = (true, false);
        }
    }

    /// The type behind `is` and `as`: `row is Row ? a : b` asks, `row as Row?` does not.
    fn tested_type(&mut self) -> Bail<()> {
        let start = self.pos;
        self.deeper(Self::bare_type)?;
        if self.pos == start + 1 && self.is(start, "void") {
            return Err(());
        }
        if self.at("?") && !self.asks(self.pos) {
            self.pos += 1;
        }
        Ok(())
    }

    /// Whether the `?` at `index` has a `:` of its own before the expression ends.
    fn asks(&self, index: usize) -> bool {
        if !self.leads_operand(index + 1) && !self.is(index + 1, "throw") {
            return false;
        }
        let mut open = 1 + self.questions;
        let mut at = index + 1;
        loop {
            match self.text_of(at) {
                "" | ")" | "]" | "}" | "," | ";" => return false,
                ":" => {
                    open -= 1;
                    if open == 0 {
                        return true;
                    }
                }
                "?" if self.leads_operand(at + 1)
                    && !(self.is(at + 1, "[") && self.glued(at) && self.glued(at + 1)) =>
                {
                    open += 1;
                }
                _ => {}
            }
            at = match self.closers.get(at) {
                // The next part of a text can open an expression again.
                Some(&close) if close != usize::MAX && self.tok(at).kind == Tok::Str => close,
                Some(&close) if close != usize::MAX => close + 1,
                _ => at + 1,
            };
        }
    }

    /// An operand can start at `index`.
    fn leads_operand(&self, index: usize) -> bool {
        let text = self.text_of(index);
        match self.tok(index).kind {
            Tok::Number => true,
            Tok::Str | Tok::RawStr => self.starts_text(index),
            Tok::Word if is_reserved(text) => matches!(
                text,
                "this" | "super" | "null" | "true" | "false" | "new" | "const" | "switch"
            ),
            Tok::Word => text != "as",
            _ => matches!(
                text,
                "(" | "[" | "{" | "<" | "-" | "!" | "~" | "++" | "--" | "#" | "."
            ),
        }
    }

    /// `await value` and `yield value`; `await.value` and `yield = 1` are about something named so.
    fn takes_operand(&self) -> bool {
        let next = self.pos + 1;
        self.leads_operand(next) && !(self.is(next, ".") && self.glued(next))
    }

    fn operand(&mut self) -> Bail<Shape> {
        match self.text_of(self.pos) {
            "-" | "~" | "!" => {}
            "await" if self.takes_operand() => {}
            "++" | "--" => {
                self.pos += 1;
                let place = self.deeper(Self::operand)?.is_place();
                return place.then_some(Shape::Other).ok_or(());
            }
            _ => {
                let start = self.pos;
                if self.at("await") {
                    // A name, which the grammar takes for the keyword.
                    super::beyond_grammar();
                }
                let shape = self.primary()?;
                return self.selectors(start, shape, false);
            }
        }
        self.pos += 1;
        self.deeper(Self::operand)?;
        Ok(Shape::Other)
    }

    /// Calls, members, indexes and `!` behind a value that starts at `start`. The query has no
    /// pattern for the calls of a cascade.
    fn selectors(&mut self, start: usize, shape: Shape, cascade: bool) -> Bail<Shape> {
        let mut shape = shape;
        // How many names stand here when nothing else does: `a.Row` can be a type.
        let mut names = usize::from(matches!(shape, Shape::Name(_)));
        loop {
            let end = self.pos - 1;
            let typed = (1..=2).contains(&names);
            match self.text_of(self.pos) {
                "(" => {
                    let items = self.items(true)?;
                    shape = self.called(start, shape, items, cascade);
                    names = 0;
                }
                "<" => {
                    let mark = self.mark();
                    if self.type_arguments().is_err() || !self.ends_generic(cascade) {
                        self.back(&mark);
                        return Ok(shape);
                    }
                    if self.at("(") {
                        let items = self.items(true)?;
                        self.called(start, shape, items, cascade);
                    } else if typed && self.at(".") && self.constructs() {
                        // `Box<int>.of(1)` is no call of the query.
                        self.pos += 1;
                        self.constructor_name()?;
                        if self.at("(") {
                            self.items(true)?;
                        }
                    }
                    shape = Shape::Other;
                    names = 0;
                }
                "." if typed && !cascade && self.is(self.pos + 1, "new") => {
                    // `Row.new` and `Row.new(1)` are none of the query.
                    self.pos += 2;
                    if self.at("(") {
                        self.items(true)?;
                    }
                    shape = Shape::Other;
                    names = 0;
                }
                "." | "?." => {
                    names = if names > 0 && self.at(".") {
                        names + 1
                    } else {
                        0
                    };
                    self.pos += 1;
                    shape = Shape::Member(self.name()?, end);
                }
                "[" => {
                    self.index()?;
                    shape = Shape::Index;
                    names = 0;
                }
                "?" if self.is(self.pos + 1, "[") && !self.asks(self.pos) => {
                    self.pos += 1;
                    self.index()?;
                    shape = Shape::Index;
                    names = 0;
                }
                "!" => {
                    self.pos += 1;
                    shape = Shape::Other;
                    names = 0;
                }
                "++" | "--" if !cascade && shape.is_place() => {
                    self.pos += 1;
                    shape = Shape::Other;
                    names = 0;
                }
                _ => return Ok(shape),
            }
        }
    }

    /// Behind `Box<int>`: `.of(` or `.new`
    fn constructs(&self) -> bool {
        self.is(self.pos + 1, "new") || self.is_name(self.pos + 1) && self.is(self.pos + 2, "(")
    }

    /// What can follow the type arguments of a value; in front of anything else `<` and `>`
    /// compare.
    fn ends_generic(&self, cascade: bool) -> bool {
        const ENDS: &[&str] = &["(", ")", "]", "}", ";", ":", ",", ".", "==", "!=", ""];
        if cascade {
            return self.at("(");
        }
        self.any_of(self.pos, ENDS)
            || self.tok(self.pos).kind == Tok::Str && !self.starts_text(self.pos)
    }

    fn index(&mut self) -> Bail<()> {
        self.expect("[")?;
        self.enclosed(Self::expression)?;
        self.expect("]")
    }

    fn called(&mut self, start: usize, callee: Shape, items: Items, cascade: bool) -> Shape {
        if cascade {
            return Shape::Other;
        }
        match callee {
            Shape::Name(name) => {
                self.emit_call(name, None, items);
                Shape::Call(name)
            }
            Shape::Member(name, end) => {
                let object = Span {
                    start: self.byte_of(start),
                    end: self.end_of(end),
                };
                let qualifier =
                    facts::clip_receiver(self.source(object), facts::QUALIFIER_TEXT_BUDGET);
                self.emit_call(name, Some(qualifier), items);
                Shape::Other
            }
            _ => Shape::Other,
        }
    }

    /// `(1, row, size: 2)`. A plain name is a value of a call, but not of an annotation.
    fn items(&mut self, values: bool) -> Bail<Items> {
        self.expect("(")?;
        self.enclosed(|skim| {
            let mut count = 0usize;
            let mut this = false;
            while !skim.eat(")") {
                let labeled = skim.eat_label();
                match skim.expression()? {
                    Shape::Name(name) if values && !labeled => {
                        skim.emit(RefKind::Value, name, None, NO_ARITY);
                    }
                    Shape::This => this |= !labeled,
                    _ => {}
                }
                count += 1;
                if !skim.eat(",") {
                    skim.expect(")")?;
                    break;
                }
            }
            Ok(Items {
                count: u8::try_from(count).unwrap_or(NO_ARITY - 1),
                this,
            })
        })
    }

    /// `..name = 1`, `?..[0].load(1)`
    fn cascade(&mut self) -> Bail<()> {
        self.pos += 1;
        let start = self.pos;
        if self.at("?") && self.is(self.pos + 1, "[") {
            self.pos += 1;
        }
        if self.at("[") {
            self.index()?;
        } else {
            self.name()?;
        }
        self.selectors(start, Shape::Other, true)?;
        if let Some(length) = self.assignment() {
            self.pos += length;
            self.part()?;
        }
        Ok(())
    }

    fn primary(&mut self) -> Bail<Shape> {
        match self.tok(self.pos).kind {
            Tok::Number => {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            Tok::Str | Tok::RawStr => {
                self.strings()?;
                return Ok(Shape::Other);
            }
            _ => {}
        }
        match self.text_of(self.pos) {
            "true" | "false" | "null" | "super" => self.pos += 1,
            "this" => {
                self.pos += 1;
                return Ok(Shape::This);
            }
            "new" => {
                self.pos += 1;
                self.creation()?;
            }
            "const" => {
                self.pos += 1;
                self.constant(false)?;
            }
            "switch" => self.switch_expression()?,
            "(" => {
                if !self.bare && self.starts_body(self.after(self.pos)) {
                    self.closure()?;
                } else {
                    self.tuple()?;
                }
            }
            "[" | "{" => self.collection()?,
            "<" => {
                if self
                    .after_angles(self.pos)
                    .is_some_and(|after| self.is(after, "("))
                {
                    self.type_parameters()?;
                    self.closure()?;
                } else {
                    self.type_arguments()?;
                    self.collection()?;
                }
            }
            "#" => self.symbol()?,
            "." => {
                // `.red` of the type that is expected here
                self.pos += 1;
                self.constructor_name()?;
            }
            _ => return self.name().map(Shape::Name),
        }
        Ok(Shape::Other)
    }

    /// `Row<int>.named(1)` behind `new` or `const`
    fn creation(&mut self) -> Bail<()> {
        let (first, _) = self.type_name()?;
        if self.eat(".") {
            self.constructor_name()?;
        }
        let items = self.items(true)?;
        self.emit_call(first, None, items);
        Ok(())
    }

    /// What `const` stands in front of; in a pattern also `const (1 + 2)`.
    fn constant(&mut self, pattern: bool) -> Bail<()> {
        match self.text_of(self.pos) {
            "[" | "{" => self.collection(),
            "<" => {
                self.type_arguments()?;
                self.collection()
            }
            "(" => {
                let record = self.tuple()?;
                (record || pattern).then_some(()).ok_or(())
            }
            "." => {
                self.pos += 1;
                self.constructor_name()?;
                self.items(true).map(|_| ())
            }
            _ => self.creation(),
        }
    }

    /// `(a) => ..`, from its parameters on
    fn closure(&mut self) -> Bail<()> {
        self.formal_parameters()?;
        self.function_body(true).map(|_| ())
    }

    /// `(a)`, `()`, `(a, b: 1)`. Returns whether it is a record.
    fn tuple(&mut self) -> Bail<bool> {
        self.expect("(")?;
        self.enclosed(|skim| {
            let mut count = 0usize;
            let mut record = true;
            while !skim.eat(")") {
                let labeled = skim.eat_label();
                skim.expression()?;
                count += 1;
                let more = skim.eat(",");
                record = labeled || more || count > 1;
                if !more {
                    skim.expect(")")?;
                    break;
                }
            }
            Ok(record)
        })
    }

    /// `[1, ...rows, if (a) b else c]`, `{'a': 1, for (final x in y) x: 2}`
    fn collection(&mut self) -> Bail<()> {
        let close = if self.eat("[") {
            "]"
        } else {
            self.expect("{")?;
            "}"
        };
        self.enclosed(|skim| {
            while !skim.eat(close) {
                skim.element()?;
                if !skim.eat(",") {
                    return skim.expect(close);
                }
            }
            Ok(())
        })
    }

    fn element(&mut self) -> Bail<()> {
        self.deeper(Self::one_element)
    }

    fn one_element(&mut self) -> Bail<()> {
        if self.eat("if") {
            self.condition()?;
            self.element()?;
            if self.eat("else") {
                self.element()?;
            }
            return Ok(());
        }
        if self.at("for") || self.at("await") && self.is(self.pos + 1, "for") {
            self.eat("await");
            self.loop_head()?;
            return self.element();
        }
        if self.eat("...") || self.eat("...?") {
            return self.expression().map(|_| ());
        }
        // `?key: ?value` leaves out what is null.
        self.eat("?");
        self.expression()?;
        if self.eat(":") {
            self.eat("?");
            self.expression()?;
        }
        Ok(())
    }

    /// `switch (row) { Row(:var id) when id > 1 => id, _ => 0 }`
    fn switch_expression(&mut self) -> Bail<()> {
        self.pos += 1;
        self.subject()?;
        self.expect("{")?;
        self.enclosed(|skim| {
            while !skim.eat("}") {
                skim.guarded_pattern(true)?;
                skim.expect("=>")?;
                skim.expression()?;
                if !skim.eat(",") {
                    return skim.expect("}");
                }
            }
            Ok(())
        })
    }

    /// `#name.part`, `#+`, `#[]=`
    fn symbol(&mut self) -> Bail<()> {
        self.pos += 1;
        if self.is_name(self.pos) {
            self.pos += 1;
            while self.at(".") && self.is_name(self.pos + 1) {
                self.pos += 2;
            }
            return Ok(());
        }
        if self.eat("void") {
            return Ok(());
        }
        self.operator_name()
    }

    /// A text starts at `index`, no next part of one that is open.
    fn starts_text(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::RawStr => true,
            Tok::Str => !self.text_of(index).starts_with('}'),
            _ => false,
        }
    }

    /// One text or several side by side, with their `${..}` parts.
    fn strings(&mut self) -> Bail<()> {
        self.starts_text(self.pos).then_some(()).ok_or(())?;
        while self.starts_text(self.pos) {
            let mut open = self.opens_part();
            self.pos += 1;
            while open {
                self.enclosed(Self::expression)?;
                if self.tok(self.pos).kind != Tok::Str || self.starts_text(self.pos) {
                    return Err(());
                }
                open = self.opens_part();
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn opens_part(&self) -> bool {
        self.tok(self.pos).kind == Tok::Str && self.text_of(self.pos).ends_with("${")
    }
}

// ---- patterns ----

impl<'a> Skim<'a> {
    /// `pattern when test`. In front of `=>` the test is no function (`arrow`).
    fn guarded_pattern(&mut self, arrow: bool) -> Bail<()> {
        self.pattern(false)?;
        if self.eat("when") {
            let bare = std::mem::replace(&mut self.bare, arrow);
            let test = self.expression();
            self.bare = bare;
            test?;
        }
        Ok(())
    }

    /// A pattern that matches, or one that declares names behind `final` and `var`.
    fn pattern(&mut self, declares: bool) -> Bail<()> {
        self.deeper(|skim| {
            loop {
                skim.unary_pattern(declares)?;
                if !skim.eat("&&") && (declares || !skim.eat("||")) {
                    return Ok(());
                }
            }
        })
    }

    fn unary_pattern(&mut self, declares: bool) -> Bail<()> {
        if !declares && let Some(length) = self.comparison() {
            self.pos += length;
            self.deeper(Self::operand)?;
            return self.operators(true).map(|_| ());
        }
        self.primary_pattern(declares)?;
        if self.eat("as") {
            self.a_type()?;
        } else if declares || !self.eat("?") {
            self.eat("!");
        }
        Ok(())
    }

    /// The number of tokens of `==` or `>=` in front of a value.
    fn comparison(&self) -> Option<usize> {
        match self.text_of(self.pos) {
            "==" | "!=" | "<=" => Some(1),
            // `<int>[..]` is a list.
            "<" => {
                let list = self
                    .after_angles(self.pos)
                    .is_some_and(|after| self.any_of(after, &["[", "{"]));
                (!list).then_some(1)
            }
            ">" => match self.angles() {
                (1, equals) => Some(1 + usize::from(equals)),
                _ => None,
            },
            _ => None,
        }
    }

    fn primary_pattern(&mut self, declares: bool) -> Bail<()> {
        let kind = self.tok(self.pos).kind;
        match self.text_of(self.pos) {
            "var" | "final" => {
                // `var` stands for the type.
                let typed = self.at("final");
                self.pos += 1;
                if !(typed && self.typed_name()) {
                    self.name()?;
                }
                Ok(())
            }
            "(" => {
                if self.typed_name() {
                    return Ok(());
                }
                self.pattern_fields(declares)
            }
            "[" | "{" => self.collection_pattern(declares),
            "<" => {
                self.type_arguments()?;
                self.collection_pattern(declares)
            }
            _ if self.is_name(self.pos) || self.at("void") => self.named_pattern(declares),
            _ if declares => Err(()),
            "const" => {
                self.pos += 1;
                self.constant(true)
            }
            "-" => {
                self.pos += 1;
                (self.tok(self.pos).kind == Tok::Number)
                    .then_some(())
                    .ok_or(())?;
                self.pos += 1;
                Ok(())
            }
            "true" | "false" | "null" => {
                self.pos += 1;
                Ok(())
            }
            "#" => self.symbol(),
            "." => {
                self.pos += 1;
                self.constructor_name().map(|_| ())
            }
            _ if kind == Tok::Number => {
                self.pos += 1;
                Ok(())
            }
            _ => {
                self.strings()?;
                if self.eat(".") {
                    self.name()?;
                }
                Ok(())
            }
        }
    }

    /// `Row row` or `(int, int)? pair`; `row when` and `row as` are no such.
    fn typed_name(&mut self) -> bool {
        if !self.starts_variable() {
            return false;
        }
        let mark = self.mark();
        let found = self.a_type().is_ok()
            && self.is_name(self.pos)
            && !self.any_of(self.pos, &["when", "as"]);
        if found {
            self.pos += 1;
        } else {
            self.back(&mark);
        }
        found
    }

    /// `Row row`, `Row<int>(:id)`, `limit`, `a.Kind.big`. The query has no pattern for the type of
    /// `Row(:id)`.
    fn named_pattern(&mut self, declares: bool) -> Bail<()> {
        if self.typed_name() {
            return Ok(());
        }
        self.name()?;
        let mut names = 1;
        while names < 3 && self.at(".") {
            self.pos += 1;
            self.constructor_name()?;
            names += 1;
        }
        if names < 3 && self.at("<") {
            self.type_arguments()?;
            self.at("(").then_some(()).ok_or(())?;
        }
        if names < 3 && self.at("(") {
            return self.pattern_fields(declares);
        }
        (names == 1 || !declares).then_some(()).ok_or(())
    }

    /// `(id: 1, :var name, _)`
    fn pattern_fields(&mut self, declares: bool) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                if !skim.eat(":") {
                    skim.eat_label();
                }
                skim.pattern(declares)?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// `[a, ...rest]`, `{'id': var id}`
    fn collection_pattern(&mut self, declares: bool) -> Bail<()> {
        let list = self.eat("[");
        let close = if list { "]" } else { "}" };
        if !list {
            self.expect("{")?;
        }
        self.enclosed(|skim| {
            while !skim.eat(close) {
                if skim.eat("...") {
                    if !skim.any_of(skim.pos, &[",", close]) {
                        skim.pattern(declares)?;
                    }
                } else {
                    if !list {
                        skim.expression()?;
                        skim.expect(":")?;
                    }
                    skim.pattern(declares)?;
                }
                if !skim.eat(",") {
                    return skim.expect(close);
                }
            }
            Ok(())
        })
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
            None => engine::first_header(whole),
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
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        for (index, def) in defs.iter().enumerate() {
            let parent = parents[index];
            let parent_kind = parent.map(|parent| symbols[parent].kind());
            let in_type = parent_kind.is_some_and(SymKind::is_type);
            // `void helper() {}` in an operator, which is no definition, belongs to the class.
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
            let line = if def.kind == SymKind::Alias {
                self.byte_of(def.name)
            } else {
                def.start
            };
            symbols.push(Symbol {
                kind: Some(kind),
                name: name.into(),
                parent: parent.and_then(|parent| u32::try_from(parent).ok()),
                owner,
                line: self.line_at(line),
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
            if let Some(owner) = scope_of(field.position) {
                fields.push(Fields {
                    owner,
                    names: vec![FieldName::Text(field.name.to_owned())],
                    types: vec![field.type_name],
                });
            }
        }
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                symbols,
                imports,
                refs,
                bindings,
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

#[cfg(all(test, feature = "lang-dart"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Dart file: grammar pack plus
    /// the SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Dart, path, Some(source))
                .expect("Dart pack");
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
            crate::extract::lang::lookup_for_source(FileType::Dart, path, Some(source))
                .expect("Dart pack");
        super::extract(path, source, false, true, &pack.hooks)
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = reader_parsed(path, source) else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    /// One area each, and short: the mutation test costs the square of the length.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("x.dart", ""),
        (
            "external.dart",
            "/// Loads.\n@Native<Int Function(Int)>()\nexternal int load(int id);\nexternal void close();\n",
        ),
        (
            "directives.dart",
            "// Rows.\nlibrary a.b;\n\nimport 'dart:io';\nimport 'a.dart' if (dart.library.io) 'b.dart' as p show A, B hide C;\nexport 'c.dart' show D;\n\npart 'd.dart';\n\n/// Starts.\nvoid main() => run();\n",
        ),
        ("part.dart", "part of 'a.dart';\n\nint a = 1;\n"),
        (
            "types.dart",
            "/// A row.\nabstract base class Row<T extends Base> extends Base<T> with A, B<int> implements C {\n  final int id;\n  static const limit = 5, last = 6;\n  static late final Row? one;\n  late List<Row<T>> rows = [], more;\n}\n\nsealed class S {}\nclass M = Base with A implements C;\nenum Kind<T> with A implements C {\n  /// Small.\n  small(1),\n  @old\n  big<int>.of(2);\n\n  const Kind(this.size);\n  final int size;\n}\n",
        ),
        (
            "aliases.dart",
            "typedef Load<T> = Future<T?> Function(int id, {required Row row, String? name});\ntypedef int Compare(Row a, Row b);\ntypedef Pair = (int, String name, {Row row});\nvoid Function([int])? handler;\nfinal (int, int) pair = (1, 2);\nconst a = 1, b = 2;\nlate final String c;\nvar d = 1;\nexternal int e;\n",
        ),
        (
            "members.dart",
            "class A {\n  // Reads.\n  @override\n  int get size => _size;\n  set size(int value) {\n    _size = value;\n  }\n\n  /// Adds.\n  A operator +(A other) => this;\n  int operator [](int i) => i;\n  void operator []=(int i, A a) {}\n  bool operator >=(A a) => true;\n  Future<Row> load<T>(int id, [Row? row, int n = 1]) async => row!;\n  static void run() {}\n  external void close();\n  int get open;\n  void Function() get on => run;\n}\n",
        ),
        (
            "constructors.dart",
            "class A extends B {\n  A(this.a, {super.key, required int b, void on(int c)?}) : c = (b), assert(b > 0), super.of(a) {\n    run();\n  }\n  A.named(int a) : this(a, b: 1);\n  const A.zero() : a = 0;\n  factory A.of(Row row) => A(row);\n  const factory A.other() = B<int>.made;\n  A.new();\n}\n",
        ),
        (
            "mixins.dart",
            "base mixin M<T> on A, B implements C {\n  int m = 1;\n  void f();\n}\n\nextension E<T> on List<T> {\n  T? get first2 => isEmpty ? null : this[0];\n  static int n = 1;\n}\n\nextension on int {\n  int twice() => this * 2;\n}\n\nextension type const Id(int value) implements int {\n  Id.of(String s) : this(int.parse(s));\n  bool get ok => value > 0;\n}\n",
        ),
        (
            "calls.dart",
            "void f() {\n  load(a, b.c, d: e);\n  a.b?.c(1).d!.e(f);\n  this.g();\n  super.h(x);\n  id<int>(3);\n  a.m<Row, int>(y);\n  new Row(1);\n  const p.Row<int>.named(2);\n  Box<int>.of(z);\n  Row.new(1);\n  (g)(1);\n  a[0](1);\n  g(a < b, c > d);\n  g(a < b, c > (d));\n  h = Row.new;\n}\n",
        ),
        (
            "locals.dart",
            "void f() {\n  final row = Row(1), next = 2;\n  Row other = load();\n  var a = b.load();\n  int? b;\n  late final List<Row> c;\n  const d = 1;\n  p.Row e = Row<int>();\n  (int, int) g = (1, 2);\n  final r = Row()..id = 1;\n  /// Helps.\n  int help(int x) => x;\n  go() async {}\n  void Function(int) h = help;\n  a ? b : c;\n  a as Row;\n}\n",
        ),
        (
            "cascades.dart",
            "void f() {\n  row\n    ..id = 1\n    ..names.add(a)\n    ..[0] = make(b)\n    ..open<int>(c)?.d![1].e();\n  x?..a()..b += 1;\n  y = z..run(d);\n}\n",
        ),
        (
            "collections.dart",
            "final a = <int>[1, ...b, ...?c, if (d) e else f(g), for (var i = 0; i < 3; i++) i];\nfinal h = {'a': 1, for (final k in l) k: m(n), if (o case int p) p: 1};\nfinal q = const <String, Row>{};\nfinal r = [?s, () => t, (u) { return u; }];\n",
        ),
        (
            "operators.dart",
            "void f() {\n  a = b ?? c || d && !e;\n  a >>= b >>> 1 >> 2 & ~c | d ^ -e;\n  a ??= b is! Row ? c as int? : d?[0];\n  ++a.b;\n  a[0]--;\n  a = b ? [c] : d?[e] ?? f;\n  x is Row<int> && y >= 1;\n  a ~/= .5 + 1e3 + 0xFF;\n}\n",
        ),
        (
            "patterns.dart",
            "void f() {\n  final (a, b: c) = pair;\n  var [d, ...e] = list;\n  (a, c) = (c, a);\n  for (final MapEntry(:key, value: v) in m.entries) {}\n  if (x case Row(id: > 1 && < 5, name: var n?) when n.ok()) g(n);\n  switch (x) {\n    case 1 || -2:\n    case const Row(1):\n      break;\n    case {'a': int k, ...}:\n      g(k);\n    l:\n    default:\n      g();\n  }\n  return switch (x) { p.Kind.big => 1, int y when (y) => 2, (_, null) => h(y), _ as int => 3 };\n}\n",
        ),
        (
            "async.dart",
            "Future<void> f() async {\n  await for (final a in b) {\n    await c.d(a);\n  }\n  final e = await load(f);\n  try {\n    await g();\n  } on p.Error<int> catch (e, s) {\n    rethrow;\n  } catch (_) {\n    throw Bad(e);\n  } finally {\n    close();\n  }\n}\n\nStream<int> h() async* {\n  yield 1;\n  yield* i(j);\n}\n\nIterable<int> k() sync* {}\n",
        ),
        (
            "strings.dart",
            "final a = 'x $b ${c.d(e)} \\'' \"y\" r'\\$z';\nfinal f = \"\"\"\n${g('${h(i)}')} \"q\"\n\"\"\";\nfinal j = #k.l;\nfinal m = #[]=;\n",
        ),
        (
            "statements.dart",
            "void f() {\n  a:\n  for (var i = 0, j = 1; i < j; i++, j--) {\n    if (b) continue a;\n    else break;\n  }\n  for (;;) {}\n  for (c in d) g(c);\n  do {\n    e();\n  } while (h(i));\n  while (k) ;\n  {\n    assert(l, m(n));\n  }\n}\n",
        ),
        (
            "annotations.dart",
            "@a.B(c, d())\n@e\n/// Runs.\nvoid f(@g int h, {@i(1) required Row j, covariant k = 1}) {}\n\n@l\nfinal m = 1;\n\nabstract class N {\n  /// Is lost.\n  @o\n  void p();\n  @q (int, int) r() => (1, 2);\n}\n",
        ),
        (
            "test/x_test.dart",
            "/* All /* of */ it. */\nvoid main() {\n  test('sql', () async {\n    db.query('select id from users');\n  });\n  setUp(() => _reset());\n}\n\nvoid _reset() {} // Behind.\nvoid open() {}\n",
        ),
        (
            "bin/tool.dart",
            "#!/usr/bin/env dart\n// Runs.\nvoid main(List<String> args) {}\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.dart", "void f() { a ?? throw b; }\n"),
        ("x.dart", "void f() { final s = 'open;\n}\n"),
        ("x.dart", "int a = 1 int b = 2;\n"),
        ("x.dart", "void f() { a + b = c; }\n"),
        ("x.dart", "void f() { g(a,, b); }\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        let mut failures = Vec::new();
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => failures.push(format!("given up: {path}")),
                Err(difference) => failures.push(format!("{path}: {difference}")),
            }
        }
        for (path, source) in BAIL_FIXTURES {
            if reader_parsed(path, source.as_bytes()).is_some() {
                failures.push(format!("read, but no Dart: {source}"));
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

    /// Name, qualifier and number of values of each call.
    fn calls(source: &str) -> Vec<(String, Option<String>, u8)> {
        reader_parsed("a.dart", source.as_bytes())
            .expect("a parsed file")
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
            .collect()
    }

    /// `this` is no node of its own in the tree, so the engine counts one value too few.
    #[test]
    fn this_is_a_value_of_a_call() {
        assert_eq!(
            calls("void f() { load(this, 1); a.b(this); }"),
            [
                ("b".to_owned(), Some("a".to_owned()), 1),
                ("load".to_owned(), None, 2)
            ]
        );
    }

    #[test]
    fn angles_compare_or_name_types() {
        assert_eq!(
            calls("void f() { g(a < b, c > (d)); h(a < b, c > d); }"),
            [
                ("a".to_owned(), None, 1),
                ("g".to_owned(), None, 1),
                ("h".to_owned(), None, 2)
            ]
        );
    }

    /// The query misses the form that the grammar has for a deferred import.
    #[test]
    fn deferred_imports_are_imports() {
        let parsed =
            reader_parsed("a.dart", b"import 'b.dart' deferred as c;\n").expect("a parsed file");
        let import = &parsed.facts.imports[0];
        assert_eq!(
            (import.spec.as_str(), import.alias.map(|name| name.as_str())),
            ("b.dart", Some("c"))
        );
    }

    /// The grammar knows `async*` only as one word.
    #[test]
    fn a_generator_can_have_a_gap() {
        let source = b"Stream<int> f() async * { yield g(1); }\n";
        let parsed = reader_parsed("a.dart", source).expect("a parsed file");
        assert_eq!(parsed.facts.symbols.len(), 1);
    }

    const SHELF_ROOT: &str = ".cache/corpus-snapshots/8fb55325c1bdb676e6c573c9d5163bc8829480cb1022418dea5f190349edb548/source/source";

    fn corpus_dart_files() -> Vec<PathBuf> {
        let mut pending = vec![PathBuf::from(SHELF_ROOT)];
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path
                .extension()
                .is_some_and(|extension| extension == "dart")
            {
                files.push(path);
            }
        }
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_dart_files();
        if files.is_empty() {
            return Err(format!("no Dart corpus files under {SHELF_ROOT}"));
        }
        let (mut identical, mut rejected) = (0usize, 0usize);
        let mut failures = Vec::new();
        for path in files.iter().take(limit) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            match check(&display, &source) {
                Ok(true) => identical += 1,
                Ok(false) => failures.push(format!("given up: {display}")),
                Err(diff) if diff.starts_with("coverage: fast Complete != engine ParseErrors") => {
                    rejected += 1;
                }
                Err(diff) => failures.push(format!("{display}: {diff}")),
            }
        }
        eprintln!("corpus identical={identical} rejected by the grammar={rejected}");
        if failures.is_empty() {
            return Ok(());
        }
        Err(failures.join("\n"))
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        corpus_matches(48)
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        corpus_matches(usize::MAX)
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("dart", check);
    }
}
