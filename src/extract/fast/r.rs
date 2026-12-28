//! R reader: recursive descent over the tokens of `r_tokens`, with the facts of the tree-sitter
//! engine (`queries/r.scm` and the reads of `tree_reads`), or `None` for the engine. It reads R 4
//! with pipes, `\(x)` and raw texts, and ends lines where R ends them. The differential oracle in
//! this file proves parity.

use super::lexer::{Tok, Token};
use super::r_tokens;
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use smallvec::SmallVec;

type Bail<T> = Result<T, ()>;

/// Extracts R facts without a syntax tree, or returns `None` for the engine path.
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
    let text = std::str::from_utf8(source).ok()?;
    super::reader_starts();
    let toks = r_tokens::tokens(text);
    if let Some(bad) = toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let mut skim = Skim::new(text, path, hooks, &toks);
    if skim.parse_file().is_err() {
        super::given_up(skim.tok(skim.pos).map_or(u32::MAX, |token| token.start));
        return None;
    }
    let mut notes = std::mem::take(&mut skim.notes);
    notes.sort_unstable_by_key(|(_, token)| token.start);
    let mut parsed = skim.assemble();
    let mut reader = Reader::new(&parsed.spans, &parsed.facts);
    for (declared, token) in notes {
        let word = &text[token.start as usize..token.end as usize];
        if reader.matters(word) {
            let role = if declared { Role::Declared } else { Role::Read };
            reader.note(role, token.start, word, token.line);
        }
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

struct RawDef<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    kind: SymKind,
    /// The line that it starts on.
    line: u32,
    /// The token in front of which the comments stand that describe it; none can stand in front of
    /// `{ .. }` at the start of a longer expression.
    above: Option<usize>,
}

struct RawRef<'a> {
    kind: RefKind,
    name: &'a str,
    qualifier: Option<&'a str>,
    byte: usize,
    line: u32,
}

/// `row <- Row$new()`: the names of the variable and of its class.
struct RawBinding<'a> {
    name: &'a str,
    class: &'a str,
    start: usize,
}

/// What an expression is, as far as the places that read it need to know. Tokens are places in
/// `sig`.
#[derive(Clone, Copy)]
enum Form<'a> {
    Name(usize),
    Text(usize),
    /// A number, `TRUE`, `FALSE` or a value behind a sign.
    Literal,
    Function,
    Call(Call<'a>),
    /// `package::name`, with the name if it is no text.
    Path(Option<usize>),
    /// `row$name`
    Member(Member<'a>),
    /// `a <- b` or another operation.
    Binary(Operation),
    /// `row[1]`, `row[[1]]`
    Element,
    /// `{ .. }`, `( .. )` with the definition that is the only thing in it.
    Block(Option<usize>),
    Other,
}

#[derive(Clone, Copy)]
struct Member<'a> {
    object: &'a str,
    /// The object if it is a single name.
    owner: Option<usize>,
    name: Option<usize>,
}

#[derive(Clone, Copy)]
struct Operation {
    /// The definition that it makes.
    def: Option<usize>,
    /// `x <- function(..)`, `x = function(..)`
    names_function: bool,
    /// `<-`, `<<-`, `:=`
    arrow: bool,
    /// The name on the left of `<-` or `=`, if what is on the right makes it a constant.
    constant: Option<usize>,
    /// The same for a function that another one wraps: `memoise(function(x) ..)`.
    wrapped: Option<usize>,
}

/// A call by what it hands over in front.
#[derive(Clone, Copy)]
struct Call<'a> {
    /// `name` of `name()` and `package::name()`.
    name: &'a str,
    /// Nothing stands in front of the name.
    plain: bool,
    /// The name of the class in `Row$new()`.
    made: Option<usize>,
    /// The first argument: a text, a name, or a function without a name.
    text: Option<usize>,
    value: Option<usize>,
    wraps: bool,
}

/// One argument of a call.
struct Argument<'a> {
    /// The first token and where it ends.
    start: usize,
    end: usize,
    /// `name = value`: the token of a name that is no text.
    label: Option<usize>,
    /// It has a name of any kind.
    labelled: bool,
    form: Form<'a>,
    /// What `inherit = Base`, `contains = c("A", "B")` name.
    parents: SmallVec<[usize; 1]>,
}

/// Where a line break ends an expression.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    File,
    Braces,
    /// Round and square brackets, in which lines do not count.
    Brackets,
}

/// A function that an argument names: `load = function(x) ..`.
#[derive(Clone, Copy)]
struct FunctionArgument {
    start: usize,
    end: usize,
    name: usize,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    /// The tokens that are no comments.
    sig: Vec<usize>,
    /// Whether a line break stands in front of each of them.
    breaks: Vec<bool>,
    pos: usize,
    scope: Scope,
    /// Functions around the current place.
    functions: usize,
    defs: Vec<RawDef<'a>>,
    refs: Vec<RawRef<'a>>,
    bindings: Vec<RawBinding<'a>>,
    /// Names that are declared, or read as values.
    notes: Vec<(bool, Token)>,
    imports: Vec<Import>,
    /// Name of a variable of the environment and the call that reads it.
    envs: Vec<(&'a str, usize)>,
    /// The functions and the texts that the call hands over which was read last.
    handed: Vec<FunctionArgument>,
    texts: SmallVec<[usize; 2]>,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "repeat"
            | "while"
            | "function"
            | "for"
            | "in"
            | "next"
            | "break"
            | "TRUE"
            | "FALSE"
            | "NULL"
            | "Inf"
            | "NaN"
            | "NA"
            | "NA_integer_"
            | "NA_real_"
            | "NA_complex_"
            | "NA_character_"
    )
}

/// `...`, `..1`
fn is_dots(word: &str) -> bool {
    word == "..."
        || word
            .strip_prefix("..")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `LIMIT`, `MAX.ROWS_2`: the names whose computed values are constants, too.
fn is_capital(name: &str) -> bool {
    name.len() > 1
        && name.starts_with(|ch: char| ch.is_ascii_uppercase())
        && name.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.')
        })
}

