//! Reads Elixir with a tokenizer (`elixir_tokens`) and a recursive descent parser. The parser makes
//! the nodes that the grammar makes, one flat list of them, and one pass over the list states the
//! facts of `queries/elixir.scm`: everything in Elixir is a call, so what a call means is known
//! only when its arguments are read.

use super::elixir_tokens::{self, Kind, Token};
use super::flat_tree::{self, NONE, Tree};
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind,
    Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use std::ops::Range;

const MAX_MATCHES: usize = 4_000_000;
const MAX_DEPTH: usize = 200;

type Bail<T> = Result<T, ()>;

/// Extracts Elixir facts without a syntax tree, or returns `None` for the engine path.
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
}

struct RawRef {
    kind: RefKind,
    start: usize,
    end: usize,
    qualifier: Option<(usize, usize)>,
    arity: u8,
}

struct RawImport {
    start: usize,
    path: (usize, usize),
    alias: bool,
}

struct RawEnv {
    start: usize,
    name: (usize, usize),
}

/// A node of the tree, named after what the grammar calls it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Source,
    /// `(a; b)`
    Block,
    Name,
    Alias,
    /// A number, a character, an atom, `true` or `nil`.
    Plain,
    /// `+` of `&+/2`
    Operator,
    Text,
    /// A charlist, a sigil or a quoted atom.
    Quoted,
    Insert,
    List,
    Tuple,
    Bits,
    Map,
    /// The name in front of the fields.
    Struct,
    Fields,
    Unary,
    Binary,
    Dot,
    Call,
    Arguments,
    Keywords,
    Pair,
    /// The quoted key of a pair, which can hold code.
    Key,
    Do,
    /// `else`, `rescue`, `catch` or `after` with its lines.
    Part,
    Access,
    Fn,
    Stab,
    Body,
    Comment,
    /// `when` of a clause, which stands above its arguments instead.
    Gone,
}

/// A clause that is read: its first token, its arrow, where its head and its body wait.
struct Clause {
    token: usize,
    arrow: usize,
    waits: usize,
    body: usize,
}

struct Parser<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    tree: Tree<Shape>,
    /// `do` belongs to an outer call without parentheses.
    no_do: bool,
    /// `{` opens the fields of a struct.
    no_brace: bool,
    depth: usize,
}

/// The facts of `text`, or the byte where it stops to be Elixir.
fn read(text: &str) -> Result<Read, usize> {
    let tokens = elixir_tokens::tokens(text)?;
    let mut parser = Parser {
        text,
        tree: Tree::new(tokens.list.len()),
        tokens: tokens.list,
        pos: 0,
        no_do: false,
        no_brace: false,
        depth: 0,
    };
    if parser.source().is_err() {
        let at = parser.tokens.get(parser.pos);
        return Err(at.map_or(text.len(), |token| token.start as usize));
    }
    parser.tree.place_comments(&tokens.comments, Shape::Comment);
    Ok(parser.facts(tokens.comments))
}

fn is_unary(sign: &str) -> bool {
    matches!(sign, "&" | "+" | "-" | "!" | "^" | "~~~" | "@")
}

/// The level of a binary operator, higher binds first, and whether it groups to the right.
fn level(sign: &str) -> Option<(u8, bool)> {
    Some(match sign {
        "<-" | "\\\\" => (1, false),
        "when" => (2, true),
        "::" => (3, true),
        "|" => (4, true),
        "=>" => (5, true),
        "=" => (7, true),
        "||" | "|||" | "or" => (8, false),
        "&&" | "&&&" | "and" => (9, false),
        "==" | "!=" | "=~" | "===" | "!==" => (10, false),
        "<" | ">" | "<=" | ">=" => (11, false),
        "|>" | "<<<" | ">>>" | "<<~" | "~>>" | "<~" | "~>" | "<~>" | "<|>" => (12, false),
        "in" => (13, false),
        "^^^" => (14, false),
        "//" => (15, true),
        "++" | "--" | "+++" | "---" | "<>" | ".." => (16, true),
        "+" | "-" => (17, false),
        "*" | "/" => (18, false),
        "**" => (19, false),
        // `not in` with any blanks between.
        _ if sign.starts_with("not") => (13, false),
        _ => return None,
    })
}

const CAPTURE: u8 = 6;
const UNARY: u8 = 20;

/// Attributes whose calls name types and the function that they describe.
fn is_specification(name: &str) -> bool {
    matches!(
        name,
        "spec" | "type" | "typep" | "opaque" | "callback" | "macrocallback"
    )
}

fn defines_function(name: &str) -> bool {
    matches!(
        name,
        "def" | "defp" | "defmacro" | "defmacrop" | "defguard" | "defguardp" | "defdelegate"
    )
}

impl<'a> Parser<'a> {
    // ---- tokens ----

