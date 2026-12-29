//! Reads Julia with a tokenizer (`julia_tokens`) and a recursive descent parser. The parser makes
//! the nodes that the grammar makes, one flat list of them, and one pass over the list states the
//! facts of `queries/julia.scm`: whether `f(x)` calls or defines is known only at the `=` behind it.

use super::flat_tree::{self, NONE, Tree};
use super::julia_tokens::{self, Kind, Token};
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, Import, JuliaCallArgument, NO_ARITY,
    NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use std::ops::Range;

const MAX_MATCHES: usize = 4_000_000;
const MAX_DEPTH: usize = 200;

type Bail<T> = Result<T, ()>;

/// Extracts Julia facts without a syntax tree, or returns `None` for the engine path.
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
    let mut read = match read(text) {
        Ok(read) => read,
        Err(byte) => {
            super::given_up(byte as u32);
            return None;
        }
    };
    if read.defs.len() + read.refs.len() + read.imports.len() > MAX_MATCHES {
        return None;
    }
    let comments = std::mem::take(&mut read.comments);
    let mut parsed = assemble(text, path, hooks, &comments, read);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, comments, &mut parsed.facts);
    }
    Some(parsed)
}

/// What a file states, in the order of its text.
struct Read {
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    bindings: Vec<RawBinding>,
    imports: Vec<RawImport>,
    envs: Vec<RawEnv>,
    comments: Vec<Range<usize>>,
}

struct RawDef {
    start: usize,
    end: usize,
    /// The place of the name.
    name: usize,
    name_end: usize,
    kind: SymKind,
    /// Where the line starts to end that the signature shows, or its end.
    header: Header,
    /// What a comment above documents: the definition or the statement around it.
    documented: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Header {
    /// Up to this byte.
    To(usize),
    /// Up to the end of the line that holds this byte.
    Line(usize),
    /// Up to the first line break or brace.
    First,
}

struct RawRef {
    kind: RefKind,
    start: usize,
    end: usize,
    qualifier: Option<(usize, usize)>,
    arity: u8,
    /// Plain names among the arguments with their places.
    arguments: Vec<(u8, (usize, usize))>,
}

/// `row::Row` among the parameters of a function.
struct RawBinding {
    start: usize,
    name: (usize, usize),
    declared: (usize, usize),
}

struct RawImport {
    start: usize,
    path: (usize, usize),
}

struct RawEnv {
    start: usize,
    name: (usize, usize),
}

/// A node of the tree, named after what the grammar calls it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Source,
    Name,
    /// A number, a character, a command or `r"a"`.
    Plain,
    Operator,
    Text,
    /// `$name`, `$(..)`
    Insert,
    Quote,
    /// `a.b`
    Field,
    Typed,
    /// `::T`
    Untyped,
    Where,
    Call,
    /// `f.(x)`
    Broadcast,
    Arguments,
    /// `limit = 1` among arguments.
    Named,
    Splat,
    /// `T{A}`
    Parametrized,
    Curly,
    Index,
    /// `[a, b]`
    Vector,
    /// `[a b; c]` or `[a for a in b]`
    Matrix,
    /// `(a)` or `(a; b)`
    Paren,
    Tuple,
    /// `a, b` without parentheses.
    OpenTuple,
    Assignment,
    /// `a += 1`
    Update,
    Binary,
    /// Any other operator: `-a`, `a'`, `a ? b : c`, `a -> b`, `2a`
    Other,
    Macro,
    Function,
    MacroDefinition,
    Struct,
    Abstract,
    Const,
    Module,
    Using,
    Import,
    /// `A: b, c`
    Selected,
    /// `..A`
    Relative,
    /// `A.B` in an import.
    Scoped,
    /// `for` and `if` of a comprehension.
    Clause,
    /// `do x .. end`
    Do,
    /// Any other statement with its lines.
    Block,
}

/// What the brackets and words around a place change there.
#[derive(Clone, Copy)]
struct Place {
    /// Line breaks are blanks.
    lines: bool,
    /// A blank parts values: `[a -b]`.
    spaced: bool,
    /// `end` and `begin` are places of an index.
    ends: bool,
    /// `:` belongs to `a ? b : c`.
    ternary: bool,
    /// `for` starts the clauses of a comprehension.
    clauses: bool,
    /// The lines are fields of a type.
    fields: bool,
}

const LINES: Place = Place {
    lines: false,
    spaced: false,
    ends: false,
    ternary: false,
    clauses: false,
    fields: false,
};

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    tree: Tree<Shape>,
    place: Place,
    /// `S where T`: the next `where` belongs to an outer value.
    no_where: bool,
    depth: usize,
}

/// The facts of `text`, or the byte where it stops to be Julia.
fn read(text: &str) -> Result<Read, usize> {
    let tokens = julia_tokens::tokens(text)?;
    let mut parser = Parser {
        text,
        tree: Tree::new(tokens.list.len()),
        tokens: tokens.list,
        pos: 0,
        place: LINES,
        no_where: false,
        depth: 0,
    };
    if parser.source().is_err() {
        let at = parser.tokens.get(parser.pos);
        return Err(at.map_or(text.len(), |token| token.start as usize));
    }
    Ok(parser.facts(tokens.comments))
}

/// The level of an operator between two values, higher binds first, and whether it groups to the
/// right.
fn level(sign: &str) -> Option<(u8, bool)> {
    let plain = match sign {
        ".." | "..." | "." => sign,
        _ => sign.strip_prefix('.').unwrap_or(sign),
    };
    let first = plain.chars().next()?;
    if !first.is_ascii() {
        let classes = [
            (julia_tokens::COMPARISONS, COMPARISON, false),
            (julia_tokens::PRODUCTS, 13, false),
            (julia_tokens::SUMS, 12, false),
            (julia_tokens::ARROWS, 5, true),
            (julia_tokens::POWERS, POWER, true),
            (julia_tokens::RANGES, RANGE, false),
        ];
        let &(_, level, right) = classes.iter().find(|(signs, _, _)| signs.contains(first))?;
        return Some((level, right));
    }
    let plain = plain.trim_end_matches(julia_tokens::is_suffix);
    Some(match plain {
        "=>" => (3, true),
        "?" => (4, true),
        "-->" | "<--" | "<-->" => (5, true),
        "||" => (6, true),
        "&&" => (7, true),
        "<" | ">" | "<=" | ">=" | "==" | "===" | "!=" | "!==" | "<:" | ">:" | "in" | "isa" => {
            (COMPARISON, false)
        }
        "<|" => (9, true),
        "|>" => (10, false),
        ":" | ".." => (RANGE, false),
        "+" | "-" | "|" | "++" | "$" => (12, false),
        "*" | "/" | "%" | "&" | "\\" => (13, false),
        "//" => (14, false),
        "<<" | ">>" | ">>>" => (15, false),
        "^" => (POWER, true),
        _ => return None,
    })
}

const VALUE: u8 = 2;
const COMPARISON: u8 = 8;
const PIPE: u8 = 9;
const RANGE: u8 = 11;
const POWER: u8 = 18;

/// Operators that can stand in front of one value.
fn is_unary(sign: &str) -> bool {
    let plain = sign.strip_prefix('.').unwrap_or(sign);
    let plain = plain.trim_end_matches(julia_tokens::is_suffix);
    matches!(
        plain,
        "+" | "-" | "!" | "~" | "&" | "<:" | ">:" | "¬" | "√" | "∛" | "∜" | "±" | "∓" | "⋆" | "−"
    )
}

/// Operators that are functions, too.
fn names_function(sign: &str) -> bool {
    !matches!(sign, "?" | ":" | "$") && (level(sign).is_some() || is_unary(sign))
}

/// Names that the grammar keeps for itself, though they are free where nothing of their own follows.
fn is_reserved_by_grammar(name: &str) -> bool {
    matches!(name, "abstract" | "mutable" | "primitive" | "public")
}

impl<'a> Parser<'a> {
    // ---- tokens ----

    fn kind(&self) -> Option<Kind> {
        self.kind_of(self.pos)
    }