/// How tightly an operator binds and whether it groups to the right. `=` binds less than `<-`.
fn infix(sign: &str) -> Option<(u8, bool)> {
    Some(match sign {
        "?" => (1, false),
        "=" => (2, true),
        "<-" | "<<-" | ":=" => (4, true),
        "->" | "->>" => (6, false),
        "~" => (7, false),
        "|" | "||" => (8, false),
        "&" | "&&" => (9, false),
        "==" | "!=" | "<" | ">" | "<=" | ">=" => (11, false),
        "+" | "-" => (12, false),
        "*" | "/" => (13, false),
        "|>" => (14, false),
        ":" => (15, false),
        "^" | "**" => (17, true),
        _ if sign.starts_with('%') => (14, false),
        _ => return None,
    })
}

/// The classes of R6, reference classes, S4, S7 and ggproto.
fn makes_class(name: &str) -> bool {
    matches!(
        name,
        "R6Class" | "setRefClass" | "setClass" | "new_class" | "ggproto"
    )
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn new(text: &'a str, path: &'a str, hooks: &'a Hooks, toks: &'a [Token]) -> Self {
        let mut sig = Vec::with_capacity(toks.len());
        let mut breaks = Vec::with_capacity(toks.len());
        let mut end = 0;
        for (index, token) in toks.iter().enumerate() {
            if token.kind == Tok::LineComment {
                continue;
            }
            let gap = &text.as_bytes()[end..token.start as usize];
            breaks.push(memchr::memchr(b'\n', gap).is_some());
            sig.push(index);
            end = token.end as usize;
        }
        Skim {
            text,
            path,
            hooks,
            toks,
            sig,
            breaks,
            pos: 0,
            scope: Scope::File,
            functions: 0,
            defs: Vec::new(),
            refs: Vec::new(),
            bindings: Vec::new(),
            notes: Vec::new(),
            imports: Vec::new(),
            envs: Vec::new(),
            handed: Vec::new(),
            texts: SmallVec::new(),
            depth: 0,
        }
    }

    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.sig.get(index).map(|&token| &self.toks[token])
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn slice(&self, token: &Token) -> &'a str {
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index).map_or("", |token| self.slice(token))
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn line_of(&self, index: usize) -> u32 {
        self.tok(index).map_or(0, |token| token.line)
    }

    /// The end of what was read last.
    fn end(&self) -> usize {
        self.tok(self.pos.saturating_sub(1))
            .map_or(self.text.len(), |token| token.end as usize)
    }

    fn sign_is(&self, index: usize, sign: &str) -> bool {
        self.kind(index) == Some(Tok::Punct) && self.text_of(index) == sign
    }

    fn at(&self, sign: &str) -> bool {
        self.sign_is(self.pos, sign)
    }

    fn at_word(&self, word: &str) -> bool {
        self.kind(self.pos) == Some(Tok::Word) && self.text_of(self.pos) == word
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.at(sign);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    /// `row`, `` `a b` ``, `_`; no `...` and no word of the language.
    fn is_name(&self, index: usize) -> bool {
        let word = self.text_of(index);
        self.kind(index) == Some(Tok::Word) && !is_reserved(word) && !is_dots(word)
    }

    fn is_text(&self, index: usize) -> bool {
        matches!(self.kind(index), Some(Tok::Str | Tok::RawStr))
    }

    /// A line break in front of the current token ends the expression.
    fn ends_line(&self) -> bool {
        self.scope != Scope::Brackets && self.breaks.get(self.pos).copied().unwrap_or(true)
    }

    /// Two tokens without a gap between them.
    fn touches(&self, index: usize) -> bool {
        let end = self.tok(index).map(|token| token.end);
        end.is_some() && end == self.tok(index + 1).map(|token| token.start)
    }

    /// No comment stands between two tokens that follow each other.
    fn adjoins(&self, index: usize) -> bool {
        match (self.sig.get(index), self.sig.get(index + 1)) {
            (Some(first), Some(second)) => first + 1 == *second,
            _ => false,
        }
    }

    /// The content of a text that has some.
    fn content(&self, index: usize) -> Option<&'a str> {
        Some(r_tokens::content(self.text_of(index))).filter(|content| !content.is_empty())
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

    fn within<T>(&mut self, scope: Scope, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let around = std::mem::replace(&mut self.scope, scope);
        let result = read(self);
        self.scope = around;
        result
    }

    fn note(&mut self, declared: bool, index: usize) {
        if let Some(&token) = self.tok(index) {
            self.notes.push((declared, token));
        }
    }

    /// Notes a name whose value is read.
    fn read(&mut self, form: Form) {
        if let Form::Name(name) = form {
            self.note(false, name);
        }
    }

    fn refer(&mut self, kind: RefKind, index: usize, qualifier: Option<&'a str>) {
        self.refs.push(RawRef {
            kind,
            name: self.text_of(index),
            qualifier,
            byte: self.byte_of(index),
            line: self.line_of(index),
        });
    }

    /// Notes the use of a function or class that a text names.
    fn refer_text(&mut self, kind: RefKind, index: usize) {
        if let Some(name) = self.content(index) {
            self.refs.push(RawRef {
                kind,
                name,
                qualifier: None,
                byte: self.byte_of(index) + r_tokens::front(self.text_of(index)),
                line: self.line_of(index),
            });
        }
    }

    fn define(&mut self, start: usize, end: usize, name: &'a str, kind: SymKind) -> usize {
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end,
            name,
            kind,
            line: self.line_of(start),
            above: Some(start),
        });
        self.defs.len() - 1
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        self.statements(true)?;
        (self.pos == self.sig.len()).then_some(()).ok_or(())
    }

    /// The expressions of a file or of `{ .. }`, each in a line of its own or behind `;`. Returns
    /// the definition that is the only one.
    fn statements(&mut self, file: bool) -> Bail<Option<usize>> {
        let (mut count, mut alone) = (0, None);
        let mut behind = false;
        while self.pos < self.sig.len() && !self.at("}") {
            if self.at(";") {
                // In a file it ends an expression, in braces it may stand alone.
                (!file || behind && !self.ends_line())
                    .then_some(())
                    .ok_or(())?;
                self.pos += 1;
                behind = false;
                continue;
            }
            behind = true;
            let start = self.pos;
            let form = self.expression(1)?;
            self.read(form);
            alone = self.statement(start, form, file);
            count += 1;
            let ends = self.pos >= self.sig.len() || self.at("}") || self.at(";");
            (ends || self.ends_line()).then_some(()).ok_or(())?;
        }
        Ok(alone.filter(|_| count == 1))
    }

    /// What an expression defines as a statement of a file or of `{ .. }`.
    fn statement(&mut self, start: usize, form: Form<'a>, file: bool) -> Option<usize> {
        match form {
            Form::Call(call) if call.plain && matches!(call.name, "setClass" | "setRefClass") => {
                let name = self.content(call.text?)?;
                Some(self.define(start, self.end(), name, SymKind::Class))
            }
            Form::Binary(operation) if file => {
                if let Some(name) = operation.wrapped {
                    match operation.def {
                        Some(def) => self.defs[def].kind = SymKind::Fn,
                        None => {
                            let name = self.text_of(name);
                            return Some(self.define(start, self.end(), name, SymKind::Fn));
                        }
                    }
                }
                if operation.def.is_some() {
                    return operation.def;
                }
                let name = self.text_of(operation.constant?);
                Some(self.define(start, self.end(), name, SymKind::Const))
            }
            Form::Binary(operation) => operation.def,
            Form::Block(alone) => alone,
            _ => None,
        }
    }

    /// `{ .. }`. The comments in front of the brace describe the only definition in it.
    fn braces(&mut self) -> Bail<Form<'a>> {
        let open = self.pos;
        self.pos += 1;
        let alone = self.within(Scope::Braces, |skim| {
            skim.deeper(|skim| skim.statements(false))
        })?;
        self.expect("}")?;
        let commented = !self.adjoins(open) || !self.adjoins(self.pos - 2);
        Ok(Form::Block(self.lift(alone.filter(|_| !commented), open)))
    }

    /// More follows a form in its expression, so the comments in front of it are not its own.
    fn leads(&mut self, form: Form) {
        if let Form::Block(Some(index)) = form {
            self.defs[index].above = None;
        }
    }

    /// Gives the only definition behind a bracket the comments in front of the bracket.
    fn lift(&mut self, alone: Option<usize>, open: usize) -> Option<usize> {
        let index = alone.filter(|&index| self.defs[index].line == self.line_of(open))?;
        self.defs[index].above = Some(open);
        Some(index)
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// An expression whose operators bind at least as tightly as `least`.
    fn expression(&mut self, least: u8) -> Bail<Form<'a>> {
        self.deeper(|skim| skim.operation(least))
    }

    fn operation(&mut self, least: u8) -> Bail<Form<'a>> {
        let start = self.pos;
        let mut left = self.operand()?;
        loop {
            if self.ends_line() || self.kind(self.pos) != Some(Tok::Punct) {
                return Ok(left);
            }
            let sign = self.text_of(self.pos);
            let Some((level, right_first)) = infix(sign) else {
                return Ok(left);
            };
            if level < least {
                return Ok(left);
            }
            let operator = self.pos;
            self.pos += 1;
            self.leads(left);
            let right = self.expression(if right_first { level } else { level + 1 })?;
            left = self.combine(start, operator, left, right);
        }
    }

    /// `left operator right` with what it defines.
    fn combine(
        &mut self,
        start: usize,
        operator: usize,
        left: Form<'a>,
        right: Form<'a>,
    ) -> Form<'a> {
        let sign = self.text_of(operator);
        if sign.starts_with('%') {
            self.refer(RefKind::Call, operator, None);
        }
        let assigns = matches!(sign, "<-" | "=");
        let arrow = matches!(sign, "<-" | "<<-" | ":=");
        // The grammar binds `=` more tightly than `<-`, R less.
        let arrows = |form: &Form| matches!(form, Form::Binary(inner) if inner.arrow);
        if sign == "=" && (arrows(&left) || arrows(&right)) {
            super::beyond_grammar();
        }
        for (form, side) in [(left, assigns), (right, sign == "->")] {
            match form {
                // Another assignment outside functions keeps the variable of the file.
                Form::Name(name) if side => {
                    if self.functions > 0 {
                        self.note(true, name);
                    }
                }
                _ => self.read(form),
            }
        }
        let name = match left {
            Form::Name(name) => Some(name),
            _ => None,
        };
        if let (Some(name), Form::Call(call)) = (name, right) {
            let class = match (call.made, call.text) {
                (Some(class), _) => Some(self.text_of(class)),
                (None, Some(text)) if call.plain && call.name == "new" => self.content(text),
                _ => None,
            };
            if let Some(class) = class {
                self.bindings.push(RawBinding {
                    name: self.text_of(name),
                    class,
                    start: self.byte_of(start),
                });
            }
        }
        let mut operation = Operation {
            def: None,
            names_function: assigns && matches!(right, Form::Function),
            arrow,
            constant: None,
            wrapped: None,
        };
        let defined = match (left, right) {
            (Form::Name(name), Form::Function) if assigns || sign == "<<-" => {
                Some((self.text_of(name), SymKind::Fn))
            }
            (Form::Text(text), Form::Function) if assigns => {
                self.content(text).map(|name| (name, SymKind::Fn))
            }
            // `method(speak, Dog) <- function(x)`
            (Form::Call(call), Form::Function) if call.plain && call.name == "method" => {
                call.value.map(|name| {
                    self.no_value(name);
                    (self.text_of(name), SymKind::Fn)
                })
            }
            (Form::Name(name), Form::Binary(inner)) if assigns && inner.names_function => {
                Some((self.text_of(name), SymKind::Fn))
            }
            (Form::Name(name), Form::Call(call)) if assigns && makes_class(call.name) => {
                Some((self.text_of(name), SymKind::Class))
            }
            _ => None,
        };
        if let Some((name, kind)) = defined {
            operation.def = Some(self.define(start, self.end(), name, kind));
        }
        if let Some(name) = name.filter(|_| assigns) {
            let known = match right {
                Form::Name(_) | Form::Text(_) | Form::Literal => true,
                Form::Call(call) if call.plain && matches!(call.name, "c" | "list") => true,
                Form::Call(_) | Form::Binary(_) | Form::Element | Form::Member(_) => {
                    is_capital(self.text_of(name))
                }
                Form::Function | Form::Path(_) | Form::Block(_) | Form::Other => false,
            };
            operation.constant = known.then_some(name);
            let wraps = matches!(right, Form::Call(call) if call.wraps);
            operation.wrapped = wraps.then_some(name);
        }
        Form::Binary(operation)
    }

    /// A value with the signs in front of it and what is called or taken from it.
    fn operand(&mut self) -> Bail<Form<'a>> {
        let start = self.pos;
        if self.kind(start) == Some(Tok::Punct) {
            let least = match self.text_of(start) {
                "-" | "+" => 17,
                "!" => 11,
                "~" => 8,
                "?" => 2,
                _ => return self.postfix(),
            };
            self.pos += 1;
            let form = self.expression(least)?;
            self.read(form);
            if let Form::Block(alone) = form
                && self.adjoins(start)
            {
                self.lift(alone, start);
            }
            return Ok(Form::Literal);
        }
        if self.kind(start) != Some(Tok::Word) {
            return self.postfix();
        }
        match self.text_of(start) {
            "function" => self.function(),
            "if" => {
                self.pos += 1;
                self.condition()?;
                self.body()?;
                let continues = self.scope != Scope::File || !self.ends_line();
                if continues && self.at_word("else") {
                    self.pos += 1;
                    self.body()?;
                }
                Ok(Form::Other)
            }
            "while" => {
                self.pos += 1;
                self.condition()?;
                self.body()?;
                Ok(Form::Other)
            }
            "for" => {
                self.pos += 1;
                self.expect("(")?;
                self.within(Scope::Brackets, |skim| {
                    let name = skim.pos;
                    skim.parameter_name()?;
                    if skim.is_name(name) {
                        skim.note(true, name);
                    }
                    skim.at_word("in").then_some(()).ok_or(())?;
                    skim.pos += 1;
                    let form = skim.expression(3)?;
                    skim.read(form);
                    skim.expect(")")
                })?;
                self.body()?;
                Ok(Form::Other)
            }
            "repeat" => {
                self.pos += 1;
                let form = self.body()?;
                if let Form::Block(alone) = form
                    && self.adjoins(start)
                {
                    return Ok(Form::Block(self.lift(alone, start)));
                }
                Ok(Form::Other)
            }
            _ => self.postfix(),
        }
    }

    /// `(ready)`
    fn condition(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.within(Scope::Brackets, |skim| {
            let form = skim.expression(3)?;
            skim.read(form);
            skim.expect(")")
        })
    }

    /// What a function, a loop or a branch runs; `?` ends it.
    fn body(&mut self) -> Bail<Form<'a>> {
        let form = self.expression(2)?;
        self.read(form);
        Ok(form)
    }

    fn parameter_name(&mut self) -> Bail<()> {
        let word = self.text_of(self.pos);
        (self.kind(self.pos) == Some(Tok::Word) && !is_reserved(word) && word != "_")
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        Ok(())
    }

    /// `function(x, limit = 10, ...) x + limit`, `\(x) x`
    fn function(&mut self) -> Bail<Form<'a>> {
        self.pos += 1;
        self.expect("(")?;
        self.functions += 1;
        self.within(Scope::Brackets, |skim| {
            if skim.eat(")") {
                return Ok(());
            }
            loop {
                let name = skim.pos;
                skim.parameter_name()?;
                if skim.is_name(name) {
                    skim.note(true, name);
                }
                if skim.eat("=") {
                    let form = skim.expression(3)?;
                    skim.read(form);
                }
                if !skim.eat(",") {
                    return skim.expect(")");
                }
            }
        })?;
        self.body()?;
        self.functions -= 1;
        Ok(Form::Function)
    }

    /// `rows$load(1)[[2]]@name`
    fn postfix(&mut self) -> Bail<Form<'a>> {
        let start = self.pos;
        let mut form = self.primary()?;
        loop {
            if self.ends_line() || self.kind(self.pos) != Some(Tok::Punct) {
                return Ok(form);
            }
            let sign = self.text_of(self.pos);
            if matches!(sign, "(" | "[" | "[[" | "$" | "@") {
                self.leads(form);
            }
            match sign {
                "(" => form = self.call(form)?,
                "[" | "[[" => {
                    self.read(form);
                    self.arguments()?;
                    form = Form::Element;
                }
                "$" | "@" => {
                    let owner = match form {
                        Form::Name(name) => Some(name),
                        _ => None,
                    };
                    self.read(form);
                    let object = &self.text[self.byte_of(start)..self.end()];
                    self.pos += 1;
                    if self.pos < self.toks.len()
                        && self.line_of(self.pos) != self.line_of(self.pos - 1)
                    {
                        // The part may stand on the next line; the grammar ends the element.
                        super::beyond_grammar();
                    }
                    let name = self.member()?;
                    form = Form::Member(Member {
                        object,
                        owner,
                        name,
                    });
                }
                _ => return Ok(form),
            }
        }
    }

    /// What stands behind `$` or `@`: a name, a text, or a value that names the part.
    fn member(&mut self) -> Bail<Option<usize>> {
        let index = self.pos;
        let word = self.kind(index) == Some(Tok::Word) && !is_reserved(self.text_of(index));
        let packed = self.sign_is(index + 1, "::") || self.sign_is(index + 1, ":::");
        if (word || self.is_text(index)) && !packed {
            self.pos += 1;
            return Ok(Some(index).filter(|&index| self.is_name(index)));
        }
        super::beyond_grammar();
        let form = self.primary()?;
        self.read(form);
        Ok(None)
    }

    fn primary(&mut self) -> Bail<Form<'a>> {
        let start = self.pos;
        match self.kind(start).ok_or(())? {
            Tok::Number => {
                self.pos += 1;
                return Ok(Form::Literal);
            }
            Tok::Str | Tok::RawStr => {
                self.pos += 1;
                if self.sign_is(self.pos, "::") || self.sign_is(self.pos, ":::") {
                    return self.name_in_package(start);
                }
                return Ok(Form::Text(start));
            }
            Tok::Word => {
                let word = self.text_of(start);
                self.pos += 1;
                if is_reserved(word) {
                    return match word {
                        "TRUE" | "FALSE" => Ok(Form::Literal),
                        "else" | "in" | "function" | "if" | "while" | "for" | "repeat" => Err(()),
                        _ => Ok(Form::Other),
                    };
                }
                if self.sign_is(self.pos, "::") || self.sign_is(self.pos, ":::") {
                    return self.name_in_package(start);
                }
                return Ok(if is_dots(word) {
                    Form::Other
                } else {
                    Form::Name(start)
                });
            }
            _ => {}
        }
        match self.text_of(start) {
            "(" => {
                self.pos += 1;
                let form = self.within(Scope::Brackets, |skim| {
                    let form = skim.expression(1)?;
                    skim.read(form);
                    skim.expect(")")?;
                    Ok(form)
                })?;
                let alone = match form {
                    Form::Binary(operation) => operation.def,
                    Form::Block(alone) => alone,
                    _ => None,
                };
                let commented = !self.adjoins(start) || !self.adjoins(self.pos - 2);
                Ok(Form::Block(self.lift(alone.filter(|_| !commented), start)))
            }
            "{" => self.braces(),
            "\\" => self.function(),
            _ => Err(()),
        }
    }

    /// `package::name`, `package:::name` behind the package.
    fn name_in_package(&mut self, package: usize) -> Bail<Form<'a>> {
        if self.is_name(package) {
            self.note(false, package);
        }
        self.pos += 1;
        let name = self.pos;
        let word = self.kind(name) == Some(Tok::Word) && !is_reserved(self.text_of(name));
        (word || self.is_text(name)).then_some(()).ok_or(())?;
        (!self.breaks[name] || self.scope == Scope::Brackets)
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        Ok(Form::Path(Some(name).filter(|&name| self.is_name(name))))
    }
}

