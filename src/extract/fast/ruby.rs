//! Ruby fast skim: hand-written token scan producing the same facts as
//! the tree-sitter engine (`queries/ruby.scm`), or bail to the engine.
//! The differential oracle in this file proves parity over fixtures,
//! mutations and the rack corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind,
    SourceIdentity, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

const MAX_MATCHES: usize = 4_000_000;

type Bail<T> = Result<T, ()>;

/// Extracts Ruby facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let toks: Vec<Token> = Lexer::new_rb(source).collect();
    if let Some(bad) = toks.iter().find(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig = significant(text, &toks);
    if let Some(number) = toks.iter().find(|token| {
        token.kind == Tok::Number
            && !text
                .get(token.start as usize..token.end as usize)
                .is_some_and(is_number)
    }) {
        super::given_up(number.start);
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
        emitted: Vec::new(),
        bindings: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        locals: Vec::new(),
        no_do: false,
        no_pipe: false,
        lists: true,
        depth: 0,
    };
    if skim.parse_program().is_err() {
        super::given_up(skim.byte_of(skim.pos) as u32);
        return None;
    }
    if skim.defs.len() + skim.refs.len() + skim.bindings.len() + skim.imports.len() > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

/// The tokens without comments, and without the line breaks in front of `.name`, `&.name`, `&&`
/// and `||`, which go on with the expression above.
fn significant(text: &str, toks: &[Token]) -> Vec<usize> {
    let bytes = text.as_bytes();
    let line_break =
        |index: usize| toks[index].kind == Tok::Punct && bytes[toks[index].start as usize] == b'\n';
    let mut sig = Vec::with_capacity(toks.len());
    let mut goes_on = false;
    for index in (0..toks.len()).rev() {
        if matches!(toks[index].kind, Tok::LineComment | Tok::BlockComment) {
            continue;
        }
        if line_break(index) {
            if !goes_on {
                sig.push(index);
            }
            continue;
        }
        let rest = &bytes[toks[index].start as usize..];
        let sign = toks[index].kind == Tok::Punct;
        // `&& ready` in a line of its own is newer than the grammar.
        let joins = sign
            && [b"&&", b"||"].iter().any(|sign| rest.starts_with(*sign))
            && rest.get(2) != Some(&b'=');
        if joins && index > 0 && line_break(index - 1) {
            super::beyond_grammar();
        }
        goes_on = joins
            || sign
                && (rest.starts_with(b".") && !rest.starts_with(b"..") || rest.starts_with(b"&."));
        sig.push(index);
    }
    sig.reverse();
    sig
}

/// `1_000`, `0xff`, `0b01`, `2.5e-3`, `3r`, `2i`
fn is_number(text: &str) -> bool {
    let digits = |part: &str, radix: u32| {
        part.starts_with(|ch: char| ch.is_digit(radix))
            && part.ends_with(|ch: char| ch.is_digit(radix))
            && part.chars().all(|ch| ch == '_' || ch.is_digit(radix))
    };
    let whole = text.strip_suffix('i').unwrap_or(text);
    let whole = whole.strip_suffix('r').unwrap_or(whole);
    match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => return digits(&whole[2..], 16),
        [b'0', b'b' | b'B', ..] => return digits(&whole[2..], 2),
        [b'0', b'o' | b'O', ..] => return digits(&whole[2..], 8),
        [b'0', b'd' | b'D', ..] => return digits(&whole[2..], 10),
        _ => {}
    }
    let (mantissa, exponent) = whole.split_once(['e', 'E']).unwrap_or((whole, "0"));
    digits(exponent.trim_start_matches(['+', '-']), 10)
        && mantissa.split('.').count() <= 2
        && mantissa.split('.').all(|part| digits(part, 10))
}

/// Where a statement stands, which says what a name alone in it is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The file itself.
    File,
    /// The body of a class, a method or `do .. end`: a call.
    Body,
    /// A branch or `{ .. }`: a value.
    Value,
    Plain,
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
}

struct RawEnv {
    name: String,
    position: usize,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, PartialEq, Eq)]
enum Shape {
    /// The token of a name.
    Name(usize),
    Constant(usize),
    /// `Outer::Inner`: the token of the name and where the path starts.
    Scoped(usize, usize),
    /// `row.name` without arguments: the token of the name and the receiver.
    Member(usize, (usize, usize)),
    /// A call; the class that `Row.new(..)` makes.
    Call(Option<String>),
    Element,
    Variable,
    /// `yield` and `super` before their arguments.
    Keyword,
    /// `ROWS = ..`: the token of the constant.
    Assigned(Option<usize>),
    Other,
}

struct Expr {
    start: usize,
    end: usize,
    shape: Shape,
}

/// What an argument is, for the calls that mean something special.
enum Argument {
    /// A text and whether it is plain.
    Text(String, bool),
    Constant(usize),
    Pair,
    Other,
}

struct Mark {
    pos: usize,
    defs: usize,
    emitted: usize,
    locals: usize,
    bindings: usize,
    envs: usize,
    imports: usize,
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
    /// References in reading order; `fold` keeps the best one of each place.
    emitted: Vec<(usize, RawRef)>,
    bindings: Vec<RawBinding>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    locals: Vec<(usize, String)>,
    /// `do` belongs to an outer call or loop.
    no_do: bool,
    /// `|` ends the parameters of a block.
    no_pipe: bool,
    /// `a = 1, 2` makes a list: the statement stands in no brackets.
    lists: bool,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

/// Binary operators, longest first, with their level.
const BINARY: [(&str, u8); 22] = [
    ("<=>", 5),
    ("===", 5),
    ("**", 13),
    ("<<", 9),
    (">>", 9),
    ("<=", 6),
    (">=", 6),
    ("==", 5),
    ("!=", 5),
    ("=~", 5),
    ("!~", 5),
    ("&&", 4),
    ("||", 3),
    ("*", 11),
    ("/", 11),
    ("%", 11),
    ("+", 10),
    ("-", 10),
    ("|", 7),
    ("^", 7),
    ("&", 8),
    (">", 6),
];

const ASSIGNMENTS: [&str; 13] = [
    "**=", "||=", "&&=", "<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "|=", "&=", "^=",
];

/// Words that never start a value or name a variable.
fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "alias"
            | "and"
            | "do"
            | "else"
            | "elsif"
            | "end"
            | "ensure"
            | "in"
            | "or"
            | "rescue"
            | "then"
            | "undef"
            | "when"
    )
}