    fn kind_of(&self, index: usize) -> Option<Kind> {
        self.tokens.get(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    /// A sign or word of the language stands here; names never match.
    fn at(&self, text: &str) -> bool {
        matches!(
            self.kind(),
            Some(Kind::Sign | Kind::Word | Kind::Open | Kind::Close)
        ) && self.text_of(self.pos) == text
    }

    /// Moves behind the token, and over line breaks where they are blanks.
    fn bump(&mut self) {
        self.pos += 1;
        self.settle();
    }

    fn settle(&mut self) {
        if self.place.lines {
            self.line_breaks();
        }
    }

    fn line_breaks(&mut self) {
        while self.kind() == Some(Kind::Line) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = self.at(text);
        if found {
            self.bump();
        }
        found
    }

    fn expect(&mut self, text: &str) -> Bail<()> {
        self.eat(text).then_some(()).ok_or(())
    }

    fn start_of(&self, index: usize) -> usize {
        self.tokens
            .get(index)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn end_of(&self, index: usize) -> usize {
        self.tokens
            .get(index)
            .map_or(self.text.len(), |token| token.end as usize)
    }

    /// Where the last token ends that is no line break.
    fn end(&self) -> usize {
        let mut last = self.pos;
        while last > 0 {
            last -= 1;
            if self.kind_of(last) != Some(Kind::Line) {
                return self.end_of(last);
            }
        }
        0
    }

    /// No blank stands in front of the token at `index`.
    fn touches(&self, index: usize) -> bool {
        index > 0
            && self.kind_of(index - 1) != Some(Kind::Line)
            && self.end_of(index - 1) == self.start_of(index)
    }

    fn adjacent(&self) -> bool {
        self.touches(self.pos)
    }

    /// `[a -b]`: the sign belongs to the value behind it.
    fn leans_right(&self) -> bool {
        self.place.spaced
            && !self.adjacent()
            && self.touches(self.pos + 1)
            && self.kind_of(self.pos + 1) != Some(Kind::Line)
    }

    /// A line of a block ends here.
    fn line_ends(&self) -> bool {
        matches!(self.kind(), None | Some(Kind::Line | Kind::Close)) || self.at(";")
    }

    fn block_ends(&self) -> bool {
        matches!(self.kind(), None | Some(Kind::Close))
            || self.kind() == Some(Kind::Word)
                && matches!(
                    self.text_of(self.pos),
                    "end" | "else" | "elseif" | "catch" | "finally"
                )
    }

    // ---- nodes ----

    /// A node over the children that wait since `from`; its last token is the one read last.
    fn close(&mut self, shape: Shape, token: usize, start: usize, from: usize) -> u32 {
        let end = self.end();
        self.tree.close(shape, token, (start, end), from)
    }

    /// A node of the token at this place, which is read.
    fn leaf(&mut self, shape: Shape) -> u32 {
        let token = self.pos;
        let range = (self.start_of(token), self.end_of(token));
        self.bump();
        self.tree
            .close(shape, token, range, self.tree.waiting.len())
    }

    /// `left` with more behind it.
    fn wrap(&mut self, shape: Shape, token: usize, left: u32, from: usize) -> u32 {
        let start = self.tree.range(left).0;
        self.close(shape, token, start, from)
    }

    fn push(&mut self, node: u32) {
        self.tree.waiting.push(node);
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

    /// Reads with the rules of `place`, then goes on with those of here.
    fn within<T>(&mut self, place: Place, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let outer = (self.place, self.no_where);
        (self.place, self.no_where) = (place, false);
        self.settle();
        let result = self.deeper(read)?;
        (self.place, self.no_where) = outer;
        self.settle();
        Ok(result)
    }

    // ---- lines ----

    fn source(&mut self) -> Bail<()> {
        if self.at(";") {
            super::beyond_grammar();
        }
        self.block()?;
        (self.pos == self.tokens.len()).then_some(()).ok_or(())?;
        self.close(Shape::Source, 0, 0, 0);
        Ok(())
    }

    /// Lines up to the word that ends the block; they wait for their parent.
    fn block(&mut self) -> Bail<()> {
        loop {
            while self.kind() == Some(Kind::Line) || self.at(";") {
                let before = self.pos.saturating_sub(1);
                let empty = self.kind_of(before) == Some(Kind::Line)
                    || self.text_of(before) == ";" && !self.adjacent();
                if self.at(";") && self.pos > 0 && empty {
                    // A line that is nothing but `;`.
                    super::beyond_grammar();
                }
                self.pos += 1;
            }
            if self.block_ends() {
                return Ok(());
            }
            let line = self.statement()?;
            self.push(line);
            let documents = self.tree.is(line, Shape::Text) && !self.adjacent();
            if documents && !self.line_ends() && !self.block_ends() {
                // `"text" f(x) = 1` documents in one line.
                super::beyond_grammar();
                let documented = self.statement()?;
                self.push(documented);
            }
            (self.line_ends() || self.block_ends())
                .then_some(())
                .ok_or(())?;
        }
    }

    /// The lines behind a head like `while a`. A sign there belongs to the head for the grammar.
    fn body(&mut self) -> Bail<()> {
        if self.kind() == Some(Kind::Sign) && !self.at(";") {
            super::beyond_grammar();
        }
        self.block()
    }

    /// `a`, `a, b` or `a, b = c`
    fn statement(&mut self) -> Bail<u32> {
        self.deeper(|parser| {
            let first = parser.expression(VALUE)?;
            let from = parser.tree.wait(first);
            let mut left = first;
            if parser.at(",") {
                let comma = parser.pos;
                while parser.eat(",") {
                    parser.line_breaks();
                    if parser.at("=") {
                        // `row, = rows()`
                        super::beyond_grammar();
                        break;
                    }
                    let next = parser.expression(VALUE)?;
                    parser.push(next);
                }
                left = parser.wrap(Shape::OpenTuple, comma, first, from);
                parser.push(left);
            }
            if !parser.at_assignment() {
                parser.tree.waiting.truncate(from);
                return Ok(left);
            }
            let token = parser.pos;
            parser.bump();
            parser.line_breaks();
            let value = parser.statement()?;
            parser.push(value);
            parser.assigned(token, left, from)
        })
    }

    fn at_assignment(&self) -> bool {
        self.kind() == Some(Kind::Sign)
            && julia_tokens::is_assignment(self.text_of(self.pos))
            && !(self.text_of(self.pos).ends_with('~') && self.leans_right())
    }

    fn assigned(&mut self, token: usize, left: u32, from: usize) -> Bail<u32> {
        let target = self.tree.shape(left);
        (target != Some(Shape::Plain)).then_some(()).ok_or(())?;
        let value = self.tree.waiting.last().copied().unwrap_or(NONE);
        let shape = if self.text_of(token) == "=" {
            // `2a = 1`, `struct A end = 1`
            if matches!(target, Some(Shape::Other)) || self.is_statement(left) {
                super::beyond_grammar();
            }
            Shape::Assignment
        } else {
            let known = !matches!(
                target,
                Some(
                    Shape::Typed
                        | Shape::Binary
                        | Shape::Where
                        | Shape::OpenTuple
                        | Shape::Other
                        | Shape::Operator
                        | Shape::Splat
                )
            );
            if !known || self.is_statement(left) || self.tree.is(value, Shape::Assignment) {
                super::beyond_grammar();
            }
            Shape::Update
        };
        Ok(self.wrap(shape, token, left, from))
    }

    /// A statement with an `end`, behind which the grammar takes no `'` and no `=`.
    fn is_statement(&self, id: u32) -> bool {
        matches!(
            self.tree.shape(id),
            Some(
                Shape::Block
                    | Shape::Function
                    | Shape::MacroDefinition
                    | Shape::Struct
                    | Shape::Abstract
                    | Shape::Module
                    | Shape::Const
            )
        )
    }

    /// `a` or `a = b` where a comma parts values.
    fn item(&mut self) -> Bail<u32> {
        self.deeper(|parser| {
            let left = parser.expression(VALUE)?;
            if !parser.at_assignment() {
                return Ok(left);
            }
            let token = parser.pos;
            let from = parser.tree.wait(left);
            parser.bump();
            parser.line_breaks();
            let value = parser.item()?;
            parser.push(value);
            parser.assigned(token, left, from)
        })
    }

    // ---- expressions ----

    fn expression(&mut self, least: u8) -> Bail<u32> {
        self.deeper(|parser| {
            let mut left = parser.operand()?;
            loop {
                let token = parser.pos;
                let sign = parser.text_of(token);
                if !matches!(parser.kind(), Some(Kind::Sign | Kind::Word)) {
                    break;
                }
                if sign == "..." && least <= RANGE {
                    let from = parser.tree.wait(left);
                    parser.bump();
                    left = parser.wrap(Shape::Splat, token, left, from);
                    continue;
                }
                let Some((level, right)) = level(sign) else {
                    break;
                };
                let leans = parser.leans_right() && (is_unary(sign) || matches!(sign, ":" | "$"));
                if sign == "$" && !leans {
                    super::beyond_grammar();
                }
                if level < least || leans || sign == ":" && parser.place.ternary {
                    break;
                }
                let from = parser.tree.wait(left);
                if sign == "?" {
                    left = parser.ternary(left, from)?;
                    continue;
                }
                let parted = sign == ":" && !parser.adjacent();
                if parted && !parser.tree.is(left, Shape::Plain) {
                    // `a : b`
                    super::beyond_grammar();
                }
                parser.bump();
                if sign != ":" {
                    parser.line_breaks();
                }
                let value = parser.expression(level + u8::from(!right))?;
                if parted {
                    parser.lose_names(value);
                }
                parser.push(value);
                left = parser.wrap(Shape::Binary, token, left, from);
            }
            Ok(left)
        })
    }

    /// `1 : length(rows)`: the grammar reads `1` times `:length`, so the names that `value` starts
    /// with are symbols there.
    fn lose_names(&self, value: u32) {
        let mut node = value;
        while node != NONE {
            if self.tree.is(node, Shape::Name) {
                super::beyond_grammar_at(self.tree.range(node).0);
            } else if self.tree.is(node, Shape::Field) {
                let field = self.tree.next(self.tree.first(node));
                super::beyond_grammar_at(self.tree.range(field).0);
            }
            node = self.tree.first(node);
        }
    }

    /// `a ? b : c` from the `?` on; blanks stand around both signs.
    fn ternary(&mut self, condition: u32, from: usize) -> Bail<u32> {
        let token = self.pos;
        let spaced = |parser: &Self, sign: usize| {
            !parser.touches(sign + 1) || parser.kind_of(sign + 1) == Some(Kind::Line)
        };
        (!self.adjacent() && spaced(self, token))
            .then_some(())
            .ok_or(())?;
        let outer = self.place;
        self.place = Place {
            ternary: true,
            ..outer
        };
        self.bump();
        self.line_breaks();
        let then = self.item()?;
        self.push(then);
        self.place = outer;
        (self.at(":") && !self.adjacent() && spaced(self, self.pos))
            .then_some(())
            .ok_or(())?;
        self.bump();
        self.line_breaks();
        let otherwise = self.item()?;
        self.push(otherwise);
        Ok(self.wrap(Shape::Other, token, condition, from))
    }

    /// A value with its signs in front, its type, its power and what is multiplied with it.
    fn operand(&mut self) -> Bail<u32> {
        self.deeper(|parser| {
            let mut left = parser.signed()?;
            while !parser.no_where && parser.at("where") {
                let token = parser.pos;
                let from = parser.tree.wait(left);
                parser.bump();
                parser.line_breaks();
                parser.no_where = true;
                let variables = parser.expression(COMPARISON);
                parser.no_where = false;
                let variables = variables?;
                (!parser.tree.is(variables, Shape::Other)
                    && !parser.tree.is(variables, Shape::Operator))
                .then_some(())
                .ok_or(())?;
                parser.push(variables);
                left = parser.wrap(Shape::Where, token, left, from);
            }
            Ok(left)
        })
    }

    fn signed(&mut self) -> Bail<u32> {
        let token = self.pos;
        let sign = self.text_of(token);
        let start = self.start_of(token);
        if self.kind() != Some(Kind::Sign) || matches!(sign, ":" | "$" | "@") {
            let left = self.primary()?;
            return self.typed(left);
        }
        if sign == "::" && self.kind_of(token + 1) != Some(Kind::Close) {
            self.bump();
            let declared = self.called()?;
            let from = self.tree.wait(declared);
            let left = self.close(Shape::Untyped, token, start, from);
            return self.typed(left);
        }
        let behind = self.kind_of(token + 1);
        let called =
            behind == Some(Kind::Open) && self.touches(token + 1) && self.text_of(token + 1) == "(";
        let alone = matches!(behind, None | Some(Kind::Close | Kind::Line))
            || behind == Some(Kind::Sign)
                && match self.text_of(token + 1) {
                    "," | ";" => true,
                    "=" => !self.place.spaced,
                    // `[+ -]`
                    next => self.place.spaced && !self.touches(token + 1) && names_function(next),
                };
        if called || alone || !is_unary(sign) {
            // `+(a, b)`, `map(+, rows)`; `=` and its like stand only in `:(=)`.
            let enclosed = behind == Some(Kind::Close)
                && token > 1
                && self.text_of(token - 1) == "("
                && self.text_of(token - 2) == ":";
            let named = enclosed && !matches!(sign, "," | ";") || names_function(sign);
            (named && (called || alone)).then_some(()).ok_or(())?;
            if self.place.spaced && !called && !self.touches(token) {
                // `[a -]`
                super::beyond_grammar();
            }
            let operator = self.leaf(Shape::Operator);
            return if called {
                self.typed(operator)
            } else {
                Ok(operator)
            };
        }
        if matches!(sign, "&" | "±" | "∓" | "⋆" | "−") {
            super::beyond_grammar();
        }
        let symbol = matches!(self.text_of(token + 1), ":" | "@");
        self.bump();
        let value = self.deeper(Self::signed)?;
        let shape = self.tree.shape(value);
        let whole = shape != Some(Shape::Operator)
            && (sign.trim_start_matches('.') != "&"
                || !matches!(shape, Some(Shape::Plain | Shape::Other)));
        whole.then_some(()).ok_or(())?;
        if symbol {
            // `a:!:b` has three parts for the grammar.
            super::beyond_grammar();
        }
        let from = self.tree.wait(value);
        Ok(self.close(Shape::Other, token, start, from))
    }

    /// What follows a value and binds closer than a sign in front: `(1)`, `.b`, `::T`, `->`, `^2`,
    /// and `x` of `2x`.
    fn typed(&mut self, left: u32) -> Bail<u32> {
        let mut left = self.chain(left)?;
        while self.at("::") && !self.leans_right() {
            let token = self.pos;
            let from = self.tree.wait(left);
            self.bump();
            let declared = self.called()?;
            if self.tree.is(declared, Shape::Macro) {
                // `a::@Row`
                super::beyond_grammar();
            }
            self.push(declared);
            left = self.wrap(Shape::Typed, token, left, from);
        }
        if self.at("->") {
            match self.tree.shape(left) {
                Some(Shape::Name | Shape::Typed | Shape::Tuple | Shape::Paren) => {}
                Some(Shape::Insert | Shape::Where | Shape::Call | Shape::Macro | Shape::Text) => {
                    super::beyond_grammar();
                }
                _ => return Err(()),
            }
            let token = self.pos;
            let from = self.tree.wait(left);
            self.bump();
            self.line_breaks();
            let body = self.item()?;
            self.push(body);
            return Ok(self.wrap(Shape::Other, token, left, from));
        }
        let sign = self.text_of(self.pos);
        if self.kind() == Some(Kind::Sign)
            && level(sign).is_some_and(|(level, _)| level == POWER)
            && !self.leans_right()
        {
            let token = self.pos;
            let from = self.tree.wait(left);
            self.bump();
            self.line_breaks();
            let power = self.deeper(Self::signed)?;
            self.push(power);
            left = self.wrap(Shape::Binary, token, left, from);
        }
        let mut factors = 0;
        while self.multiplies() && (factors == 0 || self.kind_of(self.pos - 1) == Some(Kind::Close))
        {
            factors += 1;
            match self.tree.shape(left) {
                Some(Shape::Plain | Shape::Other) => {}
                // `a::B'c`
                Some(Shape::Typed | Shape::Quote | Shape::Insert) => return Err(()),
                _ => super::beyond_grammar(),
            }
            let token = self.pos;
            let from = self.tree.wait(left);
            let factor = self.deeper(Self::signed)?;
            if self.tree.is(factor, Shape::Macro) {
                super::beyond_grammar();
            }
            self.push(factor);
            left = self.wrap(Shape::Other, token, left, from);
        }
        Ok(left)
    }

    /// `2x`, `2(x)`, `a'b`, `(a)b`
    fn multiplies(&self) -> bool {
        if !self.adjacent() {
            return false;
        }
        if matches!(self.text_of(self.pos), "√" | "∛" | "∜") {
            super::beyond_grammar();
            return true;
        }
        let number = match self.kind_of(self.pos - 1) {
            Some(Kind::Number | Kind::Prime) => true,
            // `[1, 2]pi`.
            Some(Kind::Close) => {
                self.text_of(self.pos - 1) == ")"
                    || self.text_of(self.pos - 1) == "]" && self.kind() == Some(Kind::Name)
            }
            _ => return false,
        };
        let follows = match self.kind() {
            Some(Kind::Name) => true,
            Some(Kind::Open) => self.at("(") || self.kind_of(self.pos - 1) == Some(Kind::Number),
            _ => false,
        };
        if number && follows && self.kind_of(self.pos - 1) == Some(Kind::Close) {
            // The grammar multiplies only numbers and `a'` with names and brackets.
            super::beyond_grammar();
        }
        number && follows
    }

    /// A type behind `::` or a value with its calls and fields.
    fn called(&mut self) -> Bail<u32> {
        self.deeper(|parser| {
            let left = parser.primary()?;
            parser.chain(left)
        })
    }

    /// `(1)`, `[1]`, `{T}`, `.b`, `.(1)`, `'` and `do` behind a value.
    fn chain(&mut self, mut left: u32) -> Bail<u32> {
        while self.adjacent() {
            let token = self.pos;
            let number = self.kind_of(token - 1) == Some(Kind::Number);
            if self.kind() == Some(Kind::Prime) {
                let whole = !self.is_statement(left) && !self.tree.is(left, Shape::Text);
                whole.then_some(()).ok_or(())?;
                if number {
                    // `10'`
                    super::beyond_grammar();
                }
            }
            match self.kind() {
                Some(Kind::Prime) => {
                    let from = self.tree.wait(left);
                    self.bump();
                    left = self.wrap(Shape::Other, token, left, from);
                }
                Some(Kind::Open) if number => break,
                Some(Kind::Open) if self.at("(") => {
                    let from = self.tree.wait(left);
                    self.arguments()?;
                    self.do_block()?;
                    left = self.wrap(Shape::Call, token, left, from);
                }
                Some(Kind::Open) => {
                    let from = self.tree.wait(left);
                    let shape = if self.at("[") {
                        Shape::Index
                    } else {
                        Shape::Parametrized
                    };
                    let items = self.brackets(shape == Shape::Index)?;
                    self.push(items);
                    left = self.wrap(shape, token, left, from);
                }
                Some(Kind::Quoted) if self.kind_of(token - 1) == Some(Kind::Name) => {
                    // `r"a"`, `Base.r"a"`
                    let from = self.tree.waiting.len();
                    self.pos = self.tokens[token].partner as usize;
                    self.bump();
                    left = self.wrap(Shape::Plain, token, left, from);
                }
                Some(Kind::Sign) if self.at(".") => {
                    let from = self.tree.wait(left);
                    self.pos += 1;
                    self.adjacent().then_some(()).ok_or(())?;
                    left = self.member(token, left, from)?;
                }
                _ => break,
            }
        }
        // `f (x)` is neither a call nor two values.
        let parted = self.kind() == Some(Kind::Open)
            && !self.adjacent()
            && !self.place.spaced
            && self.kind_of(self.pos - 1) != Some(Kind::Line)
            && !self.is_statement(left);
        (!parted).then_some(()).ok_or(())?;
        Ok(left)
    }

    /// What stands behind the dot of `left`.
    fn member(&mut self, token: usize, left: u32, from: usize) -> Bail<u32> {
        let field = match self.kind() {
            Some(Kind::Open) if self.at("(") => {
                self.arguments()?;
                return Ok(self.wrap(Shape::Broadcast, token, left, from));
            }
            Some(Kind::Sign) if self.at("@") => {
                self.macro_call()?;
                return Ok(self.wrap(Shape::Macro, token, left, from));
            }
            Some(Kind::Name | Kind::Word) => self.leaf(Shape::Name),
            Some(Kind::Sign) if self.at(":") => {
                let field = self.primary()?;
                self.tree.is(field, Shape::Quote).then_some(()).ok_or(())?;
                field
            }
            Some(Kind::Sign) if self.at("$") => self.primary()?,
            Some(Kind::Text) => self.quoted(Shape::Text)?,
            _ => return Err(()),
        };
        self.push(field);
        Ok(self.wrap(Shape::Field, token, left, from))
    }

    fn primary(&mut self) -> Bail<u32> {
        let token = self.pos;
        let start = self.start_of(token);
        match self.kind().ok_or(())? {
            Kind::Name => match self.text_of(token) {
                "abstract" | "primitive" if self.text_of(token + 1) == "type" => {
                    self.declared_type()
                }
                "mutable" if self.text_of(token + 1) == "struct" => {
                    self.bump();
                    self.structure(start)
                }
                "public" if self.lists_names() => self.listed(Shape::Block),
                name => {
                    if is_reserved_by_grammar(name) {
                        super::beyond_grammar();
                    }
                    Ok(self.leaf(Shape::Name))
                }
            },
            Kind::Number | Kind::Char => Ok(self.leaf(Shape::Plain)),
            Kind::Text => self.quoted(Shape::Text),
            Kind::Quoted => self.quoted(Shape::Plain),
            Kind::Open if self.at("(") => self.parentheses(),
            Kind::Open => self.brackets(false),
            Kind::Word => self.word(),
            Kind::Sign => match self.text_of(token) {
                ":" => self.quote(),
                "$" => {
                    self.pos += 1;
                    self.adjacent().then_some(()).ok_or(())?;
                    let value = match self.kind() {
                        Some(Kind::Name) => self.leaf(Shape::Name),
                        Some(Kind::Open | Kind::Text) => self.primary()?,
                        Some(Kind::Sign) if self.at("$") => {
                            // `$$name`
                            super::beyond_grammar();
                            self.primary()?
                        }
                        _ => return Err(()),
                    };
                    let from = self.tree.wait(value);
                    Ok(self.close(Shape::Insert, token, start, from))
                }
                "@" => {
                    let from = self.tree.waiting.len();
                    self.macro_call()?;
                    Ok(self.close(Shape::Macro, token, start, from))
                }
                _ => Err(()),
            },
            Kind::Insert | Kind::End | Kind::Close | Kind::Prime | Kind::Line => Err(()),
        }
    }

    /// `:name`, `:+`, `:(a + b)`; `:` alone takes all of an index.
    fn quote(&mut self) -> Bail<u32> {
        let token = self.pos;
        let start = self.start_of(token);
        if !self.touches(token + 1)
            || matches!(
                self.kind_of(token + 1),
                None | Some(Kind::Close | Kind::Line)
            )
            || self.kind_of(token + 1) == Some(Kind::Sign)
                && matches!(self.text_of(token + 1), "," | ";")
        {
            let next = self.kind_of(token + 1);
            let compared = matches!(next, None | Some(Kind::Line))
                && self.kind_of(token.saturating_sub(1)) == Some(Kind::Sign);
            let alone = next == Some(Kind::Close)
                || compared
                || matches!(self.text_of(token + 1), "," | ";");
            alone.then_some(()).ok_or(())?;
            return Ok(self.leaf(Shape::Operator));
        }
        self.pos += 1;
        let value = match self.kind() {
            Some(Kind::Name | Kind::Word) => {
                if self.at("for") && self.place.clauses
                    || self.at("where")
                    || self.at("in")
                    || self.at("isa")
                {
                    // `[:for :in]`
                    super::beyond_grammar();
                }
                self.leaf(Shape::Name)
            }
            Some(Kind::Number | Kind::Char) => self.leaf(Shape::Plain),
            Some(Kind::Text | Kind::Quoted | Kind::Open) => self.primary()?,
            Some(Kind::Sign) if self.at("@") => {
                super::beyond_grammar();
                self.primary()?
            }
            Some(Kind::Sign) if !self.at("$") && !self.at(":") => self.leaf(Shape::Operator),
            _ => return Err(()),
        };
        let from = self.tree.wait(value);
        Ok(self.close(Shape::Quote, token, start, from))
    }

    /// A text with the code in it.
    fn quoted(&mut self, shape: Shape) -> Bail<u32> {
        let token = self.pos;
        let from = self.tree.waiting.len();
        self.pos += 1;
        while self.kind() == Some(Kind::Insert) {
            self.pos += 1;
            let value = if self.kind() == Some(Kind::Name) {
                self.pos += 1;
                continue;
            } else {
                self.parentheses()?
            };
            let first = self.tree.first(value);
            let single = self.tree.is(value, Shape::Paren)
                && first != NONE
                && self.tree.next(first) == NONE
                && self.text_of(self.pos - 2) != ";";
            single.then_some(()).ok_or(())?;
            self.push(value);
        }
        (self.kind() == Some(Kind::End)).then_some(()).ok_or(())?;
        self.bump();
        Ok(self.close(shape, token, self.start_of(token), from))
    }

    // ---- brackets ----

    /// `(a)`, `(a; b)`, `(a, b)`, `(; a = 1)` or `(a for a in b)`
    fn parentheses(&mut self) -> Bail<u32> {
        let token = self.pos;
        let from = self.tree.waiting.len();
        let place = Place {
            lines: true,
            clauses: true,
            ends: self.place.ends,
            ..LINES
        };
        let tuple = self.within(place, |parser| {
            parser.bump();
            let mut commas = 0;
            let mut semicolons = 0;
            let leads = parser.at(";");
            while !parser.at(")") {
                if parser.eat(";") {
                    semicolons += 1;
                    continue;
                }
                let value = parser.item()?;
                parser.push(value);
                if parser.comprehension()? {
                    parser.at(")").then_some(()).ok_or(())?;
                    if leads {
                        super::beyond_grammar();
                    }
                }
                if parser.eat(",") {
                    commas += 1;
                } else {
                    (parser.at(";") || parser.at(")")).then_some(()).ok_or(())?;
                }
            }
            if commas > 0 && semicolons > usize::from(leads) || leads && semicolons > 1 {
                // `(a, b; c = 1)`
                super::beyond_grammar();
            }
            Ok(commas > 0 || leads || parser.tree.waiting.len() == from)
        })?;
        self.expect(")")?;
        let shape = if tuple { Shape::Tuple } else { Shape::Paren };
        Ok(self.close(shape, token, self.start_of(token), from))
    }

    /// `(a, b; c = 1)` of a call; the node waits.
    fn arguments(&mut self) -> Bail<()> {
        let token = self.pos;
        let from = self.tree.waiting.len();
        let place = Place {
            lines: true,
            clauses: true,
            ends: self.place.ends,
            ..LINES
        };
        self.within(place, |parser| {
            parser.bump();
            let mut parted = !parser.eat(";");
            while !parser.at(")") {
                if parser.at(";") {
                    // `f(a,; b)`, `f(a;; b)`
                    super::beyond_grammar();
                    parser.bump();
                    parted = false;
                    continue;
                }
                let value = parser.item()?;
                if parser.tree.is(value, Shape::Assignment) {
                    parser.tree.nodes[value as usize].shape = Shape::Named;
                }
                parser.push(value);
                parser.comprehension()?;
                parted = parser.at(",");
                if !parser.eat(",") && !parser.at(")") {
                    parser.expect(";")?;
                }
            }
            if !parted && parser.tree.waiting.len() > from && parser.text_of(parser.pos - 1) == ";"
            {
                // `f(a;)`
                super::beyond_grammar();
            }
            Ok(())
        })?;
        self.expect(")")?;
        let node = self.close(Shape::Arguments, token, self.start_of(token), from);
        self.push(node);
        Ok(())
    }

    /// `[a, b]`, `[a b; c d]`, `[a for a in b]`, `{A, B}`
    fn brackets(&mut self, index: bool) -> Bail<u32> {
        let token = self.pos;
        let from = self.tree.waiting.len();
        let curly = self.at("{");
        let place = Place {
            spaced: true,
            clauses: true,
            ends: index || self.place.ends,
            ..LINES
        };
        let typed = curly && self.adjacent();
        let rows = self.within(place, |parser| {
            parser.bump();
            parser.line_breaks();
            let (mut commas, mut rows) = (false, false);
            while parser.kind() != Some(Kind::Close) {
                if parser.at(";") {
                    (parser.tree.waiting.len() > from).then_some(()).ok_or(())?;
                    if commas {
                        // `rows[1, 2; full = true]`
                        super::beyond_grammar();
                    }
                    let before = parser.pos - 1;
                    (parser.text_of(before) != ";" || parser.adjacent())
                        .then_some(())
                        .ok_or(())?;
                    if parser.kind_of(before) == Some(Kind::Line) {
                        super::beyond_grammar();
                    }
                    rows = true;
                    parser.bump();
                    parser.line_breaks();
                    continue;
                }
                let value = parser.item()?;
                parser.push(value);
                let broken = parser.kind() == Some(Kind::Line);
                parser.line_breaks();
                let ends = parser.kind() == Some(Kind::Close);
                if broken && ends && !commas && parser.tree.is(value, Shape::Text) {
                    // The grammar sees a row in `ENV["PORT"` and a line break.
                    super::beyond_grammar();
                }
                if parser.at("for") {
                    (!commas && !rows).then_some(()).ok_or(())?;
                    parser.comprehension()?;
                    parser.line_breaks();
                    rows = true;
                    (parser.kind() == Some(Kind::Close))
                        .then_some(())
                        .ok_or(())?;
                } else if parser.at(",") {
                    (!rows).then_some(()).ok_or(())?;
                    if broken {
                        super::beyond_grammar();
                    }
                    parser.bump();
                    parser.line_breaks();
                    commas = true;
                } else if parser.kind() != Some(Kind::Close) && !parser.at(";") {
                    // Rows and columns: a blank or a line break parts them.
                    (!commas && (broken || !parser.adjacent()))
                        .then_some(())
                        .ok_or(())?;
                    rows = true;
                }
            }
            Ok(rows)
        })?;
        self.expect(if curly { "}" } else { "]" })?;
        if curly && rows {
            // `{a b}` alone; the parameters of a type stand between commas.
            (!typed).then_some(()).ok_or(())?;
            super::beyond_grammar();
        }
        let shape = match (curly, rows) {
            (true, _) => Shape::Curly,
            (false, true) => Shape::Matrix,
            (false, false) => Shape::Vector,
        };
        Ok(self.close(shape, token, self.start_of(token), from))
    }

    /// `for a in b, c in d if e`; each clause waits.
    fn comprehension(&mut self) -> Bail<bool> {
        if !self.at("for") {
            return Ok(false);
        }
        while self.at("for") || self.at("if") {
            let (token, from) = (self.pos, self.tree.waiting.len());
            let filter = self.at("if");
            self.bump();
            self.line_breaks();
            if filter {
                let condition = self.item()?;
                (!self.tree.is(condition, Shape::Assignment))
                    .then_some(())
                    .ok_or(())?;
                self.push(condition);
            } else {
                self.iterations()?;
            }
            let clause = self.close(Shape::Clause, token, self.start_of(token), from);
            self.push(clause);
            if self.place.clauses {
                self.line_breaks();
            }
        }
        Ok(true)
    }

    /// `i = 1:3, (a, b) in rows`
    fn iterations(&mut self) -> Bail<()> {
        if self.kind() == Some(Kind::Line) {
            // `for` at the end of a line
            super::beyond_grammar();
            self.line_breaks();
        }
        loop {
            let (token, from) = (self.pos, self.tree.waiting.len());
            if self.text_of(token) == "outer"
                && matches!(self.kind_of(token + 1), Some(Kind::Name | Kind::Open))
            {
                self.bump();
            }
            if self.text_of(self.pos) == "outer" {
                super::beyond_grammar();
            }
            let variable = self.expression(PIPE)?;
            let plain = matches!(
                self.tree.shape(variable),
                Some(Shape::Name | Shape::Tuple | Shape::Typed | Shape::Insert)
            );
            if !plain {
                (self.tree.is(variable, Shape::Paren)
                    || self.tree.is(variable, Shape::Index)
                    || self.tree.is(variable, Shape::Field))
                .then_some(())
                .ok_or(())?;
                super::beyond_grammar();
            }
            self.push(variable);
            (self.at("in") || self.at("=") || self.at("∈"))
                .then_some(())
                .ok_or(())?;
            self.bump();
            if self.kind() == Some(Kind::Line) {
                super::beyond_grammar();
                self.line_breaks();
            }
            let rows = self.expression(PIPE)?;
            self.push(rows);
            let node = self.close(Shape::Block, token, self.start_of(token), from);
            self.push(node);
            if !self.at(",") {
                return Ok(());
            }
            self.bump();
            self.line_breaks();
        }
    }

    // ---- calls ----

    /// `do a, b .. end` behind the arguments of a call; the node waits.
    fn do_block(&mut self) -> Bail<()> {
        if !self.at("do") {
            return Ok(());
        }
        let (token, from) = (self.pos, self.tree.waiting.len());
        self.within(LINES, |parser| {
            parser.bump();
            while !parser.line_ends() {
                let parameter = parser.item()?;
                match parser.tree.shape(parameter) {
                    Some(
                        Shape::Name | Shape::Splat | Shape::Typed | Shape::Tuple | Shape::Paren,
                    ) => {}
                    Some(Shape::Insert | Shape::Macro) => super::beyond_grammar(),
                    _ => return Err(()),
                }
                parser.push(parameter);
                if !parser.eat(",") {
                    if !parser.line_ends() {
                        // `do row load(row) end`
                        super::beyond_grammar();
                    }
                    break;
                }
                (!parser.line_ends()).then_some(()).ok_or(())?;
            }
            parser.block()
        })?;
        self.expect("end")?;
        let node = self.close(Shape::Do, token, self.start_of(token), from);
        self.push(node);
        Ok(())
    }

    /// `@name`, `@Module.name` and what is handed over, from the `@` on; all of it waits.
    fn macro_call(&mut self) -> Bail<()> {
        self.pos += 1;
        self.adjacent().then_some(()).ok_or(())?;
        let scoped =
            self.pos > 1 && self.text_of(self.pos - 2) == "." && self.touches(self.pos - 1);
        let name = match self.kind() {
            Some(Kind::Name) => self.leaf_of_line(Shape::Name),
            Some(Kind::Sign) if self.at(".") || names_function(self.text_of(self.pos)) => {
                self.leaf_of_line(Shape::Operator)
            }
            _ => return Err(()),
        };
        self.push(name);
        while self.kind() == Some(Kind::Sign) && self.text_of(self.pos) == "." && self.adjacent() {
            self.pos += 1;
            let named = self.kind() == Some(Kind::Name) && self.adjacent() && !scoped;
            named.then_some(()).ok_or(())?;
            self.pos += 1;
        }
        if self.kind() == Some(Kind::Open) && self.adjacent() {
            if self.text_of(self.pos) == "(" {
                self.arguments()?;
                if self.at("do") {
                    super::beyond_grammar();
                }
                return self.do_block();
            }
            let items = self.brackets(false)?;
            self.push(items);
            return Ok(());
        }
        let place = Place {
            lines: false,
            spaced: true,
            ..self.place
        };
        let first = self.pos;
        let operator = self.at("in") || self.at("isa");
        if operator {
            // `@test isa(row, Row)`: the grammar asks whether `@test` is one.
            super::beyond_grammar_at(self.start_of(first));
        }
        self.within(place, |parser| {
            while !parser.macro_ends() {
                let glued = parser.pos == first && parser.touches(first);
                if glued && !matches!(parser.kind(), Some(Kind::Text | Kind::Quoted)) {
                    // `@name:row`
                    super::beyond_grammar();
                }
                if operator && parser.pos > first {
                    super::beyond_grammar();
                }
                let value = parser.statement()?;
                parser.push(value);
                let parted = parser.macro_ends() || !parser.adjacent();
                parted.then_some(()).ok_or(())?;
            }
            Ok(())
        })
    }

    /// The token at this place as a node; line breaks behind it stay.
    fn leaf_of_line(&mut self, shape: Shape) -> u32 {
        self.pos += 1;
        let range = (self.start_of(self.pos - 1), self.end_of(self.pos - 1));
        let from = self.tree.waiting.len();
        self.tree.close(shape, self.pos - 1, range, from)
    }

    /// Nothing more is handed over to a macro without parentheses.
    fn macro_ends(&self) -> bool {
        self.line_ends()
            || self.block_ends() && !(self.place.ends && self.at("end"))
            || self.at(",")
            || self.at(":") && self.place.ternary
            || self.at("for") && self.place.clauses
            || self.at("do")
    }

    // ---- statements ----

    fn word(&mut self) -> Bail<u32> {
        let token = self.pos;
        let start = self.start_of(token);
        let from = self.tree.waiting.len();
        let word = self.text_of(token);
        match word {
            "true" | "false" | "break" | "continue" => return Ok(self.leaf(Shape::Plain)),
            "in" | "isa" => {
                let before = self.text_of(token.saturating_sub(1));
                if token > 0 && (before == "return" || is_unary(before)) {
                    // `!in(row, rows)`: the grammar asks whether `!` is in the rows.
                    super::beyond_grammar_at(start);
                }
                return Ok(self.leaf(Shape::Name));
            }
            "begin" | "end" if self.place.ends => {
                let node = self.leaf(Shape::Name);
                let known = word == "end"
                    || self.kind() == Some(Kind::Close)
                    || matches!(self.text_of(self.pos), ":" | ",");
                if !known {
                    // `rows[begin + 1]`
                    super::beyond_grammar();
                }
                return Ok(node);
            }
            "function" => return self.function(Shape::Function),
            "macro" => return self.function(Shape::MacroDefinition),
            "struct" => return self.structure(start),
            "module" | "baremodule" => {
                self.within(LINES, |parser| {
                    parser.bump();
                    parser.break_behind_word();
                    let name = match parser.kind() {
                        Some(Kind::Name) => parser.leaf(Shape::Name),
                        _ if parser.at("$") => parser.primary()?,
                        _ => return Err(()),
                    };
                    parser.push(name);
                    parser.block()
                })?;
                self.expect("end")?;
                return Ok(self.close(Shape::Module, token, start, from));
            }
            "using" => return self.listed(Shape::Using),
            "import" => return self.listed(Shape::Import),
            "export" => return self.listed(Shape::Block),
            "return" => {
                self.bump();
                let bare = self.line_ends() || self.block_ends() || self.at(",") || self.at("for");
                if !bare {
                    let value = self.statement()?;
                    self.push(value);
                }
                return Ok(self.close(Shape::Block, token, start, from));
            }
            "const" | "global" | "local" => {
                self.bump();
                self.line_breaks();
                let value = self.statement()?;
                self.push(value);
                if word != "const" {
                    return Ok(self.close(Shape::Block, token, start, from));
                }
                if !self.tree.is(value, Shape::Assignment) {
                    // `const id::Int` of a mutable struct, `const global limit = 1`
                    let field = self.place.fields
                        && matches!(self.tree.shape(value), Some(Shape::Typed | Shape::Name));
                    (field || self.tree.is(value, Shape::Block))
                        .then_some(())
                        .ok_or(())?;
                    super::beyond_grammar();
                }
                return Ok(self.close(Shape::Const, token, start, from));
            }
            _ => {}
        }
        self.within(LINES, |parser| {
            parser.bump();
            match word {
                "begin" | "quote" => parser.block(),
                "if" => parser.branches(),
                "while" => {
                    parser.condition()?;
                    parser.body()
                }
                "for" => {
                    parser.iterations()?;
                    parser.body()
                }
                "let" => {
                    while !parser.line_ends() {
                        let variable = parser.item()?;
                        match parser.tree.shape(variable) {
                            Some(Shape::Name) => {}
                            Some(Shape::Assignment) => {
                                parser.tree.nodes[variable as usize].shape = Shape::Named;
                            }
                            Some(Shape::Insert | Shape::Macro | Shape::Typed) => {
                                super::beyond_grammar();
                            }
                            _ => return Err(()),
                        }
                        parser.push(variable);
                        if parser.eat(",") {
                            parser.line_breaks();
                            (!parser.at(";")).then_some(()).ok_or(())?;
                        } else {
                            parser.line_ends().then_some(()).ok_or(())?;
                        }
                    }
                    parser.block()
                }
                "try" => parser.attempt(),
                _ => Err(()),
            }
        })?;
        self.expect("end")?;
        Ok(self.close(Shape::Block, token, start, from))
    }

    /// `if` and its `elseif`s behind their word.
    fn branches(&mut self) -> Bail<()> {
        loop {
            self.condition()?;
            self.body()?;
            if !self.eat("elseif") {
                break;
            }
        }
        if self.eat("else") {
            self.block()
        } else {
            Ok(())
        }
    }

    /// What `if` and `while` ask; it waits.
    fn condition(&mut self) -> Bail<()> {
        let condition = self.item()?;
        let asks = !matches!(
            self.tree.shape(condition),
            Some(Shape::Assignment | Shape::Update)
        );
        self.push(condition);
        asks.then_some(()).ok_or(())
    }

    fn attempt(&mut self) -> Bail<()> {
        self.block()?;
        let (mut caught, mut finished) = (false, false);
        loop {
            if !caught && self.eat("catch") {
                caught = true;
                if self.kind() == Some(Kind::Name) {
                    let error = self.leaf(Shape::Name);
                    self.push(error);
                    // The variable stands alone.
                    let goes_on = self.adjacent() && !self.line_ends()
                        || self.kind() == Some(Kind::Sign)
                            && level(self.text_of(self.pos)).is_some();
                    (!goes_on).then_some(()).ok_or(())?;
                } else if self.at("$") {
                    let error = self.primary()?;
                    self.push(error);
                    super::beyond_grammar();
                } else {
                    (self.line_ends() || self.block_ends())
                        .then_some(())
                        .ok_or(())?;
                }
                self.block()?;
                if self.eat("else") {
                    if finished {
                        super::beyond_grammar();
                    }
                    self.block()?;
                }
            } else if !finished && self.eat("finally") {
                finished = true;
                self.block()?;
            } else {
                return (caught || finished).then_some(()).ok_or(());
            }
        }
    }

    /// `function f(a, b)::T where T .. end`, `macro m(a) .. end`, `function f end`
    fn function(&mut self, shape: Shape) -> Bail<u32> {
        let (token, from) = (self.pos, self.tree.waiting.len());
        self.within(LINES, |parser| {
            parser.bump();
            parser.break_behind_word();
            let signature = parser.operand()?;
            let bare = parser.is_signature(signature)?;
            parser.push(signature);
            if bare {
                parser.line_breaks();
                return parser.at("end").then_some(()).ok_or(());
            }
            parser.body()
        })?;
        self.expect("end")?;
        Ok(self.close(shape, token, self.start_of(token), from))
    }

    /// The grammar wants the name in the line of `function`, `struct` or `module`.
    fn break_behind_word(&mut self) {
        if self.kind() == Some(Kind::Line) {
            super::beyond_grammar();
        }
        self.line_breaks();
    }

    /// Whether a function is only named, or an error if `id` is no head of one.
    fn is_signature(&self, id: u32) -> Bail<bool> {
        let mut head = id;
        while matches!(self.tree.shape(head), Some(Shape::Where | Shape::Typed)) {
            let first = self.tree.first(head);
            // `f(x)::Row'`, `f(x) where <`
            (!matches!(
                self.tree.shape(self.tree.next(first)),
                Some(Shape::Other | Shape::Operator)
            ))
            .then_some(())
            .ok_or(())?;
            head = first;
        }
        match self.tree.shape(head).ok_or(())? {
            Shape::Call | Shape::Tuple | Shape::Paren => Ok(false),
            Shape::Name if head == id => Ok(true),
            Shape::Operator | Shape::Insert | Shape::Plain if head == id => {
                // `function + end`, `function $name end`
                super::beyond_grammar();
                Ok(true)
            }
            _ => Err(()),
        }
    }

    /// `struct A{T} <: B .. end` from `struct` on.
    fn structure(&mut self, start: usize) -> Bail<u32> {
        let (token, from) = (self.pos, self.tree.waiting.len());
        let place = Place {
            fields: true,
            ..LINES
        };
        self.within(place, |parser| {
            parser.bump();
            parser.break_behind_word();
            parser.type_head()?;
            parser.body()
        })?;
        self.expect("end")?;
        Ok(self.close(Shape::Struct, token, start, from))
    }

    fn type_head(&mut self) -> Bail<()> {
        let head = self.expression(COMPARISON)?;
        let mut parts = [head, NONE];
        if self.tree.is(head, Shape::Binary) {
            let sign = self.text_of(self.tree.nodes[head as usize].token as usize);
            (sign == "<:").then_some(()).ok_or(())?;
            parts = [self.tree.first(head), self.tree.next(self.tree.first(head))];
        }
        for (index, part) in parts.into_iter().enumerate() {
            match self.tree.shape(part) {
                None | Some(Shape::Name | Shape::Parametrized | Shape::Insert) => {}
                Some(Shape::Field | Shape::Call | Shape::Paren | Shape::Plain) if index == 1 => {}
                // `B{T} where T`
                Some(Shape::Where | Shape::Macro) => super::beyond_grammar(),
                _ => return Err(()),
            }
        }
        self.push(head);
        Ok(())
    }

    /// `abstract type A <: B end`, `primitive type A 8 end`
    fn declared_type(&mut self) -> Bail<u32> {
        let (token, from) = (self.pos, self.tree.waiting.len());
        let primitive = self.text_of(token) == "primitive";
        self.within(LINES, |parser| {
            parser.bump();
            parser.bump();
            parser.line_breaks();
            parser.type_head()?;
            if primitive {
                let bits = parser.expression(VALUE)?;
                let token = parser.tree.nodes[bits as usize].token as usize;
                if !parser.tree.is(bits, Shape::Plain) || parser.text_of(token).contains('.') {
                    // `8 * 2`
                    super::beyond_grammar();
                }
                parser.push(bits);
            }
            if parser.at(";") {
                super::beyond_grammar();
                parser.bump();
            }
            parser.line_breaks();
            Ok(())
        })?;
        self.expect("end")?;
        let shape = if primitive {
            Shape::Block
        } else {
            Shape::Abstract
        };
        Ok(self.close(shape, token, self.start_of(token), from))
    }

    // ---- modules ----

    /// `public a, b` in a line of its own; else `public` is a name.
    fn lists_names(&self) -> bool {
        !self.touches(self.pos + 1)
            && match self.kind_of(self.pos + 1) {
                Some(Kind::Name) => true,
                Some(Kind::Sign) => self.text_of(self.pos + 1) == "@",
                _ => false,
            }
    }

    /// `using A, B.C`, `import ..A: b as c, @d`, `export a, +`
    fn listed(&mut self, shape: Shape) -> Bail<u32> {
        let (token, from) = (self.pos, self.tree.waiting.len());
        self.pos += 1;
        let mut selected = NONE;
        loop {
            let first = self.pos == token + 1;
            if first && (self.kind() == Some(Kind::Line) || self.adjacent()) {
                // `import` alone in its line.
                super::beyond_grammar();
            }
            self.line_breaks();
            let path = self.path()?;
            let known = match self.tree.shape(path) {
                Some(Shape::Relative) => selected == NONE && shape != Shape::Block,
                Some(Shape::Scoped) => shape != Shape::Block,
                _ => true,
            };
            known.then_some(()).ok_or(())?;
            self.push(path);
            if self.text_of(self.pos) == "as" && self.kind() == Some(Kind::Name) {
                self.pos += 1;
                self.path()?;
                // The name stands for another one: neither module is known by its own.
                self.tree.nodes[path as usize].shape = Shape::Block;
            }
            if self.at(":") && selected == NONE {
                (shape != Shape::Block && self.tree.waiting.len() == from + 1)
                    .then_some(())
                    .ok_or(())?;
                if !self.adjacent() {
                    super::beyond_grammar();
                }
                selected = self.pos as u32;
                self.pos += 1;
                continue;
            }
            if !self.at(",") {
                break;
            }
            self.pos += 1;
        }
        (self.line_ends() || self.block_ends())
            .then_some(())
            .ok_or(())?;
        let start = self.start_of(token);
        if selected != NONE {
            let first = self.tree.range(self.tree.waiting[from]).0;
            let node = self.close(Shape::Selected, selected as usize, first, from);
            self.push(node);
        }
        let node = self.close(shape, token, start, from);
        self.settle();
        Ok(node)
    }

    /// `A`, `A.B`, `..A`, `@m`, `+`, `(+)`, `$name`
    fn path(&mut self) -> Bail<u32> {
        let token = self.pos;
        let start = self.start_of(token);
        while matches!(self.text_of(self.pos), "." | ".." | "...")
            && self.kind() == Some(Kind::Sign)
        {
            self.pos += 1;
        }
        let relative = self.pos > token;
        let mut shape = Shape::Name;
        loop {
            match self.kind() {
                Some(Kind::Name) => self.pos += 1,
                Some(Kind::Word) if !self.block_ends() => self.pos += 1,
                Some(Kind::Sign) if self.at("@") => {
                    if shape == Shape::Scoped || relative {
                        // `import A.@m`
                        super::beyond_grammar();
                    }
                    shape = Shape::Operator;
                    self.pos += 1;
                    let named = matches!(self.kind(), Some(Kind::Name | Kind::Sign));
                    (named && self.adjacent()).then_some(()).ok_or(())?;
                    self.pos += 1;
                }
                Some(Kind::Sign) if self.at("$") => {
                    if relative || shape == Shape::Scoped {
                        // `import Shop.$name`
                        super::beyond_grammar();
                    }
                    self.primary()?;
                    shape = Shape::Operator;
                }
                Some(Kind::Sign) if self.at(":") => {
                    // `import Base.:+`
                    let value = self.primary()?;
                    (shape == Shape::Scoped && self.tree.is(value, Shape::Quote))
                        .then_some(())
                        .ok_or(())?;
                }
                Some(Kind::Sign) => {
                    let sign = self.text_of(self.pos);
                    (names_function(sign) && !relative && !sign.starts_with('.'))
                        .then_some(())
                        .ok_or(())?;
                    shape = Shape::Operator;
                    self.pos += 1;
                }
                Some(Kind::Open) if self.at("(") => {
                    let value = self.parentheses()?;
                    self.tree.is(value, Shape::Paren).then_some(()).ok_or(())?;
                    shape = Shape::Operator;
                }
                _ => return Err(()),
            }
            let sign = self.text_of(self.pos);
            if self.kind() != Some(Kind::Sign) || !self.adjacent() || !sign.starts_with('.') {
                break;
            }
            if shape == Shape::Operator {
                // `import $name.Row`
                (sign == "." && self.text_of(self.pos - 2) == "$")
                    .then_some(())
                    .ok_or(())?;
                super::beyond_grammar();
            }
            if sign == "." {
                self.pos += 1;
                if shape == Shape::Name {
                    shape = Shape::Scoped;
                }
            } else {
                // `import Base.+`
                super::beyond_grammar();
                self.pos += 1;
                shape = Shape::Operator;
                break;
            }
        }
        if relative {
            shape = Shape::Relative;
        }
        let from = self.tree.waiting.len();
        let range = (start, self.end_of(self.pos - 1));
        Ok(self.tree.close(shape, token, range, from))
    }

    // ---- facts ----

    fn node_text(&self, id: u32) -> &'a str {
        let (start, end) = self.tree.range(id);
        &self.text[start..end]
    }

    fn facts(&self, comments: Vec<Range<usize>>) -> Read {
        let mut read = Read {
            defs: Vec::new(),
            refs: Vec::new(),
            bindings: Vec::new(),
            imports: Vec::new(),
            envs: Vec::new(),
            comments,
        };
        for id in 0..self.tree.nodes.len() as u32 {
            let first = self.tree.first(id);
            match self.tree.nodes[id as usize].shape {
                Shape::Module => self.define(id, first, SymKind::Mod, Header::First, &mut read),
                Shape::Function | Shape::MacroDefinition => self.function_facts(id, &mut read),
                Shape::Assignment => {
                    let header = Header::Line(self.tree.range(first).1);
                    let head = self.head_of(first);
                    if self.tree.is(head, Shape::Call) {
                        let name = self.function_name(head);
                        self.define(id, name, SymKind::Fn, header, &mut read);
                        self.parameters(head, &mut read);
                    }
                }
                Shape::Struct => self.type_facts(id, SymKind::Struct, &mut read),
                Shape::Abstract => self.type_facts(id, SymKind::Iface, &mut read),
                Shape::Const => self.constant(id, &mut read),
                Shape::Using | Shape::Import => self.import(id, &mut read),
                Shape::Call => self.call_facts(id, &mut read),
                Shape::Parametrized if self.tree.is(first, Shape::Name) => {
                    self.refer(RefKind::Type, first, None, NO_ARITY, &mut read);
                }
                Shape::Typed => {
                    let declared = self.tree.next(first);
                    if self.tree.is(declared, Shape::Name) {
                        self.refer(RefKind::Type, declared, None, NO_ARITY, &mut read);
                    }
                }
                Shape::Binary => {
                    // `rows |> load`
                    let function = self.tree.next(first);
                    let token = self.tree.nodes[id as usize].token as usize;
                    if self.text_of(token) == "|>" && self.tree.is(function, Shape::Name) {
                        self.refer(RefKind::Call, function, None, NO_ARITY, &mut read);
                    }
                }
                Shape::Index => {
                    let items = self.tree.next(first);
                    if self.is_environment(first) && self.tree.is(items, Shape::Vector) {
                        self.environment(id, self.tree.first(items), &mut read);
                    }
                }
                _ => {}
            }
        }
        self.keep_strongest(&mut read);
        read
    }

    /// One reference for each place, the most telling one, and none for the name of a definition.
    fn keep_strongest(&self, read: &mut Read) {
        let names: HashSet<usize> = read.defs.iter().map(|def| def.name).collect();
        let rank = |kind: RefKind| match kind {
            RefKind::Inherit => 0,
            RefKind::Call => 1,
            _ => 2,
        };
        read.refs
            .sort_by_key(|reference| (reference.start, rank(reference.kind)));
        read.refs.dedup_by_key(|reference| reference.start);
        read.refs
            .retain(|reference| !names.contains(&reference.start));
        read.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
    }

    fn refer(&self, kind: RefKind, name: u32, qualifier: Option<u32>, arity: u8, read: &mut Read) {
        let (start, end) = self.tree.range(name);
        read.refs.push(RawRef {
            kind,
            start,
            end,
            qualifier: qualifier.map(|qualifier| self.tree.range(qualifier)),
            arity,
            arguments: Vec::new(),
        });
    }

    fn define(&self, id: u32, name: u32, kind: SymKind, header: Header, read: &mut Read) {
        if !self.tree.is(name, Shape::Name) && !self.tree.is(name, Shape::Operator) {
            return;
        }
        let (start, end) = self.tree.range(id);
        let (name, name_end) = self.tree.range(name);
        // `global const LIMIT = 1`: the comment stands above the whole line.
        let mut documented = id;
        loop {
            let parent = self.tree.parent(documented);
            let wraps = self.tree.parent(parent) != NONE
                && !self.tree.is(parent, Shape::Other)
                && self.tree.first(parent) == documented
                && self.tree.next(documented) == NONE
                && !self.text[self.tree.range(parent).0..start].contains('\n');
            if !wraps {
                break;
            }
            documented = parent;
        }
        // The comment above an expression is not that of its first operand.
        let parent = self.tree.parent(documented);
        let operand = [Shape::Binary, Shape::Other, Shape::OpenTuple]
            .into_iter()
            .any(|shape| self.tree.is(parent, shape))
            && {
                let first = self.tree.first(parent);
                first == documented
                    || self.tree.is(first, Shape::Operator) && self.tree.next(first) == documented
            };
        read.defs.push(RawDef {
            start,
            end,
            name,
            name_end,
            kind,
            header,
            documented: if operand {
                0
            } else {
                self.tree.range(documented).0
            },
        });
    }

    /// The call in `f(x)::T where T`.
    fn head_of(&self, signature: u32) -> u32 {
        let mut head = signature;
        let mut wheres = 0;
        while self.tree.is(head, Shape::Where) {
            head = self.tree.first(head);
            wheres += 1;
        }
        if self.tree.is(head, Shape::Typed) {
            head = self.tree.first(head);
        }
        if wheres > 2 && self.tree.is(head, Shape::Call) {
            // The query looks two of them deep.
            super::beyond_grammar();
        }
        head
    }

    /// `f`, `Base.f`, `Row{T}`, `+`, `(+)`, `Base.:+`, `Base.:(==)` in front of the parameters.
    fn function_name(&self, call: u32) -> u32 {
        let function = self.tree.first(call);
        let operator = |id: u32| {
            let inner = if self.tree.is(id, Shape::Paren) {
                self.tree.first(id)
            } else {
                id
            };
            if self.tree.is(inner, Shape::Operator) {
                inner
            } else {
                NONE
            }
        };
        match self.tree.shape(function) {
            Some(Shape::Name) => function,
            Some(Shape::Parametrized) if self.tree.is(self.tree.first(function), Shape::Name) => {
                self.tree.first(function)
            }
            Some(Shape::Operator | Shape::Paren) => operator(function),
            Some(Shape::Field) => {
                let field = self.tree.next(self.tree.first(function));
                match self.tree.shape(field) {
                    Some(Shape::Name) => field,
                    Some(Shape::Quote) => operator(self.tree.first(field)),
                    _ => NONE,
                }
            }
            _ => NONE,
        }
    }

    fn function_facts(&self, id: u32, read: &mut Read) {
        let signature = self.tree.first(id);
        let header = Header::To(self.tree.range(signature).1);
        if self.tree.is(id, Shape::MacroDefinition) {
            let name = self.tree.first(signature);
            if self.tree.is(signature, Shape::Call) && self.tree.is(name, Shape::Name) {
                self.define(id, name, SymKind::Macro, header, read);
            }
            return;
        }
        let head = self.head_of(signature);
        if self.tree.is(head, Shape::Call) {
            self.define(id, self.function_name(head), SymKind::Fn, header, read);
            self.parameters(head, read);
        } else if self.tree.is(signature, Shape::Name) {
            // `function density end` declares a function without a method.
            self.define(id, signature, SymKind::Fn, header, read);
        }
    }

    /// The parameters with a type.
    fn parameters(&self, call: u32, read: &mut Read) {
        let mut parameter = self.tree.first(self.tree.child(call, Shape::Arguments));
        while parameter != NONE {
            let name = self.tree.first(parameter);
            if self.tree.is(parameter, Shape::Typed) && self.tree.is(name, Shape::Name) {
                read.bindings.push(RawBinding {
                    start: self.tree.range(parameter).0,
                    name: self.tree.range(name),
                    declared: self.tree.range(self.tree.next(name)),
                });
            }
            parameter = self.tree.next(parameter);
        }
    }

    /// `struct A{T} <: B{T}`
    fn type_facts(&self, id: u32, kind: SymKind, read: &mut Read) {
        let head = self.tree.first(id);
        let header = Header::Line(self.tree.range(head).1);
        let plain = |name: u32| {
            if self.tree.is(name, Shape::Parametrized) {
                self.tree.first(name)
            } else {
                name
            }
        };
        if !self.tree.is(head, Shape::Binary) {
            self.define(id, plain(head), kind, header, read);
            return;
        }
        let name = self.tree.first(head);
        self.define(id, plain(name), kind, header, read);
        let base = plain(self.tree.next(name));
        if self.tree.is(base, Shape::Name) {
            self.refer(RefKind::Inherit, base, None, 0, read);
        } else if self.tree.is(base, Shape::Field) {
            let module = self.tree.first(base);
            let name = self.tree.next(module);
            if self.tree.is(name, Shape::Name) {
                self.refer(RefKind::Inherit, name, Some(module), 0, read);
            }
        }
    }

    /// `const LIMIT = 1`; of `const A, B = 1, 2` the query names the last.
    fn constant(&self, id: u32, read: &mut Read) {
        let assignment = self.tree.first(id);
        if !self.tree.is(assignment, Shape::Assignment) {
            return;
        }
        let target = self.tree.first(assignment);
        // `const Lines{T} = Table{T, Line}`
        let mut name = if self.tree.is(target, Shape::Parametrized) {
            self.tree.first(target)
        } else {
            target
        };
        if matches!(
            self.tree.shape(target),
            Some(Shape::OpenTuple | Shape::Tuple)
        ) {
            name = NONE;
            let mut item = self.tree.first(target);
            while item != NONE {
                if self.tree.is(item, Shape::Name) {
                    name = item;
                }
                item = self.tree.next(item);
            }
        }
        if self.tree.is(name, Shape::Name) {
            let header = Header::Line(self.tree.range(id).0);
            self.define(id, name, SymKind::Const, header, read);
        }
    }

    fn import(&self, id: u32, read: &mut Read) {
        let using = self.tree.is(id, Shape::Using);
        let mut path = self.tree.first(id);
        while path != NONE {
            let start = self.tree.range(path).0;
            match self.tree.shape(path) {
                Some(Shape::Name | Shape::Scoped) => read.imports.push(RawImport {
                    start,
                    path: self.tree.range(path),
                }),
                Some(Shape::Selected) => {
                    let module = self.tree.first(path);
                    if using || self.tree.is(module, Shape::Relative) {
                        read.imports.push(RawImport {
                            start: self.tree.range(id).0,
                            path: self.tree.range(module),
                        });
                    }
                }
                _ => {}
            }
            path = self.tree.next(path);
        }
    }

    fn call_facts(&self, id: u32, read: &mut Read) {
        let function = self.tree.first(id);
        let arguments = self.tree.next(function);
        let called = if self.tree.is(function, Shape::Parametrized) {
            self.tree.first(function)
        } else {
            function
        };
        let (name, module) = match self.tree.shape(called) {
            Some(Shape::Name) => (called, None),
            Some(Shape::Field) => {
                let module = self.tree.first(called);
                (self.tree.next(module), Some(module))
            }
            _ => return,
        };
        if !self.tree.is(name, Shape::Name) {
            return;
        }
        let first = self.tree.first(arguments);
        // `map(rows) do row .. end` hands the block over as the first argument.
        let block = self.tree.next(arguments) != NONE;
        let mut splats = false;
        let mut count = usize::from(block);
        let mut names = Vec::new();
        let mut argument = first;
        while argument != NONE {
            match self.tree.shape(argument) {
                Some(Shape::Named) => {}
                // `f(row for row in rows)`: what stands in front of `for` is part of the generator.
                Some(Shape::Clause) => names.retain(|&(at, _)| usize::from(at) + 1 != count),
                shape => {
                    splats |= shape == Some(Shape::Splat);
                    if shape == Some(Shape::Name)
                        && module.is_none()
                        && let Ok(position) = u8::try_from(count)
                        && position < NO_ARITY
                    {
                        names.push((position, self.tree.range(argument)));
                    }
                    count += 1;
                }
            }
            argument = self.tree.next(argument);
        }
        let arity = if splats {
            NO_ARITY
        } else {
            u8::try_from(count).unwrap_or(NO_ARITY - 1)
        };
        self.refer(RefKind::Call, name, module, arity, read);
        if let Some(reference) = read.refs.last_mut() {
            reference.arguments = names;
        }
        if called == function && module.is_none() {
            let word = self.node_text(name);
            if word == "include" {
                if let Some(path) = self.plain_text(first) {
                    read.imports.push(RawImport {
                        start: self.tree.range(id).0,
                        path,
                    });
                }
            } else if word == "get" && self.is_environment(first) {
                self.environment(id, self.tree.next(first), read);
            }
        }
    }

    fn is_environment(&self, id: u32) -> bool {
        self.tree.is(id, Shape::Name) && self.node_text(id) == "ENV"
    }

    /// `ENV["PORT"]`, `get(ENV, "PORT", "80")`
    fn environment(&self, id: u32, name: u32, read: &mut Read) {
        if let Some(name) = self.plain_text(name) {
            read.envs.push(RawEnv {
                start: self.tree.range(id).0,
                name,
            });
        }
    }

    /// What stands between the quotes of a string without inserts and escapes.
    fn plain_text(&self, id: u32) -> Option<(usize, usize)> {
        if !self.tree.is(id, Shape::Text) {
            return None;
        }
        let token = self.tree.nodes[id as usize].token as usize;
        let partner = self.tokens[token].partner as usize;
        let range = (self.end_of(token), self.start_of(partner));
        let text = &self.text[range.0..range.1];
        if partner != token + 1 || text.contains('\\') {
            // `"src/$name.jl"` names no file; the query takes its last plain part for one.
            super::beyond_grammar();
            return None;
        }
        (!text.is_empty()).then_some(range)
    }
}

/// The facts with their places in the file: lines, scopes, documentation and signatures.
fn assemble(
    text: &str,
    path: &str,
    hooks: &Hooks,
    comments: &[Range<usize>],
    read: Read,
) -> Parsed {
    let mut line_starts = vec![0usize];
    line_starts.extend(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at + 1));
    let line_at = |byte: usize| line_starts.partition_point(|&start| start <= byte) as u32;
    let context = FileContext {
        path,
        package: None,
    };
    let spans: Vec<(usize, usize)> = read.defs.iter().map(|def| (def.start, def.end)).collect();
    let mut symbols: Vec<Symbol> = Vec::with_capacity(read.defs.len());
    let mut around: Vec<usize> = Vec::new();
    for def in &read.defs {
        while around.last().is_some_and(|&top| spans[top].1 <= def.start) {
            around.pop();
        }
        let parent = around.last().copied();
        around.push(symbols.len());
        let of_type = parent.is_some_and(|parent| symbols[parent].kind().is_type());
        let kind = if def.kind == SymKind::Fn && of_type {
            SymKind::Method
        } else {
            def.kind
        };
        let owner = match parent {
            Some(parent) if kind == SymKind::Method => symbols[parent].name,
            _ => Name::new(""),
        };
        let name = &text[def.name..def.name_end];
        let written = &text[def.start..def.end];
        let inherited = parent.map_or(0, |parent| symbols[parent].flags & facts::FLAG_TEST);
        let definition = Definition {
            node_kind: "",
            kind,
            name,
            text: written,
            decorations: "",
            test_declaration: false,
            inherited,
            parent: parent.map(|parent| (symbols[parent].kind(), symbols[parent].exported)),
            in_trait_impl: false,
            export_wrapper: false,
        };
        let head = format!(
            "{}{}",
            (hooks.signature_prefix)(kind, written),
            header(text, def)
        );
        let signature = facts::clip(&engine::compact_parameters(&head, name, 160), 160);
        symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            parent: parent.and_then(|parent| u32::try_from(parent).ok()),
            owner,
            line: line_at(def.start),
            end_line: line_at(def.end.saturating_sub(1).max(def.start)),
            signature: signature.into(),
            doc: flat_tree::documentation(text, comments, def.documented, &line_at).into(),
            terms: String::new().into(),
            exported: (hooks.exported)(&definition),
            flags: (hooks.flags)(&definition, &context) | inherited,
        });
    }
    let scope_of = |byte: usize| -> Option<u32> {
        let mut inner = spans
            .partition_point(|&(start, _)| start <= byte)
            .checked_sub(1)?;
        while byte >= spans[inner].1 {
            inner = symbols[inner].parent? as usize;
        }
        u32::try_from(inner).ok()
    };
    // A function of the file with the name of a builtin is the one that is called.
    let functions: HashSet<&str> = symbols
        .iter()
        .filter(|symbol| {
            symbol.kind() == SymKind::Fn
                || symbol.kind() == SymKind::Method
                    && symbol
                        .parent
                        .is_some_and(|parent| symbols[parent as usize].kind() == SymKind::Mod)
        })
        .map(|symbol| symbol.name.as_str())
        .collect();
    let mut refs: Vec<(Ref, Option<&RawRef>)> = Vec::with_capacity(read.refs.len());
    for raw in &read.refs {
        let name = &text[raw.start..raw.end];
        let builtin = raw.qualifier.is_none() && (hooks.builtin)(name) && !functions.contains(name);
        if builtin && raw.kind != RefKind::Call {
            continue;
        }
        let qualifier = raw.qualifier.map(|(start, end)| {
            facts::clip_space(&text[start..end], facts::QUALIFIER_TEXT_BUDGET).into()
        });
        let reference = Ref {
            kind: raw.kind,
            name: name.into(),
            qualifier,
            scope: scope_of(raw.start),
            line: line_at(raw.start),
            byte: u32::try_from(raw.start).unwrap_or(NO_BYTE),
            arity: raw.arity,
        };
        refs.push((reference, builtin.then_some(raw)));
    }
    refs.sort_by(|(a, _), (b, _)| {
        (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
            b.line,
            &b.name,
            b.kind,
            &b.qualifier,
            b.scope,
            b.byte,
        ))
    });
    // Calls of builtins stay with their arguments: a method of another file can extend one.
    let mut julia_builtin_calls: Vec<u32> = Vec::new();
    let mut julia_call_arguments: Vec<JuliaCallArgument> = Vec::new();
    for (index, (_, builtin)) in refs.iter().enumerate() {
        let (Some(raw), Ok(reference)) = (builtin, u32::try_from(index)) else {
            continue;
        };
        julia_builtin_calls.push(reference);
        for &(position, (start, end)) in &raw.arguments {
            julia_call_arguments.push(JuliaCallArgument {
                reference,
                position,
                binding: text[start..end].to_owned(),
            });
        }
    }
    let mut bindings: Vec<Binding> = read
        .bindings
        .iter()
        .map(|raw| Binding {
            scope: scope_of(raw.start),
            name: text[raw.name.0..raw.name.1].into(),
            type_name: facts::normalize_space(&text[raw.declared.0..raw.declared.1]).into(),
            line: line_at(raw.start),
            visibility: None,
            value_byte: u32::try_from(raw.start).unwrap_or(NO_BYTE),
            declared: true,
        })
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
    let mut imports: Vec<Import> = read
        .imports
        .iter()
        .map(|import| Import {
            spec: engine::unquote(&text[import.path.0..import.path.1]).into(),
            alias: None,
            names: Vec::new(),
            line: line_at(import.start),
            reexport: false,
            type_only: false,
        })
        .collect();
    engine::sort_imports(&mut imports);
    let mut envs: Vec<EnvRead> = read
        .envs
        .iter()
        .map(|env| EnvRead {
            name: engine::unquote(&text[env.name.0..env.name.1]).to_owned(),
            scope: scope_of(env.start),
            line: line_at(env.start),
            access: EnvAccess::Read,
        })
        .filter(|env| !env.name.is_empty())
        .collect();
    envs.sort_by(|a, b| {
        (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
    });
    Parsed {
        facts: Facts {
            doc: flat_tree::file_documentation(text, comments),
            symbols,
            imports,
            refs: refs.into_iter().map(|(reference, _)| reference).collect(),
            julia_builtin_calls,
            julia_call_arguments,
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

/// The part of a definition that its signature shows.
fn header(text: &str, def: &RawDef) -> String {
    let written = &text[def.start..def.end];
    let tidy = |raw: &str| engine::tidy_brackets(&facts::normalize_space(raw));
    let raw = match def.header {
        // `function f(x::Union{A, B}) where T`
        Header::To(end) => return tidy(&text[def.start..end]),
        Header::Line(byte) => {
            let from = byte - def.start;
            let end = written[from..]
                .find('\n')
                .map_or(written.len(), |at| from + at);
            &written[..end]
        }
        Header::First => written.split(['{', '\n']).next().unwrap_or_default(),
    };
    tidy(raw)
        .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
        .trim_end_matches(" =")
        .to_owned()
}

#[cfg(all(test, feature = "lang-julia"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Julia, path, Some(source))
                .expect("Julia pack");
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

    fn read(path: &str, source: &[u8]) -> Option<Parsed> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Julia, path, Some(source))
                .expect("Julia pack");
        super::extract(path, source, false, true, &pack.hooks)
    }

    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = read(path, source) else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)) {
            None => Ok(true),
            Some(difference) => Err(format!("{path}: {difference}")),
        }
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("empty.jl", ""),
        (
            "module.jl",
            "#!/usr/bin/env julia\n# Sells rows.\n\nmodule Shop\n\nusing Dates, Base.Iterators\nusing ..Rows: Row, @load\nimport .Cart: total\nimport Base: show, +\ninclude(\"cart.jl\")\nexport load, @check\n\nend\n",
        ),
        (
            "types.jl",
            "\"\"\"\nA \"row\".\n\"\"\"\nstruct Row{T<:Real} <: Shop.Entry{T}\n    id::Int\n    Row{T}(id) where {T} = new{T}(id)\nend\n# All of them.\nabstract type Entry{T} end\nmutable struct Cart <: Entry{Int}\n    rows::Vector{Row}\nend\nprimitive type Bit 8 end\nconst LIMIT = 10\n",
        ),
        (
            "functions.jl",
            "# Loads.\nfunction load(id::Int, rows::Vector{Row}; full::Bool=false, rest...)::Row where {T}\n    store(rows[id], rest...; full)\nend\nBase.show(io::IO, r::Row) = print(io, r.id)\nBase.:(==)(a::Row, b::Row) = a.id == b.id\n+(a, b) = a\nsize(r)::Int = length(r)\nfunction density end\nmacro check(x) esc(x) end\n",
        ),
        (
            "blocks.jl",
            "for i in 1:n, (a, b) = rows\n    i > 1 && continue\nend\nwhile ok(a)\n    break\nend\nif a < b\n    f(a)\nelseif c g() else h(1) end\ntry open(f) catch e log(e) finally close(f) end\nlet x = 1, y\n    f(x)\nend\nbegin a; b end\n",
        ),
        (
            "calls.jl",
            "map(rows) do row, i\n    load(row)\nend\nrows |> first |> show\nf.(rows) .+ g(1)\nr = x -> h(x, 2)\nv = Vector{Int}(undef, 3)\nb ? c(1) : d[end]\n(k(z) for z in zs if ok(z))\n[m(z) for z in zs]\n",
        ),
        (
            "signs.jl",
            "a' * b'\n2x + 3f(y)\n-x^2\n
[a -b; c' d]
\nx[2:end-1, :]\n:sym, :(a + f(b)), a.:c\n!ok(x) || y isa T\nα ≤ β ⊕ f(γ)\na += b\n(a, b) = c, d\n",
        ),
        (
            "macros.jl",
            "@inline f(x) = g(x)\n@test f(1) == 2\n@m(a, b=1).c\nBase.@time run(x) y\n@inbounds for i in x h(i) end\n@. a = sin(b)\n",
        ),
        (
            "texts.jl",
            "\"a $b $(f(\"c $d\")) \\$e\"\nr\"^\\d+\"i\nraw\"C:\\\\\"\n`ls $(dir(x))`\n\"\"\"a \"b\" $c\"\"\"\n'\\'' , '\"'\n",
        ),
        (
            "env.jl",
            "h = ENV[\"HOME\"]\nget(ENV, \"PORT\", \"80\")\nlength(rows)\npush!(rows, row)\n",
        ),
        (
            "comments.jl",
            "#= a #= b =# c =#\nf(a, # one\n  b)\n# above\nconst A = 1 # behind\n\n# far\n\ng() = 2\n",
        ),
        (
            "query.jl",
            "DBInterface.execute(db, \"SELECT id FROM orders WHERE id = ?\", [id])\n",
        ),
    ];

    const INVALID: &[&str] = &[
        "function f(x)\n",
        "x = \"unterminated\n",
        "f (x)",
        "a b",
        "[1, 2\n3]",
        "f(,)",
        "a?b:c",
        "1.*x",
        "'ab'",
        "\"$(a, b)\"",
        "try a end",
        "end",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for source in INVALID {
            if read("invalid.jl", source.as_bytes()).is_some() {
                return Err(format!("read although it is not Julia:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.`$@:?!#&,|\n", check)
    }

    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for (source, expected) in [
            ("for i = 1 : length(rows) end", vec![("length", 1)]),
            ("@test isa(f(x), Row)", vec![("f", 1), ("isa", 2)]),
            ("!in(x, load(1))", vec![("in", 2), ("load", 1)]),
            ("f(a; )", vec![("f", 1)]),
            ("rows[1, g(2); full=h(3)]", vec![("g", 1), ("h", 1)]),
            ("(2)f(x)", vec![("f", 1)]),
            ("a = b +₁ f(c)", vec![("f", 1)]),
            ("@m f(x) do y g(y) end", vec![("f", 2), ("g", 1)]),
            ("\"text\" f(x) = g(x)", vec![("g", 1)]),
            ("import Base.+\nf(1)", vec![("f", 1)]),
            ("x, = f()", vec![("f", 0)]),
        ] {
            let parsed =
                read("forms.jl", source.as_bytes()).ok_or(format!("given up: {source}"))?;
            let found: Vec<(&str, u8)> = parsed
                .facts
                .refs
                .iter()
                .filter(|reference| reference.kind == RefKind::Call)
                .map(|reference| (reference.name.as_str(), reference.arity))
                .collect();
            if found != expected {
                return Err(format!("{source}: {found:?} instead of {expected:?}"));
            }
        }
        Ok(())
    }

    #[test]
    fn a_path_with_an_insert_names_no_file() -> Result<(), String> {
        for (source, imports, envs) in [
            ("include(\"src/$name.jl\")\nENV[\"$(name)_PORT\"]", 0, 0),
            ("include(\"src/row.jl\")\nENV[\"PORT\"]", 1, 1),
        ] {
            let parsed = read("paths.jl", source.as_bytes()).ok_or("given up")?;
            let found = (parsed.facts.imports.len(), parsed.facts.envs.len());
            if found != (imports, envs) {
                return Err(format!("{source}: {found:?}"));
            }
        }
        Ok(())
    }

    /// `READER_PROBE_ROOT=DIR cargo test --bins -- --ignored julia::differential_oracle::probe`
    #[test]
    #[ignore = "reads the projects below READER_PROBE_ROOT"]
    fn probe_projects() {
        probe("jl", check);
    }

    const DATA_STRUCTURES: &str = ".cache/corpus-snapshots/e31beb20ee8c45f14e067126e8a138add943e1659b772a81a00d3e0911eb6122/source/source";

    fn corpus_matches(limit: usize) -> Result<(), String> {
        let mut pending = vec![PathBuf::from(DATA_STRUCTURES)];
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path.extension().is_some_and(|extension| extension == "jl") {
                files.push(path);
            }
        }
        if files.is_empty() {
            return Err(format!("no Julia files under {DATA_STRUCTURES}"));
        }
        files.sort();
        for path in files.iter().take(limit) {
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            if !check(&path.to_string_lossy(), &source)? {
                return Err(format!("given up: {}", path.display()));
            }
        }
        Ok(())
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