// ---- calls ----

impl<'a> Skim<'a> {
    /// `(a, name = b, , c)`, `[1, ]`, `[[1]]`
    fn arguments(&mut self) -> Bail<Vec<Argument<'a>>> {
        let open = self.text_of(self.pos);
        let close = if open == "(" { ")" } else { "]" };
        self.pos += 1;
        let mut list = Vec::new();
        self.within(Scope::Brackets, |skim| {
            loop {
                if skim.eat(",") {
                    continue;
                }
                if skim.at(close) {
                    break;
                }
                let argument = skim.deeper(Self::argument)?;
                list.push(argument);
                if !skim.at(",") && !skim.at(close) {
                    return Err(());
                }
            }
            if open == "[[" {
                if !skim.touches(skim.pos) {
                    super::beyond_grammar();
                }
                skim.expect("]")?;
            }
            skim.expect(close)
        })?;
        for argument in &list {
            if let Form::Name(name) = argument.form {
                self.refer(RefKind::Value, name, None);
            }
        }
        Ok(list)
    }

    fn argument(&mut self) -> Bail<Argument<'a>> {
        let start = self.pos;
        let mut argument = Argument {
            start,
            end: 0,
            label: None,
            labelled: false,
            form: Form::Other,
            parents: SmallVec::new(),
        };
        if self.sign_is(start + 1, "=") {
            let word = self.text_of(start);
            let name = self.kind(start) == Some(Tok::Word) && !is_reserved(word) && word != "_";
            (name || word == "NULL" || self.is_text(start))
                .then_some(())
                .ok_or(())?;
            argument.labelled = true;
            argument.label = Some(start).filter(|&start| self.is_name(start));
            self.pos += 2;
            if self.at(",") || self.at(")") || self.at("]") {
                argument.end = self.end();
                return Ok(argument);
            }
        }
        argument.form = self.expression(3)?;
        argument.end = self.end();
        self.read(argument.form);
        let Some(label) = argument.label else {
            return Ok(argument);
        };
        let label = self.text_of(label);
        // `public = list(load = function() ..)`
        if let Form::Call(call) = argument.form
            && call.plain
            && call.name == "list"
            && matches!(label, "public" | "private" | "active" | "methods")
        {
            self.define_methods();
        }
        if matches!(label, "inherit" | "contains" | "parent") {
            match argument.form {
                Form::Name(name) | Form::Path(Some(name)) | Form::Text(name) => {
                    argument.parents.push(name);
                }
                Form::Call(call) if call.plain => {
                    argument.parents.extend(self.texts.iter().copied());
                }
                _ => {}
            }
        }
        Ok(argument)
    }

    /// The functions of the call that was read last are methods.
    fn define_methods(&mut self) {
        for function in std::mem::take(&mut self.handed) {
            let name = self.text_of(function.name);
            self.define(function.start, function.end, name, SymKind::Method);
        }
    }

    /// `callee(..)`
    fn call(&mut self, callee: Form<'a>) -> Bail<Form<'a>> {
        let open = self.pos;
        let list = self.arguments()?;
        let first = list
            .first()
            .filter(|first| first.start == open + 1 && self.adjoins(open));
        let mut call = Call {
            name: "",
            plain: false,
            made: None,
            text: None,
            value: None,
            wraps: false,
        };
        match callee {
            Form::Name(name) => {
                call.name = self.text_of(name);
                call.plain = true;
                self.refer(RefKind::Call, name, None);
            }
            Form::Path(Some(name)) => {
                call.name = self.text_of(name);
                if self.is_name(name - 2) {
                    self.refer(RefKind::Call, name, Some(self.text_of(name - 2)));
                }
            }
            Form::Member(member) => {
                if let Some(name) = member.name {
                    self.refer(RefKind::Call, name, Some(member.object));
                    if self.text_of(name) == "new" {
                        call.made = member.owner;
                    }
                }
            }
            _ => {}
        }
        if let Some(first) = first {
            let wrapper = matches!(callee, Form::Name(_) | Form::Path(_));
            match first.form {
                Form::Text(text) => call.text = Some(text),
                Form::Name(name) => call.value = Some(name),
                Form::Function => call.wraps = wrapper && !first.labelled,
                _ => {}
            }
        }
        self.classes(&call, open, &list);
        if let Form::Name(start) = callee {
            self.known_call(&call, start, &list);
        }
        self.handed.clear();
        self.texts.clear();
        for argument in &list {
            match (argument.form, argument.label) {
                (Form::Function, Some(name)) => self.handed.push(FunctionArgument {
                    start: argument.start,
                    end: argument.end,
                    name,
                }),
                (Form::Text(text), _) => self.texts.push(text),
                _ => {}
            }
        }
        if call.name == "ggproto" {
            self.define_methods();
        }
        Ok(Form::Call(call))
    }

    /// The parents that `R6Class("Row", inherit = Base)` and `ggproto("Row", Base)` name.
    fn classes(&mut self, call: &Call<'a>, open: usize, list: &[Argument<'a>]) {
        if call.name == "ggproto" {
            // Nothing may stand between the first two arguments but a comma.
            if let [first, second, ..] = list
                && first.start == open + 1
                && self.sign_is(second.start - 1, ",")
                && !self.sign_is(second.start - 2, ",")
                && self.adjoins(open)
                && self.adjoins(second.start - 1)
                && self.adjoins(second.start - 2)
                && let (Form::Name(name), false) = (second.form, second.labelled)
            {
                self.inherit(name);
            }
        } else if makes_class(call.name) {
            for parent in list.iter().flat_map(|argument| &argument.parents) {
                self.inherit(*parent);
            }
        }
    }

    /// A parent counts once, and no longer as a value.
    fn inherit(&mut self, name: usize) {
        if self.is_text(name) {
            return self.refer_text(RefKind::Inherit, name);
        }
        self.no_value(name);
        self.refer(RefKind::Inherit, name, None);
    }

    /// A name that turned out to be no value.
    fn no_value(&mut self, name: usize) {
        let byte = self.byte_of(name);
        let value = |known: &RawRef| known.byte == byte && known.kind == RefKind::Value;
        if let Some(at) = self.refs.iter().rposition(value) {
            self.refs.remove(at);
        }
    }

    /// Calls of base functions that load a file, read the environment or define something.
    fn known_call(&mut self, call: &Call<'a>, start: usize, list: &[Argument<'a>]) {
        let text = call.text.and_then(|text| self.content(text));
        match call.name {
            "source" | "sys.source" => self.import(start, text),
            "library" | "require" | "requireNamespace" => {
                let written = match (call.text, call.value) {
                    (Some(index), _) if text.is_some() => Some(self.text_of(index)),
                    (_, Some(name)) => Some(self.text_of(name)),
                    _ => None,
                };
                self.import(start, written);
            }
            "Sys.getenv" => {
                if let Some(name) = text {
                    self.envs.push((name, start));
                }
            }
            "new" | "UseMethod" | "standardGeneric" | "do.call" | "match.fun" => {
                if let Some(index) = call.text {
                    self.refer_text(RefKind::Call, index);
                }
            }
            "setGeneric" | "setMethod" | "setReplaceMethod" | "setValidity" => {
                let function = list
                    .iter()
                    .skip(1)
                    .any(|argument| matches!(argument.form, Form::Function));
                if let Some(name) = text.filter(|_| function) {
                    self.define(start, self.end(), name, SymKind::Fn);
                }
            }
            _ => {}
        }
    }

    fn import(&mut self, start: usize, path: Option<&str>) {
        if let Some(path) = path {
            self.imports.push(Import {
                spec: engine::unquote(path).into(),
                line: self.line_of(start),
                ..Import::default()
            });
        }
    }
}