fn has_mark(word: &str) -> bool {
    word.ends_with(['?', '!'])
}

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.sig.get(index).map(|&token| &self.toks[token])
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index)
            .and_then(|token| self.text.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn end_of(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.end as usize)
    }

    fn line_at(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        self.text.get(start..end).unwrap_or_default()
    }

    fn punct_is(&self, index: usize, byte: u8) -> bool {
        self.kind(index) == Some(Tok::Punct)
            && self.text.as_bytes().get(self.byte_of(index)) == Some(&byte)
    }

    fn at(&self, byte: u8) -> bool {
        self.punct_is(self.pos, byte)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.at(byte);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Bail<()> {
        self.eat(byte).then_some(()).ok_or(())
    }

    fn word(&self, index: usize) -> Option<&'a str> {
        (self.kind(index) == Some(Tok::Word)).then(|| self.text_of(index))
    }

    fn at_word(&self, word: &str) -> bool {
        self.word(self.pos) == Some(word)
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    /// No blank stands in front of token `index`.
    fn adjacent(&self, index: usize) -> bool {
        index > 0 && index < self.sig.len() && self.end_of(index - 1) == self.byte_of(index)
    }

    /// The operator of these bytes stands at `index` without a gap.
    fn glued(&self, index: usize, operator: &str) -> bool {
        operator.bytes().enumerate().all(|(offset, byte)| {
            self.punct_is(index + offset, byte) && (offset == 0 || self.adjacent(index + offset))
        })
    }

    /// No blank or line break stands behind token `index`.
    fn tight(&self, index: usize) -> bool {
        self.adjacent(index + 1) && !self.punct_is(index + 1, b'\n')
    }

    fn eat_glued(&mut self, operator: &str) -> bool {
        let found = self.glued(self.pos, operator);
        self.pos += if found { operator.len() } else { 0 };
        found
    }

    fn lines(&mut self) {
        while self.at(b'\n') {
            self.pos += 1;
        }
    }

    fn lines_if(&mut self, more: bool) {
        if more {
            self.lines();
        }
    }

    fn at_separator(&self) -> bool {
        self.at(b'\n') || self.at(b';')
    }

    fn separators(&mut self) {
        while self.at_separator() {
            self.pos += 1;
        }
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

    /// Reads inside brackets, where nothing outside takes a `do`, a `|` or a comma.
    fn inside<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let outer = (self.no_do, self.no_pipe, self.lists);
        (self.no_do, self.no_pipe, self.lists) = (false, false, false);
        let result = read(self);
        (self.no_do, self.no_pipe, self.lists) = outer;
        result
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            defs: self.defs.len(),
            emitted: self.emitted.len(),
            locals: self.locals.len(),
            bindings: self.bindings.len(),
            envs: self.envs.len(),
            imports: self.imports.len(),
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.defs.truncate(mark.defs);
        self.emitted.truncate(mark.emitted);
        self.locals.truncate(mark.locals);
        self.bindings.truncate(mark.bindings);
        self.envs.truncate(mark.envs);
        self.imports.truncate(mark.imports);
    }

    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    fn emit(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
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
        for (byte, mut reference) in std::mem::take(&mut self.emitted) {
            match self.refs.entry(byte) {
                std::collections::hash_map::Entry::Occupied(mut known) => {
                    if Self::priority(reference.kind) >= Self::priority(known.get().kind) {
                        if reference.qualifier.is_none() {
                            reference.qualifier = known.get_mut().qualifier.take();
                        }
                        known.insert(reference);
                    }
                }
                std::collections::hash_map::Entry::Vacant(place) => {
                    place.insert(reference);
                }
            }
        }
    }

    /// A name alone is read as a value.
    fn value(&mut self, expr: &Expr) {
        if let Shape::Name(name) = expr.shape {
            self.emit(RefKind::Value, name, None, NO_ARITY);
        }
    }

    fn local(&mut self, index: usize) {
        self.locals
            .push((self.byte_of(index), self.text_of(index).to_owned()));
    }

    fn is_name(&self, index: usize) -> bool {
        self.word(index).is_some_and(|word| {
            word.starts_with(|ch: char| ch == '_' || ch.is_lowercase() || !ch.is_ascii())
                && !is_reserved(word)
        })
    }

    fn is_constant(&self, index: usize) -> bool {
        self.word(index)
            .is_some_and(|word| word.starts_with(|ch: char| ch.is_ascii_uppercase()))
    }

    /// A constant without `?` or `!`.
    fn is_type(&self, index: usize) -> bool {
        self.is_constant(index) && !has_mark(self.text_of(index))
    }

    /// `name:` in front of a value; no blank stands before the colon.
    fn is_key(&self, index: usize) -> bool {
        let named = match self.kind(index) {
            Some(Tok::Word) => !self.text_of(index).starts_with(['@', '$']),
            Some(Tok::Str) => !self.text_of(index).ends_with("#{"),
            _ => false,
        };
        named
            && self.punct_is(index + 1, b':')
            && self.adjacent(index + 1)
            && !self.glued(index + 1, "::")
    }

    // ---- statements ----

    fn parse_program(&mut self) -> Bail<()> {
        self.statements(Place::File)?;
        (self.pos >= self.sig.len()).then_some(()).ok_or(())?;
        self.fold();
        Ok(())
    }

    fn ends_statements(&self) -> bool {
        match self.kind(self.pos) {
            None => true,
            Some(Tok::Punct) => self.at(b'}') || self.at(b')'),
            Some(Tok::Str) => self.text_of(self.pos).starts_with('}'),
            Some(Tok::Word) => matches!(
                self.text_of(self.pos),
                "end" | "else" | "elsif" | "when" | "in" | "rescue" | "ensure"
            ),
            _ => false,
        }
    }

    /// Statements up to a word or bracket that ends them, which stays.
    fn statements(&mut self, place: Place) -> Bail<()> {
        let outer = (self.no_do, self.no_pipe, self.lists);
        (self.no_do, self.no_pipe, self.lists) = (false, false, true);
        loop {
            self.separators();
            if self.ends_statements() {
                break;
            }
            self.deeper(|skim| skim.statement(place))?;
            if !self.at_separator() && !self.ends_statements() {
                return Err(());
            }
        }
        (self.no_do, self.no_pipe, self.lists) = outer;
        Ok(())
    }

    fn statement(&mut self, place: Place) -> Bail<()> {
        match self.word(self.pos) {
            Some("alias" | "undef") => {
                let several = self.at_word("undef");
                self.pos += 1;
                self.changed_name()?;
                if several {
                    while self.eat(b',') {
                        self.changed_name()?;
                    }
                } else {
                    self.changed_name()?;
                }
                return self.modified().map(|_| ());
            }
            Some("BEGIN" | "END") if self.punct_is(self.pos + 1, b'{') => {
                self.pos += 2;
                self.statements(Place::Plain)?;
                return self.expect(b'}');
            }
            _ => {}
        }
        let first = self.pos;
        let expr = self.expression(true)?;
        if self.modified()? {
            return Ok(());
        }
        match (&expr.shape, place) {
            (Shape::Name(name), Place::Body) => self.emit(RefKind::Call, *name, None, NO_ARITY),
            (Shape::Name(_), Place::Value) => self.value(&expr),
            (Shape::Assigned(Some(name)), Place::File | Place::Body) => {
                let doc = self.doc_for(first);
                self.defs.push(RawDef {
                    start: expr.start,
                    end: expr.end,
                    name: self.text_of(*name).to_owned(),
                    kind: SymKind::Const,
                    name_byte: self.byte_of(*name),
                    body_start: None,
                    doc,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// `.. if ready`; returns whether a condition stands behind the statement.
    fn modified(&mut self) -> Bail<bool> {
        let mut modified = false;
        while let Some(word @ ("if" | "unless" | "while" | "until" | "rescue")) =
            self.word(self.pos)
        {
            modified = true;
            self.pos += 1;
            self.lines();
            let condition = self.expression(false)?;
            if matches!(word, "if" | "unless") {
                self.value(&condition);
            }
        }
        Ok(modified)
    }

    /// A name behind `alias` and `undef`.
    fn changed_name(&mut self) -> Bail<()> {
        let name = self.method_name()?;
        // `alias empty? none?`: the grammar takes the names for calls.
        super::beyond_grammar_at(self.byte_of(name));
        super::beyond_grammar_at(self.byte_of(name + 1));
        Ok(())
    }

    /// The name of a method behind `def`, `alias` and `undef`.
    fn method_name(&mut self) -> Bail<usize> {
        let index = self.pos;
        match self.kind(index) {
            Some(Tok::Word | Tok::Rune) => self.pos += 1,
            Some(Tok::Str) => self.parts()?,
            Some(Tok::Punct) if self.at(b':') => {
                self.pos += 1;
                let named = self.adjacent(self.pos) && self.word(self.pos).is_some();
                named.then_some(()).ok_or(())?;
                self.pos += 1;
                return Ok(index);
            }
            _ => return Err(()),
        }
        let setter = self.kind(index) == Some(Tok::Word)
            && self.at(b'=')
            && self.adjacent(self.pos)
            && !["==", "=>", "=~"]
                .iter()
                .any(|sign| self.glued(self.pos, sign));
        self.pos += usize::from(setter);
        Ok(index)
    }

    // ---- expressions ----

    /// `a and not b`; `patterns` allows `row => { name: }` behind it.
    fn expression(&mut self, patterns: bool) -> Bail<Expr> {
        let mut left = self.negated(patterns)?;
        while self.at_word("and") || self.at_word("or") {
            self.pos += 1;
            self.lines();
            let right = self.negated(false)?;
            self.value(&left);
            self.value(&right);
            left = Expr {
                start: left.start,
                end: right.end,
                shape: Shape::Other,
            };
        }
        Ok(left)
    }

    fn negated(&mut self, patterns: bool) -> Bail<Expr> {
        let start = self.byte_of(self.pos);
        if self.at_word("not") {
            self.pos += 1;
            let operand = self.deeper(|skim| skim.negated(false))?;
            return Ok(Expr {
                start,
                end: operand.end,
                shape: Shape::Other,
            });
        }
        let expr = self.assignment(true)?;
        if patterns && (self.glued(self.pos, "=>") || self.at_word("in")) {
            if !self.at_word("in") {
                // `{ row => { id: } }` is a block with a pattern, and a hash for the grammar.
                super::beyond_grammar();
            }
            self.pos += if self.at_word("in") { 1 } else { 2 };
            self.top_pattern()?;
            return Ok(Expr {
                start,
                end: self.end_of(self.pos - 1),
                shape: Shape::Other,
            });
        }
        Ok(expr)
    }

    /// The operator of an assignment and whether it is `=` alone.
    fn assignment_sign(&self) -> Option<(usize, bool)> {
        if self.at(b'=') {
            let plain = !["==", "=>", "=~"]
                .iter()
                .any(|sign| self.glued(self.pos, sign));
            return plain.then_some((1, true));
        }
        ASSIGNMENTS
            .iter()
            .find(|sign| self.glued(self.pos, sign))
            .map(|sign| (sign.len(), false))
    }

    /// An argument; `commands` allows calls without parentheses.
    fn assignment(&mut self, commands: bool) -> Bail<Expr> {
        self.deeper(|skim| skim.one_assignment(commands))
    }

    fn one_assignment(&mut self, commands: bool) -> Bail<Expr> {
        if self.lists && self.several_ahead() {
            let mark = self.mark();
            if let Some(expr) = self.several()? {
                return Ok(expr);
            }
            self.back(&mark);
        }
        let left = self.conditional(commands)?;
        self.assigned(left, commands)
    }

    /// `left` with the assignment that can follow it.
    fn assigned(&mut self, left: Expr, commands: bool) -> Bail<Expr> {
        let Some((length, plain)) = self.assignment_sign() else {
            return Ok(left);
        };
        let assignable = match left.shape {
            Shape::Name(name) | Shape::Constant(name) => !has_mark(self.text_of(name)),
            Shape::Scoped(..) | Shape::Member(..) | Shape::Element | Shape::Variable => true,
            _ => false,
        };
        assignable.then_some(()).ok_or(())?;
        self.pos += length;
        self.lines();
        let (right, single) = self.right_side(commands)?;
        if let Shape::Name(name) = left.shape {
            self.local(name);
            let class = match &right.shape {
                Shape::Call(class) => class.clone(),
                Shape::Member(called, receiver) => self.made(*called, *receiver),
                _ => None,
            };
            if let (true, true, Some(type_name)) = (plain, single, class) {
                self.bindings.push(RawBinding {
                    position: left.start,
                    name: self.text_of(name).to_owned(),
                    type_name,
                });
            }
        }
        if plain && single {
            self.value(&right);
        }
        let constant = match left.shape {
            Shape::Constant(name) if plain => Some(name),
            _ => None,
        };
        Ok(Expr {
            start: left.start,
            end: right.end,
            shape: Shape::Assigned(constant),
        })
    }

    /// `row`, `*rows`, `a, b` or `load rescue nil`; the flag tells whether it is one value.
    fn right_side(&mut self, commands: bool) -> Bail<(Expr, bool)> {
        let start = self.byte_of(self.pos);
        // `a = b = 1, 2` gives the list to `a`.
        let lists = std::mem::replace(&mut self.lists, false);
        let mut splat = self.eat(b'*');
        let mut right = self.assignment(commands)?;
        let mut several = false;
        while lists && self.at(b',') {
            several = true;
            self.pos += 1;
            self.lines();
            splat |= self.eat(b'*');
            right = self.assignment(false)?;
        }
        self.lists = lists;
        let rescued = self.at_word("rescue");
        if rescued {
            self.pos += 1;
            right = self.assignment(commands)?;
        }
        right.start = start;
        Ok((right, !(splat || several || rescued)))
    }

    /// A comma stands in front of the `=` of this line.
    fn several_ahead(&self) -> bool {
        let mut depth = 0usize;
        let mut comma = self.at(b'*') || self.at(b'(');
        for index in self.pos..self.sig.len() {
            if self.kind(index) != Some(Tok::Punct) {
                if matches!(
                    self.word(index),
                    Some("do" | "if" | "unless" | "end" | "and" | "or")
                ) {
                    return false;
                }
                continue;
            }
            match self.text.as_bytes()[self.byte_of(index)] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth == 0 => return false,
                b')' | b']' | b'}' => depth -= 1,
                b'\n' if depth == 0 && self.punct_is(index - 1, b',') => {}
                b'\n' | b';' if depth == 0 => return false,
                b',' if depth == 0 => comma = true,
                b'=' if depth == 0 => {
                    return comma
                        && !self.glued(index, "==")
                        && !self.glued(index, "=>")
                        && !self.glued(index, "=~")
                        && !(self.adjacent(index)
                            && self.kind(index - 1) == Some(Tok::Punct)
                            && !self.punct_is(index - 1, b']')
                            && !self.punct_is(index - 1, b')')
                            && !self.punct_is(index - 1, b',')
                            && !self.punct_is(index - 1, b'*'));
                }
                _ => {}
            }
        }
        false
    }

    /// `a, (b, *c), D = ..`; `None` when it is no assignment.
    fn several(&mut self) -> Bail<Option<Expr>> {
        let start = self.byte_of(self.pos);
        let mut constant = None;
        if self.targets(&mut constant).is_err() || self.assignment_sign() != Some((1, true)) {
            return Ok(None);
        }
        self.pos += 1;
        self.lines();
        let (right, single) = self.right_side(true)?;
        if single {
            self.value(&right);
        }
        Ok(Some(Expr {
            start,
            end: right.end,
            shape: Shape::Assigned(constant),
        }))
    }

    fn targets(&mut self, constant: &mut Option<usize>) -> Bail<()> {
        loop {
            if self.at(b'=') || self.at(b')') || self.at_word("in") {
                return Ok(());
            }
            if self.at(b'(') {
                self.pos += 1;
                self.targets(constant)?;
                self.expect(b')')?;
            } else {
                let rest = self.eat(b'*');
                if !(rest && (self.at(b',') || self.at(b'=') || self.at(b')'))) {
                    let target = self.primary(false)?;
                    match target.shape {
                        Shape::Name(name) if !has_mark(self.text_of(name)) => self.local(name),
                        Shape::Constant(name) => *constant = Some(name),
                        Shape::Scoped(..)
                        | Shape::Member(..)
                        | Shape::Element
                        | Shape::Variable => {}
                        _ => return Err(()),
                    }
                }
            }
            if !self.eat(b',') {
                return Ok(());
            }
            self.lines();
        }
    }

    /// `a ? b : c`
    fn conditional(&mut self, commands: bool) -> Bail<Expr> {
        let condition = self.range(commands)?;
        if !self.at(b'?') {
            return Ok(condition);
        }
        if self.tight(self.pos) {
            // `ready ?1 : 2`
            super::beyond_grammar();
        }
        self.pos += 1;
        self.lines();
        let lists = std::mem::replace(&mut self.lists, false);
        self.assignment(false)?;
        self.lines();
        self.expect(b':')?;
        self.lines();
        let other = self.assignment(false)?;
        self.lists = lists;
        Ok(Expr {
            start: condition.start,
            end: other.end,
            shape: Shape::Other,
        })
    }

    /// `1..`, `..5`, `a...b`
    fn range(&mut self, commands: bool) -> Bail<Expr> {
        let start = self.byte_of(self.pos);
        let left = if self.glued(self.pos, "..") {
            None
        } else {
            Some(self.binary(0, commands)?)
        };
        if !self.glued(self.pos, "..") {
            return left.ok_or(());
        }
        self.pos += if self.glued(self.pos, "...") { 3 } else { 2 };
        let mut end = self.end_of(self.pos - 1);
        let open = match self.kind(self.pos) {
            None => true,
            Some(Tok::Punct) => b"\n;)],}=?".iter().any(|&byte| self.at(byte)),
            Some(Tok::Word) => {
                is_reserved(self.text_of(self.pos))
                    || matches!(self.text_of(self.pos), "if" | "unless" | "while" | "until")
            }
            Some(Tok::Str) => self.text_of(self.pos).starts_with('}'),
            _ => false,
        };
        if !(open && left.is_some()) {
            end = self.binary(0, false)?.end;
        }
        Ok(Expr {
            start,
            end,
            shape: Shape::Other,
        })
    }

    fn operator(&self) -> Option<(usize, u8)> {
        if self.kind(self.pos) != Some(Tok::Punct)
            || self.assignment_sign().is_some()
            || self.glued(self.pos, "&.")
            || self.glued(self.pos, "=>")
            || self.no_pipe && self.at(b'|') && !self.glued(self.pos, "||")
        {
            return None;
        }
        BINARY
            .iter()
            .chain(&[("<", 6)])
            .find(|(sign, _)| self.glued(self.pos, sign))
            .map(|(sign, level)| (sign.len(), *level))
    }

    fn binary(&mut self, least: u8, commands: bool) -> Bail<Expr> {
        let mut left = self.unary(commands)?;
        while let Some((length, level)) = self.operator() {
            if level < least {
                break;
            }
            if self.at(b'&') && length == 1 && self.adjacent(self.pos) && self.tight(self.pos) {
                // `rows&limit`: a block argument for the grammar.
                super::beyond_grammar();
            }
            if self.at(b'%')
                && self
                    .word(self.pos + 1)
                    .is_some_and(|word| "wWiIqQrx".contains(word))
                && self.adjacent(self.pos + 2)
                && self.kind(self.pos + 2) == Some(Tok::Punct)
            {
                // `$= %w[a]`: a text for the grammar.
                super::beyond_grammar();
            }
            self.pos += length;
            self.lines();
            // `**` binds to the right.
            let right = self.deeper(|skim| {
                let right = skim.binary(level + u8::from(level != 13), false)?;
                // `ready && row = first`
                skim.assigned(right, false)
            })?;
            self.value(&left);
            self.value(&right);
            left = Expr {
                start: left.start,
                end: right.end,
                shape: Shape::Other,
            };
        }
        Ok(left)
    }

    fn unary(&mut self, commands: bool) -> Bail<Expr> {
        let start = self.byte_of(self.pos);
        if self.at(b'-')
            && self.adjacent(self.pos + 1)
            && self.kind(self.pos + 1) == Some(Tok::Number)
        {
            // `-1.abs`
            self.pos += 2;
            let expr = Expr {
                start,
                end: self.end_of(self.pos - 1),
                shape: Shape::Other,
            };
            return self.suffixes(expr, commands);
        }
        let sign = b"!~+-".iter().any(|&byte| self.at(byte)) && !self.glued(self.pos, "->");
        if !sign && !self.at_word("defined?") {
            return self.primary(commands);
        }
        let group = !sign && self.punct_is(self.pos + 1, b'(');
        self.pos += 1;
        if group {
            // `defined?(Row).inspect`
            self.pos += 1;
            self.statements(Place::Plain)?;
            self.expect(b')')?;
            let expr = Expr {
                start,
                end: self.end_of(self.pos - 1),
                shape: Shape::Other,
            };
            return self.suffixes(expr, commands);
        }
        self.lines();
        let operand = self.deeper(|skim| skim.unary(commands))?;
        Ok(Expr {
            start,
            end: operand.end,
            shape: Shape::Other,
        })
    }

    // ---- values ----

    fn primary(&mut self, commands: bool) -> Bail<Expr> {
        let start = self.byte_of(self.pos);
        let first = self.pos;
        let mut expr = Expr {
            start,
            end: self.end_of(self.pos),
            shape: Shape::Other,
        };
        match self.kind(first).ok_or(())? {
            Tok::Word => {
                let word = self.text_of(first);
                self.pos += 1;
                match word {
                    "self" | "nil" | "true" | "false" | "__FILE__" | "__LINE__"
                    | "__ENCODING__" => {}
                    "yield" | "super" => expr.shape = Shape::Keyword,
                    "return" | "break" | "next" | "redo" | "retry" => {
                        self.stands_alone(first);
                        return self.leave(start);
                    }
                    "if" | "unless" => self.branches(word == "if" || word == "unless")?,
                    "while" | "until" => self.repeat()?,
                    "for" => self.each()?,
                    "case" => self.cases()?,
                    "begin" => {
                        self.body(Place::Plain)?;
                        self.end_word()?;
                    }
                    "def" | "class" | "module" => {
                        self.stands_alone(first);
                        match word {
                            "def" => self.method(first)?,
                            "class" => self.class(first)?,
                            _ => self.module(first)?,
                        }
                    }
                    "not" => {
                        let operand = self.unary(false)?;
                        expr.end = operand.end;
                        return Ok(expr);
                    }
                    _ if is_reserved(word) => return Err(()),
                    _ if word.starts_with(['@', '$']) => expr.shape = Shape::Variable,
                    _ if self.is_constant(first) => {
                        if has_mark(word) {
                            // `Row?` is a method for the language, a constant for the grammar.
                            super::beyond_grammar();
                        }
                        self.emit(RefKind::Type, first, None, NO_ARITY);
                        expr.shape = Shape::Constant(first);
                    }
                    _ => {
                        if has_mark(word) {
                            self.emit(RefKind::Call, first, None, NO_ARITY);
                        }
                        expr.shape = Shape::Name(first);
                    }
                }
                if self.pos > first + 1 {
                    expr.end = self.end_of(self.pos - 1);
                }
            }
            Tok::Number | Tok::Rune => self.pos += 1,
            Tok::RawStr if self.text_of(first).starts_with("<<") => {
                // The lines of the text follow their opener.
                self.pos += 1;
                self.parts()?;
            }
            Tok::RawStr => {
                self.pos += 1;
                self.chained(&mut expr)?;
            }
            Tok::Str | Tok::Regex => {
                (!self.text_of(first).starts_with('}'))
                    .then_some(())
                    .ok_or(())?;
                self.parts()?;
                expr.end = self.end_of(self.pos - 1);
                self.chained(&mut expr)?;
            }
            Tok::Punct => match self.text.as_bytes()[start] {
                b'[' => {
                    self.pos += 1;
                    expr.end = self.items(b']', Place::Plain)?.1;
                }
                b'{' => {
                    self.pos += 1;
                    let (items, end) = self.items(b'}', Place::Plain)?;
                    items
                        .iter()
                        .all(|item| matches!(item, Argument::Pair))
                        .then_some(())
                        .ok_or(())?;
                    expr.end = end;
                }
                b'(' => {
                    self.pos += 1;
                    self.statements(Place::Plain)?;
                    self.expect(b')')?;
                    expr.end = self.end_of(self.pos - 1);
                }
                b':' if self.glued(first, "::") => {
                    self.pos += 2;
                    self.is_constant(self.pos).then_some(()).ok_or(())?;
                    self.emit(RefKind::Type, self.pos, None, NO_ARITY);
                    expr.shape = Shape::Scoped(self.pos, self.pos);
                    expr.end = self.end_of(self.pos);
                    self.pos += 1;
                }
                b':' => {
                    self.pos += 1;
                    let named = self.adjacent(self.pos) && self.word(self.pos).is_some();
                    named.then_some(()).ok_or(())?;
                    expr.end = self.end_of(self.pos);
                    self.pos += 1;
                }
                b'-' if self.eat_glued("->") => {
                    self.lambda()?;
                    expr.end = self.end_of(self.pos - 1);
                }
                _ => return Err(()),
            },
            _ => return Err(()),
        }
        self.suffixes(expr, commands)
    }

    /// Behind an operator the grammar takes the comment above a definition for its own, and no
    /// `return`.
    fn stands_alone(&self, first: usize) {
        let before = (0..first).rev().find(|&index| !self.punct_is(index, b'\n'));
        if before.is_some_and(|index| {
            b"!~<>=+-*/%&^,?"
                .iter()
                .any(|&byte| self.punct_is(index, byte))
        }) {
            super::beyond_grammar();
        }
    }

    /// `"a" "b"` is one text.
    fn chained(&mut self, expr: &mut Expr) -> Bail<()> {
        let quoted = |text: &str| {
            text.starts_with(['"', '\'', '}'])
                || text.starts_with('%')
                    && !text[1..].starts_with(['w', 'W', 'i', 'I', 'r', 's', 'x'])
        };
        if !quoted(self.slice(expr.start, expr.end)) {
            return Ok(());
        }
        while matches!(self.kind(self.pos), Some(Tok::Str | Tok::RawStr))
            && !self.text_of(self.pos).starts_with(['}', ':'])
            && quoted(self.text_of(self.pos))
        {
            if self.kind(self.pos) == Some(Tok::Str) {
                self.parts()?;
            } else {
                self.pos += 1;
            }
            expr.end = self.end_of(self.pos - 1);
        }
        Ok(())
    }

    /// The parts of a text and the expressions between them.
    fn parts(&mut self) -> Bail<()> {
        loop {
            let open = self.text_of(self.pos).ends_with("#{");
            self.pos += 1;
            if !open {
                return Ok(());
            }
            self.statements(Place::Plain)?;
            if self.kind(self.pos) != Some(Tok::Str) || !self.text_of(self.pos).starts_with('}') {
                return Err(());
            }
        }
    }

    /// `return`, `break` and `next` with what they give back.
    fn leave(&mut self, start: usize) -> Bail<Expr> {
        let mut end = self.end_of(self.pos - 1);
        if self.starts_argument(false) {
            end = self.command(self.no_do)?.1;
        }
        Ok(Expr {
            start,
            end,
            shape: Shape::Other,
        })
    }

    /// Whether an argument without parentheses starts here. Behind a `name` a sign with a blank
    /// on both sides is an operator.
    fn starts_argument(&self, name: bool) -> bool {
        let index = self.pos;
        if self.adjacent(index) && name {
            return false;
        }
        match self.kind(index) {
            None => false,
            Some(Tok::Word) => {
                let word = self.text_of(index);
                self.is_key(index)
                    || !is_reserved(word) && !matches!(word, "if" | "unless" | "while" | "until")
            }
            Some(Tok::Str) => !self.text_of(index).starts_with('}'),
            Some(Tok::Number | Tok::RawStr | Tok::Regex | Tok::Rune) => true,
            Some(Tok::Punct) => {
                let near = self.tight(index);
                match self.text.as_bytes()[self.byte_of(index)] {
                    b'[' | b'(' => true,
                    b'{' => !name,
                    b':' => near,
                    b'-' => self.glued(index, "->") || !name || near && !self.glued(index, "-="),
                    b'*' | b'&' => {
                        let double = usize::from(self.glued(index, "**"));
                        !self.glued(index, "&&")
                            && !self.glued(index, "&.")
                            && (!name || self.tight(index + double))
                            && self.assignment_sign().is_none()
                    }
                    b'!' => !self.glued(index, "!=") && !self.glued(index, "!~"),
                    b'~' => true,
                    b'.' => !name && self.glued(index, ".."),
                    b'+' => !name,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The arguments of a call without parentheses, and where they end.
    ///
    /// A `do` behind them belongs to the call, but `return rows.map do .. end` has no other one.
    fn command(&mut self, no_do: bool) -> Bail<(Vec<Argument>, usize)> {
        let outer = (self.no_do, self.lists);
        (self.no_do, self.lists) = (no_do, false);
        let mut items = Vec::new();
        let mut end;
        loop {
            let (item, item_end) = self.item(Place::Value, None)?;
            items.push(item);
            end = item_end;
            if !self.eat(b',') {
                break;
            }
            self.lines();
        }
        (self.no_do, self.lists) = outer;
        Ok((items, end))
    }

    /// Items up to the bracket, which is taken, and where it ends.
    fn items(&mut self, close: u8, place: Place) -> Bail<(Vec<Argument>, usize)> {
        self.inside(|skim| {
            let mut items = Vec::new();
            loop {
                skim.lines();
                if skim.eat(close) {
                    break;
                }
                items.push(skim.item(place, Some(close))?.0);
                skim.lines();
                if !skim.eat(b',') {
                    skim.expect(close)?;
                    break;
                }
            }
            Ok((items, skim.end_of(skim.pos - 1)))
        })
    }

    fn item(&mut self, place: Place, close: Option<u8>) -> Bail<(Argument, usize)> {
        let ends = |skim: &Self| {
            skim.at(b',')
                || skim.at(b'\n')
                || skim.at(b';')
                || close.is_some_and(|close| skim.at(close))
                || skim.pos >= skim.sig.len()
        };
        if self.glued(self.pos, "...")
            && close.is_some_and(|close| self.punct_is(self.pos + 3, close))
        {
            self.pos += 3;
            return Ok((Argument::Other, self.end_of(self.pos - 1)));
        }
        let pairs = self.glued(self.pos, "**");
        if pairs || self.at(b'*') || self.at(b'&') {
            self.pos += 1 + usize::from(pairs);
            let mut end = self.end_of(self.pos - 1);
            if !ends(self) {
                end = self.assignment(false)?.end;
            }
            let item = if pairs {
                Argument::Pair
            } else {
                Argument::Other
            };
            return Ok((item, end));
        }
        if self.is_key(self.pos) {
            let text = self.kind(self.pos) == Some(Tok::Str);
            self.pos += 2;
            let mut end = self.end_of(self.pos - 1);
            if close.is_some() {
                self.lines();
            }
            if text || !ends(self) && !self.ends_command() {
                end = self.assignment(false)?.end;
            } else if close.is_none() && self.at_separator() {
                // `load path:` at the end of a line
                super::beyond_grammar();
            }
            return Ok((Argument::Pair, end));
        }
        let first = self.pos;
        let expr = self.expression(false)?;
        let mut end = expr.end;
        if self.eat_glued("=>") {
            self.lines();
            end = self.assignment(false)?.end;
            return Ok((Argument::Pair, end));
        }
        if self.at(b':') && self.adjacent(self.pos) && self.kind(first) == Some(Tok::Str) {
            // `"a#{b}": 1`
            self.pos += 1;
            self.lines();
            end = self.assignment(false)?.end;
            return Ok((Argument::Pair, end));
        }
        if place == Place::Value {
            self.value(&expr);
        }
        let item = match expr.shape {
            Shape::Constant(name) => Argument::Constant(name),
            Shape::Other if self.kind(first) == Some(Tok::Str) => {
                let text = self.text_of(first);
                let quoted = text.len() > 1 && text.starts_with(['"', '\'']);
                if !quoted {
                    Argument::Other
                } else if self.pos == first + 1 {
                    let content = text[1..text.len() - 1].to_owned();
                    let plain = !content.contains('\\');
                    Argument::Text(content, plain)
                } else {
                    Argument::Text(String::new(), false)
                }
            }
            _ => Argument::Other,
        };
        Ok((item, end))
    }

    /// Nothing of a command follows.
    fn ends_command(&self) -> bool {
        self.word(self.pos).is_some_and(is_reserved)
            || self.at(b')')
            || self.at(b'}')
            || self.at(b']')
    }

    fn suffixes(&mut self, mut expr: Expr, commands: bool) -> Bail<Expr> {
        loop {
            let near = self.adjacent(self.pos);
            let safe = self.glued(self.pos, "&.");
            if safe || self.at(b'.') && !self.glued(self.pos, "..") {
                self.pos += 1 + usize::from(safe);
                let cut = self.at(b'\n');
                self.lines();
                if cut && self.at(b'(') {
                    return Err(());
                }
                self.member(&mut expr)?;
                continue;
            }
            if near && self.glued(self.pos, "::") {
                self.pos += 2;
                if self.is_constant(self.pos)
                    && !(self.punct_is(self.pos + 1, b'(') && self.adjacent(self.pos + 1))
                {
                    if has_mark(self.text_of(self.pos)) {
                        super::beyond_grammar();
                    }
                    let path = facts::clip_space(self.slice(expr.start, expr.end), 80);
                    self.emit(RefKind::Type, self.pos, Some(path), NO_ARITY);
                    expr.shape = Shape::Scoped(self.pos, self.pos);
                    expr.end = self.end_of(self.pos);
                    self.pos += 1;
                } else {
                    self.member(&mut expr)?;
                }
                continue;
            }
            let named = matches!(
                expr.shape,
                Shape::Name(_) | Shape::Constant(_) | Shape::Member(..) | Shape::Keyword
            );
            if near && named && self.at(b'(') {
                self.pos += 1;
                let (items, end) = self.items(b')', Place::Value)?;
                self.called(&mut expr, Some(&items))?;
                expr.end = end;
                continue;
            }
            if self.at(b'[') && (near || !(commands && named)) {
                if !near {
                    // `$rows [1]`
                    super::beyond_grammar();
                }
                self.value(&expr);
                self.pos += 1;
                let (items, end) = self.items(b']', Place::Value)?;
                if let (Shape::Constant(name), [Argument::Text(variable, plain)]) =
                    (&expr.shape, items.as_slice())
                    && self.text_of(*name) == "ENV"
                {
                    self.variable(variable, *plain, expr.start);
                }
                expr.shape = Shape::Element;
                expr.end = end;
                continue;
            }
            if commands && named && self.starts_argument(true) {
                let (items, end) = self.command(true)?;
                self.called(&mut expr, Some(&items))?;
                expr.end = end;
                if !self.at_word("do") {
                    if self.at(b'{') {
                        return Err(());
                    }
                    if !self.glued(self.pos, "&.") && !self.at(b'.') {
                        return Ok(expr);
                    }
                    continue;
                }
            }
            let calls = match expr.shape {
                Shape::Name(_) | Shape::Member(..) | Shape::Call(_) | Shape::Keyword => true,
                Shape::Element => self.at_word("do"),
                Shape::Constant(_) => commands && self.at_word("do"),
                _ => false,
            };
            if calls && (self.at(b'{') || self.at_word("do") && !self.no_do) {
                if !matches!(expr.shape, Shape::Call(_)) {
                    self.called(&mut expr, None)?;
                }
                self.block()?;
                expr.end = self.end_of(self.pos - 1);
                continue;
            }
            return Ok(expr);
        }
    }

    /// `.name`, `.class`, `.<=>(..)` or `.(..)` behind the dot.
    fn member(&mut self, expr: &mut Expr) -> Bail<()> {
        if self.at(b'(') {
            self.pos += 1;
            expr.end = self.items(b')', Place::Value)?.1;
            expr.shape = Shape::Call(None);
            return Ok(());
        }
        let receiver = (expr.start, expr.end);
        let name = self.pos;
        match self.kind(name) {
            Some(Tok::Word) if !self.text_of(name).starts_with(['@', '$']) => {}
            Some(Tok::Rune) => {
                self.pos += 1;
                expr.end = self.end_of(name);
                expr.shape = Shape::Keyword;
                return Ok(());
            }
            _ => return Err(()),
        }
        self.pos += 1;
        expr.end = self.end_of(name);
        if self.is_constant(name) {
            self.emit(RefKind::Type, name, None, NO_ARITY);
            expr.shape = Shape::Member(name, receiver);
            return Ok(());
        }
        let text = facts::clip_space(self.slice(receiver.0, receiver.1), 80);
        self.emit(RefKind::Call, name, Some(text), NO_ARITY);
        expr.shape = Shape::Member(name, receiver);
        Ok(())
    }

    /// The class whose object `Row.new` makes.
    fn made(&self, name: usize, receiver: (usize, usize)) -> Option<String> {
        let path = self.slice(receiver.0, receiver.1);
        let class = self.text_of(name) == "new"
            && path
                .rsplit("::")
                .next()
                .is_some_and(|name| name.starts_with(|ch: char| ch.is_ascii_uppercase()));
        let plain = path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_:".contains(&byte));
        if class && !plain {
            // `self.class::Row.new` makes what the grammar calls `self.class::Row`.
            super::beyond_grammar();
        }
        (class && plain).then(|| engine::type_name(path))
    }

    /// The call of what `expr` names, with its arguments when it has some.
    fn called(&mut self, expr: &mut Expr, items: Option<&[Argument]>) -> Bail<()> {
        let count = items.map_or(NO_ARITY, |items| {
            u8::try_from(items.len()).unwrap_or(NO_ARITY - 1)
        });
        let mut made = None;
        let (name, receiver) = match expr.shape {
            Shape::Name(name) => (name, None),
            Shape::Member(name, receiver) => {
                made = self.made(name, receiver);
                (name, Some(receiver))
            }
            _ => {
                expr.shape = Shape::Call(None);
                return Ok(());
            }
        };
        if self.is_constant(name) {
            expr.shape = Shape::Call(None);
            return Ok(());
        }
        let arity = if has_mark(self.text_of(name)) {
            NO_ARITY
        } else {
            count
        };
        self.emit(RefKind::Call, name, None, arity);
        if let Some(items) = items {
            self.special(name, receiver, items, expr.start);
        }
        expr.shape = Shape::Call(made);
        Ok(())
    }

    /// `ENV["HOME"]` and `ENV.fetch("HOME")`
    fn variable(&mut self, name: &str, plain: bool, position: usize) {
        if plain && !name.is_empty() {
            self.envs.push(RawEnv {
                name: engine::unquote(name).to_owned(),
                position,
            });
        }
    }

    /// Calls that load files, mix modules in or read the environment.
    fn special(
        &mut self,
        name: usize,
        receiver: Option<(usize, usize)>,
        items: &[Argument],
        start: usize,
    ) {
        match self.text_of(name) {
            "require" | "require_relative" | "load" if receiver.is_none() => {
                for item in items {
                    if let Argument::Text(spec, true) = item
                        && !spec.is_empty()
                    {
                        self.imports.push(Import {
                            spec: engine::unquote(spec).into(),
                            line: self.line_at(start),
                            ..Import::default()
                        });
                    }
                }
            }
            "include" | "extend" | "prepend" => {
                for item in items {
                    if let Argument::Constant(module) = item {
                        self.emit(RefKind::Implement, *module, None, 0);
                    }
                }
            }
            "fetch" | "key?"
                if receiver.is_some_and(|(from, to)| self.slice(from, to) == "ENV") =>
            {
                if let Some(Argument::Text(variable, plain)) = items.first() {
                    self.variable(variable, *plain, start);
                }
            }
            _ => {}
        }
    }

    // ---- blocks and parameters ----

    /// `{ |row| .. }` or `do |row| .. end`
    fn block(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            if skim.eat(b'{') {
                skim.lines();
                skim.block_parameters()?;
                skim.statements(Place::Value)?;
                return skim.expect(b'}');
            }
            skim.eat_word("do").then_some(()).ok_or(())?;
            skim.separators();
            skim.block_parameters()?;
            skim.body(Place::Body)?;
            skim.end_word()
        })
    }

    fn block_parameters(&mut self) -> Bail<()> {
        if self.eat_glued("||") || !self.eat(b'|') {
            return Ok(());
        }
        self.inside(|skim| {
            skim.no_pipe = true;
            skim.parameters(b'|')
        })
    }

    /// Parameters up to the bracket, which is taken.
    fn parameters(&mut self, close: u8) -> Bail<()> {
        loop {
            self.lines();
            if self.eat(close) {
                return Ok(());
            }
            if close == b'|' && self.eat(b';') {
                // `|row; count|`
                loop {
                    self.is_name(self.pos).then_some(()).ok_or(())?;
                    self.local(self.pos);
                    self.pos += 1;
                    if !self.eat(b',') {
                        break;
                    }
                }
                return self.expect(close);
            }
            self.parameter(close)?;
            self.lines();
            if !self.eat(b',') && !self.at(b';') {
                return self.expect(close);
            }
        }
    }

    fn parameter(&mut self, close: u8) -> Bail<()> {
        if self.eat_glued("...") {
            return Ok(());
        }
        if self.at(b'(') {
            self.pos += 1;
            return self.parameters(b')');
        }
        if self.at(b'*') || self.at(b'&') {
            self.pos += if self.glued(self.pos, "**") { 2 } else { 1 };
            if self.at_word("nil") {
                self.pos += 1;
            } else if self.is_name(self.pos) {
                (!has_mark(self.text_of(self.pos)))
                    .then_some(())
                    .ok_or(())?;
                self.local(self.pos);
                self.pos += 1;
            }
            return Ok(());
        }
        let named = self.is_name(self.pos) && !has_mark(self.text_of(self.pos));
        named.then_some(()).ok_or(())?;
        let keyword = self.is_key(self.pos);
        self.local(self.pos);
        self.pos += 1;
        if keyword {
            self.pos += 1;
            let bare = self.at(b',') || self.at(b'\n') || self.at(b';') || self.at(close);
            if !bare {
                self.assignment(false)?;
            }
        } else if self.at(b'=') {
            self.pos += 1;
            self.assignment(false)?;
        }
        Ok(())
    }

    /// `(a, b = 1) { .. }` behind `->`
    fn lambda(&mut self) -> Bail<()> {
        if self.eat(b'(') {
            self.inside(|skim| skim.parameters(b')'))?;
        } else {
            let outer = std::mem::replace(&mut self.no_do, true);
            while !self.at(b'{') && !self.at_word("do") {
                self.parameter(b'{')?;
                if !self.eat(b',') {
                    break;
                }
            }
            self.no_do = outer;
        }
        self.block()
    }

    // ---- definitions ----

    fn end_word(&mut self) -> Bail<()> {
        self.eat_word("end").then_some(()).ok_or(())
    }

    /// Statements with `rescue`, `else` and `ensure` behind them.
    fn body(&mut self, place: Place) -> Bail<()> {
        self.statements(place)?;
        loop {
            if self.eat_word("rescue") {
                let lists = std::mem::replace(&mut self.lists, false);
                let mut more =
                    !self.at_separator() && !self.at_word("then") && !self.glued(self.pos, "=>");
                while more {
                    self.eat(b'*');
                    self.assignment(false)?;
                    more = self.eat(b',');
                    self.lines_if(more);
                }
                self.lists = lists;
                if self.eat_glued("=>") {
                    match self.primary(false)?.shape {
                        Shape::Name(name) if !has_mark(self.text_of(name)) => self.local(name),
                        Shape::Variable | Shape::Member(..) | Shape::Element => {}
                        _ => return Err(()),
                    }
                }
                self.then()?;
                self.statements(Place::Value)?;
            } else if self.eat_word("else") {
                self.statements(Place::Value)?;
            } else if self.eat_word("ensure") {
                self.statements(Place::Plain)?;
            } else {
                return Ok(());
            }
        }
    }

    /// Skips the line break or `then` in front of a branch.
    fn then(&mut self) -> Bail<()> {
        let mut found = self.at_separator();
        self.separators();
        found |= self.eat_word("then");
        found.then_some(()).ok_or(())
    }

    /// Where the body of a definition starts; `None` when it is empty.
    fn body_start(&mut self) -> Option<usize> {
        if self.at_separator() {
            self.pos += 1;
        }
        self.lines();
        (!self.at_word("end")).then(|| self.byte_of(self.pos))
    }

    fn define(
        &mut self,
        first: usize,
        name: usize,
        kind: SymKind,
        end: usize,
        body_start: Option<usize>,
    ) {
        let mut text = self.text_of(name).to_owned();
        let setter = kind == SymKind::Method
            && self.punct_is(name + 1, b'=')
            && self.adjacent(name + 1)
            && body_start.is_none_or(|start| start > self.end_of(name + 1))
            && !["==", "=>", "=~"]
                .iter()
                .any(|sign| self.glued(name + 1, sign));
        if setter {
            text.push('=');
        }
        self.defs.push(RawDef {
            start: self.byte_of(first),
            end,
            name: text,
            kind,
            name_byte: self.byte_of(name),
            body_start,
            doc: self.doc_for(first),
        });
    }

    fn method(&mut self, first: usize) -> Bail<()> {
        if self.at(b':') {
            // `def :load`
            return Err(());
        }
        if self.at(b'(') {
            // `def (row).name`
            self.pos += 1;
            self.statements(Place::Plain)?;
            self.expect(b')')?;
            self.expect(b'.')?;
        } else if self.punct_is(self.pos + 1, b'.') || self.glued(self.pos + 1, "::") {
            if self.is_constant(self.pos) {
                self.emit(RefKind::Type, self.pos, None, NO_ARITY);
            }
            self.word(self.pos)
                .filter(|word| !has_mark(word))
                .ok_or(())?;
            self.pos += if self.punct_is(self.pos + 1, b'.') {
                2
            } else {
                3
            };
            (!self.at(b':')).then_some(()).ok_or(())?;
        }
        if self.at_word("self") {
            super::beyond_grammar();
        }
        if self.kind(self.pos) == Some(Tok::Str) || self.text_of(self.pos).starts_with(['@', '$']) {
            return Err(());
        }
        let name = self.method_name()?;
        if self.kind(name) == Some(Tok::Rune) && self.at(b'=') && self.adjacent(self.pos) {
            return Err(());
        }
        if self.at(b'(') {
            self.pos += 1;
            self.inside(|skim| skim.parameters(b')'))?;
        } else if !self.at_separator() && !self.at(b'=') && !self.at_word("end") {
            loop {
                self.parameter(b'\n')?;
                if !self.eat(b',') {
                    break;
                }
                self.lines();
            }
            self.at_separator().then_some(()).ok_or(())?;
        }
        if self.at(b'=') {
            self.pos += 1;
            self.lines();
            let start = self.byte_of(self.pos);
            let outer = std::mem::replace(&mut self.lists, false);
            let mut end = self.assignment(true)?.end;
            if self.eat_word("rescue") {
                end = self.assignment(false)?.end;
            }
            self.lists = outer;
            self.define(first, name, SymKind::Method, end, Some(start));
            return Ok(());
        }
        let start = self.body_start();
        self.body(Place::Body)?;
        self.end_word()?;
        let end = self.end_of(self.pos - 1);
        self.define(first, name, SymKind::Method, end, start);
        Ok(())
    }

    /// `Outer::Inner` of a declaration; returns the token of the last name.
    fn constant_path(&mut self) -> Bail<usize> {
        let start = self.byte_of(self.pos);
        if self.is_name(self.pos)
            || self
                .word(self.pos)
                .is_some_and(|word| word.starts_with('@'))
        {
            // `class self.class::Row`
            let path = self.primary(false)?;
            return match path.shape {
                Shape::Scoped(name, _) => Ok(name),
                _ => Err(()),
            };
        }
        self.eat_glued("::");
        self.is_type(self.pos).then_some(()).ok_or(())?;
        self.emit(RefKind::Type, self.pos, None, NO_ARITY);
        self.pos += 1;
        while self.glued(self.pos, "::") {
            let path = facts::clip_space(self.slice(start, self.end_of(self.pos - 1)), 80);
            self.pos += 2;
            self.is_type(self.pos).then_some(()).ok_or(())?;
            self.emit(RefKind::Type, self.pos, Some(path), NO_ARITY);
            self.pos += 1;
        }
        Ok(self.pos - 1)
    }

    fn class(&mut self, first: usize) -> Bail<()> {
        if self.eat_glued("<<") {
            self.assignment(false)?;
            self.at_separator().then_some(()).ok_or(())?;
            self.body(Place::Body)?;
            return self.end_word();
        }
        let name = self.constant_path()?;
        if self.eat(b'<') {
            let start = self.byte_of(self.pos);
            let base = self.expression(false)?;
            match base.shape {
                Shape::Constant(name) => self.emit(RefKind::Inherit, name, None, 0),
                Shape::Scoped(name, _) if self.byte_of(name) > start + 2 => {
                    let path = self.slice(start, self.byte_of(name) - 2).trim_end();
                    let path = facts::clip_space(path, 80);
                    self.emit(RefKind::Inherit, name, Some(path), 0);
                }
                _ => {}
            }
            self.at_separator().then_some(()).ok_or(())?;
        }
        self.type_body(first, name, SymKind::Class)
    }

    fn module(&mut self, first: usize) -> Bail<()> {
        let name = self.constant_path()?;
        self.type_body(first, name, SymKind::Trait)
    }

    fn type_body(&mut self, first: usize, name: usize, kind: SymKind) -> Bail<()> {
        let start = self.body_start();
        self.body(Place::Body)?;
        self.end_word()?;
        let end = self.end_of(self.pos - 1);
        self.define(first, name, kind, end, start);
        Ok(())
    }

    // ---- control flow ----

    /// `if` and `unless` behind their word.
    fn branches(&mut self, read: bool) -> Bail<()> {
        let condition = self.free_expression()?;
        if read {
            self.value(&condition);
        }
        self.then()?;
        self.statements(Place::Value)?;
        while self.eat_word("elsif") {
            self.free_expression()?;
            self.then()?;
            self.statements(Place::Value)?;
        }
        if self.eat_word("else") {
            self.statements(Place::Value)?;
        }
        self.end_word()
    }

    /// A condition: nothing around the statement takes its `do` or `|`.
    fn free_expression(&mut self) -> Bail<Expr> {
        self.inside(|skim| skim.expression(true))
    }

    fn loop_body(&mut self) -> Bail<()> {
        let mut found = self.at_separator();
        self.separators();
        if found && self.at_word("do") {
            super::beyond_grammar();
        }
        found |= self.eat_word("do");
        found.then_some(()).ok_or(())?;
        self.statements(Place::Plain)?;
        self.end_word()
    }

    fn repeat(&mut self) -> Bail<()> {
        self.inside(|skim| {
            skim.no_do = true;
            skim.expression(true)
        })?;
        self.loop_body()
    }

    fn each(&mut self) -> Bail<()> {
        self.targets(&mut None)?;
        self.eat_word("in").then_some(()).ok_or(())?;
        self.inside(|skim| {
            skim.no_do = true;
            skim.assignment(false)
        })?;
        self.loop_body()
    }

    fn cases(&mut self) -> Bail<()> {
        let subject = !self.at_separator();
        if subject {
            self.inside(|skim| skim.expression(false))?;
        }
        let inline = !self.at_separator();
        self.lines();
        if self.at(b';') {
            super::beyond_grammar();
            self.separators();
        }
        if self.at_word("in") && (!subject || inline) {
            return Err(());
        }
        while self.at_word("when") || self.at_word("in") {
            let pattern = self.at_word("in");
            self.pos += 1;
            if pattern {
                self.top_pattern()?;
                if self.eat_word("if") || self.eat_word("unless") {
                    self.free_expression()?;
                }
            } else {
                loop {
                    self.lines();
                    self.eat(b'*');
                    self.inside(|skim| skim.assignment(false))?;
                    if !self.eat(b',') {
                        break;
                    }
                }
            }
            self.then()?;
            self.statements(Place::Value)?;
        }
        if self.eat_word("else") {
            self.statements(Place::Value)?;
        }
        self.end_word()
    }

    // ---- patterns ----

    /// The pattern behind `in` and `=>`; a list or keys need no brackets there.
    fn top_pattern(&mut self) -> Bail<()> {
        self.inside(|skim| {
            loop {
                skim.pattern_item()?;
                if !skim.eat(b',') {
                    return Ok(());
                }
                if skim.at_separator() || skim.at_word("then") {
                    return Ok(());
                }
                skim.lines();
            }
        })
    }

    /// `name: Row`, `*rest`, `**nil` or a pattern.
    fn pattern_item(&mut self) -> Bail<()> {
        if self.is_key(self.pos) {
            let name = self.pos;
            self.pos += 2;
            let bare = self.at_separator()
                || b",})]".iter().any(|&byte| self.at(byte))
                || matches!(
                    self.word(self.pos),
                    Some("then" | "if" | "unless" | "and" | "or")
                )
                || self.pos >= self.sig.len();
            if !bare {
                return self.pattern();
            }
            if self.is_name(name) {
                self.local(name);
            }
            return Ok(());
        }
        if self.at(b'*') {
            self.pos += if self.glued(self.pos, "**") { 2 } else { 1 };
            if self.at_word("nil") {
                self.pos += 1;
            } else if self.is_name(self.pos) {
                (!has_mark(self.text_of(self.pos)))
                    .then_some(())
                    .ok_or(())?;
                self.local(self.pos);
                self.pos += 1;
            }
            return Ok(());
        }
        self.pattern()
    }

    /// `Row(name:) | nil => row`
    fn pattern(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.one_pattern()?;
            while skim.eat(b'|') {
                skim.lines();
                skim.one_pattern()?;
            }
            while skim.eat_glued("=>") {
                let named = skim.is_name(skim.pos) && !has_mark(skim.text_of(skim.pos));
                named.then_some(()).ok_or(())?;
                skim.local(skim.pos);
                skim.pos += 1;
            }
            Ok(())
        })
    }

    /// Patterns up to the bracket, which is taken: keys or places, never both.
    fn pattern_items(&mut self, close: u8) -> Bail<()> {
        let mut keyed = (close == b'}').then_some(true);
        loop {
            self.lines();
            if self.eat(close) {
                return Ok(());
            }
            let key = self.is_key(self.pos) || self.glued(self.pos, "**");
            if *keyed.get_or_insert(key) != key {
                return Err(());
            }
            self.pattern_item()?;
            self.lines();
            if !self.eat(b',') {
                return self.expect(close);
            }
        }
    }

    fn one_pattern(&mut self) -> Bail<()> {
        let plain_name = self.is_name(self.pos)
            && !matches!(
                self.text_of(self.pos),
                "nil" | "self" | "true" | "false" | "__FILE__" | "__LINE__" | "__ENCODING__"
            );
        if plain_name {
            (!has_mark(self.text_of(self.pos)))
                .then_some(())
                .ok_or(())?;
            self.local(self.pos);
            self.pos += 1;
            return Ok(());
        }
        for (open, close) in [(b'[', b']'), (b'{', b'}'), (b'(', b')')] {
            if self.at(open) && open != b'{' && self.is_key(self.pos + 1) {
                return Err(());
            }
            if self.eat(open) {
                return self.pattern_items(close);
            }
        }
        if self.eat(b'^') {
            if self.eat(b'(') {
                self.expression(false)?;
                return self.expect(b')');
            }
            self.word(self.pos).ok_or(())?;
            self.pos += 1;
            return Ok(());
        }
        if self.is_constant(self.pos) || self.glued(self.pos, "::") {
            self.constant_path()?;
            for (open, close) in [(b'[', b']'), (b'(', b')')] {
                if self.at(open) && self.adjacent(self.pos) {
                    self.pos += 1;
                    return self.pattern_items(close);
                }
            }
            if !self.glued(self.pos, "..") {
                return Ok(());
            }
            self.pos += if self.glued(self.pos, "...") { 3 } else { 2 };
        }
        let literal = match self.kind(self.pos) {
            Some(Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune | Tok::Regex) => true,
            Some(Tok::Word) => !self.text_of(self.pos).starts_with(['@', '$']),
            Some(Tok::Punct) => {
                self.at(b'-') || self.at(b':') || self.glued(self.pos, "..") || self.at(b'+')
            }
            _ => false,
        };
        literal.then_some(()).ok_or(())?;
        // A value or range; `|` parts alternatives.
        let outer = std::mem::replace(&mut self.no_pipe, true);
        self.range(false)?;
        self.no_pipe = outer;
        Ok(())
    }

    fn doc_for(&self, sig_index: usize) -> String {
        let orig = self.sig.get(sig_index).copied().unwrap_or(self.toks.len());
        let start_byte = self
            .toks
            .get(orig)
            .map_or(self.text.len(), |token| token.start as usize);
        let mut expected = self.line_at(start_byte);
        let mut lines: Vec<String> = Vec::new();
        for token in self.toks[..orig].iter().rev() {
            if token.kind == Tok::Punct
                && self
                    .text
                    .as_bytes()
                    .get(token.start as usize)
                    .is_some_and(|b| *b == b'\n')
            {
                continue;
            }
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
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
            let trails = crate::extract::engine::trails_code(
                self.text.as_bytes(),
                cstart,
                end_line,
                expected,
            );
            if !trails && (token.start != 0 || !text.starts_with("#!")) {
                lines.push(super::strip_comment(text));
            }
            expected = self.line_at(cstart);
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in self.toks {
            if token.kind == Tok::Punct
                && self
                    .text
                    .as_bytes()
                    .get(token.start as usize)
                    .is_some_and(|b| *b == b'\n')
            {
                continue;
            }
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                let text = self
                    .text
                    .get(token.start as usize..token.end as usize)
                    .unwrap_or_default();
                if text.starts_with("#!") {
                    continue;
                }
                lines.push(super::strip_comment(text));
            } else {
                break;
            }
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> = self.defs.iter().map(|d| (d.start, d.end)).collect();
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
        let def_name_bytes: HashSet<usize> = self.defs.iter().map(|d| d.name_byte).collect();
        for (index, def) in self.defs.iter().enumerate() {
            let parent = parents[index];
            let kind = def.kind;
            kinds.push(kind);
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let owner = if kind == SymKind::Method && parent_is_type {
                self.defs[parent.unwrap_or(0)].name.clone()
            } else {
                String::new()
            };
            let node_text = self.slice(def.start, def.end);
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
            let end_bound = def.body_start.unwrap_or(def.end).max(def.start);
            let raw = self.slice(def.start, end_bound);
            let raw = match def.body_start {
                Some(_) => raw,
                None => raw.split(['{', '\n']).next().unwrap_or_default(),
            };
            let tidy = engine::tidy_brackets(&facts::normalize_space(raw));
            let trimmed = tidy
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .to_owned();
            let signature = facts::clip(
                &engine::compact_ruby_parameters(&format!("{prefix}{trimmed}"), &def.name, 160),
                160,
            );
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: self.line_at(def.start),
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: signature.into(),
                doc: def.doc.clone().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let local_names: HashSet<(Option<u32>, &str)> = self
            .locals
            .iter()
            .map(|(byte, name)| (scope_of(*byte), name.as_str()))
            .collect();
        let mut refs: Vec<Ref> = Vec::new();
        let mut entries: Vec<(usize, RawRef)> =
            std::mem::take(&mut self.refs).into_iter().collect();
        entries.sort_by_key(|(byte, _)| *byte);
        for (byte, raw) in entries {
            if def_name_bytes.contains(&byte) {
                continue;
            }
            if raw.qualifier.is_none() && (self.hooks.builtin)(&raw.name) && !raw.name.is_empty() {
                continue;
            }
            let scope = scope_of(byte);
            let shadowable = match raw.kind {
                RefKind::Value => true,
                RefKind::Call => raw.arity == NO_ARITY,
                _ => false,
            };
            if shadowable
                && raw.qualifier.is_none()
                && local_names.contains(&(scope, raw.name.as_str()))
            {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope,
                line: self.line_at(byte),
                byte: u32::try_from(byte).unwrap_or(NO_BYTE),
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
        let mut bindings: Vec<Binding> = Vec::new();
        for raw in &self.bindings {
            if raw.type_name.is_empty() {
                continue;
            }
            bindings.push(Binding {
                scope: scope_of(raw.position),
                name: raw.name.clone().into(),
                type_name: raw.type_name.clone().into(),
                line: self.line_at(raw.position),
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: true,
            });
        }
        bindings.sort_by(|a, b| {
            (
                a.line,
                &a.name,
                &a.type_name,
                a.scope,
                a.visibility.as_ref().map(|r| (r.start, r.end)),
                a.value_byte,
                a.declared,
            )
                .cmp(&(
                    b.line,
                    &b.name,
                    &b.type_name,
                    b.scope,
                    b.visibility.as_ref().map(|r| (r.start, r.end)),
                    b.value_byte,
                    b.declared,
                ))
        });
        bindings.dedup();
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .filter(|env| !env.name.is_empty())
            .map(|env| EnvRead {
                name: env.name.clone(),
                scope: scope_of(env.position),
                line: self.line_at(env.position),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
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
                envs,
                coverage: Coverage::Complete,
                source_identities: None::<Box<[SourceIdentity]>>,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-ruby"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Ruby, path, Some(source))
                .expect("Ruby pack");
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

    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Ruby, path, Some(source))
                .expect("Ruby pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(format!("{path}: {diff}")),
        }
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
        (
            "forms0.rb",
            "# frozen_string_literal: true\n\nrequire \"json\"\nrequire_relative \"shop/row\"\n\nmodule Shop\n  # Sells rows.\n  class Store < Base::Model\n    # The limit.\n    LIMIT = 10\n    NAMES = %w[a b].freeze\n    include Enumerable\n    attr_reader :rows, :owner\n\n  end\nend\n",
        ),
        (
            "forms1.rb",
            "class Store\n    # Loads the rows.\n    def initialize(rows = [], owner:, limit: LIMIT, *rest, **options, &block)\n      @rows, @owner = rows, owner\n      super()\n      @cache ||= Cache.new(size: 1_000)\n      yield self if block_given?\n    end\n\nend\n",
        ),
        (
            "forms2.rb",
            "class Store\n    def self.open(path)\n      file = File.new(path)\n      return nil unless file\n      new(file.read.split(\"\\\n\"), owner: ENV[\"USER\"])\n    rescue IOError, SystemCallError => e\n      logger.error \"no #{path}: #{e.message}\"\n      raise\n    else\n      log(path)\n    ensure\n      file&.close\n    end\n\nend\n",
        ),
        (
            "forms3.rb",
            "class Store\n    def each\n      return enum_for(:each) unless block_given?\n      @rows.each_with_index do |row, index|\n        next if row.nil? || index > LIMIT\n        yield row\n      end\n    end\n\n    def find(id, name: nil) = rows.find { |row| row.id == id && row.name =~ /#{name}/i }\n\nend\n",
        ),
        (
            "forms4.rb",
            "    def label(row)\n      kind = case row\n             when Row, nil then :plain\n             when 1..3 then \"few\"\n             else row.kind.to_s\n             end\n      case row\n      in { id: Integer => id, name: } if id > 1\n        show(id, name)\n      in [first, *rest]\n        first\n      end\n    end\n",
        ),
        (
            "forms5.rb",
            "def f(row)\n      text = <<~SQL.strip\n        SELECT * FROM rows WHERE id = #{row.id}\n      SQL\n      size = row ? row.size : -1\n      a, (b, *c) = pair(row)\n      while size < 3 do size += 1 end\n      until done?\n        work\n      end\n    end\n",
        ),
        (
            "forms6.rb",
            "def f\n      for item in items\n        item.call(1, *c, &b)\n      end\n      begin\n        retry_it\n      rescue\n        nil\n      end while size > 4\n      value = if ready then load else default end\n      add = ->(x, y = 1) { x + y }\n      scope :open, -> { where(closed: false) }\n      add.(1) + add[2]\n      text.gsub(/a/, \"b\" => 'c').then { _1 }\n      puts \"done\", value if value and not text.empty?\n      %i[a b].map(&:to_s).each { |name| send(:\"#{name}=\", 1) }\n      [text, kind]\n    end\n",
        ),
        (
            "forms7.rb",
            "class Store\n    private\n\n    def reset! = @rows.clear\n\n    class << self\n      alias_method :build, :new\n      def ==(other) = other.is_a?(Store)\n    end\nend\n",
        ),
        ("x.rb", ""),
        (
            "lib/app.rb",
            "require_relative \"store/repository\"\n\nclass App\n  def run\n    repository = Store::MemoryRepository.new\n    repository.put(Row.new(1))\n    url = ENV.fetch(\"APP_URL\")\n    report(repository.find(1), url)\n  end\n\n  def report(row, url)\n    puts \"#{row} #{url}\"\n  end\nend\n\nRow = Struct.new(:id)\n",
        ),
        (
            "lib/store/repository.rb",
            "module Store\n  # Reads rows by id.\n  module Readable\n    def find(id)\n      raise NotImplementedError\n    end\n  end\n\n  class Base\n    def check(id)\n      raise ArgumentError unless valid?(id)\n    end\n\n    def valid?(id)\n      id.positive?\n    end\n  end\n\n  class MemoryRepository < Base\n    include Readable\n\n    def initialize\n      @rows = {}\n    end\n\n    def find(id)\n      check(id)\n      @rows[id]\n    end\n\n    def put(row)\n      @rows[row.id] = row\n    end\n  end\nend\n",
        ),
        (
            "test/repository_test.rb",
            "require \"minitest/autorun\"\nrequire_relative \"../lib/store/repository\"\n\nclass RepositoryTest < Minitest::Test\n  def test_find\n    repository = Store::MemoryRepository.new\n    repository.put(1)\n    assert repository.find(1)\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f\n  foo\n  bar(1)\n  baz 2\n  x = y\n  if cond\n    yes\n  else\n    no\n  end\n  x = y + z\n  sink(a)\nend\n",
        ),
        (
            "x.rb",
            "# File comment.\n# Second line.\n\n# Doc for Thing.\nclass Thing\n  def run(x)\n    x\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f(a, b = 1, *c, d:, **e, &g)\n  a\n  b\n  c\n  d\n  e\n  g\nend\n",
        ),
        (
            "x.rb",
            "def f\n  items.each do |x|\n    x\n    work(x)\n  end\n  items.map { |y| y }\nend\n",
        ),
        (
            "x.rb",
            "def f\n  v = ENV[\"A\"]\n  w = ENV.key?(\"B\")\n  if guard\n    ok\n  end\n  return fallback unless ready\n  value if other\nend\n",
        ),
        (
            "x.rb",
            "def f\n  a = B::C::D.new\n  b = foo.bar(1, 2)\n  c = foo.bar\n  d = obj[i]\n  e = \"hi #{name} there\"\n  @x = 1\nend\n",
        ),
        (
            "x.rb",
            "def f(x)\n  return x\nend\n\nclass Version\n  VERSION = \"3.2.0\"\n  def self.release\n    VERSION\n  end\nend\n",
        ),
        (
            "x.rb",
            "module Rack\n  class Config\n    def initialize(app, &block)\n      @app = app\n      @block = block\n    end\n\n    def call(env)\n      @block.call(env)\n      @app.call(env)\n    end\n  end\nend\n",
        ),
        (
            "x.rb",
            "module Rack\n  class << self\n    attr_accessor :realm\n    def release\n      true\n    end\n  end\nend\n",
        ),
        (
            "x.rb",
            "def initialize(app, mutex)\n  @app, @mutex = app, mutex\nend\n\ndef call(env)\n  status, headers, body = response = @app.call(env)\n  super(body, &block)\nend\n",
        ),
        (
            "x.rb",
            "describe Rack::Config do\n  it \"works\" do\n    expect(1).must_equal 1\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f\n  if @cooldown and Time.now > @last + @cooldown\n    raise \"reloaded\"\n  end\n  return unless !authorization_key.nil? && valid?\n  values = %w(a b)\n  names = %i(x y)\nend\n",
        ),
        (
            "x.rb",
            "def f(app)\n  app = Rack::Lint.new(lambda { |env| [200, {}, \"ok\"] })\n  FORMAT = %{x %s}\n  label = %q(foo)\nend\n",
        ),
        (
            "x.rb",
            "def f(x)\n  case x\n  when 1 then one\n  when 2\n    two\n  else\n    three\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f(app)\n  while ready\n    work\n  end\n  until done\n    wait\n  end\n  yield body.shift until body.empty?\nend\n",
        ),
        (
            "x.rb",
            "def f(tmpdir)\n  items = arr[1..-1]\n  tmpdir[1..2] = \".*\"\n  status, header, body = *response\nend\n",
        ),
        (
            "x.rb",
            "class F\n  alias :to_path :path\n  alias include? has_key?\nend\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.rb", "class Foo\n"),
        ("x.rb", "def f() { let s = \"open\n}\n"),
        ("x.rb", "x = [1\n"),
        ("x.rb", "foo)\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        let mut failures = Vec::new();
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => failures.push(format!("given up:\n{source}")),
                Err(difference) => failures.push(format!("{difference}\n{source}")),
            }
        }
        if !failures.is_empty() {
            return Err(failures.join("\n"));
        }
        for (path, source) in BAIL_FIXTURES {
            if check(path, source.as_bytes())? {
                return Err(format!("skim completed on bail fixture:\n{source}"));
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("rb", check);
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.`$@:?!#\n", check)
    }

    const RACK_ROOT: &str = ".cache/corpus-snapshots/5f6a6f563bda34d05329165c1c10ed844ff00bac9cb001b277bcba0039f0dde1/source/source";

    fn corpus_ruby_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rb") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(RACK_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_ruby_files();
        if files.is_empty() {
            return Err(format!("no Ruby corpus files under {RACK_ROOT}"));
        }
        let (mut identical, mut rejected) = (0usize, 0usize);
        let mut failures = Vec::new();
        for path in files.iter().take(limit) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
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
}