    fn kind(&self, index: usize) -> Option<Kind> {
        self.tokens.get(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tokens.get(index).map_or("", |token| {
            &self.text[token.start as usize..token.end as usize]
        })
    }

    fn at(&self, kind: Kind, text: &str) -> bool {
        self.kind(self.pos) == Some(kind) && self.text_of(self.pos) == text
    }

    fn eat(&mut self, kind: Kind, text: &str) -> bool {
        let found = self.at(kind, text);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, kind: Kind, text: &str) -> Bail<()> {
        self.eat(kind, text).then_some(()).ok_or(())
    }

    /// A line break where the language allows one.
    fn line(&mut self) {
        self.pos += usize::from(self.kind(self.pos) == Some(Kind::Line));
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

    /// No blank stands in front of the token at this place.
    fn adjacent(&self) -> bool {
        self.pos > 0 && self.end_of(self.pos - 1) == self.start_of(self.pos)
    }

    fn partner(&self, index: usize) -> usize {
        self.tokens[index].partner as usize
    }

    /// `name: ` or `"name": ` stands at `index`.
    fn is_key(&self, index: usize) -> bool {
        match self.kind(index) {
            Some(Kind::Key) => true,
            Some(Kind::Text | Kind::Quoted) => self.kind(self.partner(index)) == Some(Kind::KeyEnd),
            _ => false,
        }
    }

    /// Nothing of a list of lines follows.
    fn ends(&self) -> bool {
        match self.kind(self.pos) {
            None | Some(Kind::Close | Kind::InsertEnd) => true,
            Some(Kind::Word) => matches!(
                self.text_of(self.pos),
                "end" | "after" | "else" | "rescue" | "catch"
            ),
            _ => false,
        }
    }

    // ---- nodes ----

    /// A node over the children that wait since `from`; its last token is the one read last.
    fn close(&mut self, shape: Shape, token: usize, start: usize, from: usize) -> u32 {
        let end = self.end_of(self.pos - 1);
        self.tree.close(shape, token, (start, end), from)
    }

    /// A node of the token at this place, which is read.
    fn leaf(&mut self, shape: Shape) -> u32 {
        self.pos += 1;
        let start = self.start_of(self.pos - 1);
        self.close(shape, self.pos - 1, start, self.tree.waiting.len())
    }

    fn wait(&mut self, node: u32) -> usize {
        self.tree.wait(node)
    }

    fn start(&self, node: u32) -> usize {
        self.tree.range(node).0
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

    /// Reads inside of brackets or a block, where no call outside takes a `do`.
    fn inside<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let outer = (self.no_do, self.no_brace);
        (self.no_do, self.no_brace) = (false, false);
        let result = self.deeper(read);
        (self.no_do, self.no_brace) = outer;
        result
    }

    // ---- lines and clauses ----

    fn source(&mut self) -> Bail<()> {
        self.lines(false)?;
        (self.pos == self.tokens.len()).then_some(()).ok_or(())?;
        self.pos += 1;
        self.close(Shape::Source, 0, 0, 0);
        Ok(())
    }

    /// Expressions, or clauses `a, b when c -> d` where they can stand, up to the end of the
    /// block. They wait for their parent.
    fn lines(&mut self, clauses: bool) -> Bail<()> {
        self.separator();
        let from = self.tree.waiting.len();
        let mut open: Option<Clause> = None;
        // The arrow read last has nothing behind it yet.
        let mut bare = false;
        while !self.ends() {
            let token = self.pos;
            let head = if clauses {
                self.head()?
            } else {
                let line = self.expression(0)?;
                self.tree.waiting.push(line);
                None
            };
            if let Some(head) = head {
                match open.take() {
                    Some(clause) => self.end_clause(&clause),
                    // Lines in front of the first clause belong to nothing.
                    None => (self.tree.waiting.len() == from).then_some(()).ok_or(())?,
                }
                // `a -> b -> c`: only `;` leaves a clause empty.
                (!bare || self.text_of(token - 1) == ";")
                    .then_some(())
                    .ok_or(())?;
                bare = true;
                let waits = self.tree.waiting.len();
                if head != NONE {
                    self.tree.waiting.push(head);
                }
                open = Some(Clause {
                    token,
                    arrow: self.pos - 1,
                    waits,
                    body: self.tree.waiting.len(),
                });
                self.line_behind();
            } else {
                bare = false;
                let found = if open.is_some() {
                    self.line_behind()
                } else {
                    self.separator()
                };
                (found || self.ends()).then_some(()).ok_or(())?;
            }
        }
        if let Some(clause) = open {
            self.end_clause(&clause);
        }
        Ok(())
    }

    /// A line break or `;`.
    fn separator(&mut self) -> bool {
        let found = matches!(self.kind(self.pos), Some(Kind::Line | Kind::Semicolon));
        self.pos += usize::from(found);
        found
    }

    /// A separator in a clause. The grammar takes the line break behind `;` there for a blank.
    fn line_behind(&mut self) -> bool {
        let semicolon = self.kind(self.pos) == Some(Kind::Semicolon);
        let found = self.separator();
        let gap = self.end_of(self.pos - 1)..self.start_of(self.pos);
        if semicolon && self.text[gap].contains('\n') {
            super::beyond_grammar();
        }
        found
    }

    fn end_clause(&mut self, clause: &Clause) {
        let mut end = self.end_of(clause.arrow);
        if let Some(&last) = self.tree.waiting.last()
            && self.tree.waiting.len() > clause.body
        {
            end = self.tree.nodes[last as usize].end as usize;
            let from = self.start(self.tree.waiting[clause.body]);
            let body = self
                .tree
                .close(Shape::Body, clause.token, (from, end), clause.body);
            self.tree.waiting.push(body);
        }
        let start = self.start_of(clause.token);
        let node = self
            .tree
            .close(Shape::Stab, clause.token, (start, end), clause.waits);
        self.tree.waiting.push(node);
    }

    /// `a, b when c ->` up to behind the arrow: its node, `NONE` for `->` alone. Without an arrow
    /// the one expression read waits as a line.
    fn head(&mut self) -> Bail<Option<u32>> {
        if self.eat(Kind::Sign, "->") {
            return Ok(Some(NONE));
        }
        let (token, from) = (self.pos, self.tree.waiting.len());
        let start = self.start_of(token);
        if self.at(Kind::Open, "(") {
            let behind = self.partner(token) + 1;
            if self.kind(behind) == Some(Kind::Sign)
                && matches!(self.text_of(behind), "->" | "when")
            {
                self.arguments()?;
                let mut head = self.tree.waiting[from];
                if self.eat(Kind::Sign, "when") {
                    self.line();
                    let guard = self.expression(0)?;
                    self.tree.waiting.push(guard);
                    head = self.close(Shape::Binary, behind, start, from);
                }
                self.tree.waiting.truncate(from);
                self.expect(Kind::Sign, "->")?;
                return Ok(Some(head));
            }
        }
        let last = loop {
            let keyed = self.is_key(self.pos);
            let item = if keyed {
                self.keywords()?
            } else {
                self.expression(0)?
            };
            self.tree.waiting.push(item);
            if keyed || !self.eat(Kind::Sign, ",") {
                break item;
            }
        };
        let node = self.tree.nodes[last as usize];
        if !self.at(Kind::Sign, "->") {
            let lone = node.shape != Shape::Keywords && self.tree.waiting.len() == from + 1;
            return if lone { Ok(None) } else { Err(()) };
        }
        let guarded = node.shape == Shape::Binary && self.text_of(node.token as usize) == "when";
        if guarded {
            // The guard belongs to all arguments.
            self.tree.nodes[last as usize].shape = Shape::Gone;
            self.tree.waiting.truncate(self.tree.waiting.len() - 1);
            self.tree.waiting.push(node.first);
        }
        let guard = self.tree.node(node.first).map_or(NONE, |left| left.next);
        let mut head = self.close(Shape::Arguments, token, start, from);
        if guarded {
            self.tree.waiting.push(head);
            self.tree.waiting.push(guard);
            head = self.close(Shape::Binary, node.token as usize, start, from);
        }
        self.pos += 1;
        Ok(Some(head))
    }

    // ---- expressions ----

    fn expression(&mut self, least: u8) -> Bail<u32> {
        self.deeper(|parser| {
            let mut left = parser.operand()?;
            while parser.kind(parser.pos) == Some(Kind::Sign) {
                let token = parser.pos;
                let sign = parser.text_of(token);
                let Some((level, right)) = level(sign) else {
                    break;
                };
                if level < least {
                    break;
                }
                let keys = matches!(sign, "when" | "|");
                parser.pos += 1;
                parser.line();
                let start = parser.start(left);
                let from = parser.wait(left);
                let value = if keys && parser.is_key(parser.pos) {
                    let keywords = parser.keywords()?;
                    if parser.at(Kind::Sign, ",") {
                        // `%{row | id: 1,}`
                        let ends = parser.kind(parser.pos + 1) == Some(Kind::Close);
                        (ends && sign == "|").then_some(()).ok_or(())?;
                        super::beyond_grammar();
                    }
                    keywords
                } else {
                    parser.expression(level + u8::from(!right))?
                };
                parser.tree.waiting.push(value);
                left = parser.close(Shape::Binary, token, start, from);
            }
            Ok(left)
        })
    }

    fn operand(&mut self) -> Bail<u32> {
        let token = self.pos;
        let sign = self.text_of(token);
        let unary = self.at(Kind::Word, "not")
            || self.kind(token) == Some(Kind::Sign) && is_unary(sign) && sign != "@";
        if !unary {
            if self.at(Kind::Sign, "..") {
                // The whole range `..`.
                let range = self.leaf(Shape::Operator);
                let stands_alone = self.ends()
                    || self.at(Kind::Sign, ",")
                    || matches!(self.kind(self.pos), Some(Kind::Line | Kind::Semicolon));
                return stands_alone.then_some(range).ok_or(());
            }
            let left = self.primary()?;
            return self.suffixes(left);
        }
        let start = self.start_of(token);
        let capture = sign == "&";
        self.pos += 1;
        if capture && self.kind(self.pos) == Some(Kind::Number) && self.adjacent() {
            // `&1`
            let number = self.leaf(Shape::Plain);
            let from = self.wait(number);
            let unary = self.close(Shape::Unary, token, start, from);
            return self.suffixes(unary);
        }
        self.line();
        let value = self.expression(if capture { CAPTURE } else { UNARY })?;
        let from = self.wait(value);
        if capture {
            let lower = self.kind(self.pos) == Some(Kind::Sign)
                && level(self.text_of(self.pos)).is_some_and(|(level, _)| level < CAPTURE);
            if lower {
                // `&row :: t`: the capture of the grammar takes all that follows.
                super::beyond_grammar();
            }
            self.open_capture(value, from);
        }
        Ok(self.close(Shape::Unary, token, start, from))
    }

    /// `&(&1 + 1)`: the grammar counts the parentheses as part of the capture.
    fn open_capture(&mut self, value: u32, from: usize) {
        let block = self.tree.nodes[value as usize];
        if block.shape != Shape::Block || block.first == NONE {
            return;
        }
        let first = self.tree.nodes[block.first as usize];
        if first.next == NONE && first.shape != Shape::Stab {
            self.tree.nodes[value as usize].shape = Shape::Gone;
            self.tree.waiting[from] = block.first;
        }
    }

    /// `@name`, `@doc "text"`; what follows a dot belongs to the value of the attribute.
    fn attribute(&mut self) -> Bail<u32> {
        let token = self.pos;
        self.pos += 1;
        self.line();
        let value = self.deeper(Self::primary)?;
        let from = self.wait(value);
        Ok(self.close(Shape::Unary, token, self.start_of(token), from))
    }

    fn primary(&mut self) -> Bail<u32> {
        let token = self.pos;
        let start = self.start_of(token);
        let from = self.tree.waiting.len();
        match self.kind(token).ok_or(())? {
            Kind::Name => {
                let name = self.leaf(Shape::Name);
                self.call(name)
            }
            Kind::Alias => Ok(self.leaf(Shape::Alias)),
            Kind::Number | Kind::Char | Kind::Atom => Ok(self.leaf(Shape::Plain)),
            Kind::Named => {
                let operator = self.leaf(Shape::Operator);
                let arity =
                    self.at(Kind::Sign, "/") && self.kind(self.pos + 1) == Some(Kind::Number);
                arity.then_some(operator).ok_or(())
            }
            Kind::Text | Kind::Quoted => {
                (!self.is_key(token)).then_some(()).ok_or(())?;
                self.quoted()
            }
            Kind::Sign => match self.text_of(token) {
                "@" => self.attribute(),
                "%" => self.map(),
                _ => Err(()),
            },
            Kind::Open => {
                let shape = match self.text_of(token) {
                    "(" => {
                        self.pos += 1;
                        self.inside(|parser| parser.lines(true))?;
                        self.expect(Kind::Close, ")")?;
                        return Ok(self.close(Shape::Block, token, start, from));
                    }
                    "[" => Shape::List,
                    "{" => Shape::Tuple,
                    _ => Shape::Bits,
                };
                self.items()?;
                Ok(self.close(shape, token, start, from))
            }
            Kind::Word => match self.text_of(token) {
                "true" | "false" | "nil" => Ok(self.leaf(Shape::Plain)),
                "fn" => {
                    self.pos += 1;
                    self.inside(|parser| parser.lines(true))?;
                    let clauses = self.tree.waiting.get(from).copied().ok_or(())?;
                    (self.tree.nodes[clauses as usize].shape == Shape::Stab)
                        .then_some(())
                        .ok_or(())?;
                    self.expect(Kind::Word, "end")?;
                    Ok(self.close(Shape::Fn, token, start, from))
                }
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    /// A text with the code in it.
    fn quoted(&mut self) -> Bail<u32> {
        let token = self.pos;
        let start = self.start_of(token);
        let from = self.tree.waiting.len();
        let shape = if self.is_key(token) {
            Shape::Key
        } else if self.kind(token) == Some(Kind::Text) {
            Shape::Text
        } else {
            Shape::Quoted
        };
        self.pos += 1;
        while self.kind(self.pos) == Some(Kind::Insert) {
            let (insert, waits) = (self.pos, self.tree.waiting.len());
            self.pos += 1;
            self.inside(|parser| parser.lines(false))?;
            (self.kind(self.pos) == Some(Kind::InsertEnd))
                .then_some(())
                .ok_or(())?;
            let semicolon =
                (insert..self.pos).any(|index| self.kind(index) == Some(Kind::Semicolon));
            if self.tree.waiting.len() > waits + 1 || semicolon {
                // The grammar knows one expression there and no `;`.
                super::beyond_grammar();
            }
            self.pos += 1;
            let node = self.close(Shape::Insert, insert, self.start_of(insert), waits);
            self.tree.waiting.push(node);
        }
        self.pos += 1;
        Ok(self.close(shape, token, start, from))
    }

    /// `%{a: 1}`, `%Row{row | id: 1}`, `%module{}`
    fn map(&mut self) -> Bail<u32> {
        let token = self.pos;
        let from = self.tree.waiting.len();
        self.pos += 1;
        if !self.at(Kind::Open, "{") {
            let start = self.start_of(self.pos);
            let outer = (self.no_do, self.no_brace);
            (self.no_do, self.no_brace) = (true, true);
            let name = self.deeper(Self::operand);
            (self.no_do, self.no_brace) = outer;
            let name = name?;
            if self.tree.is(name, Shape::Call) {
                let arguments = self.tree.child(name, Shape::Arguments);
                if arguments == NONE {
                    // `%row.module{}`
                    super::beyond_grammar();
                } else {
                    let called = self.node_text(arguments).starts_with('(');
                    called.then_some(()).ok_or(())?;
                }
            }
            let waits = self.wait(name);
            let name = self.close(Shape::Struct, self.pos, start, waits);
            self.tree.waiting.push(name);
        }
        self.at(Kind::Open, "{").then_some(()).ok_or(())?;
        let (open, waits) = (self.pos, self.tree.waiting.len());
        self.items()?;
        if self.tree.waiting.len() > waits {
            let start = self.start(self.tree.waiting[waits]);
            let fields = self.close(Shape::Fields, open, start, waits);
            self.tree.waiting.push(fields);
        }
        Ok(self.close(Shape::Map, token, self.start_of(token), from))
    }

    /// The items between the bracket here and its partner; keys come last.
    fn items(&mut self) -> Bail<()> {
        let end = self.partner(self.pos);
        self.pos += 1;
        self.inside(|parser| {
            parser.line();
            while parser.pos < end {
                let keyed = parser.is_key(parser.pos);
                let item = if keyed {
                    parser.keywords()?
                } else {
                    parser.expression(0)?
                };
                parser.tree.waiting.push(item);
                let more = parser.eat(Kind::Sign, ",");
                if keyed || !more {
                    parser.line();
                    (parser.pos == end).then_some(()).ok_or(())?;
                }
            }
            Ok(())
        })?;
        (self.pos == end).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(())
    }

    /// `a: 1, "b": 2`; a comma that no key follows stays.
    fn keywords(&mut self) -> Bail<u32> {
        let (token, from) = (self.pos, self.tree.waiting.len());
        loop {
            let (pair, waits) = (self.pos, self.tree.waiting.len());
            let key = if self.kind(pair) == Some(Kind::Key) {
                self.leaf(Shape::Plain)
            } else {
                self.quoted()?
            };
            self.tree.waiting.push(key);
            self.line();
            let value = self.expression(0)?;
            self.tree.waiting.push(value);
            let pair = self.close(Shape::Pair, pair, self.start_of(pair), waits);
            self.tree.waiting.push(pair);
            if !(self.at(Kind::Sign, ",") && self.is_key(self.pos + 1)) {
                break;
            }
            self.pos += 1;
        }
        Ok(self.close(Shape::Keywords, token, self.start_of(token), from))
    }

    // ---- calls ----

    /// `.name`, `.Alias`, `.{A, B}`, `.(1)` and `[key]` behind a value.
    fn suffixes(&mut self, mut left: u32) -> Bail<u32> {
        loop {
            let start = self.start(left);
            if self.eat(Kind::Sign, ".") {
                let dot = self.pos - 1;
                let from = self.wait(left);
                match self.kind(self.pos).ok_or(())? {
                    Kind::Alias => {
                        let name = self.leaf(Shape::Alias);
                        self.tree.waiting.push(name);
                        left = self.close(Shape::Dot, dot, start, from);
                    }
                    Kind::Open if self.at(Kind::Open, "{") => {
                        let names = self.primary()?;
                        self.tree.waiting.push(names);
                        left = self.close(Shape::Dot, dot, start, from);
                    }
                    Kind::Open if self.at(Kind::Open, "(") => {
                        let function = self.close(Shape::Dot, dot, start, from);
                        left = self.called(function)?;
                    }
                    Kind::Name | Kind::Named | Kind::Text | Kind::Quoted => {
                        let shape = match self.kind(self.pos) {
                            Some(Kind::Name) => Shape::Name,
                            Some(Kind::Named) => Shape::Operator,
                            _ => Shape::Quoted,
                        };
                        let name = if shape == Shape::Quoted {
                            let quote = self.text_of(self.pos);
                            matches!(quote, "\"" | "'").then_some(()).ok_or(())?;
                            self.quoted()?
                        } else {
                            self.leaf(shape)
                        };
                        self.tree.waiting.push(name);
                        let function = self.close(Shape::Dot, dot, start, from);
                        left = self.call(function)?;
                    }
                    _ => return Err(()),
                }
            } else if self.at(Kind::Open, "[") {
                if !self.adjacent() {
                    // `{1, 2} [0]`
                    super::beyond_grammar();
                }
                let (open, from) = (self.pos, self.wait(left));
                self.items()?;
                let keys = self.tree.waiting.get(from + 1).copied().ok_or(())?;
                let single = self.tree.waiting.len() == from + 2;
                single.then_some(()).ok_or(())?;
                let trailing = self.text_of(self.pos - 2) == ",";
                if self.tree.nodes[keys as usize].shape == Shape::Keywords || trailing {
                    super::beyond_grammar();
                }
                left = self.close(Shape::Access, open, start, from);
            } else {
                return Ok(left);
            }
        }
    }

    /// The call of `target`, a name or a dot; a name without arguments stays one.
    fn call(&mut self, target: u32) -> Bail<u32> {
        if self.at(Kind::Open, "(") && self.adjacent() {
            return self.called(target);
        }
        let local = self.tree.nodes[target as usize].shape == Shape::Name;
        let start = self.start(target);
        if self.starts_argument() {
            // `Shop.sort </2` hands nothing over that a call can take.
            (local || self.kind(self.pos) != Some(Kind::Named))
                .then_some(())
                .ok_or(())?;
            let from = self.wait(target);
            let arguments = self.bare_arguments()?;
            self.tree.waiting.push(arguments);
            self.block()?;
            return Ok(self.close(Shape::Call, self.pos, start, from));
        }
        let from = self.wait(target);
        // The `do` of a name alone stands in its line.
        let gap = self.end_of(self.pos - 1)..self.start_of(self.pos);
        let taken = !self.text[gap].contains('\n') && self.block()?;
        if local && !taken {
            self.tree.waiting.truncate(from);
            return Ok(target);
        }
        Ok(self.close(Shape::Call, self.pos, start, from))
    }

    /// `f(1)` or `f(1)(2)`, maybe with a block.
    fn called(&mut self, target: u32) -> Bail<u32> {
        let start = self.start(target);
        let from = self.wait(target);
        self.arguments()?;
        if self.at(Kind::Open, "(") {
            let first = self.close(Shape::Call, self.pos, start, from);
            self.tree.waiting.push(first);
            self.arguments()?;
        }
        self.block()?;
        Ok(self.close(Shape::Call, self.pos, start, from))
    }

    /// An argument without parentheses follows the name.
    fn starts_argument(&self) -> bool {
        let adjacent = self.adjacent();
        match self.kind(self.pos) {
            Some(
                Kind::Name
                | Kind::Alias
                | Kind::Named
                | Kind::Key
                | Kind::Number
                | Kind::Char
                | Kind::Atom
                | Kind::Text
                | Kind::Quoted,
            ) => true,
            Some(Kind::Word) => matches!(
                self.text_of(self.pos),
                "true" | "false" | "nil" | "fn" | "not"
            ),
            Some(Kind::Open) => match self.text_of(self.pos) {
                "(" | "[" => !adjacent,
                "{" => !self.no_brace,
                _ => true,
            },
            Some(Kind::Sign) => match self.text_of(self.pos) {
                "%" | "@" | "!" | "^" | "&" | "~~~" => true,
                // `f -1` calls, `f - 1` and `f-1` subtract.
                "+" | "-" => {
                    let behind = self.end_of(self.pos);
                    let next = self.text.as_bytes().get(behind).copied().unwrap_or(b' ');
                    !adjacent && !next.is_ascii_whitespace()
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// `a, b, c: 1` without parentheses.
    fn bare_arguments(&mut self) -> Bail<u32> {
        let (token, from) = (self.pos, self.tree.waiting.len());
        let outer = std::mem::replace(&mut self.no_do, true);
        let read = self.deeper(|parser| {
            loop {
                if parser.is_key(parser.pos) {
                    let keywords = parser.keywords()?;
                    parser.tree.waiting.push(keywords);
                    return (!parser.at(Kind::Sign, ",")).then_some(()).ok_or(());
                }
                let value = parser.expression(0)?;
                parser.tree.waiting.push(value);
                if !parser.eat(Kind::Sign, ",") {
                    return Ok(());
                }
            }
        });
        self.no_do = outer;
        read?;
        Ok(self.close(Shape::Arguments, token, self.start_of(token), from))
    }

    /// `(a, b, c: 1)`; the node waits.
    fn arguments(&mut self) -> Bail<()> {
        let (open, from) = (self.pos, self.tree.waiting.len());
        self.items()?;
        if self.text_of(self.pos - 2) == "," {
            // Only keys can have a comma behind them.
            let last = self.tree.waiting.last().copied().ok_or(())?;
            (self.tree.nodes[last as usize].shape == Shape::Keywords)
                .then_some(())
                .ok_or(())?;
        }
        let node = self.close(Shape::Arguments, open, self.start_of(open), from);
        self.tree.waiting.push(node);
        Ok(())
    }

    /// `do .. end` of the call that is read, unless an outer one takes it; the node waits.
    fn block(&mut self) -> Bail<bool> {
        if self.no_do || !self.at(Kind::Word, "do") {
            return Ok(false);
        }
        let (token, from) = (self.pos, self.tree.waiting.len());
        self.pos += 1;
        self.inside(|parser| parser.lines(true))?;
        while !self.at(Kind::Word, "end") {
            let (part, waits) = (self.pos, self.tree.waiting.len());
            (self.kind(part) == Some(Kind::Word))
                .then_some(())
                .ok_or(())?;
            self.pos += 1;
            self.inside(|parser| parser.lines(true))?;
            let node = self.close(Shape::Part, part, self.start_of(part), waits);
            self.tree.waiting.push(node);
        }
        self.pos += 1;
        let node = self.close(Shape::Do, token, self.start_of(token), from);
        self.tree.waiting.push(node);
        Ok(true)
    }

    // ---- facts ----

    fn node_text(&self, id: u32) -> &'a str {
        self.tree.node(id).map_or("", |node| {
            &self.text[node.start as usize..node.end as usize]
        })
    }

    /// How many children `id` has, with or without comments.
    fn count(&self, id: u32, comments: bool) -> usize {
        let mut count = 0;
        let mut child = self.tree.first(id);
        while child != NONE {
            count += usize::from(comments || !self.tree.is(child, Shape::Comment));
            child = self.tree.next(child);
        }
        count
    }

    fn sign_of(&self, id: u32) -> &'a str {
        self.tree
            .node(id)
            .filter(|node| node.token != NONE)
            .map_or("", |node| self.text_of(node.token as usize))
    }

    /// The name that `id`, a call, calls without a module.
    fn called_name(&self, id: u32) -> &'a str {
        let target = self.tree.first(id);
        if self.tree.is(id, Shape::Call) && self.tree.is(target, Shape::Name) {
            self.node_text(target)
        } else {
            ""
        }
    }

    /// Whether the name stands in `@spec`, `@type` or `@callback`.
    fn in_specification(&self, name: u32) -> bool {
        let mut current = name;
        for _ in 0..8 {
            let parent = self.tree.parent(current);
            match self.tree.shape(parent) {
                None => return false,
                Some(Shape::Unary) => {
                    let value = self.tree.first(parent);
                    return self.sign_of(parent) == "@"
                        && is_specification(self.called_name(value));
                }
                _ => current = parent,
            }
        }
        false
    }

    /// Arguments of a call; the pipe passes one that nobody counts.
    fn arity(&self, call: u32) -> u8 {
        let parent = self.tree.parent(call);
        let arguments = self.tree.child(call, Shape::Arguments);
        let piped = self.tree.is(parent, Shape::Binary) && self.sign_of(parent) == "|>";
        if arguments == NONE || piped {
            return NO_ARITY;
        }
        u8::try_from(self.count(arguments, false)).unwrap_or(NO_ARITY - 1)
    }

    fn facts(&self, comments: Vec<Range<usize>>) -> Read {
        let mut read = Read {
            defs: Vec::new(),
            refs: Vec::new(),
            imports: Vec::new(),
            envs: Vec::new(),
            comments,
        };
        let mut found: Vec<(u32, u32, SymKind)> = Vec::new();
        for id in 0..self.tree.nodes.len() as u32 {
            match self.tree.nodes[id as usize].shape {
                Shape::Alias => self.alias(id, &mut read),
                Shape::Call => self.call_facts(id, &mut read, &mut found),
                Shape::Binary if self.sign_of(id) == "|>" => {
                    // `rows |> load`
                    let left = self.tree.first(id);
                    let right = self.tree.next_beyond(left, Shape::Comment);
                    if self.tree.is(right, Shape::Name) && !self.in_specification(right) {
                        self.refer(RefKind::Call, right, None, NO_ARITY, &mut read);
                    }
                }
                _ => {}
            }
        }
        let names: HashSet<usize> = found.iter().map(|def| self.tree.range(def.1).0).collect();
        read.refs
            .retain(|reference| !names.contains(&reference.start));
        self.definitions(found, &mut read);
        read
    }

    fn refer(&self, kind: RefKind, name: u32, qualifier: Option<u32>, arity: u8, read: &mut Read) {
        let (start, end) = self.tree.range(name);
        read.refs.push(RawRef {
            kind,
            start,
            end,
            qualifier: qualifier.map(|qualifier| self.tree.range(qualifier)),
            arity,
        });
    }

    /// Any alias names a module; `defimpl` implements the protocol.
    fn alias(&self, id: u32, read: &mut Read) {
        let parent = self.tree.parent(id);
        let call = self.tree.parent(parent);
        if self.tree.is(parent, Shape::Arguments) && self.called_name(call) == "defimpl" {
            self.refer(RefKind::Implement, id, None, 0, read);
        } else {
            self.refer(RefKind::Type, id, None, NO_ARITY, read);
        }
    }

    fn call_facts(&self, id: u32, read: &mut Read, found: &mut Vec<(u32, u32, SymKind)>) {
        let call = self.tree.nodes[id as usize];
        let target = call.first;
        let arguments = self.tree.child(id, Shape::Arguments);
        match self.tree.shape(target) {
            Some(Shape::Name) => {
                if !self.in_specification(target) {
                    self.refer(RefKind::Call, target, None, self.arity(id), read);
                }
                self.declared(id, arguments, read, found);
            }
            Some(Shape::Dot) => {
                let module = self.tree.first(target);
                let name = self.tree.next_beyond(module, Shape::Comment);
                let of_module = self.tree.is(module, Shape::Alias);
                if !self.tree.is(name, Shape::Name) || arguments == NONE && !of_module {
                    return;
                }
                let start = self.tree.nodes[module as usize].start as usize;
                if self.text[start..].starts_with('(') && self.text[..start].ends_with('&') {
                    // `&(row(&1)).load()`: the grammar takes the `&` into the receiver.
                    super::beyond_grammar_at(self.tree.range(name).0);
                }
                if !self.in_specification(name) {
                    self.refer(RefKind::Call, name, Some(module), self.arity(id), read);
                }
                let reads = matches!(self.node_text(name), "get_env" | "fetch_env" | "fetch_env!");
                if of_module && reads && self.node_text(module) == "System" {
                    self.environment(call.start as usize, arguments, read);
                }
            }
            _ => {}
        }
    }

    /// `System.get_env("PORT")`
    fn environment(&self, start: usize, arguments: u32, read: &mut Read) {
        let first = self.tree.first(arguments);
        if !self.tree.is(first, Shape::Text) {
            return;
        }
        let token = self.tree.nodes[first as usize].token as usize;
        let name = (self.end_of(token), self.start_of(self.partner(token)));
        let text = &self.text[name.0..name.1];
        if self.partner(token) != token + 1 || text.contains('\\') {
            // `"APP_#{name}"` names no variable; the query takes its last plain part for one.
            super::beyond_grammar();
        } else if !text.is_empty() {
            read.envs.push(RawEnv { start, name });
        }
    }

    /// Modules, functions and imports: calls with a meaning of their own.
    fn declared(
        &self,
        id: u32,
        arguments: u32,
        read: &mut Read,
        found: &mut Vec<(u32, u32, SymKind)>,
    ) {
        let first = self.tree.first(arguments);
        let word = self.called_name(id);
        if matches!(word, "alias" | "import" | "use" | "require") {
            if self.tree.is(first, Shape::Alias) {
                read.imports.push(RawImport {
                    start: self.tree.nodes[id as usize].start as usize,
                    path: self.tree.range(first),
                    alias: word == "alias",
                });
            }
            return;
        }
        let kind = match word {
            "defmodule" | "defimpl" => SymKind::Class,
            "defprotocol" => SymKind::Iface,
            _ if defines_function(word) => SymKind::Fn,
            _ => return,
        };
        let mut name = NONE;
        let mut argument = first;
        while argument != NONE {
            let node = self.tree.nodes[argument as usize];
            let named = match node.shape {
                Shape::Alias if kind != SymKind::Fn => argument,
                Shape::Name if kind == SymKind::Fn => argument,
                Shape::Call if kind == SymKind::Fn => node.first,
                Shape::Binary if kind == SymKind::Fn && self.sign_of(argument) == "when" => {
                    match self.tree.node(node.first) {
                        Some(head) if head.shape == Shape::Call => head.first,
                        _ => NONE,
                    }
                }
                _ => NONE,
            };
            if matches!(self.tree.shape(named), Some(Shape::Name | Shape::Alias)) {
                name = named;
            }
            argument = node.next;
        }
        if name != NONE {
            found.push((id, name, kind));
        }
    }

    /// Parameters of the function that `call` defines.
    fn parameters(&self, call: u32) -> usize {
        let arguments = self.tree.child(call, Shape::Arguments);
        let mut head = self.tree.first(arguments);
        if self.tree.is(head, Shape::Binary) {
            head = self.tree.first(head);
        }
        if !self.tree.is(head, Shape::Call) {
            return 0;
        }
        self.count(self.tree.child(head, Shape::Arguments), true)
    }

    /// The definitions in the order of the text; clauses of one function that follow each other
    /// are one.
    fn definitions(&self, mut found: Vec<(u32, u32, SymKind)>, read: &mut Read) {
        found.sort_by_key(|def| self.tree.range(def.0).0);
        let mut last: Option<(u32, usize)> = None;
        for (call, name, kind) in found {
            let (start, end) = self.tree.range(call);
            let (name_start, name_end) = self.tree.range(name);
            let parameters = self.parameters(call);
            if let Some((previous, count)) = last
                && let Some(def) = read.defs.last_mut()
                && count == parameters
                && def.kind == kind
                && self.text[def.name..def.name_end] == self.text[name_start..name_end]
                && self.tree.next_beyond(previous, Shape::Comment) == call
            {
                def.end = end;
                last = Some((call, count));
                continue;
            }
            last = Some((call, parameters));
            read.defs.push(RawDef {
                start,
                end,
                name: name_start,
                name_end,
                kind,
            });
        }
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
        let of_module = parent.is_some_and(|parent| symbols[parent].kind().is_type());
        let kind = if def.kind == SymKind::Fn && of_module {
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
            node_kind: "call",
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
        let prefix = (hooks.signature_prefix)(kind, written);
        let head = format!("{prefix}{}", engine::clause_head(written, true));
        let signature = facts::clip(&engine::compact_patterns(&head, name, 160, true), 160);
        symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            parent: parent.and_then(|parent| u32::try_from(parent).ok()),
            owner,
            line: line_at(def.start),
            end_line: line_at(def.end.saturating_sub(1).max(def.start)),
            signature: signature.into(),
            doc: flat_tree::documentation(text, comments, def.start, &line_at).into(),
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
                        .is_some_and(|parent| symbols[parent as usize].kind() == SymKind::Class)
        })
        .map(|symbol| symbol.name.as_str())
        .collect();
    let mut refs: Vec<Ref> = Vec::with_capacity(read.refs.len());
    for raw in &read.refs {
        let name = &text[raw.start..raw.end];
        if raw.qualifier.is_none() && (hooks.builtin)(name) && !functions.contains(name) {
            continue;
        }
        let qualifier = raw.qualifier.map(|(start, end)| {
            facts::clip_space(&text[start..end], facts::QUALIFIER_TEXT_BUDGET).into()
        });
        refs.push(Ref {
            kind: raw.kind,
            name: name.into(),
            qualifier,
            scope: scope_of(raw.start),
            line: line_at(raw.start),
            byte: u32::try_from(raw.start).unwrap_or(NO_BYTE),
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
    let mut imports: Vec<Import> = read
        .imports
        .iter()
        .map(|import| {
            let module = &text[import.path.0..import.path.1];
            Import {
                spec: module.into(),
                alias: import.alias.then(|| module.into()),
                names: Vec::new(),
                line: line_at(import.start),
                reexport: false,
                type_only: false,
            }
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
            refs,
            envs,
            coverage: Coverage::Complete,
            ..Facts::default()
        },
        spans,
        identities: Vec::new(),
        incomplete: false,
    }
}

#[cfg(all(test, feature = "lang-elixir"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{NO_ARITY, RefKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Elixir, path, Some(source))
                .expect("Elixir pack");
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
            crate::extract::lang::lookup_for_source(FileType::Elixir, path, Some(source))
                .expect("Elixir pack");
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
        ("empty.ex", ""),
        (
            "module.ex",
            "#!/usr/bin/env elixir\n# Sells rows.\n\ndefmodule Shop.Store do\n  @moduledoc \"\"\"\n  Rows \"here\".\n  \"\"\"\n  use GenServer, restart: :temporary\n  alias Shop.{Row, Item}\n  alias Shop.Cart, as: C\n  import Ecto.Query, only: [from: 2]\n  require Logger\n  @limit 10\nend\n",
        ),
        (
            "clauses.ex",
            "defmodule S do\n  # Loads a row.\n  def load(nil), do: nil\n  # or not\n  def load(id) when is_integer(id) and id > 0, do: get(id)\n\n  def load(id, opts \\\\ []) do\n    Row.find(id, opts)\n  end\n  defp size, do: map_size(%{})\n  defguard is_id(x) when x > 0\n  defdelegate all(q), to: Shop.Repo\nend\n",
        ),
        (
            "protocol.ex",
            "defprotocol Size do\n  @spec size(t) :: integer when t: term()\n  def size(data)\nend\n\ndefimpl Size, for: Shop.Row do\n  def size(row), do: row.size\nend\n",
        ),
        (
            "types.ex",
            "@type t :: %Row{id: pos_integer, run: (atom(), t -> any())} | nil\n@callback run((-> t), keyword(Row.t)) :: {:ok, t} | {:error, ...}\n@typep n :: [-1 | f(2)]\n",
        ),
        (
            "blocks.ex",
            "case load(id) do\n  {:ok, %{id: ^id} = row} when row.a > 1 -> row\n  {:error, _} ->\n    log(id)\n    nil\nend\nif a, do: b, else: c\nx = if ready?(a) do go! end\n",
        ),
        (
            "rescue.ex",
            "try do\n  run(1)\nrescue\n  e in [KeyError] -> warn(e)\ncatch\n  :exit, r -> r\nelse\n  y -> y\nafter\n  close()\nend\n",
        ),
        (
            "pipes.ex",
            "rows\n|> Enum.map(& &1.name)\n# the first\n|> hd\n|> Shop.show(1)\n|> case do\n  nil -> f\nend\n",
        ),
        (
            "bare.ex",
            "assert load 1, a: 2\nf -1\nf - 1\na.b [1], fn x, y when x > y -> g x end\nc.d[1].e\nwith {:ok, a} <- f(b), c = a, do: c\n",
        ),
        (
            "capture.ex",
            "f(&g/1, &Mod.h/2, &+/2, &(&1 + i(&2)), &{&1, 2})\nKernel.<>(a, b)\nfun.(1).(2)\nunquote(n)(3)\n@limit[:a]\nmod.fun()\n",
        ),
        (
            "texts.ex",
            "a = \"x #{f(\"y #{z}\")} \\\" \\n\"\nb = 'c' <> ~s(#{g(1)}) <> ~S(#{h})\n~r/a\\/b/i\n~w[a b]a\n[\"k e\": ?\", l: ?\\s, m: :\"n #{o()}\"]\n",
        ),
        (
            "page.ex",
            "def render(assigns) do\n  ~H\"\"\"\n  <.link href={load(@a)}>\"it's\" #{b}</.link>\n  \"\"\"\nend\n",
        ),
        (
            "env.ex",
            "p = System.get_env(\"PORT\") || System.fetch_env!(\"P\")\nSystem.get_env()\n",
        ),
        (
            "values.ex",
            "<<a::size(8)-binary, 0xFF>> = 1_0.5e-3\n%{m | a: 1, b: 2}\n%__MODULE__{}\n%{1 => 2,}\n1..n//2\nnot a in b\nx not in y\n(a; b)\nfor x <- l, into: %{}, do: {x, 1}\n",
        ),
        (
            "query.ex",
            "Repo.query(\"SELECT id FROM orders WHERE id = $1\", [id])\n",
        ),
    ];

    const INVALID: &[&str] = &[
        "defmodule X do\n",
        "x = 'unterminated\n",
        "f(a,)",
        "f (a, b)",
        "a;;b",
        "after = 1",
        "[a: 1, b]",
        "fn end",
        "f do\nz\nw -> v\nend",
        "f()()()",
        "\"\\xg\"",
        "a -> b",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for source in INVALID {
            if read("invalid.ex", source.as_bytes()).is_some() {
                return Err(format!("read although it is not Elixir:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.`$@:?!#&,|\n", check)
    }

    /// The calls of `source` with their receivers and numbers of arguments.
    fn calls(source: &str) -> Result<Vec<(String, String, u8)>, String> {
        let parsed = read("forms.ex", source.as_bytes()).ok_or(format!("given up: {source}"))?;
        let calls = parsed.facts.refs.iter();
        Ok(calls
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| {
                let receiver = reference.qualifier.as_ref();
                (
                    receiver.map_or("", |name| name.as_str()).to_owned(),
                    reference.name.as_str().to_owned(),
                    reference.arity,
                )
            })
            .collect())
    }

    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for (source, expected) in [
            // Two lines in an insert are two names, no call.
            ("\"#{a\nb}\" <> g(1)", vec![("", "g", 1)]),
            ("\"#{f(1); g(2)}\"", vec![("", "f", 1), ("", "g", 1)]),
            ("g(~S(\\\\), h(1))", vec![("", "g", 2), ("", "h", 1)]),
            ("g(~r/\\u/, 1)", vec![("", "g", 2)]),
            ("g(1) [h(2)]", vec![("", "g", 1), ("", "h", 1)]),
            ("rows[limit: g(1)]", vec![("", "g", 1)]),
            ("g(&..///3)", vec![("", "g", 1)]),
            (
                "&(row(&1)).load()",
                vec![("(row(&1))", "load", 0), ("", "row", 1)],
            ),
            ("&(&1) |> g", vec![("", "g", NO_ARITY)]),
        ] {
            let expected: Vec<(String, String, u8)> = expected
                .into_iter()
                .map(|(receiver, name, arity)| (receiver.to_owned(), name.to_owned(), arity))
                .collect();
            let found = calls(source)?;
            if found != expected {
                return Err(format!("{source}: {found:?} instead of {expected:?}"));
            }
        }
        Ok(())
    }

    #[test]
    fn a_name_with_an_insert_is_no_variable() -> Result<(), String> {
        for (source, expected) in [
            ("System.get_env(\"APP_#{name}\")", vec![]),
            ("System.get_env(\"#{name}_PORT\")", vec![]),
            ("System.get_env(\"PORT\", \"80\")", vec!["PORT"]),
        ] {
            let parsed = read("env.ex", source.as_bytes()).ok_or("given up")?;
            let found: Vec<&str> = parsed
                .facts
                .envs
                .iter()
                .map(|env| env.name.as_str())
                .collect();
            if found != expected {
                return Err(format!("{source}: {found:?}"));
            }
        }
        Ok(())
    }

    /// `READER_PROBE_ROOT=DIR cargo test --bins -- --ignored elixir::differential_oracle::probe`
    #[test]
    #[ignore = "reads the projects below READER_PROBE_ROOT"]
    fn probe_projects() {
        for extension in ["ex", "exs"] {
            probe(extension, check);
        }
    }

    const PLUG_ROOT: &str = ".cache/corpus-snapshots/8a2c2b72e3942d139328ad548fc276323ccff1e4aba3afde4c0a138918085507/source/source";

    fn corpus_matches(limit: usize) -> Result<(), String> {
        let mut pending = vec![PathBuf::from(PLUG_ROOT)];
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path
                .extension()
                .is_some_and(|extension| extension == "ex" || extension == "exs")
            {
                files.push(path);
            }
        }
        if files.is_empty() {
            return Err(format!("no Elixir files under {PLUG_ROOT}"));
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