// ---- facts ----

impl Skim<'_> {
    /// The comments directly above a definition, as the engine takes them.
    fn doc(&self, def: &RawDef, line_at: impl Fn(usize) -> u32) -> String {
        let Some(above) = def.above else {
            return String::new();
        };
        let mut expected = self.line_of(above);
        let mut lines: Vec<String> = Vec::new();
        for token in self.toks[..self.sig[above]].iter().rev() {
            if token.kind != Tok::LineComment {
                if token.kind == Tok::Punct && self.slice(token) == ";" {
                    continue;
                }
                break;
            }
            let end_line = line_at(token.end as usize - 1);
            if end_line + 1 < expected {
                break;
            }
            let (start, comment) = (token.start as usize, self.slice(token));
            let shebang = start == 0 && comment.starts_with("#!");
            if !shebang && !engine::trails_code(self.text.as_bytes(), start, end_line, expected) {
                lines.push(super::strip_comment(comment));
            }
            expected = token.line;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments that open the file.
    fn file_doc(&self) -> String {
        let lines: Vec<String> = self
            .toks
            .iter()
            .take_while(|token| token.kind == Tok::LineComment)
            .map(|token| self.slice(token))
            .filter(|comment| !comment.starts_with("#!"))
            .map(super::strip_comment)
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }

    fn header(&self, def: &RawDef) -> String {
        let whole = self.text.get(def.start..def.end).unwrap_or_default();
        let raw = whole.split(['{', '\n']).next().unwrap_or_default();
        let written = engine::tidy_brackets(&facts::normalize_space(raw));
        let written = written
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        facts::clip(&engine::compact_parameters(written, def.name, 160), 160)
    }

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let mut line_starts: Vec<usize> = vec![0];
        line_starts.extend(memchr::memchr_iter(b'\n', self.text.as_bytes()).map(|at| at + 1));
        let line_at = |byte: usize| line_starts.partition_point(|&start| start <= byte) as u32;
        let spans: Vec<(usize, usize)> = self.defs.iter().map(|def| (def.start, def.end)).collect();
        let context = FileContext {
            path: self.path,
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut around: Vec<usize> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            while around.last().is_some_and(|&top| spans[top].1 <= def.start) {
                around.pop();
            }
            let parent = around.last().copied();
            around.push(index);
            let class = parent.filter(|&at| symbols[at].kind().is_type());
            // A function in a class is a method of it.
            let kind = if def.kind == SymKind::Fn && class.is_some() {
                SymKind::Method
            } else {
                def.kind
            };
            let owner = class
                .filter(|_| kind == SymKind::Method)
                .map_or_else(String::new, |at| symbols[at].name.to_string());
            let definition = Definition {
                node_kind: "",
                kind,
                name: def.name,
                text: self.text.get(def.start..def.end).unwrap_or_default(),
                decorations: "",
                test_declaration: false,
                inherited: 0,
                parent: parent.map(|at| (symbols[at].kind(), symbols[at].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context);
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.into(),
                parent: parent.and_then(|at| u32::try_from(at).ok()),
                owner: owner.into(),
                line: def.line,
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.header(def).into(),
                doc: self.doc(def, line_at).into(),
                exported,
                flags,
                ..Symbol::default()
            });
        }
        let scope_of = |byte: usize| -> Option<u32> {
            let mut candidate = spans
                .partition_point(|&(start, _)| start <= byte)
                .checked_sub(1)?;
            while byte >= spans[candidate].1 {
                candidate = symbols[candidate].parent? as usize;
            }
            u32::try_from(candidate).ok()
        };
        let functions: FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind() == SymKind::Fn)
            .map(|symbol| symbol.name.as_str())
            .collect();
        let mut refs: Vec<Ref> = Vec::with_capacity(self.refs.len());
        for raw in &self.refs {
            let known = raw.qualifier.is_none() && (self.hooks.builtin)(raw.name);
            if known && !functions.contains(raw.name) {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(|object| {
                    Name::from(facts::clip_space(object, facts::QUALIFIER_TEXT_BUDGET))
                }),
                scope: scope_of(raw.byte),
                line: raw.line,
                byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                // `r_values` leaves out how many arguments a call has.
                arity: if raw.kind == RefKind::Inherit {
                    0
                } else {
                    NO_ARITY
                },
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
        let mut bindings: Vec<Binding> = self
            .bindings
            .iter()
            .map(|raw| Binding {
                scope: scope_of(raw.start),
                name: raw.name.into(),
                type_name: engine::declared_type(self.path, raw.class)
                    .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
                    .into(),
                line: line_at(raw.start),
                visibility: None,
                value_byte: u32::try_from(raw.start).unwrap_or(NO_BYTE),
                declared: true,
            })
            .filter(|binding| !binding.type_name.is_empty())
            .collect();
        bindings.sort_by(|a, b| {
            (a.line, &a.name, &a.type_name, a.scope, a.value_byte).cmp(&(
                b.line,
                &b.name,
                &b.type_name,
                b.scope,
                b.value_byte,
            ))
        });
        bindings.dedup();
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .map(|&(name, index)| {
                let byte = self.byte_of(index);
                EnvRead {
                    name: engine::unquote(name).to_owned(),
                    scope: scope_of(byte),
                    line: line_at(byte),
                    access: EnvAccess::Read,
                }
            })
            .filter(|read| !read.name.is_empty())
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                symbols,
                imports,
                refs,
                bindings,
                envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-r"))]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// `r_values` runs behind both paths and takes the numbers of arguments away.
    fn finished(source: &[u8], mut parsed: Parsed) -> Parsed {
        let text = String::from_utf8_lossy(source);
        crate::extract::r_values::add(&text, &parsed.spans, &mut parsed.facts);
        parsed
    }

    /// The engine side of the oracle with the passes that the dispatch gives an R file.
    fn engine_parsed(path: &str, source: &[u8]) -> Result<Parsed, String> {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::R, path, Some(source))
                .ok_or("no R pack")?;
        let reads = crate::extract::tree_reads::hook(FileType::R).ok_or("no reads of R")?;
        let post_parse = [reads, crate::extract::sql::post_parse];
        let parsed = engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        );
        Ok(finished(source, parsed))
    }

    fn read(path: &str, source: &[u8]) -> Result<Option<Parsed>, String> {
        let (pack, _, _) = crate::extract::lang::lookup_for_source(FileType::R, path, Some(source))
            .ok_or("no R pack")?;
        let parsed = super::extract(path, source, false, true, &pack.hooks);
        Ok(parsed.map(|parsed| finished(source, parsed)))
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = read(path, source)? else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)?) {
            None => Ok(true),
            Some(difference) => Err(format!("{path}: {difference}")),
        }
    }

    const FIXTURES: &[(&str, &str)] = &[
        ("empty.R", ""),
        (
            "functions.R",
            "# Rows.\nlibrary(dplyr)\n#' Loads. Twice.\nload <- function(path, limit = LIMIT, ...) {\n  rows <- read(path) # of it\n  rows$a[limit]\n}\nh <<- \\(x) x\n\"k\" = function() 1\na <- b <- function(x) x\n`f<-` <- function(x, value) x\nwrapped <- memoise(function(p) p)\n",
        ),
        (
            "constants.R",
            "LIMIT <- 5L\nname = \"a\"; neg <- -1; all <- c(1, x)\nMAX.X <- f(1)\nMAX_Y <- a + b\nlow <- f(1)\nother <- name\nnone <- NULL\n3 -> three\nx <- y <- 5\n",
        ),
        (
            "classes.R",
            "Row <- R6::R6Class(\"Row\", inherit = pkg::Base, public = list(\n  # Loads.\n  load = function(x) self$rows,\n  size = 1\n))\nsetClass(\"A\", contains = c(\"B\", \"C\"))\nG <- ggproto(\"G\", Geom, draw = function(d) d)\nAcc <- setRefClass(\"Acc\", methods = list(add = function(x) x))\n",
        ),
        (
            "generics.R",
            "setGeneric(\"size\", function(x) standardGeneric(\"size\"))\nsetMethod(\"size\", \"A\", function(x) x@a)\nDog <- new_class(\"Dog\", parent = Animal)\nmethod(speak, Dog) <- function(x) UseMethod(\"speak\")\nx <- new(\"A\", a = 1)\ny <- Row$new(1)\ny$load()\n",
        ),
        (
            "lines.R",
            "x <- a +\n  b\n+ c\nf(1,\n  2)\n(g\n(3))\ny <- xs |>\n  h() %>%\n  # of it\n  k(z = _)\n{ if (a) b\n  else c }\nif (d) e else\n  f\nfunction(x)\n\n  x\n",
        ),
        (
            "flow.R",
            "f <- function(xs) {\n  for (x in xs) { if (x > LIMIT) next else print(x) }\n  while (TRUE) break\n  repeat { n <- 1; 2 -> m }\n  m <- -n^2:3 %% 4\n  !m & n || ~ x + y ~ z\n}\n",
        ),
        (
            "calls.R",
            "a::b(1)$c@d(x, , y = z)[[1]][2, ]\nlapply(xs, helper); do.call(\"run\", args)\nswitch(x, a = , \"b\" = 2)\nf()(...)\n(\\(x) x)(..1)\ndt[, n := .N, by = g]\n",
        ),
        (
            "texts.R",
            "a <- r\"---(b\"c)---\"; b <- 'd\\'\\x41\\u{e9}\n'\nc <- 0xFFL + 1e-5 + 2i + .5\nq <- \"SELECT id FROM rows\" # \"SELECT id FROM none\"\nsource(r\"(d.R)\"); require('e')\n",
        ),
        (
            "environment.R",
            "#!/usr/bin/env Rscript\n# Run.\nhome <- Sys.getenv(\"HOME\")\nlocal({ v <- Sys.getenv(x = \"X\") })\n",
        ),
        (
            "documents.R",
            "# One.\nif (a) {\n  f <- function() 1\n}\n# Two.\n{ g <- function() 2 }\n# Three.\n(h <- function() 3)\n\n# Far.\n\ni <- 4 # behind\nj <- 5\n",
        ),
    ];

    const GIVEN_UP: &[(&str, &str)] = &[
        ("x.R", "x <- \n"),
        ("x.R", "f(a b)\n"),
        ("x.R", "a b\n"),
        ("x.R", "x <- \"a\n"),
        ("x.R", "x <- '\\d'\n"),
        ("x.R", "if (a) b\nelse c\n"),
        ("x.R", "f(a = b = c)\n"),
        ("x.R", "x[[1]\n"),
        ("x.R", "function(x,) x\n"),
        ("x.R", "}\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for (path, source) in GIVEN_UP {
            if check(path, source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"{}[]()'\";=<.,:-|~$", check)
    }

    /// Forms that the grammar rejects or reads in another way still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        // `=` binds less than `<-`, so both names are functions.
        let parsed = read("a.R", b"x = y <- function(a) load(a)\n")?.ok_or("given up")?;
        let known: Vec<(SymKind, &str)> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| (symbol.kind(), symbol.name.as_str()))
            .collect();
        if known != [(SymKind::Fn, "x"), (SymKind::Fn, "y")] {
            return Err(format!("{known:?}"));
        }
        for source in ["rows[[load(1)] ]\n", "rows$(load(1))\n"] {
            let parsed = read("a.R", source.as_bytes())?.ok_or("given up")?;
            let calls: Vec<&str> = parsed
                .facts
                .refs
                .iter()
                .filter(|reference| reference.kind == RefKind::Call)
                .map(|reference| reference.name.as_str())
                .collect();
            if calls != ["load"] {
                return Err(format!("{source}: {calls:?}"));
            }
        }
        Ok(())
    }

    /// The `glue` package.
    const ROOT: &str = ".cache/corpus-snapshots/61fb55a55f6ea67526846ce833c4b9b439ef4c3814ab0c64054d316254074249/source/source";

    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("r"))
            {
                files.push(path);
            }
        }
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    #[test]
    #[ignore = "needs the local corpus snapshots; run with --ignored"]
    fn corpus_matches_engine() -> Result<(), String> {
        let mut files = Vec::new();
        collect(Path::new(ROOT), &mut files);
        if files.is_empty() {
            return Err("no R corpus files".to_owned());
        }
        files.sort();
        for path in &files {
            let name = path.to_string_lossy();
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            if !check(&name, &source)? {
                return Err(format!("given up: {name}"));
            }
        }
        eprintln!("corpus identical={}", files.len());
        Ok(())
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        probe("R", check);
        probe("r", check);
    }
}
