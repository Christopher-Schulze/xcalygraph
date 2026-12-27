//! Scala without a syntax tree: a parser by recursive descent over the tokens, for Scala 2 and 3,
//! with braces and with indentation. It states the facts of the tree-sitter engine
//! (`queries/scala.scm`) or gives up; where the grammar is wrong, it follows the language. The
//! oracle in this file proves both over fixtures, mutations and the os-lib corpus.

use super::lexer::{Tok, Token};
use super::scala_tokens;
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

/// Extracts Scala facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let mut toks = scala_tokens::tokens(text);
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
    for &token in &sig {
        let start = toks[token].start as usize;
        breaks.push(line_breaks(source.get(end..start).unwrap_or_default()));
        end = toks[token].end as usize;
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
        region: Region {
            newlines: true,
            width: 0,
            kind: RegionKind::Free,
        },
        region_end: usize::MAX,
        arrowless: false,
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

/// For each opening bracket, and each part of a text or XML literal that ends with `{`, the place
/// of what closes it. Nothing when they do not pair up.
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
            (Tok::Str | Tok::JsxText, _) => (
                part.starts_with(b"}").then_some(b'$'),
                part.ends_with(b"{").then_some(b'$'),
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

/// 0 when both sides of the gap stand on one line, 2 when an empty line parts them, else 1.
fn line_breaks(gap: &[u8]) -> u8 {
    let mut breaks = 0;
    let mut empty = false;
    for &byte in gap {
        if byte == b'\n' {
            if empty {
                return 2;
            }
            breaks = 1;
            empty = true;
        } else if !byte.is_ascii_whitespace() {
            empty = false;
        }
    }
    breaks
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionKind {
    /// A file, braces or brackets: only a bracket ends it.
    Free,
    /// Ends in front of a line that starts further left.
    Indented,
    /// `case` lines as far left as their `match`: ends at any other line there.
    Cases,
}

/// What holds between two brackets or as long as the lines are indented.
#[derive(Clone, Copy)]
struct Region {
    /// A line break can end a statement.
    newlines: bool,
    /// The column where its lines start.
    width: usize,
    kind: RegionKind,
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
    /// The line breaks in front of each token, by `line_breaks`.
    breaks: Vec<u8>,
    /// The token that is read next, as an index into `sig`.
    pos: usize,
    line_starts: Vec<usize>,
    package: Option<String>,
    defs: Vec<RawDef>,
    /// References in reading order; `assemble` keeps the best one of each place.
    emitted: Vec<RawRef<'a>>,
    bindings: Vec<RawBinding<'a>>,
    /// Where a function starts and the type of its result.
    returns: Vec<(usize, String)>,
    fields: Vec<RawField<'a>>,
    /// Where a call reads the environment, and the name.
    envs: Vec<(usize, &'a str)>,
    imports: Vec<Import>,
    region: Region,
    /// The token in front of which the last indented region ended.
    region_end: usize,
    /// `x =>` is no function here: in the guard of a `case`.
    arrowless: bool,
    depth: usize,
}

/// Words that are never a name.
fn is_reserved(text: &str) -> bool {
    matches!(
        text,
        "_" | "abstract"
            | "case"
            | "catch"
            | "class"
            | "def"
            | "do"
            | "else"
            | "extends"
            | "false"
            | "final"
            | "finally"
            | "for"
            | "forSome"
            | "if"
            | "implicit"
            | "import"
            | "lazy"
            | "match"
            | "new"
            | "null"
            | "object"
            | "override"
            | "package"
            | "private"
            | "protected"
            | "return"
            | "sealed"
            | "super"
            | "this"
            | "throw"
            | "trait"
            | "true"
            | "try"
            | "type"
            | "val"
            | "var"
            | "while"
            | "with"
            | "yield"
    )
}

/// Operator characters with a meaning of their own.
fn is_reserved_sign(text: &str) -> bool {
    matches!(
        text,
        "" | "("
            | ")"
            | "["
            | "]"
            | "{"
            | "}"
            | ","
            | ";"
            | "."
            | "'"
            | "="
            | "=>"
            | "⇒"
            | "?=>"
            | "=>>"
            | "<-"
            | "←"
            | "<:"
            | ">:"
            | "<%"
            | ":"
            | "#"
            | "@"
    )
}

const ARROWS: &[&str] = &["=>", "⇒", "?=>"];

/// Signs that end an expression and are no operators.
const CLOSING: &[&str] = &[
    ")", "]", "}", ",", ";", ":", "=", "=>", "?=>", "<-", "@", ".",
];

const UNARY: &[&str] = &["-", "+", "!", "~"];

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
    /// `name[Type]`, with the name if it stands alone.
    Generic(Option<usize>),
    /// `make(..)` of a plain name.
    Call(usize),
    /// Any other call.
    Applied,
    /// `new Row(..)`, with its type if it is only one.
    New(Option<Span>),
    /// A text alone.
    Text(usize),
    Other,
}

impl Shape {
    /// `=` can follow.
    fn is_place(self) -> bool {
        matches!(
            self,
            Self::Name(_) | Self::Member { .. } | Self::Call(_) | Self::Applied
        )
    }

    /// A block on the next line is an argument.
    fn takes_block(self) -> bool {
        self.is_place() || matches!(self, Self::Generic(_))
    }
}

/// The bytes of a type.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

/// A type that is a name, with the number of its arguments.
#[derive(Clone, Copy)]
struct Named {
    name: usize,
    count: u8,
}

/// The values between two parentheses.
#[derive(Clone, Copy)]
struct Items {
    count: u8,
    /// The first one, if it is a text.
    text: Option<usize>,
}

/// One more argument list in braces or behind `:`.
const BLOCK_ARGUMENT: Items = Items {
    count: 1,
    text: None,
};

/// Where a statement stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A file or the body of a package.
    File,
    Object,
    /// A class or trait.
    Type,
    Enum,
    /// Any other body or block.
    Other,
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
    imports: usize,
    region_end: usize,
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

    fn eat_any(&mut self, texts: &[&str]) -> bool {
        let found = self.any_of(self.pos, texts);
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

    /// `+`, `::` or `???`, but no sign of the language.
    fn is_sign(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Punct && !is_reserved_sign(self.text_of(index))
    }

    /// A name in letters or operator characters.
    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        (self.is_name(index) || self.is_sign(index))
            .then_some(())
            .ok_or(())?;
        if self.any_of(index, &["enum", "given", "then"]) {
            // Names of Scala 2, which the grammar takes for keywords.
            super::beyond_grammar();
        }
        self.pos += 1;
        Ok(index)
    }

    /// Where the source goes on behind the bracket that opens at `index`.
    fn after(&self, index: usize) -> usize {
        match self.closers.get(index) {
            Some(&close) if close != usize::MAX => close + 1,
            _ => self.sig.len(),
        }
    }

    fn breaks(&self, index: usize) -> u8 {
        self.breaks.get(index).copied().unwrap_or(1)
    }

    /// The first token of a line.
    fn starts_line(&self, index: usize) -> bool {
        index == 0 || self.breaks(index) > 0
    }

    fn column(&self, index: usize) -> usize {
        let byte = self.byte_of(index);
        let line = self.line_at(byte) as usize;
        let start = line
            .checked_sub(1)
            .and_then(|line| self.line_starts.get(line).copied())
            .unwrap_or_default();
        let before = self.text.get(start..byte).unwrap_or_default();
        before.chars().count()
    }

    /// How far the line is indented that the token stands on.
    fn indentation(&self, index: usize) -> usize {
        let line = self.line_at(self.byte_of(index)) as usize;
        let start = line
            .checked_sub(1)
            .and_then(|line| self.line_starts.get(line).copied())
            .unwrap_or_default();
        let rest = self.text.as_bytes().get(start..).unwrap_or_default();
        rest.iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count()
    }

    /// Where the lines start that the token at `index` begins.
    fn width_from(&self, index: usize) -> usize {
        if self.starts_line(index) {
            self.column(index)
        } else {
            self.indentation(index)
        }
    }

    /// The next part of a text or XML literal that is open.
    fn is_next_part(&self, index: usize) -> bool {
        matches!(self.tok(index).kind, Tok::Str | Tok::JsxText)
            && self.text_of(index).starts_with('}')
    }

    fn starts_text(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Str && !self.is_next_part(index)
    }

    fn starts_xml(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::JsxText && !self.is_next_part(index)
    }

    /// `case` of a clause, not of a class.
    fn at_clause(&self, index: usize) -> bool {
        self.is(index, "case") && !self.any_of(index + 1, &["class", "object"])
    }

    /// A line break behind the token can end a statement.
    fn can_end(&self, index: usize) -> bool {
        let text = self.text_of(index);
        match self.tok(index).kind {
            Tok::Word => {
                !is_reserved(text)
                    || matches!(
                        text,
                        "_" | "false" | "null" | "return" | "super" | "this" | "true" | "type"
                    )
            }
            Tok::Str | Tok::JsxText => !text.ends_with('{'),
            Tok::Punct => matches!(text, ")" | "]" | "}") || !is_reserved_sign(text),
            _ => true,
        }
    }

    /// A statement can start with the token.
    fn can_begin(&self, index: usize) -> bool {
        let text = self.text_of(index);
        match self.tok(index).kind {
            Tok::Word => {
                !self.at_clause(index)
                    && !matches!(
                        text,
                        "catch"
                            | "else"
                            | "extends"
                            | "finally"
                            | "forSome"
                            | "match"
                            | "then"
                            | "with"
                            | "yield"
                    )
            }
            Tok::Str | Tok::JsxText => !self.is_next_part(index),
            Tok::Punct => matches!(text, "(" | "{" | "@" | "'") || !is_reserved_sign(text),
            _ => true,
        }
    }

    /// An operator at the start of a line, with a gap and a value behind it, goes on with the
    /// expression of the line above.
    fn leads_infix(&self, index: usize) -> bool {
        let text = self.text_of(index);
        let operator = self.is_sign(index)
            || self.is_word(index)
                && text.ends_with(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '$')));
        let next = index + 1;
        operator
            && self.breaks(index) == 1
            && !self.glued(next)
            && self.breaks(next) == 0
            && self.starts_value(next)
    }

    /// A line break in front of the token ends a statement.
    /// `end if`, `end match`
    fn closes_marker(&self, index: usize) -> bool {
        index > 0 && self.is(index - 1, "end") && self.starts_line(index - 1)
    }

    fn ends_statement(&self, index: usize) -> bool {
        self.region.newlines
            && index > 0
            && self.breaks(index) > 0
            && (self.can_end(index - 1) || self.closes_marker(index - 1))
            && self.can_begin(index)
            && !self.leads_infix(index)
    }

    /// The indented region around the current place ends in front of the token.
    fn is_outside(&self, index: usize) -> bool {
        if self.region.kind == RegionKind::Free || self.breaks(index) == 0 {
            return false;
        }
        let column = self.column(index);
        (column < self.region.width
            || self.region.kind == RegionKind::Cases
                && column == self.region.width
                && !self.at_clause(index))
            && !self.leads_infix(index)
    }

    /// The expression cannot go on with the next token.
    fn stops(&self) -> bool {
        self.ends_statement(self.pos) || self.is_outside(self.pos)
    }

    /// A deeper indented region starts here.
    fn opens_region(&self) -> bool {
        self.starts_line(self.pos)
            && !self.any_of(
                self.pos,
                &[
                    "", ")", "]", "}", ",", ";", ".", "else", "catch", "finally", "yield", "do",
                    "then",
                ],
            )
            && !self.is_next_part(self.pos)
            && self.column(self.pos) > self.region.width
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
            imports: self.imports.len(),
            region_end: self.region_end,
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
        self.imports.truncate(mark.imports);
        self.region_end = mark.region_end;
        self.depth = mark.depth;
    }

    /// Reads what can also be something else: takes everything back when it does not fit.
    fn attempt<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Option<T> {
        let mark = self.mark();
        let (region, arrowless) = (self.region, self.arrowless);
        let result = read(self).ok();
        if result.is_none() {
            self.back(&mark);
            self.region = region;
            self.arrowless = arrowless;
        }
        result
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

    fn within<T>(&mut self, region: Region, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let region = std::mem::replace(&mut self.region, region);
        let arrowless = std::mem::replace(&mut self.arrowless, false);
        let result = read(self);
        self.region = region;
        self.arrowless = arrowless;
        result
    }

    /// Reads what stands in parentheses or square brackets, where line breaks mean nothing.
    fn enclosed<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let region = Region {
            newlines: false,
            width: self.indentation(self.pos.saturating_sub(1)),
            kind: RegionKind::Free,
        };
        self.within(region, read)
    }

    /// Reads statements in braces, from behind the brace on.
    fn opened<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let region = Region {
            newlines: true,
            width: self.width_from(self.pos),
            kind: RegionKind::Free,
        };
        self.within(region, read)
    }

    fn braces<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        self.expect("{")?;
        let result = self.opened(read)?;
        self.expect("}")?;
        Ok(result)
    }

    /// Reads lines that are indented deeper than the ones around them.
    fn indented<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let region = Region {
            newlines: true,
            width: self.column(self.pos),
            kind: RegionKind::Indented,
        };
        let result = self.within(region, read)?;
        self.region_end = self.pos;
        Ok(result)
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

    fn qualifier(&self, start: usize, end: usize) -> String {
        let object = Span {
            start: self.byte_of(start),
            end: self.end_of(end),
        };
        facts::clip_receiver(self.source(object), facts::QUALIFIER_TEXT_BUDGET)
    }

    /// A type or extractor at the end of the names that start at `first`.
    fn emit_type(&mut self, first: usize, last: usize) {
        let qualifier = (last > first).then(|| self.qualifier(first, last - 2));
        self.emit(RefKind::Type, last, qualifier, NO_ARITY);
    }

    /// Adds the definition from the token at `start` to the last one read, unless its name is an
    /// operator, which the query does not list. `doc` is the token below its comment.
    fn define(
        &mut self,
        start: usize,
        doc: Option<usize>,
        name: usize,
        kind: SymKind,
        body: Option<usize>,
    ) {
        if !self.is_word(name) && kind != SymKind::Alias {
            return;
        }
        let doc = doc.map(|doc| self.doc_for(doc)).unwrap_or_default();
        if !doc.is_empty() && start > 0 && self.is(start - 1, "=>") {
            // The grammar puts the first comment of a function in front of its block.
            super::beyond_grammar();
        }
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end_of(self.pos - 1),
            name,
            kind,
            body: body.map(|body| self.byte_of(body)),
            doc,
        });
    }

    fn bind(&mut self, start: usize, name: usize, type_name: String, declared: bool) {
        self.bindings.push(RawBinding {
            position: self.byte_of(start),
            name: self.text_of(name),
            type_name,
            declared,
        });
    }

    fn declared_type(&self, span: Span) -> String {
        engine::declared_type(self.path, self.source(span))
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    fn add_field(&mut self, start: usize, name: usize, span: Span) {
        self.fields.push(RawField {
            position: self.byte_of(start),
            name: self.text_of(name),
            type_name: engine::field_type(self.path, self.source(span)),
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

    /// The comments in front of the first code.
    fn file_doc(&self) -> String {
        let end = self.sig.first().copied().unwrap_or(self.toks.len() - 1);
        let mut lines: Vec<String> = Vec::new();
        for token in &self.toks[..end] {
            let text = self
                .text
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if !text.starts_with("#!") {
                lines.push(super::strip_comment(
                    text.trim_start_matches("//!").trim_start_matches("/*!"),
                ));
            }
        }
        facts::clip_space(&lines.join(" "), 400)
    }
}

// ---- types ----

impl<'a> Skim<'a> {
    fn a_type(&mut self) -> Bail<Span> {
        let start = self.pos;
        self.deeper(Self::whole_type)?;
        Ok(self.span(start))
    }

    /// `A => B`, `[X] =>> F[X]`, `A match { case B => C }`, `A forSome { type B }`
    fn whole_type(&mut self) -> Bail<()> {
        if self.pos > 0 && self.any_of(self.pos - 1, ARROWS) && self.starts_line(self.pos) {
            // The result of a function type on a line of its own.
            super::beyond_grammar();
        }
        if self.at("[") {
            self.type_parameters()?;
            self.eat_any(&["=>>", "=>", "⇒", "?=>"])
                .then_some(())
                .ok_or(())?;
            return self.a_type().map(|_| ());
        }
        self.infix_type()?;
        if self.eat_any(ARROWS) || self.eat_any(&["->", "?->"]) {
            self.capture_set();
            return self.a_type().map(|_| ());
        }
        if self.at("match") && !self.is_outside(self.pos) {
            self.pos += 1;
            return self.clauses(Self::type_clause);
        }
        if self.eat("forSome") {
            return self.braces(|skim| skim.statements(Place::Other));
        }
        Ok(())
    }

    /// `case List[t] => t` of a match type
    fn type_clause(&mut self) -> Bail<()> {
        self.pos += 1;
        self.infix_type()?;
        self.eat_any(ARROWS).then_some(()).ok_or(())?;
        self.a_type()?;
        self.eat(";");
        Ok(())
    }

    /// `{a, b}` behind `^` and `->`
    fn capture_set(&mut self) {
        if self.at("{") {
            self.pos = self.after(self.pos);
        }
    }

    /// `A`, `A | B`, `A Or B`
    fn infix_type(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.compound_type()?;
            loop {
                if skim.stops() || !(skim.is_sign(skim.pos) || skim.is_type_operator()) {
                    return Ok(());
                }
                if skim.at("macro") || skim.at("<") {
                    super::beyond_grammar();
                }
                if skim.at("^") && (!skim.starts_type(skim.pos + 1) || skim.is(skim.pos + 1, "{")) {
                    skim.pos += 1;
                    skim.capture_set();
                    continue;
                }
                if !skim.starts_type(skim.pos + 1) {
                    return Ok(());
                }
                skim.pos += 1;
                skim.compound_type()?;
            }
        })
    }

    fn is_type_operator(&self) -> bool {
        self.is_name(self.pos) && !self.any_of(self.pos, &["as", "derives", "then", "uses"])
    }

    fn starts_type(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Word => {
                self.is_name(index)
                    || self.any_of(index, &["_", "this", "super", "true", "false", "null"])
            }
            Tok::Punct => self.any_of(index, &["(", "{", "?"]) || self.is_sign(index),
            Tok::Str | Tok::JsxText => self.starts_text(index),
            _ => true,
        }
    }

    /// `A with B { def c: Int }`
    fn compound_type(&mut self) -> Bail<()> {
        if !self.at("{") {
            self.annotated_type()?;
            while self.leads_mixin() {
                self.pos += 1;
                if self.starts_line(self.pos) {
                    super::beyond_grammar();
                }
                self.annotated_type()?;
            }
        }
        if self.at("{") && self.breaks(self.pos) == 0 {
            self.braces(|skim| {
                skim.self_type();
                skim.statements(Place::Other)
            })?;
        }
        Ok(())
    }

    /// `with` and a type, not the body of an instance.
    fn leads_mixin(&self) -> bool {
        let next = self.pos + 1;
        let body = self.starts_line(next)
            && (self.any_of(next, &["@", "import", "export"])
                || self.definition_word(next, Place::Other).is_some());
        self.at("with") && self.starts_type(next) && !self.is(next, "{") && !body
    }

    /// A type with annotations behind it. Returns its name if it is only one.
    fn annotated_type(&mut self) -> Bail<Option<Named>> {
        let mut named = self.deeper(Self::simple_type)?;
        while self.at("@") && !self.stops() {
            self.annotation(false)?;
            named = None;
        }
        Ok(named)
    }

    fn simple_type(&mut self) -> Bail<Option<Named>> {
        let first = self.pos;
        let mut named = None;
        match self.tok(first).kind {
            Tok::Number => self.pos += 1,
            Tok::Rune if self.text_of(first).ends_with('\'') => self.pos += 1,
            Tok::Str if self.starts_text(first) && !self.text_of(first).ends_with('{') => {
                self.pos += 1;
            }
            Tok::Word if self.any_of(first, &["true", "false", "null"]) => self.pos += 1,
            Tok::Word if self.is(first, "_") => {
                self.pos += 1;
                self.type_bounds()?;
                if !self.at("[") {
                    return Ok(None);
                }
            }
            Tok::Word if self.is(first, "$") && self.any_of(first + 1, &["{", "["]) => {
                self.splice()?;
                return Ok(None);
            }
            Tok::Word => {
                let last = self.type_path()?;
                if let Some(last) = last {
                    self.emit_type(first, last);
                    named = (last == first).then_some(Named {
                        name: last,
                        count: 0,
                    });
                }
            }
            Tok::Punct => match self.text_of(first) {
                "(" => self.type_list()?,
                "-" if self.tok(first + 1).kind == Tok::Number => self.pos += 2,
                "+" | "-" if self.is(first + 1, "_") => self.pos += 2,
                // `?` and the `*` of a type without its argument stand for no type.
                "?" => {
                    self.pos += 1;
                    self.type_bounds()?;
                }
                "*" if self.any_of(first + 1, &[",", "]"]) => self.pos += 1,
                _ if self.is_sign(first) => {
                    self.pos += 1;
                    self.emit_type(first, first);
                    named = Some(Named {
                        name: first,
                        count: 0,
                    });
                }
                _ => return Err(()),
            },
            _ => return Err(()),
        }
        let mut lists = 0;
        loop {
            if self.at("[") {
                let count = self.type_arguments()?;
                lists += 1;
                named = named
                    .filter(|_| lists == 1)
                    .map(|named| Named { count, ..named });
            } else if self.eat("#") {
                let name = self.name()?;
                self.emit_type(name, name);
                named = None;
            } else {
                return Ok(named);
            }
        }
    }

    /// `a.b.Row`: its last name; nothing for `a.type`.
    fn type_path(&mut self) -> Bail<Option<usize>> {
        let mut last = self.pos;
        (self.is_name(last) || self.any_of(last, &["this", "super"]))
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        while self.at(".") {
            if self.starts_line(self.pos) {
                super::beyond_grammar();
            }
            self.pos += 1;
            if self.eat("type") {
                return Ok(None);
            }
            last = self.pos;
            if !self.eat("this") && !self.eat("super") {
                self.name()?;
            }
        }
        Ok(Some(last))
    }

    /// `>: A <: B`
    fn type_bounds(&mut self) -> Bail<()> {
        while self.eat_any(&[">:", "<:", "<%"]) {
            if self.at("{") {
                self.capture_set();
            } else {
                self.a_type()?;
            }
        }
        Ok(())
    }

    /// `[A, size = B]`
    fn type_arguments(&mut self) -> Bail<u8> {
        self.expect("[")?;
        self.enclosed(|skim| {
            let mut count = 0usize;
            loop {
                if skim.is_name(skim.pos) && skim.is(skim.pos + 1, "=") {
                    skim.pos += 2;
                }
                skim.a_type()?;
                count += 1;
                let more = skim.eat(",");
                if skim.eat("]") {
                    return Ok(u8::try_from(count).unwrap_or(NO_ARITY - 1));
                }
                more.then_some(()).ok_or(())?;
            }
        })
    }

    /// `(A, b: B, => C, D*)`
    fn type_list(&mut self) -> Bail<()> {
        if self.is(self.pos + 1, ")") && !self.any_of(self.pos + 2, &["=>", "?=>", "->"]) {
            // `()` is a value; only a function has it in its type.
            return Err(());
        }
        self.expect("(")?;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                if skim.any_of(skim.pos, &["erased", "implicit", "using"])
                    && skim.starts_type(skim.pos + 1)
                {
                    skim.pos += 1;
                }
                if skim.is_name(skim.pos) && skim.is(skim.pos + 1, ":") {
                    super::beyond_grammar();
                    skim.pos += 2;
                }
                skim.parameter_type()?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// `A`, `=> A` or `A*`
    fn parameter_type(&mut self) -> Bail<Span> {
        let start = self.pos;
        if self.eat_any(&["=>", "⇒", "->", "?->"]) {
            self.capture_set();
        }
        self.a_type()?;
        self.eat("*");
        Ok(self.span(start))
    }

    /// `[+A <: B : Ordering, F[_]]` of a declaration
    fn type_parameters(&mut self) -> Bail<()> {
        self.expect("[")?;
        self.enclosed(|skim| {
            loop {
                while skim.at("@") {
                    skim.annotation(false)?;
                }
                if !skim.is(skim.pos + 1, "]") && !skim.is(skim.pos + 1, ",") {
                    skim.eat_any(&["+", "-"]);
                }
                if !skim.eat("_") {
                    skim.name()?;
                }
                skim.eat("^");
                if skim.at("[") {
                    skim.deeper(Self::type_parameters)?;
                }
                skim.type_bounds()?;
                while skim.eat(":") {
                    skim.context_bounds()?;
                }
                let more = skim.eat(",");
                if skim.eat("]") {
                    return Ok(());
                }
                more.then_some(()).ok_or(())?;
            }
        })
    }

    /// `Ordering`, `Ordering as order` or `{Ordering, Show}`
    fn context_bounds(&mut self) -> Bail<()> {
        if !self.eat("{") {
            return self.context_bound();
        }
        loop {
            self.context_bound()?;
            let more = self.eat(",");
            if self.eat("}") {
                return Ok(());
            }
            more.then_some(()).ok_or(())?;
        }
    }

    fn context_bound(&mut self) -> Bail<()> {
        self.a_type()?;
        if self.eat("as") {
            self.name()?;
        }
        Ok(())
    }

    /// `@a.Named("x")(y)`. A constructor stands behind at most one list of values, and a list
    /// that nothing follows belongs to the constructor.
    fn annotation(&mut self, constructor: bool) -> Bail<()> {
        self.expect("@")?;
        // `@Inject`, `@(Inject @field)`
        let plain = self.is_word(self.pos) || self.at("(") && self.is_word(self.pos + 1);
        plain.then_some(()).ok_or(())?;
        self.deeper(Self::simple_type)?;
        if !constructor {
            while self.at("(") && !self.stops() {
                self.items()?;
            }
            return Ok(());
        }
        let after = self.after(self.pos);
        if self.at("(")
            && (after == self.pos + 2 || self.any_of(after, &["(", "@", "private", "protected"]))
        {
            self.items()?;
        }
        Ok(())
    }
}

// ---- statements and definitions ----

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        self.region.width = self.width_from(0);
        self.statements(Place::File)?;
        (self.pos >= self.sig.len()).then_some(()).ok_or(())
    }

    /// Nothing more of a list of statements stands here.
    fn block_ends(&self, place: Place) -> bool {
        let text = self.text_of(self.pos);
        matches!(
            text,
            "" | ")" | "]" | "}" | "else" | "catch" | "finally" | "then" | "yield"
        ) || self.is_next_part(self.pos)
            || place != Place::Enum && self.at_clause(self.pos)
            || self.is_outside(self.pos)
            || self.region.kind != RegionKind::Free
                && (text == "," || text == "do" && self.breaks(self.pos) == 0)
    }

    fn statements(&mut self, place: Place) -> Bail<()> {
        let mut ended = false;
        loop {
            let first = self.pos;
            let odd = self.region.kind != RegionKind::Free
                || self.glued(self.pos + 1)
                || self.is(self.pos + 1, "}")
                || self.pos > 0 && self.closes_marker(self.pos - 1);
            if self.at(";") && odd {
                // `;` in an indented block moves its end for the grammar.
                super::beyond_grammar();
            }
            while self.eat(";") {}
            // The grammar takes one `;`, and only behind a statement.
            if self.pos > first + usize::from(ended && !self.starts_line(first)) {
                super::beyond_grammar();
            }
            if self.block_ends(place) {
                return Ok(());
            }
            self.deeper(|skim| skim.statement(place))?;
            ended = true;
            let separated = self.at(";")
                || self.block_ends(place)
                || self.ends_statement(self.pos)
                || self.breaks(self.pos) > 0
                    && (self.region_end == self.pos
                        || place == Place::Enum && self.at_clause(self.pos));
            separated.then_some(()).ok_or(())?;
        }
    }

    fn statement(&mut self, place: Place) -> Bail<()> {
        let next = self.pos + 1;
        match self.text_of(self.pos) {
            "import" => return self.import(),
            "export" if self.is_name(next) && self.breaks(next) == 0 => return self.export(),
            "package" => return self.package(),
            "case" if place == Place::Enum => return self.enum_case(self.pos),
            // A marker that fits no definition or expression.
            "end" if self.is_word(next) && self.breaks(next) == 0 && self.starts_line(next + 1) => {
                return Err(());
            }
            _ => {}
        }
        if self.at("@") || self.definition_word(self.pos, place).is_some() {
            return self.definition(place);
        }
        if place == Place::Other && self.block_parameters()? {
            return self.statements(Place::Other);
        }
        self.expression().map(|_| ())
    }

    /// The keyword of the definition whose modifiers start at `index`.
    fn definition_word(&self, index: usize, place: Place) -> Option<usize> {
        let mut at = index;
        loop {
            let next = at + 1;
            match self.text_of(at) {
                "private" | "protected" => {
                    at = if self.is(next, "[") {
                        if !self.is_word(next + 1) || !self.is(next + 2, "]") {
                            return None;
                        }
                        next + 3
                    } else {
                        next
                    }
                }
                "abstract" | "final" | "sealed" | "implicit" | "lazy" | "override" => at = next,
                "val" | "var" | "def" | "type" | "class" | "trait" | "object" => return Some(at),
                "case" if self.any_of(next, &["class", "object"]) => return Some(next),
                "case" if place == Place::Enum && at > index => return Some(at),
                "enum" if self.is_name(next) && self.breaks(next) == 0 => return Some(at),
                "given" if self.starts_given(at) => return Some(at),
                "extension" if self.starts_extension(at) => return Some(at),
                "inline" | "open" | "opaque" | "infix" | "transparent" | "erased" | "tracked"
                | "into" | "update" | "consume"
                    if self.is_word(next) =>
                {
                    at = next;
                }
                _ => return None,
            }
        }
    }

    /// `given (x: A) => B`, but not the call `given(a).b()`.
    fn starts_given(&self, index: usize) -> bool {
        let next = index + 1;
        if self.is(next, "(") {
            let after = self.after(next);
            let goes_on = self.any_of(after, &["=>", "⇒", ":", "(", "with"]);
            if !goes_on || self.is(after, "(") && !self.names_type(next + 1) {
                return false;
            }
            return true;
        }
        self.breaks(next) == 0
            && (self.is(next, "[")
                || self.is_name(next)
                || self.is_sign(next) && !self.is_word(next + 1))
    }

    /// `name :` or `using name`
    fn names_type(&self, index: usize) -> bool {
        self.is_name(index) && self.is(index + 1, ":") || self.any_of(index, &["implicit", "using"])
    }

    /// `extension [A](a: A)` in front of a method, but not the call `extension(a)`.
    fn starts_extension(&self, index: usize) -> bool {
        let mut at = index + 1;
        if self.is(at, "[") {
            at = self.after(at);
        }
        if !self.is(at, "(") {
            return false;
        }
        while self.is(at, "(") {
            at = self.after(at);
        }
        at += usize::from(self.is(at, "{"));
        self.any_of(at, &["@", "export"]) || self.definition_word(at, Place::Other).is_some()
    }

    fn definition(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        while self.at("@") {
            self.annotation(false)?;
        }
        let word = if place == Place::Enum && self.at("case") {
            self.pos
        } else {
            self.definition_word(self.pos, place).ok_or(())?
        };
        self.pos = word + 1;
        match self.text_of(word) {
            "val" | "var" => self.variable(start, place, self.is(word, "val")),
            "def" => self.function(start),
            "type" => self.alias(start),
            "class" => self.class(start, SymKind::Class),
            "trait" => self.class(start, SymKind::Iface),
            "object" => self.object(start),
            "enum" => self.enumeration(start),
            "given" => self.given(),
            "extension" => self.extension(),
            _ => self.enum_case(word),
        }
    }

    /// `end name` or `end if` behind what it closes.
    fn end_marker(&mut self, words: &[&str]) {
        let word = self.pos + 1;
        if self.at("end")
            && self.breaks(self.pos) > 0
            && !self.is_outside(self.pos)
            && self.any_of(word, words)
            && self.breaks(word) == 0
            && self.starts_line(word + 1)
        {
            self.pos += 2;
        }
    }

    /// `package a.b`, `package a { .. }`, `package object a { .. }`
    fn package(&mut self) -> Bail<()> {
        self.pos += 1;
        if self.eat("object") {
            let name = self.name()?;
            self.supertypes()?;
            self.template(Place::Other)?;
            self.end_marker(&[self.text_of(name)]);
            return Ok(());
        }
        let start = self.pos;
        self.name()?;
        while self.eat(".") {
            self.name()?;
        }
        let last = self.pos - 1;
        if self.package.is_none() {
            self.package = Some(engine::unquote(self.source(self.span(start))).to_owned());
        }
        if self.at("{") && self.breaks(self.pos) == 1 {
            super::beyond_grammar();
        }
        self.template(Place::File)?;
        self.end_marker(&[self.text_of(last)]);
        Ok(())
    }

    fn import(&mut self) -> Bail<()> {
        let start = self.pos;
        self.import_paths()?;
        if self.sig[self.pos - 1] - self.sig[start] >= self.pos - start {
            // The engine reads the words of a comment as names.
            super::beyond_grammar();
        }
        let mut text = String::new();
        for index in start..self.pos {
            if index > start && !self.glued(index) {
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

    /// The query has no pattern for it.
    fn export(&mut self) -> Bail<()> {
        self.import_paths()
    }

    /// `a.b.C, d.{E, F => G, given H, _}` behind `import` or `export`
    fn import_paths(&mut self) -> Bail<()> {
        self.pos += 1;
        loop {
            if !self.eat("this") {
                self.name()?;
            }
            while self.eat(".") {
                if self.at("{") {
                    self.selectors_of_import()?;
                    break;
                }
                if self.import_all()? {
                    break;
                }
                if !self.eat("this") {
                    self.name()?;
                }
            }
            if self.at("as") && self.breaks(self.pos) == 0 {
                self.pos += 1;
                if !self.eat("_") {
                    self.name()?;
                }
            }
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    /// `_`, `*`, `given` or `given A`
    fn import_all(&mut self) -> Bail<bool> {
        if self.eat("_") || self.eat("*") {
            return Ok(true);
        }
        if !self.eat("given") {
            return Ok(false);
        }
        if self.starts_type(self.pos) && !self.stops() {
            self.a_type()?;
        }
        Ok(true)
    }

    fn selectors_of_import(&mut self) -> Bail<()> {
        self.expect("{")?;
        self.enclosed(|skim| {
            while !skim.eat("}") {
                if !skim.import_all()? {
                    skim.name()?;
                    if skim.eat_any(&["=>", "⇒", "as"]) && !skim.eat("_") {
                        skim.name()?;
                    }
                }
                if !skim.eat(",") {
                    return skim.expect("}");
                }
            }
            Ok(())
        })
    }

    /// Everything behind `class` or `trait`.
    fn class(&mut self, start: usize, kind: SymKind) -> Bail<()> {
        let name = self.name()?;
        self.constructor()?;
        self.supertypes()?;
        let body = self.template(Place::Type)?;
        self.end_marker(&[self.text_of(name)]);
        self.define(start, Some(start), name, kind, body);
        Ok(())
    }

    /// `[A] @Inject() private (val a: A)(implicit b: B)` behind the name of a class
    fn constructor(&mut self) -> Bail<()> {
        if self.at("[") {
            self.type_parameters()?;
        }
        while self.at("@") && self.breaks(self.pos) == 0 {
            self.annotation(true)?;
        }
        if self.any_of(self.pos, &["private", "protected"]) && self.breaks(self.pos) == 0 {
            self.pos += 1;
            if self.at("[") {
                self.pos = self.after(self.pos);
            }
        }
        while self.at("(") && self.breaks(self.pos) < 2 {
            self.parameters(true)?;
        }
        Ok(())
    }

    /// `(using a: A, b: B = c)` of a method, or of a class, whose parameters are fields.
    fn parameters(&mut self, fields: bool) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            if skim.at("using") && skim.is(skim.pos + 1, ":") {
                super::beyond_grammar();
            }
            if skim.at("using") && !skim.is(skim.pos + 1, ":") {
                skim.pos += 1;
                if !skim.starts_parameter() {
                    // `(using Ordering[A], Show[A])`
                    loop {
                        skim.parameter_type()?;
                        let more = skim.eat(",");
                        if skim.eat(")") {
                            return Ok(());
                        }
                        more.then_some(()).ok_or(())?;
                    }
                }
            } else {
                skim.eat("implicit");
            }
            while !skim.eat(")") {
                skim.parameter(fields)?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// The name of a parameter stands here, behind annotations and modifiers.
    fn starts_parameter(&self) -> bool {
        self.at("@")
            || self.is(self.pos + 1, ":")
            || self.is_word(self.pos + 1) && !self.is(self.pos + 1, "with") && {
                let mut at = self.pos;
                while self.is_word(at) {
                    at += 1;
                }
                self.is(at, ":")
            }
    }

    fn parameter(&mut self, field: bool) -> Bail<()> {
        const MODIFIERS: &[&str] = &[
            "abstract", "consume", "erased", "final", "implicit", "inline", "into", "lazy",
            "override", "sealed", "tracked", "update", "val", "var",
        ];
        let start = self.pos;
        while self.at("@") {
            self.annotation(false)?;
        }
        while !self.any_of(self.pos + 1, &[":", ",", ")", "="]) {
            if self.any_of(self.pos, &["private", "protected"]) {
                self.pos += 1;
                if self.at("[") {
                    self.pos = self.after(self.pos);
                }
            } else {
                self.eat_any(MODIFIERS).then_some(()).ok_or(())?;
            }
        }
        let name = self.name()?;
        if self.eat(":") {
            let span = self.parameter_type()?;
            if self.is_word(name) {
                self.bind(start, name, self.declared_type(span), true);
                if field {
                    self.add_field(start, name, span);
                }
            }
        } else if !field {
            return Err(());
        }
        if self.eat("=") {
            self.expression()?;
        }
        Ok(())
    }

    /// `extends A(1) with B derives C`
    fn supertypes(&mut self) -> Bail<()> {
        if self.eat("extends") {
            if self.at("{") && self.is(self.after(self.pos), "with") {
                self.template(Place::Other)?;
                self.pos += 1;
            }
            loop {
                if let (Some(named), _) = self.created_type()? {
                    self.emit(RefKind::Inherit, named.name, None, named.count);
                }
                if !self.eat("with") && !self.eat(",") {
                    break;
                }
            }
        }
        if self.any_of(self.pos, &["derives", "uses"])
            && self.is_name(self.pos + 1)
            && self.breaks(self.pos) < 2
        {
            self.pos += 1;
            loop {
                let first = self.pos;
                let last = self.type_path()?.ok_or(())?;
                self.emit_type(first, last);
                if !self.eat(",") {
                    break;
                }
            }
        }
        Ok(())
    }

    /// `A[B](1)(2)`: its name if it is only one, and the values of its first list.
    fn created_type(&mut self) -> Bail<(Option<Named>, u8)> {
        let named = self.annotated_type()?;
        let mut arity = NO_ARITY;
        while self.at("(") && !self.stops() {
            let items = self.items()?;
            if arity == NO_ARITY {
                arity = items.count;
            }
        }
        Ok((named, arity))
    }

    /// A body in braces or behind `:`, if there is one.
    fn template(&mut self, place: Place) -> Bail<Option<usize>> {
        let body = self.pos;
        if self.at("{") && self.breaks(body) < 2 && !self.is_outside(body) {
            self.braces(|skim| skim.members(place))?;
            return Ok(Some(body));
        }
        if self.at(":") {
            self.pos += 1;
            self.opens_region().then_some(()).ok_or(())?;
            self.indented(|skim| skim.members(place))?;
            return Ok(Some(body));
        }
        Ok(None)
    }

    fn members(&mut self, place: Place) -> Bail<()> {
        self.self_type();
        self.statements(place)
    }

    /// `self: A =>` at the start of a body
    fn self_type(&mut self) {
        let named = self.is_name(self.pos) || self.any_of(self.pos, &["_", "this"]);
        if !named {
            return;
        }
        let next = self.pos + 1;
        if self.any_of(next, &["=>", "⇒"]) {
            self.pos += 2;
        } else if self.is(next, ":") {
            self.attempt(|skim| {
                skim.pos += 2;
                skim.infix_type()?;
                skim.eat_any(&["=>", "⇒"]).then_some(()).ok_or(())
            });
        }
        if self.pos > next && self.starts_line(self.pos) && self.region.kind == RegionKind::Free {
            self.region.width = self.column(self.pos);
        }
    }

    fn object(&mut self, start: usize) -> Bail<()> {
        let name = self.name()?;
        self.supertypes()?;
        let body = self.template(Place::Object)?;
        self.end_marker(&[self.text_of(name)]);
        self.define(start, Some(start), name, SymKind::Class, body);
        Ok(())
    }

    fn enumeration(&mut self, start: usize) -> Bail<()> {
        let name = self.name()?;
        self.constructor()?;
        self.supertypes()?;
        let body = self.template(Place::Enum)?;
        body.is_some().then_some(()).ok_or(())?;
        self.end_marker(&[self.text_of(name)]);
        self.define(start, Some(start), name, SymKind::Enum, body);
        Ok(())
    }

    /// `case Red, Green`, `case Rgb(value: Int) extends Color(value)`
    fn enum_case(&mut self, word: usize) -> Bail<()> {
        // Behind annotations and modifiers the engine finds no comment, and with several names
        // none that belongs to one of them.
        let plain = self.pos == word;
        self.pos = word + 1;
        let first = self.pos;
        loop {
            let name = self.name()?;
            let full = self.any_of(self.pos, &["[", "("]);
            if full {
                self.constructor()?;
            }
            if self.at("extends") {
                self.supertypes()?;
            }
            let more = !full && self.at(",");
            let doc = (plain && name == first && !more).then_some(word);
            let kind = if full { SymKind::Class } else { SymKind::Const };
            self.define(name, doc, name, kind, None);
            if !more {
                return Ok(());
            }
            self.pos += 1;
        }
    }

    /// `type Row[A] <: B = C`
    fn alias(&mut self, start: usize) -> Bail<()> {
        if self.starts_line(self.pos) {
            super::beyond_grammar();
        }
        let name = self.name()?;
        self.eat("^");
        if self.at("[") {
            self.type_parameters()?;
        }
        self.type_bounds()?;
        while self.eat(":") {
            self.context_bounds()?;
        }
        if self.eat("=") {
            if self.opens_region() {
                self.indented(|skim| skim.a_type().map(|_| ()))?;
            } else {
                self.a_type()?;
            }
        }
        self.define(start, Some(start), name, SymKind::Alias, None);
        Ok(())
    }

    /// Everything behind `val` or `var`.
    fn variable(&mut self, start: usize, place: Place, fixed: bool) -> Bail<()> {
        let first = self.pos;
        self.binding_pattern()?;
        let single = self.pos == first + 1 && self.is_name(first);
        let mut names = single || self.pos == first + 1 && self.is_sign(first);
        let mut name = single.then_some(first);
        while self.eat(",") {
            names &= self.is_name(self.pos) || self.is_sign(self.pos);
            self.binding_pattern()?;
            name = None;
        }
        let typed = if self.eat(":") {
            Some(self.a_type()?)
        } else {
            None
        };
        if !self.eat("=") {
            // A declaration, which the query does not list.
            (names && typed.is_some()).then_some(()).ok_or(())?;
            return Ok(());
        }
        let value = self.body()?;
        if let (true, Shape::Name(value)) = (fixed, value) {
            self.emit(RefKind::Value, value, None, NO_ARITY);
        }
        let word = if fixed { "val" } else { "var" };
        self.end_marker(&[word, name.map_or(word, |name| self.text_of(name))]);
        let Some(name) = name else { return Ok(()) };
        if fixed {
            self.bind_value(start, name, typed, value);
            match place {
                Place::File => self.define(start, Some(start), name, SymKind::Var, None),
                Place::Object => self.define(start, Some(start), name, SymKind::Const, None),
                _ => {}
            }
        }
        if let Some(span) = typed.filter(|_| matches!(place, Place::Object | Place::Type)) {
            self.add_field(start, name, span);
        }
        Ok(())
    }

    /// `val row: Row = ..`: what is created says more than the written type, and that more than
    /// the function that is called.
    fn bind_value(&mut self, start: usize, name: usize, typed: Option<Span>, value: Shape) {
        match value {
            Shape::New(Some(span)) => {
                self.bind(start, name, self.declared_type(span), true);
            }
            Shape::Call(callee) => {
                let callee = self.text_of(callee);
                let first = callee.as_bytes().first().copied().unwrap_or_default();
                if first.is_ascii_uppercase() {
                    self.bind(start, name, engine::type_name(callee), true);
                } else if let Some(span) = typed {
                    self.bind(start, name, self.declared_type(span), true);
                } else if first.is_ascii_lowercase() || first == b'_' {
                    self.bind(start, name, format!("{callee}()"), false);
                }
            }
            _ => {
                if let Some(span) = typed {
                    self.bind(start, name, self.declared_type(span), true);
                }
            }
        }
    }

    /// Everything behind `def`.
    fn function(&mut self, start: usize) -> Bail<()> {
        let name = self.pos;
        if !self.eat("this") {
            self.name()?;
        }
        let mut lists = false;
        loop {
            if self.at("[") {
                self.type_parameters()?;
            } else if self.at("(") && self.breaks(self.pos) < 2 {
                self.parameters(false)?;
                lists = true;
            } else {
                break;
            }
        }
        let typed = if self.eat(":") {
            Some(self.a_type()?)
        } else {
            None
        };
        let mut body = None;
        if self.eat("=") {
            body = Some(self.pos);
            let expands =
                self.at("macro") && self.is_name(self.pos + 1) && self.breaks(self.pos + 1) == 0;
            self.pos += usize::from(expands);
            let from = self.pos;
            self.body()?;
            if expands && (from..self.pos).any(|index| self.any_of(index, &["=", ":"])) {
                super::beyond_grammar();
            }
        } else if self.at("{") && typed.is_none() && self.breaks(self.pos) < 2 {
            // `def run() { .. }`, in Scala 2 also with the brace on the next line.
            if self.breaks(self.pos) == 1 {
                lists.then_some(()).ok_or(())?;
                super::beyond_grammar();
            }
            body = Some(self.pos);
            self.block()?;
        }
        self.end_marker(&[self.text_of(name)]);
        self.define(start, Some(start), name, SymKind::Fn, body);
        if let Some(span) = typed.filter(|_| self.is_word(name)) {
            let type_name = engine::result_type(self.path, self.source(span));
            self.returns.push((self.byte_of(start), type_name));
        }
        Ok(())
    }

    /// `given order[A](using b: B): Ordering[A] with { .. }`, `given Row = ..`,
    /// `given [A] => Show[A] => Show[List[A]]: ..`. The query has no pattern for it, only for what
    /// stands inside.
    fn given(&mut self) -> Bail<()> {
        let name = self.pos;
        if self.names_given() {
            self.name()?;
        }
        if self.pos == name && !self.is_given_head(self.pos) {
            // `[A] => (a: A) =>` in front of the type
            while self.at("[") && self.any_of(self.after(self.pos), ARROWS) {
                self.type_parameters()?;
                self.pos += 1;
            }
            while self.at("(") && self.any_of(self.after(self.pos), ARROWS) {
                if self.names_type(self.pos + 1) {
                    self.parameters(false)?;
                } else {
                    self.type_list()?;
                }
                self.pos += 1;
            }
        } else {
            if self.at("[") {
                self.type_parameters()?;
            }
            while self.at("(") {
                self.parameters(false)?;
            }
            self.expect(":")?;
        }
        loop {
            self.a_type()?;
            while self.at("(") && !self.stops() {
                self.items()?;
            }
            let more = self.at(",") || self.leads_mixin();
            if !more {
                break;
            }
            self.pos += 1;
        }
        if self.eat("=") {
            self.body()?;
        } else if self.eat("with") {
            if self.at("{") {
                self.braces(|skim| skim.members(Place::Other))?;
            } else {
                self.opens_region().then_some(()).ok_or(())?;
                if self.definition_word(self.pos, Place::Other).is_none() && !self.at("@") {
                    super::beyond_grammar();
                }
                self.indented(|skim| skim.members(Place::Other))?;
            }
        } else {
            self.template(Place::Other)?;
        }
        self.end_marker(&["given", self.text_of(name)]);
        Ok(())
    }

    /// The name of an instance stands here: `order[A](using b: B):` or `order: Type`.
    fn names_given(&self) -> bool {
        (self.is_name(self.pos) || self.is_sign(self.pos)) && self.is_given_head(self.pos + 1)
    }

    /// Type parameters and parameters from `index` on, up to a `:` that starts no body.
    fn is_given_head(&self, index: usize) -> bool {
        let mut at = index;
        if self.is(at, "[") {
            at = self.after(at);
        }
        while self.is(at, "(") && self.breaks(at) < 2 {
            at = self.after(at);
        }
        self.is(at, ":") && !self.starts_line(at + 1)
    }

    /// `extension [A](a: A) def b: B`, `extension (a: A) { .. }` or with indented methods
    fn extension(&mut self) -> Bail<()> {
        if self.at("[") {
            self.type_parameters()?;
        }
        while self.at("(") {
            self.parameters(false)?;
        }
        if self.at("{") {
            self.braces(|skim| skim.statements(Place::Other))?;
        } else if self.opens_region() {
            if self.definition_word(self.pos, Place::Other).is_none() {
                super::beyond_grammar();
            }
            self.indented(|skim| skim.statements(Place::Other))?;
        } else if self.at("export") {
            self.export()?;
        } else {
            self.definition(Place::Other)?;
        }
        self.end_marker(&["extension"]);
        Ok(())
    }
}

// ---- patterns ----

impl<'a> Skim<'a> {
    /// `a | b: B | C(d)`
    fn pattern(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            loop {
                if skim.eat("given") {
                    skim.infix_type()?;
                } else {
                    skim.binding_pattern()?;
                    if skim.eat(":") {
                        skim.pattern_type()?;
                    }
                }
                if !skim.eat("|") {
                    return Ok(());
                }
            }
        })
    }

    /// The type behind `row:`; a `|` behind it starts the next pattern.
    fn pattern_type(&mut self) -> Bail<()> {
        if self.at("_") && self.is(self.pos + 1, "*") {
            self.pos += 2;
            return Ok(());
        }
        self.compound_type()?;
        while self.eat("&") {
            self.compound_type()?;
        }
        Ok(())
    }

    /// A pattern without its type: `row @ Row(a)`, `a :: b`, `rest*`
    fn binding_pattern(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            if (skim.is_name(skim.pos) || skim.at("_")) && skim.is(skim.pos + 1, "@") {
                skim.pos += 2;
                return skim.binding_pattern();
            }
            skim.simple_pattern()?;
            while !skim.stops() && !skim.at("|") {
                if !skim.is_sign(skim.pos) && !skim.is_name(skim.pos) {
                    break;
                }
                skim.pos += 1;
                if skim.is(skim.pos - 1, "*") && skim.any_of(skim.pos, &[")", ",", "}", "|"]) {
                    break;
                }
                skim.simple_pattern()?;
            }
            Ok(())
        })
    }

    fn simple_pattern(&mut self) -> Bail<()> {
        let first = self.pos;
        match self.tok(first).kind {
            Tok::Number | Tok::Rune => self.pos += 1,
            Tok::Str => self.text_parts(true)?,
            Tok::JsxText => self.xml(true)?,
            Tok::Word if self.any_of(first, &["_", "true", "false", "null"]) => {
                self.pos += 1;
                if self.at("*") && !self.is(self.pos + 1, ")") {
                    super::beyond_grammar();
                }
            }
            Tok::Word if self.is(first, "$") && self.is(first + 1, "{") => self.splice()?,
            Tok::Word if self.glued(first + 1) && self.starts_text(first + 1) => {
                self.name()?;
                self.text_parts(true)?;
            }
            Tok::Punct if self.at("(") => self.patterns()?,
            Tok::Punct if self.at("'") => self.quote()?,
            Tok::Punct if self.at("-") && self.tok(first + 1).kind == Tok::Number => {
                self.pos += 2;
            }
            Tok::Word | Tok::Punct => {
                let last = if self.is_sign(first) {
                    self.pos += 1;
                    first
                } else {
                    self.type_path()?.ok_or(())?
                };
                let typed = self.at("[");
                if typed {
                    self.type_arguments()?;
                }
                if self.at("(") && !self.stops() {
                    self.patterns()?;
                    self.emit_type(first, last);
                } else if typed {
                    return Err(());
                }
            }
            _ => return Err(()),
        }
        Ok(())
    }

    /// `(a, b = c)`
    fn patterns(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                if skim.is_name(skim.pos) && skim.is(skim.pos + 1, "=") {
                    skim.pos += 2;
                }
                skim.pattern()?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// `case a if b => c`
    fn clause(&mut self) -> Bail<()> {
        self.clause_head()?;
        self.statements(Place::Other)
    }

    fn clause_head(&mut self) -> Bail<()> {
        self.pos += 1;
        self.enclosed(Self::pattern)?;
        if self.eat("if") {
            let arrowless = std::mem::replace(&mut self.arrowless, true);
            let from = self.pos;
            let guard = self.expression();
            self.arrowless = arrowless;
            guard?;
            if (from..self.pos).any(|index| self.any_of(index, &["=", ":"])) {
                super::beyond_grammar();
            }
        }
        self.eat_any(&["=>", "⇒"]).then_some(()).ok_or(())
    }

    /// The `case`s behind `match` or `catch`, in braces, indented, or as far left as the line above.
    fn clauses(&mut self, clause: fn(&mut Self) -> Bail<()>) -> Bail<()> {
        let read = |skim: &mut Self| -> Bail<()> {
            skim.at_clause(skim.pos).then_some(()).ok_or(())?;
            while skim.at_clause(skim.pos) && !skim.is_outside(skim.pos) {
                skim.deeper(clause)?;
            }
            Ok(())
        };
        if self.at("{") {
            if self.is(self.pos + 1, "}") {
                self.pos += 2;
                return Ok(());
            }
            return self.braces(read);
        }
        (self.starts_line(self.pos) && self.at_clause(self.pos))
            .then_some(())
            .ok_or(())?;
        let width = self.column(self.pos);
        if width > self.region.width {
            return self.indented(read);
        }
        (width == self.region.width).then_some(()).ok_or(())?;
        let region = Region {
            newlines: true,
            width,
            kind: RegionKind::Cases,
        };
        self.within(region, read)?;
        self.region_end = self.pos;
        Ok(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    fn expression(&mut self) -> Bail<Shape> {
        self.deeper(Self::one_expression)
    }

    /// What stands behind `=`, `=>`, `then` and the like: indented statements or an expression.
    fn body(&mut self) -> Bail<Shape> {
        let start = self.pos;
        if !self.opens_region() {
            if self.starts_line(start) && self.region.kind == RegionKind::Free {
                // The grammar takes the next lines for a block even when they are not indented.
                super::beyond_grammar();
            }
            return self.expression();
        }
        self.indented(|skim| skim.statements(Place::Other))?;
        if self.any_of(self.pos, &[".", "match"]) && !self.is_outside(self.pos) {
            // `.b` further left than `a` still belongs to it.
            super::beyond_grammar();
            let shape = self.selectors(start, Shape::Other, false)?;
            let shape = self.operators(shape)?;
            return self.ends(shape);
        }
        Ok(Shape::Other)
    }

    /// The parameters of a function start here, up to its arrow.
    fn starts_function(&self) -> bool {
        let next = self.pos + 1;
        !self.arrowless
            && match self.text_of(self.pos) {
                "(" => self.any_of(self.after(self.pos), ARROWS),
                "implicit" => true,
                "_" => self.any_of(next, ARROWS),
                _ => {
                    (self.is_name(self.pos) || self.is_sign(self.pos)) && self.any_of(next, ARROWS)
                }
            }
    }

    /// `a =>`, `(a: A, _) =>`, `implicit a: A =>`
    fn function_head(&mut self) -> Bail<()> {
        if self.at("(") {
            self.pos += 1;
            self.enclosed(|skim| {
                while !skim.eat(")") {
                    if skim.any_of(skim.pos, &["erased", "implicit", "using"])
                        && skim.is_word(skim.pos + 1)
                    {
                        skim.pos += 1;
                    }
                    if !skim.eat("_") {
                        skim.name()?;
                    }
                    if skim.eat(":") {
                        skim.parameter_type()?;
                    }
                    if !skim.eat(",") {
                        return skim.expect(")");
                    }
                }
                Ok(())
            })?;
        } else {
            self.eat("implicit");
            if !self.eat("_") {
                self.name()?;
            }
            if self.eat(":") {
                self.infix_type()?;
            }
        }
        self.eat_any(ARROWS).then_some(()).ok_or(())
    }

    /// The head of a function whose body is the rest of the block: `a =>` or `a: A =>`.
    fn block_parameters(&mut self) -> Bail<bool> {
        let next = self.pos + 1;
        let found = if self.starts_function() {
            self.function_head()?;
            true
        } else {
            // `{ a: A =>`; `test: a =>` calls `test` with a function.
            let first =
                self.pos > 0 && (self.is(self.pos - 1, "{") || self.any_of(self.pos - 1, ARROWS));
            let calls = self
                .text_of(next + 1)
                .starts_with(|ch: char| ch.is_lowercase() || ch == '_');
            (self.is_name(self.pos) || self.at("_"))
                && self.is(next, ":")
                && !self.starts_line(next + 1)
                && first
                && !(calls && self.is_colon_call(next))
                && self.attempt(Self::function_head).is_some()
        };
        if found && self.at("}") {
            super::beyond_grammar();
        }
        if found && self.starts_line(self.pos) && self.region.kind == RegionKind::Free {
            self.region.width = self.column(self.pos);
        }
        Ok(found)
    }

    fn one_expression(&mut self) -> Bail<Shape> {
        if self.starts_function() {
            self.function_head()?;
            if self.any_of(self.pos, &[")", "]", "}", ","]) {
                super::beyond_grammar();
            } else {
                self.body()?;
            }
            return Ok(Shape::Other);
        }
        let next = self.pos + 1;
        match self.text_of(self.pos) {
            "if" => self.condition()?,
            "while" => self.while_loop()?,
            "do" => self.do_loop()?,
            "for" => self.for_loop()?,
            "try" => self.try_block()?,
            "throw" => {
                self.pos += 1;
                self.body()?;
            }
            "return" => {
                self.pos += 1;
                if !self.stops() && self.starts_expression(self.pos) {
                    self.expression()?;
                }
            }
            "[" => {
                self.type_parameters()?;
                self.eat_any(&["=>", "⇒"]).then_some(()).ok_or(())?;
                self.expression()?;
            }
            "inline"
                if self.breaks(next) == 0
                    && (self.is(next, "if")
                        || self.starts_value(next)
                            && !self.is_sign(next)
                            && !(self.is(next, "(")
                                && self.glued(next)
                                && !self.leads_match(next))) =>
            {
                self.pos += 1;
                return self.one_expression();
            }
            _ => {
                let shape = self.operand(false)?;
                let shape = self.operators(shape)?;
                return self.ends(shape);
            }
        }
        Ok(Shape::Other)
    }

    /// `(..) match` stands at `index`.
    fn leads_match(&self, index: usize) -> bool {
        self.is(self.after(index), "match")
    }

    /// What binds weaker than every operator: `match`, `: Type` and `= value`.
    fn ends(&mut self, shape: Shape) -> Bail<Shape> {
        let mut shape = shape;
        let mut typed = false;
        loop {
            if self.is_outside(self.pos) {
                return Ok(shape);
            }
            match self.text_of(self.pos) {
                "match" => {
                    self.pos += 1;
                    self.clauses(Self::clause)?;
                    self.end_marker(&["match"]);
                }
                ":" => {
                    // `a: B: C` is no value.
                    (!std::mem::replace(&mut typed, true))
                        .then_some(())
                        .ok_or(())?;
                    if self.starts_line(self.pos) || self.starts_line(self.pos + 1) {
                        super::beyond_grammar();
                    }
                    self.pos += 1;
                    self.ascription()?;
                }
                "=" if shape.is_place() => {
                    if self.starts_line(self.pos) {
                        super::beyond_grammar();
                    }
                    self.pos += 1;
                    self.body()?;
                    return Ok(Shape::Other);
                }
                _ => return Ok(shape),
            }
            shape = Shape::Other;
        }
    }

    /// `Type`, `_*` or `@unchecked` behind `value:`
    fn ascription(&mut self) -> Bail<()> {
        if self.at("_") && self.is(self.pos + 1, "*") {
            self.pos += 2;
            return Ok(());
        }
        if self.at("@") {
            while self.at("@") && !self.stops() {
                self.annotation(false)?;
            }
            return Ok(());
        }
        if self.arrowless {
            return self.infix_type();
        }
        self.parameter_type().map(|_| ())
    }

    /// A value can start at the token, as the right side of an operator.
    fn starts_value(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Word => {
                self.is_name(index) && !self.is(index, "then")
                    || self.any_of(
                        index,
                        &["_", "this", "super", "null", "true", "false", "new"],
                    )
            }
            Tok::Str => self.starts_text(index),
            Tok::JsxText => self.starts_xml(index),
            Tok::Punct => {
                self.any_of(index, &["(", "{", "'"])
                    || self.any_of(index, UNARY)
                    || self.is(index, "???")
            }
            _ => true,
        }
    }

    fn starts_expression(&self, index: usize) -> bool {
        self.starts_value(index)
            || self.is_sign(index)
            || self.any_of(
                index,
                &["if", "for", "while", "do", "try", "throw", "return", "["],
            )
    }

    /// Operators and their right sides; how they bind says nothing about any fact.
    fn operators(&mut self, shape: Shape) -> Bail<Shape> {
        let mut shape = shape;
        loop {
            let word = self.is_name(self.pos) && !self.at("then");
            if self.stops() || !word && !self.is_sign(self.pos) {
                return Ok(shape);
            }
            let text = self.glued(self.pos + 1) && self.starts_text(self.pos + 1);
            let first = self.starts_line(self.pos) && self.column(self.pos) == 0;
            if matches!(shape, Shape::New(_)) || self.at("macro") || word && text || first {
                super::beyond_grammar();
            }
            self.pos += 1;
            shape = Shape::Other;
            if self.at("[") && word {
                // `a combine[B] c`, which the grammar does not know.
                super::beyond_grammar();
                self.type_arguments()?;
            }
            let lines = self.breaks(self.pos);
            let goes_on = lines > 1 && !word && self.starts_value(self.pos);
            if goes_on {
                // `a +`, an empty line and `b`: the grammar ends the value.
                super::beyond_grammar();
            }
            if lines > 1 && !goes_on || !self.starts_value(self.pos) || self.is_outside(self.pos) {
                // `list size`; the grammar has no operator behind it.
                if !word || self.is_sign(self.pos) && !self.any_of(self.pos, CLOSING) {
                    super::beyond_grammar();
                }
                continue;
            }
            if self.definition_word(self.pos, Place::Other).is_some() {
                continue;
            }
            if lines == 1 && word {
                // The grammar ends the statement here.
                super::beyond_grammar();
            }
            self.deeper(|skim| skim.operand(true))?;
        }
    }

    /// `-a.b(c)`. On the right of an operator the grammar gives a block behind `:` to the whole
    /// operation (`right`).
    fn operand(&mut self, right: bool) -> Bail<Shape> {
        let next = self.pos + 1;
        if self.any_of(self.pos, UNARY) && self.starts_value(next) && self.breaks(next) == 0 {
            self.pos += 1;
            let start = self.pos;
            let shape = self.primary()?;
            self.selectors(start, shape, right)?;
            return Ok(Shape::Other);
        }
        let start = self.pos;
        let shape = self.primary()?;
        self.selectors(start, shape, right)
    }

    fn primary(&mut self) -> Bail<Shape> {
        let first = self.pos;
        match self.tok(first).kind {
            Tok::Number => self.pos += 1,
            Tok::Rune => {
                let text = self.text_of(first);
                let symbol = !text.ends_with('\'');
                if symbol
                    && (is_reserved(&text[1..])
                        || &text[1..] == "macro"
                        || !text[1..]
                            .starts_with(|ch: char| ch.is_alphabetic() || matches!(ch, '_' | '$')))
                {
                    super::beyond_grammar();
                }
                self.pos += 1;
            }
            Tok::Str => {
                self.text_parts(false)?;
                return Ok(Shape::Text(first));
            }
            Tok::JsxText => self.xml(false)?,
            Tok::Word => match self.text_of(first) {
                "_" | "true" | "false" | "null" => self.pos += 1,
                "this" | "super" => {
                    self.pos += 1;
                    return Ok(Shape::Name(first));
                }
                "macro" => {
                    // A word of Scala 2, a name of Scala 3.
                    super::beyond_grammar();
                    self.pos += 1;
                }
                "new" => return self.creation(),
                "$" if self.any_of(first + 1, &["{", "["]) => self.splice()?,
                _ if self.glued(first + 1) && self.starts_text(first + 1) => {
                    self.name()?;
                    self.text_parts(false)?;
                }
                "$" => {
                    super::beyond_grammar();
                    self.pos += 1;
                }
                "extension" => {
                    super::beyond_grammar();
                    self.pos += 1;
                    return Ok(Shape::Name(first));
                }
                _ => return self.name().map(Shape::Name),
            },
            Tok::Punct => match self.text_of(first) {
                "(" => self.tuple()?,
                "{" => self.block()?,
                "'" => self.quote()?,
                _ => {
                    // An operator as a name: `/ apply rows`.
                    super::beyond_grammar();
                    self.name()?;
                }
            },
            _ => return Err(()),
        }
        Ok(Shape::Other)
    }

    /// Members, calls and type arguments behind a value that starts at `start`.
    fn selectors(&mut self, start: usize, shape: Shape, right: bool) -> Bail<Shape> {
        let mut shape = shape;
        loop {
            if self.is_outside(self.pos) {
                return Ok(shape);
            }
            let end = self.pos.saturating_sub(1);
            match self.text_of(self.pos) {
                "." => {
                    if self.starts_line(self.pos) && !self.glued(self.pos + 1) {
                        super::beyond_grammar();
                    }
                    self.pos += 1;
                    if self.eat("match") {
                        self.clauses(Self::clause)?;
                        self.end_marker(&["match"]);
                        shape = Shape::Other;
                        continue;
                    }
                    let object = match shape {
                        Shape::Name(object) => Some(object),
                        _ => None,
                    };
                    let name = self.pos;
                    if !self.is_word(name) {
                        super::beyond_grammar();
                    }
                    if !self.eat("this") && !self.eat("super") {
                        self.name()?;
                    }
                    if let Some(object) = object.filter(|_| self.is_word(name)) {
                        let qualifier = self.qualifier(object, object);
                        self.emit(RefKind::Value, name, Some(qualifier), NO_ARITY);
                    }
                    shape = Shape::Member { name, object, end };
                }
                "[" => {
                    if self.starts_line(self.pos) {
                        super::beyond_grammar();
                    }
                    self.type_arguments()?;
                    shape = match shape {
                        Shape::Name(name) => {
                            if right {
                                // `test - load[Row](id)`: the grammar calls the difference.
                                super::beyond_grammar_at(self.byte_of(name));
                            }
                            Shape::Generic(Some(name))
                        }
                        _ => Shape::Generic(None),
                    };
                }
                "(" if !self.stops() => {
                    let items = self.items()?;
                    shape = self.called(start, shape, items);
                }
                "{" if !self.stops() || shape.takes_block() && self.breaks(self.pos) == 1 => {
                    if self.stops() {
                        // The grammar starts a statement with the brace.
                        super::beyond_grammar();
                    }
                    if let (true, Shape::Name(name) | Shape::Member { name, .. }) = (right, shape) {
                        // `a < b.map { .. }`: the grammar gives the block to the comparison.
                        super::beyond_grammar_at(self.byte_of(name));
                    }
                    self.block()?;
                    shape = self.called(start, shape, BLOCK_ARGUMENT);
                }
                "_" if !self.stops() => {
                    self.pos += 1;
                    shape = Shape::Other;
                }
                ":" if self.takes_lines() => {
                    if let (true, Shape::Name(name) | Shape::Member { name, .. }) = (right, shape) {
                        super::beyond_grammar_at(self.byte_of(name));
                    }
                    self.colon_argument()?;
                    shape = self.called(start, shape, BLOCK_ARGUMENT);
                }
                _ => return Ok(shape),
            }
        }
    }

    /// The `:` here ends its line, or only the head of a function follows, and the next line is
    /// indented: `rows.map: row =>`.
    fn takes_lines(&self) -> bool {
        self.is_colon_call(self.pos)
    }

    fn is_colon_call(&self, colon: usize) -> bool {
        let next = colon + 1;
        let body = if self.starts_line(next) {
            next
        } else {
            let arrow = if self.is(next, "(") {
                self.after(next)
            } else if self.is_name(next) || self.is(next, "_") {
                next + 1
            } else {
                return false;
            };
            if !self.any_of(arrow, ARROWS) || !self.starts_line(arrow + 1) {
                return false;
            }
            arrow + 1
        };
        body < self.sig.len()
            && self.column(body) > self.region.width
            && !self.any_of(body, &[")", "]", "}"])
    }

    fn colon_argument(&mut self) -> Bail<()> {
        self.pos += 1;
        if !self.starts_line(self.pos) {
            self.function_head()?;
        }
        if self.at_clause(self.pos) {
            return self.clauses(Self::clause);
        }
        if self.column(self.pos) == 0 {
            // Nothing is indented below the `:`, so the function is empty.
            super::beyond_grammar();
        }
        self.indented(|skim| skim.statements(Place::Other))
    }

    fn called(&mut self, start: usize, callee: Shape, items: Items) -> Shape {
        match callee {
            Shape::Name(name) => {
                self.emit(RefKind::Call, name, None, items.count);
                Shape::Call(name)
            }
            Shape::Generic(Some(name)) => {
                self.emit(RefKind::Call, name, None, items.count);
                Shape::Applied
            }
            Shape::Member { name, object, end } => {
                if self.is_word(name) {
                    let qualifier = self.qualifier(start, end);
                    self.emit(RefKind::Call, name, Some(qualifier), items.count);
                    let object = object.map_or("", |object| self.text_of(object));
                    let reads = matches!(
                        (object, self.text_of(name)),
                        ("System", "getenv") | ("sys", "env")
                    );
                    if let Some(text) = items.text.filter(|_| reads) {
                        let variable = engine::unquote(self.text_of(text));
                        self.envs.push((self.byte_of(start), variable));
                    }
                }
                Shape::Applied
            }
            _ => Shape::Applied,
        }
    }

    /// `(1, row, size = 2)`
    fn items(&mut self) -> Bail<Items> {
        self.expect("(")?;
        self.enclosed(|skim| {
            let mut count = 0usize;
            let mut text = None;
            let next = skim.pos + 1;
            let function = skim.is(next, "(") && skim.any_of(skim.after(next), ARROWS);
            if skim.at("using") && skim.starts_value(next) && (function || !skim.is(next, "(")) {
                skim.pos += 1;
            }
            while !skim.eat(")") {
                match skim.expression()? {
                    Shape::Name(name) => skim.emit(RefKind::Value, name, None, NO_ARITY),
                    Shape::Text(first) if count == 0 => text = Some(first),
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
                text,
            })
        })
    }

    /// `()`, `(a)`, `(a, b)`
    fn tuple(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            while !skim.eat(")") {
                skim.expression()?;
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
            Ok(())
        })
    }

    /// Statements, a function or `case`s in braces.
    fn block(&mut self) -> Bail<()> {
        if self.at_clause(self.pos + 1) {
            return self.clauses(Self::clause);
        }
        self.braces(|skim| skim.statements(Place::Other))
    }

    /// `new Row[A](1) { .. }`, `new { .. }`, `new { val a = 1 } with Row`
    fn creation(&mut self) -> Bail<Shape> {
        self.pos += 1;
        if self.at("{") {
            self.template(Place::Other)?;
            if !self.eat("with") {
                return Ok(Shape::New(None));
            }
        }
        let start = self.pos;
        let named = self.annotated_type()?;
        let written = self.span(start);
        let mut arity = NO_ARITY;
        while self.at("(") && !self.stops() {
            let items = self.items()?;
            if arity == NO_ARITY {
                arity = items.count;
            }
        }
        let mut mixed = false;
        while self.eat("with") {
            self.created_type()?;
            mixed = true;
        }
        // The query has no pattern for a class with traits.
        let named = named.filter(|_| !mixed);
        if let Some(named) = named {
            self.emit(RefKind::Call, named.name, None, arity);
        }
        if self.at("{") && self.breaks(self.pos) == 1 {
            super::beyond_grammar();
        }
        if self.at("{") || self.at(":") && self.takes_body() {
            self.template(Place::Other)?;
            self.end_marker(&["new"]);
        }
        let written_name = self.source(written).split('[').next().unwrap_or_default();
        let class = !written_name.contains(['@', '#', '(', '{']);
        Ok(Shape::New((class && !mixed).then_some(written)))
    }

    /// The `:` here ends its line, and the next one is indented.
    fn takes_body(&self) -> bool {
        self.starts_line(self.pos + 1) && self.column(self.pos + 1) > self.region.width
    }

    /// `"a"` or the part with `${..}` of a text with an interpolator, whose name has been read
    fn text_parts(&mut self, pattern: bool) -> Bail<()> {
        self.starts_text(self.pos).then_some(()).ok_or(())?;
        self.parts(Tok::Str, pattern)
    }

    /// Elements side by side
    fn xml(&mut self, pattern: bool) -> Bail<()> {
        self.starts_xml(self.pos).then_some(()).ok_or(())?;
        while self.starts_xml(self.pos) {
            self.parts(Tok::JsxText, pattern)?;
        }
        Ok(())
    }

    fn parts(&mut self, kind: Tok, pattern: bool) -> Bail<()> {
        loop {
            let open = self.text_of(self.pos).ends_with('{');
            self.pos += 1;
            if open && !pattern && self.text_of(self.pos + 1).starts_with('"') {
                // `${rows"a"}`, a text in a text.
                super::beyond_grammar();
            }
            if !open {
                return Ok(());
            }
            let start = self.pos;
            if pattern {
                self.opened(|skim| {
                    skim.pattern()?;
                    while skim.eat(",") {
                        skim.pattern()?;
                    }
                    Ok(())
                })?;
                if kind == Tok::Str {
                    // The grammar takes the pattern for an expression.
                    for index in start..self.pos {
                        super::beyond_grammar_at(self.byte_of(index));
                    }
                }
            } else {
                self.opened(|skim| {
                    if skim.at_clause(skim.pos) {
                        while skim.at_clause(skim.pos) {
                            skim.clause()?;
                        }
                        return Ok(());
                    }
                    skim.statements(Place::Other)
                })?;
            }
            (self.is_next_part(self.pos) && self.tok(self.pos).kind == kind)
                .then_some(())
                .ok_or(())?;
        }
    }

    /// `'{ a }` or `'[A]`
    fn quote(&mut self) -> Bail<()> {
        super::beyond_grammar();
        self.pos += 1;
        if self.at("{") {
            return self.block();
        }
        self.expect("[")?;
        self.enclosed(|skim| {
            while skim.at("type") {
                skim.definition(Place::Other)?;
                skim.expect(";")?;
            }
            skim.a_type()?;
            skim.expect("]")
        })
    }

    /// `${ a }` or `$[A]` of a quote
    fn splice(&mut self) -> Bail<()> {
        super::beyond_grammar();
        self.pos += 1;
        self.glued(self.pos).then_some(()).ok_or(())?;
        if self.at("{") {
            return self.block();
        }
        self.expect("[")?;
        self.enclosed(|skim| {
            skim.a_type()?;
            skim.expect("]")
        })
    }
}

// ---- control ----

impl<'a> Skim<'a> {
    /// The parentheses at the current place are only the start of a condition that ends with
    /// `word`: `(a) && b then`.
    fn goes_on_to(&self, word: &str) -> bool {
        let mut at = self.after(self.pos);
        if self.is(at, word) {
            return true;
        }
        if !(self.is_sign(at) || self.is_name(at) || self.any_of(at, &[".", "(", "["])) {
            return false;
        }
        while at < self.sig.len() && !self.ends_statement(at) {
            let text = self.text_of(at);
            if text == word {
                return true;
            }
            if matches!(
                text,
                ")" | "]" | "}" | ";" | "," | "if" | "while" | "for" | "else" | "=" | "yield"
            ) || self.is_next_part(at)
            {
                return false;
            }
            at = if self.any_of(at, &["(", "[", "{"]) {
                self.after(at)
            } else {
                at + 1
            };
        }
        false
    }

    /// `(a)` or `a then` behind `if`, `(a)` or `a do` behind `while`. Returns whether it is the
    /// form with the word.
    fn test(&mut self, word: &str) -> Bail<bool> {
        if self.at("(") && !self.goes_on_to(word) {
            self.tuple()?;
            return Ok(false);
        }
        self.body()?;
        self.expect(word)?;
        Ok(true)
    }

    /// `if ()` asks nothing.
    fn asks(&self) -> Bail<()> {
        (!self.at("(") || !self.is(self.pos + 1, ")"))
            .then_some(())
            .ok_or(())
    }

    fn condition(&mut self) -> Bail<()> {
        self.pos += 1;
        self.asks()?;
        let worded = self.test("then")?;
        self.body()?;
        if self.at(";") && self.is(self.pos + 1, "else") {
            self.pos += 1;
        }
        if self.at("else") && !self.is_outside(self.pos) {
            self.pos += 1;
            self.body()?;
        }
        if worded {
            self.end_marker(&["if"]);
        }
        Ok(())
    }

    fn while_loop(&mut self) -> Bail<()> {
        self.pos += 1;
        self.asks()?;
        let worded = self.test("do")?;
        self.body()?;
        if worded {
            self.end_marker(&["while"]);
        }
        Ok(())
    }

    /// `do { .. } while (a)`
    fn do_loop(&mut self) -> Bail<()> {
        self.pos += 1;
        self.body()?;
        if self.eat(";") || !self.is(self.pos - 1, "}") {
            super::beyond_grammar();
        }
        self.expect("while")?;
        (self.at("(") && !self.is(self.pos + 1, ")"))
            .then_some(())
            .ok_or(())?;
        self.tuple()
    }

    fn try_block(&mut self) -> Bail<()> {
        self.pos += 1;
        self.body()?;
        if self.at("catch") && !self.is_outside(self.pos) {
            self.pos += 1;
            if self.at_clause(self.pos) && !self.starts_line(self.pos) {
                self.clause_head()?;
                self.body()?;
            } else if self.at_clause(self.pos) || self.at("{") && self.at_clause(self.pos + 1) {
                self.clauses(Self::clause)?;
            } else {
                self.body()?;
            }
        }
        if self.at("finally") && !self.is_outside(self.pos) {
            self.pos += 1;
            self.body()?;
        }
        self.end_marker(&["try"]);
        Ok(())
    }

    /// `for (a <- b) c`, `for { a <- b; if c } yield d`, `for a <- b do c`
    fn for_loop(&mut self) -> Bail<()> {
        self.pos += 1;
        let pattern =
            self.at("(") && self.any_of(self.after(self.pos), &["<-", "←", "=", "@", ":"]);
        let bracketed = self.at("{") || self.at("(") && !pattern;
        if self.at("{") {
            self.braces(|skim| skim.generators("}"))?;
        } else if bracketed {
            self.pos += 1;
            self.enclosed(|skim| skim.generators(")"))?;
            self.expect(")")?;
        } else if self.opens_region() {
            self.indented(|skim| skim.generators(""))?;
        } else {
            self.generators("")?;
        }
        let worded = !self.is_outside(self.pos) && self.eat_any(&["yield", "do"]);
        if !worded && !bracketed {
            return Err(());
        }
        self.body()?;
        if !bracketed {
            self.end_marker(&["for"]);
        }
        Ok(())
    }

    /// `(a, b) <- c if d; e = f` up to `close`
    fn generators(&mut self, close: &str) -> Bail<()> {
        let mut any = false;
        loop {
            // One `;` stands between two of them.
            if self.at(";") {
                if self.starts_line(self.pos) {
                    super::beyond_grammar();
                }
                self.pos += 1;
                if !any || self.at(";") || self.at(close) || self.any_of(self.pos, &["yield", "do"])
                {
                    return Err(());
                }
            }
            if self.at(close) && !close.is_empty()
                || self.any_of(self.pos, &["yield", "do"])
                || self.is_outside(self.pos)
            {
                if close.is_empty() && !self.starts_line(self.pos) {
                    // `for`, its lines, and `yield` behind the last of them.
                    super::beyond_grammar();
                }
                return any.then_some(()).ok_or(());
            }
            if any && self.eat("if") {
                self.expression()?;
            } else {
                self.eat("case");
                self.pattern()?;
                self.eat_any(&["<-", "←", "="]).then_some(()).ok_or(())?;
                self.body()?;
            }
            any = true;
            let separated = self.any_of(self.pos, &[";", "if", "yield", "do"])
                || self.breaks(self.pos) > 0
                || self.at(close);
            separated.then_some(()).ok_or(())?;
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
            // A constant of an object is a definition of its own inside of its owner.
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

#[cfg(all(test, feature = "lang-scala"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use crate::extract::fast::lexer::Tok;
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Scala file: grammar pack plus
    /// the SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Scala, path, Some(source))
                .expect("Scala pack");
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
            crate::extract::lang::lookup_for_source(FileType::Scala, path, Some(source))
                .expect("Scala pack");
        super::extract(path, source, false, true, &pack.hooks)
    }

    /// An indented region ends for the grammar only in front of the next code, so a definition
    /// takes the comments of the next one, which then has none. Gives the engine what the reader
    /// states where only this parts them.
    fn forget_indented_ends(fast: &Parsed, engine: &mut Parsed, source: &[u8]) {
        if fast.facts.symbols.len() != engine.facts.symbols.len()
            || fast.spans.len() != engine.spans.len()
        {
            return;
        }
        let text = std::str::from_utf8(source).unwrap_or_default();
        let code: Vec<usize> = super::scala_tokens::tokens(text)
            .iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .map(|token| token.start as usize)
            .collect();
        let ends: Vec<usize> = engine.spans.iter().map(|span| span.1).collect();
        for (index, known) in fast.facts.symbols.iter().enumerate() {
            let (start, end) = fast.spans[index];
            let (from, to) = engine.spans[index];
            let stated = &mut engine.facts.symbols[index];
            let next = code.get(code.partition_point(|&at| at < end));
            if from == start && to > end && next.is_none_or(|&next| next >= to) {
                engine.spans[index].1 = end;
                stated.end_line = known.end_line;
            }
            if stated.doc.is_empty() && ends.contains(&start) {
                stated.doc = known.doc.clone();
            }
        }
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = reader_parsed(path, source) else {
            return Ok(false);
        };
        let mut engine = engine_parsed(path, source);
        forget_indented_ends(&fast, &mut engine, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    /// One area each, and short: the mutation test costs the square of the length.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("x.scala", ""),
        (
            "imports.scala",
            "// Rows.\npackage a.b\n\nimport c.D\nimport e.{F, G => H, _}, i.J._\nimport k.*\nimport l.m as n\n\n/** One. */\nval one = 1\nvar two = 2\n",
        ),
        (
            "classes.scala",
            "/** A row. */\n@Entity(\"a\")\nfinal case class Row[+A <: B, C[_]](id: Int, private val name: String = \"x\", rest: A*)(implicit o: Ord[A])\n    extends Base[A, C](id) with T {\n  self: U =>\n  val size: Int = 1\n  var kind: p.Kind = _\n  lazy val made = new Made(id, name)\n}\ntrait T extends V[W] { type X <: Y; type Z = p.Q[X] }\nclass E @Inject() private (a: A)\n",
        ),
        (
            "objects.scala",
            "object A extends B {\n  /** Most. */\n  val Most: Int = 3\n  private val less = Most\n  val (x, y) = pair\n  case object C\n  def this_=(v: Int) = v\n}\npackage p {\n  val q = 1\n}\npackage object r { def s = 1 }\n",
        ),
        (
            "methods.scala",
            "class A {\n  // Loads.\n  @tailrec protected[this] def load[T: Tag](id: Int, by: => Row)(using r: Row): Future[Row] = {\n    go(id)\n  }\n  def +(a: A): A = a\n  def unary_! : A = this\n  def open(): Unit\n  def close() { stop }\n  def m(): Int = macro impl\n  def this(b: B) = this()\n}\n",
        ),
        (
            "calls.scala",
            "object A {\n  def f = {\n    load(a, b.c, d = e)\n    a.b(1).c[Int](d).e { x => g(x) }\n    h[Row](i, xs: _*)\n    a.b.c = f(1)(2)\n    j { k }\n    l { case Some(m) => n(m); case _ => }\n    new Row(1).o\n    new p.Q[R](s)\n    new T with U { val v: Int = w }\n    a.x _\n    super.y(this)\n  }\n}\n",
        ),
        (
            "operators.scala",
            "object A {\n  val a = b + c * -d :: e\n  val f = g max h.i(j)\n  x += 1\n  val k = !l && (m || n(o))\n  p ! Q(r)\n  val s = (t: Int, u) => t\n  val v = w: X\n  y should z { 1 }\n}\n",
        ),
        (
            "control.scala",
            "object A {\n  def f(a: Int): Int = {\n    if (a > 0) b(a) else if (c) d else { e }\n    while (g) h()\n    do { i() } while (j)\n    for (k <- l; m = n(k); if o) p(k)\n    for {\n      (q, r) <- s if t\n      u <- v\n    } yield w(q)\n    try x() catch { case e: p.E[_] => y(e) } finally z()\n    throw new E(a)\n    return a\n  }\n}\n",
        ),
        (
            "patterns.scala",
            "object A {\n  a match {\n    case 1 | -2 | \"b\" | 'c' => d\n    case e @ F(g, _: H, i.J(k), l @ _*) if m(e) => n\n    case o :: p :: Nil => q\n    case (r, s: T[u]) =>\n      v(r)\n      w\n    case `x` | Y.Z => null\n    case s\"$a-${b}\" => 1\n  }\n}\n",
        ),
        (
            "strings.scala",
            "object A {\n  val a = s\"x $b ${c.d(e)} $$ \\\"\" + \"\\n\"\n  val f = \"\"\"g\n\"h\" \"\"\"\n  val i = raw\"\\$j\" + sql\"\"\"${k(l)}\"\"\"\n  val m = 'n'\n  val o = 'p\n  val q = System.getenv(\"HOME\") + sys.env(\"PATH\")\n}\n",
        ),
        (
            "xml.scala",
            "object A {\n  val a = <b c=\"1\" d={e(f)}>\n    text {g.h(i)} {{ }}\n    <j/><!-- k -->\n  </b>\n  val l = m < n\n}\n",
        ),
        (
            "types.scala",
            "object A {\n  type F = (Int, B) => C with D { def e: G }\n  type H[X] = X match { case I => J }\n  def k(l: M#N, o: p.type, q: R | S & T): U[_ <: V] = w\n  type L = [Y] =>> Z[Y]\n  val x: Map[A, B[C]] = Map()\n  val y: List[Int] = make(1)\n}\n",
        ),
        (
            "indented.scala",
            "package a:\n  class B(c: Int) extends D:\n    /** Runs. */\n    def run(e: Int): Unit =\n      val f = g(e)\n      f.h()\n\n    // Next.\n    def next = 1\n  end B\n\n  object I:\n    val j: Int = 2\n",
        ),
        (
            "indented_control.scala",
            "def f(a: Int) =\n  if a > 0 then\n    b(a)\n  else\n    c(a)\n  while d do e()\n  for\n    g <- h\n    if i\n  yield j(g)\n  a match\n    case 1 => k()\n    case _ =>\n      l()\n  try m()\n  catch\n    case n: O => p(n)\n  q\n\ndef r = 1\n",
        ),
        (
            "aligned.scala",
            "def a(b: Int) =\n  b match\n  case 1 => c\n  case 2 => d(b)\n  end match\nend a\n\nval e = 1\n",
        ),
        (
            "contexts.scala",
            "given Ord[Int] with\n  def compare(a: Int, b: Int) = 0\n\ngiven list[T](using o: Ord[T]): Ord[List[T]] = make(o)\n\nextension [T](a: Box[T])\n  def b: T = a.c\n  def d(e: Int) = e\n\nextension (f: F) def g = f.h(1)\n",
        ),
        (
            "enums.scala",
            "/** Colors. */\nenum Color(val rgb: Int) extends Base derives Eql {\n  /** Is red. */\n  case Red extends Color(1)\n  case Green, Blue\n  case Mix[A](mix: Int) extends Color(mix)\n  def f = rgb\n}\nenum B:\n  case C\n  case D(e: Int)\n",
        ),
        (
            "colon_calls.scala",
            "val a = b.map: c =>\n  d(c)\n\ndef e =\n  test(\"f\"):\n    g(h)\n  i.foreach: (j, k) =>\n    l(j)\n",
        ),
        (
            "lambdas.scala",
            "object A {\n  a.b(c => d(c))\n  a.e { (f, g: H) =>\n    val i = f\n    j(i)\n  }\n  k(_ + 1, _.l(m))\n  n { implicit o => p }\n  q { r: S => t(r) }\n}\n",
        ),
        (
            "src/test/scala/RowSpec.scala",
            "#!/usr/bin/env scala\n/* Of /* the */ row. */\nclass RowSpec extends Suite {\n  @Test def reads() = query(\"select id from users\")\n}\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.scala", "object A { def f = 'ab' }\n"),
        ("x.scala", "object A { val a = b(,) }\n"),
        ("x.scala", "class A { val b = 1 val c = 2 }\n"),
        ("x.scala", "object A { def f = (1 }\n"),
        ("x.scala", "class\n"),
        ("x.scala", "object A { a match { 1 => 2 } }\n"),
        ("x.scala", "val a = <b></c>\n"),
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
                failures.push(format!("read, but no Scala: {source}"));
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

    fn parsed(source: &str) -> Result<Parsed, String> {
        reader_parsed("a.scala", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))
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

    /// The grammar starts a statement with a brace on the next line.
    #[test]
    fn a_brace_on_the_next_line_belongs_to_the_call() -> Result<(), String> {
        let source = "object A {\n  def f()\n  {\n    g(1)\n    {\n      h(i)\n    }\n  }\n}\n";
        assert_eq!(calls(source)?, [call("g", None, 1), call("h", None, 1)]);
        let symbols = parsed(source)?.facts.symbols;
        assert_eq!(symbols.len(), 2);
        assert_eq!((symbols[1].line, symbols[1].end_line), (2, 8));
        Ok(())
    }

    /// `given` and `enum` are plain names in Scala 2.
    #[test]
    fn new_keywords_were_names() -> Result<(), String> {
        assert_eq!(
            calls("object A {\n  given(a.b).willReturn(c)\n  val enum = d(1)\n}\n")?,
            [
                call("given", None, 1),
                call("willReturn", Some("given(a.b)"), 1),
                call("d", None, 1)
            ]
        );
        Ok(())
    }

    /// Scala 2 has no indented regions: `.c` further left than `b` belongs to it.
    #[test]
    fn a_chain_can_go_on_further_left() -> Result<(), String> {
        assert_eq!(
            calls("object A {\n  val a =\n      b\n    .c(1)\n}\n")?,
            [call("c", Some("b"), 1)]
        );
        Ok(())
    }

    /// The comment above a method belongs to it, also behind an indented body.
    #[test]
    fn indented_methods_keep_their_comments_and_ends() -> Result<(), String> {
        let parsed = parsed("def a =\n  1\n\n/** Is two. */\ndef b =\n  2\n// Done.\n")?;
        let found: Vec<(&str, u32, u32, &str)> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| {
                let doc: &str = &symbol.doc;
                (symbol.name.as_str(), symbol.line, symbol.end_line, doc)
            })
            .collect();
        assert_eq!(found, [("a", 1, 2, ""), ("b", 5, 6, "Is two.")]);
        Ok(())
    }

    /// The right side of an operator is called, not the whole operation.
    #[test]
    fn a_block_behind_a_colon_belongs_to_the_last_name() -> Result<(), String> {
        assert_eq!(
            calls("val a = b + c.d:\n  e(1)\n")?,
            [call("d", Some("c"), 1), call("e", None, 1)]
        );
        Ok(())
    }

    /// The parts of a pattern name types, where the grammar reads calls.
    #[test]
    fn a_text_as_a_pattern_calls_nothing() -> Result<(), String> {
        let source = "def f = a match { case s\"${B(c)}\" => d }\n";
        assert!(calls(source)?.is_empty());
        let refs = parsed(source)?.facts.refs;
        assert!(
            refs.iter()
                .any(|reference| reference.kind == RefKind::Type && reference.name.as_str() == "B")
        );
        Ok(())
    }

    /// A method of an operator has no symbol, so its result is not the one of its class.
    #[test]
    fn an_operator_gives_its_class_no_result() -> Result<(), String> {
        let facts = parsed("class A {\n  def +(b: B): C = c\n}\n")?.facts;
        assert_eq!(facts.bindings.len(), 1);
        assert_eq!(facts.bindings[0].name.as_str(), "b");
        Ok(())
    }

    /// The members of a class without a name are no fields of the class around it.
    #[test]
    fn members_of_a_created_class_are_no_fields() -> Result<(), String> {
        let facts = parsed("class A {\n  val b: B = new C { val d: D = e }\n}\n")?.facts;
        assert_eq!(facts.fields.len(), 1);
        assert_eq!(facts.fields[0].types, ["B"]);
        assert_eq!(facts.symbols[0].kind, Some(SymKind::Class));
        Ok(())
    }

    const OS_LIB_ROOT: &str = ".cache/corpus-snapshots/8df2bad12cc559d07b2193489672a36cbffef320c873bdfcf8b14517f38ff632/source/source";

    fn corpus_scala_files() -> Vec<PathBuf> {
        let mut pending = vec![PathBuf::from(OS_LIB_ROOT)];
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path
                .extension()
                .is_some_and(|extension| extension == "scala")
            {
                files.push(path);
            }
        }
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_scala_files();
        if files.is_empty() {
            return Err(format!("no Scala corpus files under {OS_LIB_ROOT}"));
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
        corpus_matches(24)
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        corpus_matches(usize::MAX)
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("scala", check);
    }
}
