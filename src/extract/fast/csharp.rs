//! C# reader: a recursive descent over `csharp_tokens` that states the facts of the tree-sitter
//! engine (`queries/csharp.scm`) without a syntax tree, or gives the file up to the engine.
//!
//! Conditions: the grammar takes `#if` where whole declarations, statements, enum members,
//! attribute lists or values stand, and all branches count. A file whose conditions cut through
//! anything else is read a second time with the first branch of each one alone, like the engine.
//!
//! Where the grammar misreads the language, the reader follows the language and notes the place
//! for the tests: `a && b?.c()` calls on `b`, `(a) - b` subtracts, `x is Row` names a type.

use super::csharp_tokens;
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

/// Whether a line behind `#` is a directive, and the condition of `#if` and `#elif` a condition.
fn is_directive(line: &str) -> bool {
    let rest = line.trim_start_matches('#').trim_start();
    if line.len() - line.trim_start_matches('#').len() != 1 {
        return false;
    }
    let length = rest
        .find(|ch: char| !ch.is_ascii_alphabetic())
        .unwrap_or(rest.len());
    let (word, rest) = rest.split_at(length);
    if matches!(word, "else" | "endif") {
        let rest = rest.trim();
        return rest.is_empty() || rest.starts_with("//");
    }
    if !matches!(word, "if" | "elif") {
        // `#!`, `#:package` and the other lines have words of their own.
        return word.is_empty()
            || matches!(
                word,
                "define"
                    | "undef"
                    | "region"
                    | "endregion"
                    | "pragma"
                    | "nullable"
                    | "line"
                    | "error"
                    | "warning"
            );
    }
    let mut rest = rest.split("//").next().unwrap_or_default();
    if !rest.starts_with([' ', '\t', '(', '!']) {
        return false;
    }
    let (mut depth, mut value) = (0usize, false);
    loop {
        rest = rest.trim_start();
        let Some(first) = rest.chars().next() else {
            return value && depth == 0;
        };
        let mut length = first.len_utf8();
        if first == '_' || first.is_alphanumeric() {
            if std::mem::replace(&mut value, true) {
                return false;
            }
            length = rest
                .find(|ch: char| ch != '_' && !ch.is_alphanumeric())
                .unwrap_or(rest.len());
        } else if value
            && ["&&", "||", "==", "!="]
                .iter()
                .any(|sign| rest.starts_with(sign))
        {
            value = false;
            length = 2;
        } else if first == '(' && !value {
            depth += 1;
        } else if first == ')' && value && depth > 0 {
            depth -= 1;
        } else if first != '!' || value {
            return false;
        }
        rest = &rest[length..];
    }
}

/// Extracts C# facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let toks = csharp_tokens::tokens(source);
    let written = |token: &Token| text.get(token.start as usize..token.end as usize);
    if let Some(line) = toks
        .iter()
        .find(|token| // A `#` behind code starts no directive.
        token.kind == Tok::Regex && !written(token).is_some_and(is_directive)
            || token.kind == Tok::Punct && written(token) == Some("#"))
    {
        super::given_up(line.start);
        return None;
    }
    let (mut parsed, comments) = read(text, path, hooks, source, toks).or_else(|| {
        let (single, _) = crate::extract::preprocessor::first_branches(source, true)?;
        super::reader_starts();
        read(text, path, hooks, &single, csharp_tokens::tokens(&single))
    })?;
    if capture_sql {
        crate::extract::sql::embedded_outside(text, comments, &mut parsed.facts);
    }
    Some(parsed)
}

/// Reads the tokens of `bytes`: `text` itself, or `text` with blanks for the lines left out.
fn read(
    text: &str,
    path: &str,
    hooks: &Hooks,
    bytes: &[u8],
    toks: Vec<Token>,
) -> Option<(Parsed, Vec<std::ops::Range<usize>>)> {
    if let Some(bad) = toks.iter().find(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let comments = super::comments(&toks);
    let mut sig = Vec::with_capacity(toks.len());
    for (index, token) in toks.iter().enumerate() {
        let kept = match token.kind {
            Tok::LineComment | Tok::BlockComment => false,
            Tok::Regex => {
                let line = text.get(token.start as usize..token.end as usize)?;
                is_condition(line, index)?
            }
            _ => true,
        };
        if kept {
            sig.push(index);
        }
    }
    let match_of = brackets(&toks, &sig, bytes)?;
    let mut line_starts: Vec<usize> = vec![0];
    line_starts.extend(memchr::memchr_iter(b'\n', bytes).map(|at| at + 1));
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks,
        sig,
        match_of,
        line_starts,
        pos: 0,
        depth: 0,
        tight: false,
        guard: false,
        query: false,
        defs: Vec::new(),
        emitted: Vec::new(),
        bindings: Vec::new(),
        returns: Vec::new(),
        fields: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        globals: Vec::new(),
        package: None,
    };
    if skim.file().is_err() {
        super::given_up(skim.tok(skim.pos).start);
        return None;
    }
    let total = skim.defs.len()
        + skim.emitted.len()
        + skim.bindings.len()
        + skim.returns.len()
        + skim.fields.len()
        + skim.imports.len()
        + skim.envs.len();
    (total <= MAX_MATCHES).then(|| (skim.assemble(), comments))
}

/// `warning disable CS1, 612 // why` or `checksum ..`
fn is_pragma(text: &str) -> bool {
    let text = text.split("//").next().unwrap_or_default();
    let mut words = text.split([' ', '\t', ',']).filter(|word| !word.is_empty());
    match words.next() {
        Some("checksum") => true,
        Some("warning") => {
            matches!(words.next(), Some("disable" | "enable" | "restore"))
                && words.all(|word| word.chars().all(|ch| ch == '_' || ch.is_alphanumeric()))
        }
        _ => false,
    }
}

/// Whether a `#` line is part of a condition; `None` for a line that is no directive.
fn is_condition(line: &str, index: usize) -> Option<bool> {
    let word = line.trim_start_matches('#').trim_start();
    if index == 0 && word.starts_with('!') {
        return Some(false);
    }
    if word.starts_with(':') {
        // `#:package Name@1.0` of a program in one file.
        super::beyond_grammar();
        return Some(false);
    }
    let end = word
        .find(|ch: char| !ch.is_ascii_alphabetic())
        .unwrap_or(word.len());
    let rest = word[end..].trim_start();
    match &word[..end] {
        "if" | "elif" | "else" | "endif" => return Some(true),
        "region" | "endregion" | "line" | "define" | "undef" | "nullable" => {}
        "pragma" if is_pragma(rest) => {}
        // The language ignores others, the grammar knows two; an error has a text for it.
        "pragma" => super::beyond_grammar(),
        "error" | "warning" if rest.is_empty() => super::beyond_grammar(),
        "error" | "warning" => {}
        _ => return None,
    }
    Some(false)
}

/// Matching sig index for every bracket token (`(`/`[`/`{` and closers), `-1` otherwise.
fn brackets(tokens: &[Token], sig: &[usize], bytes: &[u8]) -> Option<Vec<i32>> {
    let mut matching = vec![-1i32; sig.len()];
    let mut stack: Vec<(usize, u8)> = Vec::new();
    for (position, &full) in sig.iter().enumerate() {
        let token = &tokens[full];
        if token.kind != Tok::Punct {
            continue;
        }
        let byte = *bytes.get(token.start as usize)?;
        match byte {
            b'(' => stack.push((position, b')')),
            b'[' => stack.push((position, b']')),
            b'{' => stack.push((position, b'}')),
            b')' | b']' | b'}' => {
                let (open, close) = stack.pop()?;
                if close != byte {
                    super::given_up(token.start);
                    return None;
                }
                matching[open] = i32::try_from(position).ok()?;
                matching[position] = i32::try_from(open).ok()?;
            }
            _ => {}
        }
    }
    stack.is_empty().then_some(matching)
}

/// `^[A-Z][A-Za-z0-9_]*(\.[A-Z][A-Za-z0-9_]*)+$`: what the query takes for the full name of a type.
fn capital_path(text: &str) -> bool {
    text.contains('.')
        && text.split('.').all(|part| {
            part.starts_with(|first: char| first.is_ascii_uppercase())
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

/// `IRow`: a name of an interface.
fn is_interface(name: &str) -> bool {
    matches!(name.as_bytes(), [b'I', b'A'..=b'Z', ..])
}

fn is_predefined(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "byte"
            | "char"
            | "decimal"
            | "double"
            | "float"
            | "int"
            | "long"
            | "nint"
            | "nuint"
            | "object"
            | "sbyte"
            | "short"
            | "string"
            | "uint"
            | "ulong"
            | "ushort"
            | "void"
    )
}

/// Words that are never a name without `@`.
fn is_keyword(word: &str) -> bool {
    is_predefined(word)
        || matches!(
            word,
            "abstract"
                | "as"
                | "await"
                | "base"
                | "break"
                | "case"
                | "catch"
                | "checked"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "delegate"
                | "do"
                | "else"
                | "enum"
                | "event"
                | "explicit"
                | "extern"
                | "false"
                | "finally"
                | "fixed"
                | "for"
                | "foreach"
                | "goto"
                | "if"
                | "implicit"
                | "in"
                | "interface"
                | "internal"
                | "is"
                | "lock"
                | "namespace"
                | "new"
                | "null"
                | "operator"
                | "out"
                | "override"
                | "params"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "ref"
                | "return"
                | "sealed"
                | "sizeof"
                | "stackalloc"
                | "static"
                | "struct"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "unchecked"
                | "unsafe"
                | "using"
                | "virtual"
                | "volatile"
                | "while"
        )
}

/// Keywords that a value can start with.
fn starts_value(word: &str) -> bool {
    matches!(
        word,
        "await"
            | "base"
            | "checked"
            | "default"
            | "delegate"
            | "false"
            | "new"
            | "null"
            | "ref"
            | "sizeof"
            | "stackalloc"
            | "static"
            | "this"
            | "throw"
            | "true"
            | "typeof"
            | "unchecked"
    )
}

/// Words that go on with a query and are names elsewhere.
fn is_query_word(word: &str) -> bool {
    matches!(
        word,
        "ascending"
            | "by"
            | "descending"
            | "equals"
            | "from"
            | "group"
            | "into"
            | "join"
            | "let"
            | "on"
            | "orderby"
            | "select"
            | "where"
    )
}

const COALESCE: u8 = 1;
const RELATION: u8 = 8;
const SHIFT: u8 = 9;

/// Binary operators, longest first, with their levels.
const BINARY: [(&str, u8); 20] = [
    (">>>", SHIFT),
    ("??", COALESCE),
    ("||", 2),
    ("&&", 3),
    ("==", 7),
    ("!=", 7),
    ("<=", RELATION),
    (">=", RELATION),
    ("<<", SHIFT),
    (">>", SHIFT),
    ("|", 4),
    ("^", 5),
    ("&", 6),
    ("<", RELATION),
    (">", RELATION),
    ("+", 10),
    ("-", 10),
    ("*", 11),
    ("/", 11),
    ("%", 11),
];

const COMPOUND: [&str; 12] = [
    ">>>=", "<<=", ">>=", "??=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
];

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
    byte: usize,
    line: u32,
    arity: u8,
}

struct RawBinding {
    position: usize,
    line: u32,
    name: String,
    type_name: String,
    declared: bool,
}

struct RawField {
    position: usize,
    name: String,
    type_name: String,
}

struct RawEnv {
    byte: usize,
    line: u32,
    name: String,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: Vec<Token>,
    /// The tokens that are read: all but comments and the directives without a condition.
    sig: Vec<usize>,
    match_of: Vec<i32>,
    line_starts: Vec<usize>,
    /// The token that is read next, as an index into `sig`.
    pos: usize,
    depth: usize,
    /// An operator in front binds the operand that is read: the grammar takes both for the object
    /// of a `?.` that follows.
    tight: bool,
    /// `=>` ends a pattern or its `when` here and starts no lambda.
    guard: bool,
    /// The words of a query go on with it.
    query: bool,
    defs: Vec<RawDef>,
    /// References in reading order; `fold` keeps the best one of each place.
    emitted: Vec<RawRef>,
    bindings: Vec<RawBinding>,
    returns: Vec<(usize, String)>,
    fields: Vec<RawField>,
    imports: Vec<Import>,
    envs: Vec<RawEnv>,
    /// `[assembly: ..]` lists as first and last token: comments document what stands behind them.
    globals: Vec<(usize, usize)>,
    package: Option<String>,
}

/// Everything after an attempt that did not fit is taken back.
struct Mark {
    pos: usize,
    depth: usize,
    tight: bool,
    guard: bool,
    query: bool,
    emitted: usize,
    bindings: usize,
}

/// What a type is, as far as the query tells types apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Base {
    /// `Row`
    Plain(usize),
    /// `Row?`
    Nullable(usize),
    /// `Box<Row>` with the number of its arguments.
    Generic(usize, u8),
    /// `a.b.Row`, and the end of what stands in front of its last name.
    Qualified(usize, usize),
    Var,
    /// `int`
    Predefined,
    Other,
}

#[derive(Clone, Copy)]
struct Typed {
    start: usize,
    /// Behind the last token.
    end: usize,
    base: Base,
    /// No value is written like this: `int`, `Row?`, `Row[]`, `Box<Row>`.
    certain: bool,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Name(usize),
    /// `object.name`
    Member,
    /// `object?.name`
    Reached,
    /// Another place for a value: `row[0]`, `*row`, `(row)`, `this`.
    Place,
    Tuple,
    /// `make(..)` of a plain name.
    Call(usize),
    /// `new Row(..)` with the tokens of its type.
    New(usize, usize),
    /// Another expression that stands as a statement: `a.b()`, `a++`, `await a`, `a = b`.
    Effect,
    Other,
}

/// What the modifiers in front of a declaration say.
#[derive(Clone, Copy, Default)]
struct Modifiers {
    any: bool,
    constant: bool,
}

/// Where a list of parameters stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Method,
    /// Its parameters are properties.
    Record,
    Lambda,
}

/// Tokens.
impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Token {
        match self.sig.get(index) {
            Some(&full) => self.toks[full],
            None => Token {
                kind: Tok::Punct,
                start: u32::MAX,
                end: u32::MAX,
                line: 0,
                bad: true,
            },
        }
    }

    fn txt(&self, index: usize) -> &'a str {
        let token = self.tok(index);
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index).start as usize
    }

    /// The source of the tokens from `from` to in front of `to`.
    fn slice(&self, from: usize, to: usize) -> &'a str {
        let end = to.checked_sub(1).map_or(0, |last| self.tok(last).end);
        self.text
            .get(self.byte_of(from)..end as usize)
            .unwrap_or_default()
    }

    fn receiver(&self, from: usize, to: usize) -> String {
        facts::clip_receiver(self.slice(from, to), facts::QUALIFIER_TEXT_BUDGET)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.sig.len()
    }

    fn is_word(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Word
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.is_word(index) && self.txt(index) == word
    }

    fn punct(&self, index: usize, byte: u8) -> bool {
        let token = self.tok(index);
        token.kind == Tok::Punct && self.text.as_bytes().get(token.start as usize) == Some(&byte)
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

    fn expect_word(&mut self, word: &str) -> Bail<()> {
        self.eat_word(word).then_some(()).ok_or(())
    }

    /// The operator of these bytes stands at `index` without a gap.
    fn glued(&self, index: usize, operator: &str) -> bool {
        let start = self.byte_of(index);
        operator.bytes().enumerate().all(|(offset, byte)| {
            self.punct(index + offset, byte) && self.byte_of(index + offset) == start + offset
        })
    }

    fn eat_glued(&mut self, operator: &str) -> bool {
        let found = self.glued(self.pos, operator);
        self.pos += if found { operator.len() } else { 0 };
        found
    }

    fn is_name(&self, index: usize) -> bool {
        self.is_word(index) && !is_keyword(self.txt(index))
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    fn matching(&self, index: usize) -> Bail<usize> {
        let matching = self.match_of.get(index).copied().ok_or(())?;
        usize::try_from(matching).map_err(|_| ())
    }

    /// `if`, `elif`, `else` or `endif` when a condition stands at `index`.
    fn condition_word(&self, index: usize) -> Option<&'a str> {
        if self.tok(index).kind != Tok::Regex {
            return None;
        }
        let word = self.txt(index).trim_start_matches('#').trim_start();
        let end = word
            .find(|ch: char| !ch.is_ascii_alphabetic())
            .unwrap_or(word.len());
        Some(&word[..end])
    }

    /// `=` in front of a value.
    fn at_equals(&self, index: usize) -> bool {
        self.punct(index, b'=') && !self.glued(index, "==") && !self.glued(index, "=>")
    }

    fn eat_equals(&mut self) -> bool {
        let found = self.at_equals(self.pos);
        self.pos += usize::from(found);
        found
    }

    /// `:` behind a label.
    fn at_colon(&self, index: usize) -> bool {
        self.punct(index, b':') && !self.glued(index, "::")
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            depth: self.depth,
            tight: self.tight,
            guard: self.guard,
            query: self.query,
            emitted: self.emitted.len(),
            bindings: self.bindings.len(),
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.depth = mark.depth;
        self.tight = mark.tight;
        self.guard = mark.guard;
        self.query = mark.query;
        self.emitted.truncate(mark.emitted);
        self.bindings.truncate(mark.bindings);
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(());
        }
        let result = read(self)?;
        self.depth -= 1;
        Ok(result)
    }

    /// Reads what stands in brackets of its own: nothing in front of them has a say there.
    fn inside<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let before = (self.tight, self.guard, self.query);
        (self.tight, self.guard, self.query) = (false, false, false);
        let result = read(self)?;
        (self.tight, self.guard, self.query) = before;
        Ok(result)
    }

    /// Reads up to a `=>` that starts no lambda.
    fn guarded<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let before = std::mem::replace(&mut self.guard, true);
        let result = read(self)?;
        self.guard = before;
        Ok(result)
    }

    fn emit(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
        let token = self.tok(index);
        self.emitted.push(RawRef {
            kind,
            name: self.txt(index).to_owned(),
            qualifier,
            byte: token.start as usize,
            line: token.line,
            arity,
        });
    }

    /// A plain name that is read as a value.
    fn value(&mut self, shape: Shape) {
        if let Shape::Name(index) = shape {
            self.emit(RefKind::Value, index, None, NO_ARITY);
        }
    }

    /// The grammar reads the names of these tokens in another way.
    fn lost(&self, from: usize, to: usize) {
        for index in from..to.min(self.sig.len()) {
            if self.is_word(index) {
                super::beyond_grammar_at(self.byte_of(index));
            }
        }
    }
}

/// Conditions.
impl<'a> Skim<'a> {
    /// The operands of `&&`, `||`, `==` and `!=` in the condition at `index` are read as values.
    fn condition(&mut self, index: usize) {
        #[derive(PartialEq)]
        enum Part {
            Operator,
            Not,
            Other,
        }
        let line = self.txt(index);
        let bytes = line.as_bytes();
        let start = self.byte_of(index);
        // Behind `#`, blanks and the word of the directive.
        let mut at = line
            .find(|ch: char| ch.is_ascii_alphabetic())
            .unwrap_or(line.len());
        while bytes.get(at).is_some_and(u8::is_ascii_alphabetic) {
            at += 1;
        }
        let mut before = Part::Other;
        while let Some(&byte) = bytes.get(at) {
            let pair = bytes.get(at..at + 2).unwrap_or_default();
            if byte.is_ascii_whitespace() {
                at += 1;
            } else if matches!(pair, b"&&" | b"||" | b"==" | b"!=") {
                before = Part::Operator;
                at += 2;
            } else if byte == b'_' || byte.is_ascii_alphabetic() || byte >= 0x80 {
                let end = bytes[at..]
                    .iter()
                    .position(|&byte| {
                        !(byte == b'_' || byte.is_ascii_alphanumeric() || byte >= 0x80)
                    })
                    .map_or(bytes.len(), |length| at + length);
                let word = &line[at..end];
                let next = bytes[end..].trim_ascii_start();
                let followed = [&b"&&"[..], b"||", b"==", b"!="]
                    .iter()
                    .any(|operator| next.starts_with(operator));
                if (before == Part::Operator || followed && before != Part::Not)
                    && !matches!(word, "true" | "false")
                {
                    self.emitted.push(RawRef {
                        kind: RefKind::Value,
                        name: word.to_owned(),
                        qualifier: None,
                        byte: start + at,
                        line: self.tok(index).line,
                        arity: NO_ARITY,
                    });
                }
                before = Part::Other;
                at = end;
            } else {
                before = if byte == b'!' { Part::Not } else { Part::Other };
                at += 1;
            }
        }
    }

    /// `#if` to `#endif` with what `read` takes in each branch, once or any number of times.
    fn branches(&mut self, many: bool, read: fn(&mut Self) -> Bail<()>) -> Bail<()> {
        self.deeper(|skim| {
            skim.condition(skim.pos);
            skim.pos += 1;
            let mut count = 0;
            loop {
                match skim.condition_word(skim.pos) {
                    Some("elif") => {
                        skim.condition(skim.pos);
                        skim.pos += 1;
                        count = 0;
                    }
                    Some("else") => {
                        skim.pos += 1;
                        count = 0;
                    }
                    Some("endif") => {
                        skim.pos += 1;
                        return Ok(());
                    }
                    _ if skim.at_end() || !many && count > 0 => return Err(()),
                    _ => {
                        read(skim)?;
                        count += 1;
                    }
                }
            }
        })
    }

    /// The branches of the condition here hold attributes and nothing else, so they belong to the
    /// declaration behind `#endif`.
    fn conditional_attributes(&self) -> bool {
        if self.condition_word(self.pos) != Some("if") {
            return false;
        }
        let mut index = self.pos + 1;
        let mut any = false;
        loop {
            if self.punct(index, b'[') && !self.global_attribute(index) {
                let Ok(close) = self.matching(index) else {
                    return false;
                };
                any = true;
                index = close + 1;
            }
            match self.condition_word(index) {
                Some("elif" | "else") => index += 1,
                Some("endif") => return any,
                _ => return false,
            }
        }
    }
}

/// Types.
impl<'a> Skim<'a> {
    /// Reads a type. `careful`: a `?` can also belong to a condition, as in `x is Row ? a : b`.
    fn a_type(&mut self, careful: bool) -> Bail<Typed> {
        self.deeper(|skim| skim.one_type(careful))
    }

    fn one_type(&mut self, careful: bool) -> Bail<Typed> {
        let start = self.pos;
        let reference = self.eat_word("ref");
        if reference {
            self.eat_word("readonly");
        } else if self.scoped_ahead() {
            self.pos += 1;
        }
        if self.pos > start {
            self.a_type(careful)?;
            return Ok(Typed {
                start,
                end: self.pos,
                base: Base::Other,
                certain: true,
            });
        }
        let mut certain = false;
        let mut base = if self.at(b'(') {
            self.tuple_type()?;
            Base::Other
        } else if self.eat_word("delegate") {
            self.function_pointer()?;
            certain = true;
            Base::Other
        } else if self.is_word(start) && is_predefined(self.txt(start)) {
            self.pos += 1;
            certain = true;
            Base::Predefined
        } else if self.at_word("var")
            && !self.punct(start + 1, b'.')
            && !self.punct(start + 1, b'<')
        {
            self.pos += 1;
            Base::Var
        } else {
            let base = self.type_path()?;
            certain = matches!(base, Base::Generic(..)) || self.punct(self.pos - 1, b'>');
            base
        };
        loop {
            if self.at(b'?')
                && !self.glued(self.pos, "??")
                && !self.punct(self.pos + 1, b'.')
                && !(careful
                    && self.value_ahead(self.pos + 1)
                    && (!self.array_ahead(self.pos + 1)
                        // `row is Part ? [] : [1]`
                        || self.punct(self.pos + 2, b']') && self.punct(self.pos + 3, b':')))
            {
                (!self.punct(self.pos - 1, b'?') && !self.punct(self.pos - 1, b'*'))
                    .then_some(())
                    .ok_or(())?;
                self.pos += 1;
                base = match base {
                    Base::Plain(index) => Base::Nullable(index),
                    _ => Base::Other,
                };
            } else if self.at(b'*') && !careful {
                self.pos += 1;
                base = Base::Other;
            } else if self.array_ahead(self.pos) {
                self.pos = self.matching(self.pos)? + 1;
                base = Base::Other;
            } else {
                break;
            }
            certain = true;
        }
        Ok(Typed {
            start,
            end: self.pos,
            base,
            certain,
        })
    }

    /// `scoped Span<int> row`: a word in front of a type and not the type itself.
    fn scoped_ahead(&self) -> bool {
        self.at_word("scoped")
            && (self.word_is(self.pos + 1, "ref")
                || self.is_name(self.pos + 1)
                    && (self.is_name(self.pos + 2)
                        || b"<.?".iter().any(|&byte| self.punct(self.pos + 2, byte))))
    }

    /// `[]` or `[,]`
    fn array_ahead(&self, index: usize) -> bool {
        if !self.punct(index, b'[') {
            return false;
        }
        let mut next = index + 1;
        while self.punct(next, b',') {
            next += 1;
        }
        self.punct(next, b']')
    }

    /// `(int, string name)`
    fn tuple_type(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        let mut count = 0;
        loop {
            self.a_type(false)?;
            if self.is_name(self.pos) {
                self.pos += 1;
            }
            count += 1;
            if !self.eat(b',') {
                break;
            }
        }
        self.expect(b')')?;
        (count > 1).then_some(()).ok_or(())
    }

    /// `delegate* unmanaged[Cdecl]<ref int, void>` behind its first word.
    fn function_pointer(&mut self) -> Bail<()> {
        self.expect(b'*')?;
        if self.eat_word("unmanaged") {
            if self.eat(b'[') {
                loop {
                    self.name()?;
                    if !self.eat(b',') {
                        break;
                    }
                }
                self.expect(b']')?;
            }
        } else {
            self.eat_word("managed");
        }
        self.expect(b'<')?;
        loop {
            if !self.eat_word("out") {
                self.eat_word("in");
            }
            self.a_type(false)?;
            if !self.eat(b',') {
                break;
            }
        }
        self.expect(b'>')
    }

    /// `a.b.Box<Row>.Part`: each name behind a dot is a use of its own, qualified by what stands
    /// in front of it.
    fn type_path(&mut self) -> Bail<Base> {
        let from = self.pos;
        let mut last = self.name()?;
        let mut object = None;
        if self.word_is(from, "async") && self.at(b'.')
            || self.word_is(from, "property") && self.glued(self.pos, "::")
        {
            // Names for the language, keywords for the grammar.
            super::beyond_grammar();
        }
        if self.eat_glued("::") {
            object = Some(last + 1);
            last = self.name()?;
        }
        let mut arguments = self.type_arguments_here()?;
        while self.at(b'.') && self.is_name(self.pos + 1) {
            let end = self.pos;
            object = Some(end);
            last = self.pos + 1;
            self.pos += 2;
            arguments = self.type_arguments_here()?;
            if arguments.is_none() {
                self.emit(
                    RefKind::Type,
                    last,
                    Some(self.receiver(from, end)),
                    NO_ARITY,
                );
            }
        }
        Ok(match (object, arguments) {
            (None, None) => Base::Plain(last),
            (None, Some(count)) => Base::Generic(last, count),
            (Some(end), None) if !self.punct(last - 1, b':') => Base::Qualified(last, end),
            _ => Base::Other,
        })
    }

    fn type_arguments_here(&mut self) -> Bail<Option<u8>> {
        if self.at(b'<') {
            self.type_arguments().map(Some)
        } else {
            Ok(None)
        }
    }

    /// `<int, Row>` or `<,>`, and the number of types in it.
    fn type_arguments(&mut self) -> Bail<u8> {
        self.expect(b'<')?;
        if self.at(b'>') || self.at(b',') {
            while self.eat(b',') {}
            self.expect(b'>')?;
            return Ok(0);
        }
        let mut count = 0u8;
        loop {
            let typed = self.a_type(false)?;
            self.emit_plain(typed);
            count = count.saturating_add(1).min(NO_ARITY - 1);
            if !self.eat(b',') {
                break;
            }
        }
        self.expect(b'>')?;
        Ok(count)
    }

    /// The use of a type where the query asks for a plain name alone.
    fn emit_plain(&mut self, typed: Typed) {
        if let Base::Plain(index) = typed.base {
            self.emit(RefKind::Type, index, None, NO_ARITY);
        }
    }

    /// The use of a type where the query also asks for `Row?` and `Box<Row>`.
    fn emit_type(&mut self, typed: Typed) {
        if let Base::Plain(index) | Base::Nullable(index) | Base::Generic(index, _) = typed.base {
            self.emit(RefKind::Type, index, None, NO_ARITY);
        }
    }

    /// Words that go on with a pattern or a query and name nothing there.
    fn connects(&self, index: usize) -> bool {
        let word = self.txt(index);
        self.guard && matches!(word, "and" | "or" | "when")
            || self.query && is_query_word(word)
            || word == "with" && self.punct(index + 1, b'{')
    }

    /// A value starts at `index`.
    fn value_ahead(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune => true,
            Tok::Word => {
                let word = self.txt(index);
                self.is_name(index) && !self.connects(index)
                    || is_predefined(word)
                    || starts_value(word)
            }
            Tok::Punct => {
                b"([~".iter().any(|&byte| self.punct(index, byte))
                    || self.punct(index, b'!') && !self.glued(index, "!=")
                    || self.glued(index, "..")
                    || self.glued(index, "++")
                    || self.glued(index, "--")
                    || b"+-*&^".iter().any(|&byte| self.punct(index, byte))
                        && !self.glued(index, "&&")
                        && !self.glued(index, "->")
                        && self.assignment(index) == 0
            }
            _ => false,
        }
    }
}

/// Declarations.
impl<'a> Skim<'a> {
    fn file(&mut self) -> Bail<()> {
        while !self.at_end() {
            self.top_item()?;
        }
        Ok(())
    }

    fn top_item(&mut self) -> Bail<()> {
        if self.namespace_item(Self::top_item)? {
            return Ok(());
        }
        self.statement()
    }

    fn inner_item(&mut self) -> Bail<()> {
        if self.eat(b';') {
            // `class Row { } ;` with a gap.
            super::beyond_grammar();
            return Ok(());
        }
        self.namespace_item(Self::inner_item)?
            .then_some(())
            .ok_or(())
    }

    /// What stands in a namespace; false where a statement of the program starts. `item` reads
    /// what the branches of a condition hold.
    fn namespace_item(&mut self, item: fn(&mut Self) -> Bail<()>) -> Bail<bool> {
        if self.condition_word(self.pos) == Some("if") && !self.conditional_attributes() {
            self.branches(true, item)?;
            return Ok(true);
        }
        if self.at_word("extern") && self.word_is(self.pos + 1, "alias") {
            self.pos += 2;
            self.name()?;
            self.expect(b';')?;
            return Ok(true);
        }
        if self.using_ahead() {
            self.using_directive()?;
            return Ok(true);
        }
        if self.global_attribute(self.pos) {
            let close = self.matching(self.pos)?;
            self.globals.push((self.sig[self.pos], self.sig[close]));
            self.pos += 1;
            self.attribute_list()?;
            return Ok(true);
        }
        if self.at_word("namespace") {
            self.namespace()?;
            return Ok(true);
        }
        let mark = self.mark();
        self.attributes()?;
        self.modifiers(false);
        if self.type_ahead() {
            self.type_declaration(mark.pos)?;
            return Ok(true);
        }
        self.back(&mark);
        Ok(false)
    }

    /// `using A.B;`, `using X = A.B;`, `global using static A;`, but `using var x = ..;` is a
    /// statement.
    fn using_ahead(&self) -> bool {
        if self.at_word("global") && self.word_is(self.pos + 1, "using") {
            return true;
        }
        if !self.at_word("using") {
            return false;
        }
        let mut index = self.pos + 1;
        if self.word_is(index, "static") || self.word_is(index, "unsafe") {
            return true;
        }
        if self.is_name(index) && self.at_equals(index + 1) {
            return true;
        }
        while self.is_name(index) && (self.punct(index + 1, b'.') || self.glued(index + 1, "::")) {
            index += if self.punct(index + 1, b'.') { 2 } else { 3 };
        }
        self.is_name(index) && self.punct(index + 1, b';')
    }

    fn using_directive(&mut self) -> Bail<()> {
        let start = self.pos;
        self.eat_word("global");
        self.expect_word("using")?;
        while self.eat_word("static") || self.eat_word("unsafe") {}
        if self.is_name(self.pos) && self.at_equals(self.pos + 1) {
            self.pos += 2;
        }
        self.a_type(false)?;
        if self.punct(self.pos - 1, b'?') {
            return Err(());
        }
        self.expect(b';')?;
        let text = self.slice(start, self.pos);
        let line = self.tok(start).line;
        match self.hooks.expand_import {
            ImportExpansion::Text(expand) => self.imports.extend(expand(text, line, false)),
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            ImportExpansion::Tree(_) => return Err(()),
        }
        Ok(())
    }

    fn namespace(&mut self) -> Bail<()> {
        self.expect_word("namespace")?;
        let start = self.pos;
        self.type_path()?;
        if self.package.is_none() {
            self.package = Some(engine::unquote(self.slice(start, self.pos)).to_owned());
        }
        if self.eat(b';') {
            return Ok(());
        }
        self.deeper(|skim| {
            skim.expect(b'{')?;
            while !skim.eat(b'}') {
                skim.inner_item()?;
            }
            Ok(())
        })?;
        self.closing_semicolon();
        Ok(())
    }

    /// The `;` directly behind the body of a type belongs to it.
    fn closing_semicolon(&mut self) {
        if self.at(b';') && self.tok(self.pos - 1).end == self.tok(self.pos).start {
            self.pos += 1;
        }
    }

    /// `[assembly: ..]` or `[module: ..]`
    fn global_attribute(&self, index: usize) -> bool {
        self.punct(index, b'[')
            && (self.word_is(index + 1, "assembly") || self.word_is(index + 1, "module"))
            && self.at_colon(index + 2)
    }

    /// The attribute lists in front of a declaration or parameter.
    fn attributes(&mut self) -> Bail<()> {
        loop {
            if self.conditional_attributes() {
                self.branches(false, |skim| {
                    skim.expect(b'[')?;
                    skim.attribute_list()
                })?;
            } else if self.eat(b'[') {
                self.attribute_list()?;
            } else {
                return Ok(());
            }
        }
    }

    /// `return: NotNull, Route("/", Order = 1)]`
    fn attribute_list(&mut self) -> Bail<()> {
        self.inside(|skim| {
            if skim.is_word(skim.pos) && skim.at_colon(skim.pos + 1) {
                matches!(
                    skim.txt(skim.pos),
                    "assembly"
                        | "module"
                        | "field"
                        | "event"
                        | "method"
                        | "param"
                        | "property"
                        | "return"
                        | "type"
                        | "typevar"
                )
                .then_some(())
                .ok_or(())?;
                skim.pos += 2;
            }
            loop {
                if let Base::Plain(index) = skim.type_path()? {
                    skim.emit(RefKind::Type, index, None, NO_ARITY);
                }
                if skim.eat(b'(') {
                    while !skim.eat(b')') {
                        if skim.is_name(skim.pos)
                            && (skim.at_colon(skim.pos + 1) || skim.at_equals(skim.pos + 1))
                        {
                            skim.pos += 2;
                        }
                        skim.expression()?;
                        if !skim.eat(b',') {
                            skim.expect(b')')?;
                            break;
                        }
                        if skim.at(b')') {
                            return Err(());
                        }
                    }
                }
                if skim.eat(b',') && !skim.at(b']') {
                    continue;
                }
                return skim.expect(b']');
            }
        })
    }

    /// The modifiers of a declaration. In a type `new` is one as well.
    fn modifiers(&mut self, member: bool) -> Modifiers {
        let mut found = Modifiers::default();
        let mut fixed = false;
        while self.is_word(self.pos) {
            let next = self.pos + 1;
            let word = self.txt(self.pos);
            let modifies = match word {
                "abstract" | "const" | "extern" | "internal" | "override" | "private"
                | "protected" | "public" | "sealed" | "virtual" | "volatile" => true,
                "static" | "readonly" => self.is_word(next) || self.punct(next, b'('),
                "unsafe" => self.is_word(next) || member,
                "new" | "fixed" => member,
                // Names elsewhere.
                "file" | "partial" => self.is_word(next),
                "async" | "required" => self.is_word(next) || self.returns_tuple(next),
                _ => false,
            };
            if !modifies {
                break;
            }
            found.any = true;
            found.constant |= word == "const" || word == "readonly" && fixed;
            fixed |= word == "static";
            self.pos = next;
        }
        found
    }

    /// `(int, Row) Load(`: a tuple type in front of a name.
    fn returns_tuple(&self, index: usize) -> bool {
        self.punct(index, b'(')
            && self
                .matching(index)
                .is_ok_and(|close| self.is_name(close + 1))
    }

    /// The word of a type declaration stands here, behind the modifiers.
    fn type_ahead(&self) -> bool {
        let next = self.pos + 1;
        match self.txt(self.pos) {
            "class" | "struct" | "interface" | "enum" => true,
            "delegate" => {
                !self.punct(next, b'*') && !self.punct(next, b'(') && !self.punct(next, b'{')
            }
            "ref" => {
                self.word_is(next, "struct")
                    || self.word_is(next, "partial") && self.word_is(next + 1, "struct")
            }
            "record" => {
                self.word_is(next, "struct")
                    || self.word_is(next, "class")
                    || self.is_name(next)
                        && (b"({<:;".iter().any(|&byte| self.punct(next + 1, byte))
                            || self.word_is(next + 1, "where"))
            }
            _ => false,
        }
    }

    /// A type whose attributes and modifiers start at `start`.
    fn type_declaration(&mut self, start: usize) -> Bail<()> {
        self.deeper(|skim| {
            if skim.eat_word("delegate") {
                return skim.delegate(start);
            }
            if skim.eat_word("enum") {
                return skim.enumeration(start);
            }
            if skim.eat_word("ref") && skim.eat_word("partial") {
                super::beyond_grammar();
            }
            let record = skim.eat_word("record");
            let kind = match skim.txt(skim.pos) {
                _ if record => SymKind::Class,
                "struct" => SymKind::Struct,
                "interface" => SymKind::Iface,
                _ => SymKind::Class,
            };
            if !record || skim.at_word("class") || skim.at_word("struct") {
                skim.pos += 1;
            }
            let name = skim.name()?;
            if skim.at(b'<') {
                skim.type_parameters()?;
            }
            if skim.at(b'(') {
                if kind == SymKind::Iface {
                    return Err(());
                }
                skim.parameters(if record { Owner::Record } else { Owner::Method })?;
            }
            if skim.eat(b':') {
                skim.bases(record)?;
            }
            skim.constraints()?;
            if skim.eat(b';') {
                return skim.define(start, name, kind, None, false);
            }
            let body = skim.pos;
            skim.members()?;
            skim.closing_semicolon();
            skim.define(start, name, kind, Some(body), false)
        })
    }

    fn delegate(&mut self, start: usize) -> Bail<()> {
        self.a_type(false)?;
        let name = self.name()?;
        if self.at(b'<') {
            self.type_parameters()?;
        }
        self.parameters(Owner::Method)?;
        self.constraints()?;
        self.expect(b';')?;
        self.define(start, name, SymKind::Alias, None, false)
    }

    fn enumeration(&mut self, start: usize) -> Bail<()> {
        let name = self.name()?;
        if self.eat(b':') {
            self.bases(false)?;
        }
        let body = self.pos;
        self.expect(b'{')?;
        while !self.eat(b'}') {
            if self.condition_word(self.pos) == Some("if") && !self.conditional_attributes() {
                self.branches(false, Self::enum_member)?;
            } else {
                self.enum_member()?;
            }
            if !self.eat(b',') {
                self.expect(b'}')?;
                break;
            }
        }
        self.closing_semicolon();
        self.define(start, name, SymKind::Enum, Some(body), false)
    }

    fn enum_member(&mut self) -> Bail<()> {
        let start = self.pos;
        self.attributes()?;
        let name = self.name()?;
        if self.eat_equals() {
            self.expression()?;
        }
        self.define(start, name, SymKind::Const, None, true)
    }

    /// The types behind the `:` of a type.
    fn bases(&mut self, record: bool) -> Bail<()> {
        loop {
            let typed = self.a_type(false)?;
            // No `Row?`, `Row[]` or `(int, Row)` can be a base.
            (!b"?])*".iter().any(|&byte| self.punct(self.pos - 1, byte)))
                .then_some(())
                .ok_or(())?;
            let built = self.at(b'(');
            let named = match typed.base {
                Base::Plain(index) => Some((index, 0)),
                Base::Generic(index, count) => Some((index, count)),
                _ => None,
            };
            if let Some((index, count)) = named {
                let kind = if is_interface(self.txt(index)) {
                    RefKind::Implement
                } else {
                    RefKind::Inherit
                };
                self.emit(kind, index, None, count);
                if record && built {
                    // The grammar gives the base of `record A(int x) : B(x)` a node of its own.
                    super::beyond_grammar_at(self.byte_of(index));
                }
            } else if let Base::Qualified(index, _) = typed.base
                && is_interface(self.txt(index))
            {
                self.emit(RefKind::Implement, index, None, 0);
            }
            if built {
                self.arguments(b'(', b')')?;
            }
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }

    /// `<[Mark] in T, U>`
    fn type_parameters(&mut self) -> Bail<()> {
        self.expect(b'<')?;
        loop {
            self.attributes()?;
            if !self.eat_word("in") {
                self.eat_word("out");
            }
            self.name()?;
            if !self.eat(b',') {
                return self.expect(b'>');
            }
        }
    }

    /// `where T : class, IRow, new()`
    fn constraints(&mut self) -> Bail<()> {
        while self.eat_word("where") {
            self.name()?;
            self.expect(b':')?;
            loop {
                if self.eat_word("class") {
                    self.eat(b'?');
                } else if self.eat_word("new") {
                    self.expect(b'(')?;
                    self.expect(b')')?;
                } else if self.eat_word("default") {
                    super::beyond_grammar();
                } else if self.at_word("allows") && self.word_is(self.pos + 1, "ref") {
                    super::beyond_grammar();
                    self.pos += 2;
                    self.expect_word("struct")?;
                } else if !self.eat_word("struct") {
                    self.a_type(false)?;
                }
                if !self.eat(b',') {
                    break;
                }
            }
        }
        Ok(())
    }

    fn members(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        while !self.eat(b'}') {
            self.member()?;
        }
        Ok(())
    }

    fn member(&mut self) -> Bail<()> {
        if self.condition_word(self.pos) == Some("if") && !self.conditional_attributes() {
            return self.branches(true, Self::member);
        }
        if self.eat(b';') {
            // `class Part { } ;` with a gap.
            super::beyond_grammar();
            return Ok(());
        }
        let start = self.pos;
        self.attributes()?;
        let modifiers = self.modifiers(true);
        if self.type_ahead() {
            return self.type_declaration(start);
        }
        if self.eat(b'~') {
            self.name()?;
            self.parameters(Owner::Method)?;
            return self.function_body().map(|_| ());
        }
        if self.eat_word("event") {
            return self.event(start);
        }
        if self.eat_word("implicit") || self.eat_word("explicit") {
            if !self.at_word("operator") {
                self.interface_path()?;
            }
            self.expect_word("operator")?;
            self.eat_word("checked");
            self.a_type(false)?;
            self.parameters(Owner::Method)?;
            return self.function_body().map(|_| ());
        }
        if !modifiers.any && self.extension_ahead() {
            return self.extension();
        }
        if self.is_name(self.pos) && self.punct(self.pos + 1, b'(') {
            return self.constructor(start);
        }
        let typed = self.a_type(false)?;
        let direct = self.pos;
        self.interface_path()?;
        if self.eat_word("operator") {
            return self.operator_declaration();
        }
        if self.eat_word("this") {
            self.parameter_list(b'[', b']', Owner::Method)?;
            return self.property_body();
        }
        let name = self.name()?;
        if self.at(b'(') || self.at(b'<') {
            self.emit_type(typed);
            let result = engine::result_type(self.path, self.slice(typed.start, typed.end));
            self.returns.push((self.byte_of(start), result));
            return self.function(start, name, SymKind::Method);
        }
        self.emit_type(typed);
        if self.at(b'{') || self.glued(self.pos, "=>") {
            self.field(start, name, typed);
            return self.property_body();
        }
        // Only a property or a method can belong to an interface.
        (name == direct).then_some(()).ok_or(())?;
        self.pos = name;
        let (last, _) = self.declarators()?;
        self.expect(b';')?;
        // One field and one definition per declaration: the last declarator names them.
        self.field(start, last, typed);
        if modifiers.constant {
            self.define(start, last, SymKind::Const, None, false)?;
        }
        Ok(())
    }

    fn field(&mut self, start: usize, name: usize, typed: Typed) {
        self.fields.push(RawField {
            position: self.byte_of(start),
            name: self.txt(name).to_owned(),
            type_name: engine::field_type(self.path, self.slice(typed.start, typed.end)),
        });
    }

    /// `event EventHandler Changed;` or `event Handler Source.Changed { add { } remove { } }`
    fn event(&mut self, start: usize) -> Bail<()> {
        let typed = self.a_type(false)?;
        let direct = self.pos;
        self.interface_path()?;
        let name = self.name()?;
        if self.at(b'{') {
            return self.accessors();
        }
        (name == direct).then_some(()).ok_or(())?;
        self.pos = name;
        self.emit_type(typed);
        let (last, _) = self.declarators()?;
        self.expect(b';')?;
        self.field(start, last, typed);
        Ok(())
    }

    /// `a.b.IRow<T>.` in front of the name of a member that belongs to an interface.
    fn interface_path(&mut self) -> Bail<()> {
        let from = self.pos;
        let mut parts = 0;
        loop {
            let mark = self.mark();
            let name = self.pos;
            if !self.is_name(name) {
                return Ok(());
            }
            self.pos += 1;
            let mut plain = true;
            if self.glued(self.pos, "::") {
                self.pos += 2;
                self.name()?;
                plain = false;
            }
            if self.at(b'<') {
                plain = false;
                if self.type_arguments().is_err() {
                    // `Load<[Mark] T>(..)`
                    self.back(&mark);
                    return Ok(());
                }
            }
            if !self.at(b'.') {
                self.back(&mark);
                return Ok(());
            }
            if parts > 0 && plain {
                let object = self.receiver(from, name - 1);
                self.emit(RefKind::Type, name, Some(object), NO_ARITY);
            }
            parts += 1;
            self.pos += 1;
        }
    }

    /// `operator +(Row a, Row b)` behind its first word.
    fn operator_declaration(&mut self) -> Bail<()> {
        self.eat_word("checked");
        let from = self.pos;
        if !self.eat_word("true") && !self.eat_word("false") {
            while !self.at(b'(') {
                (self.tok(self.pos).kind == Tok::Punct && self.pos < from + 4)
                    .then_some(())
                    .ok_or(())?;
                self.pos += 1;
            }
        }
        let operator = self.slice(from, self.pos);
        if COMPOUND.contains(&operator) {
            super::beyond_grammar();
        } else if !matches!(operator, "true" | "false" | "!" | "~" | "++" | "--")
            && !BINARY.iter().any(|(known, _)| *known == operator)
        {
            return Err(());
        }
        self.parameters(Owner::Method)?;
        self.function_body().map(|_| ())
    }

    /// `extension(string text) { .. }` of a static class; no constructor has this name there.
    fn extension_ahead(&self) -> bool {
        let mut index = self.pos + 1;
        if !self.at_word("extension") {
            return false;
        }
        if self.punct(index, b'<') {
            while index < self.sig.len() && !self.punct(index, b'(') && !self.punct(index, b'{') {
                index += 1;
            }
        }
        self.punct(index, b'(')
            && self
                .matching(index)
                .is_ok_and(|close| self.punct(close + 1, b'{') || self.word_is(close + 1, "where"))
    }

    /// The grammar knows no such block. Its members are members of the class around it.
    fn extension(&mut self) -> Bail<()> {
        super::beyond_grammar();
        self.pos += 1;
        if self.at(b'<') {
            self.type_parameters()?;
        }
        // The receiver of static members has no name.
        let mark = self.mark();
        self.expect(b'(')?;
        self.attributes()?;
        if self.a_type(false).is_err() || !self.eat(b')') {
            self.back(&mark);
            self.parameters(Owner::Method)?;
        }
        self.constraints()?;
        self.deeper(Self::members)
    }

    fn constructor(&mut self, start: usize) -> Bail<()> {
        let name = self.name()?;
        self.parameters(Owner::Method)?;
        if self.eat(b':') {
            if !self.eat_word("base") {
                self.expect_word("this")?;
            }
            self.arguments(b'(', b')')?;
        }
        let body = self.function_body()?;
        self.define(start, name, SymKind::Method, body, false)
    }

    /// A method or local function from its type parameters on.
    fn function(&mut self, start: usize, name: usize, kind: SymKind) -> Bail<()> {
        if self.at(b'<') {
            self.type_parameters()?;
        }
        self.parameters(Owner::Method)?;
        self.constraints()?;
        let body = self.function_body()?;
        self.define(start, name, kind, body, false)
    }

    /// `{ .. }`, `=> value;` or `;`, and where the body starts.
    fn function_body(&mut self) -> Bail<Option<usize>> {
        if self.eat(b';') {
            return Ok(None);
        }
        let start = self.pos;
        if self.at(b'{') {
            self.inside(Self::block)?;
        } else {
            self.arrow_value()?;
        }
        Ok(Some(start))
    }

    /// `=> value;`
    fn arrow_value(&mut self) -> Bail<()> {
        self.eat_glued("=>").then_some(()).ok_or(())?;
        let shape = self.expression()?;
        self.value(shape);
        self.expect(b';')
    }

    fn property_body(&mut self) -> Bail<()> {
        if !self.at(b'{') {
            return self.arrow_value();
        }
        self.accessors()?;
        if self.eat_equals() {
            self.initializer()?;
            self.expect(b';')?;
        }
        Ok(())
    }

    /// `{ get; private set { .. } }`
    fn accessors(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        while !self.eat(b'}') {
            self.attributes()?;
            self.modifiers(true);
            matches!(
                self.txt(self.pos),
                "get" | "set" | "init" | "add" | "remove"
            )
            .then_some(())
            .ok_or(())?;
            self.pos += 1;
            self.function_body()?;
        }
        Ok(())
    }

    fn parameters(&mut self, owner: Owner) -> Bail<()> {
        self.parameter_list(b'(', b')', owner)
    }

    fn parameter_list(&mut self, open: u8, close: u8, owner: Owner) -> Bail<()> {
        self.expect(open)?;
        if self.eat(close) {
            return Ok(());
        }
        self.inside(|skim| {
            loop {
                skim.parameter(owner)?;
                if !skim.eat(b',') {
                    return skim.expect(close);
                }
            }
        })
    }

    /// `[Mark] ref readonly Row row = null`
    fn parameter(&mut self, owner: Owner) -> Bail<()> {
        let start = self.pos;
        self.attributes()?;
        let mut several = false;
        loop {
            match self.txt(self.pos) {
                "params" => several = true,
                "this" | "readonly" => {}
                "ref" | "out" | "in" => {
                    if owner == Owner::Lambda {
                        // The grammar takes `ref Row` for the type there and knows no `out`.
                        super::beyond_grammar();
                    }
                }
                "scoped"
                    if ["ref", "in", "out"]
                        .iter()
                        .any(|word| self.word_is(self.pos + 1, word)) => {}
                _ => break,
            }
            self.pos += 1;
        }
        let next = self.pos + 1;
        let untyped = owner == Owner::Lambda
            && self.is_name(self.pos)
            && (self.punct(next, b',') || self.punct(next, b')') || self.at_equals(next));
        if untyped {
            self.pos += 1;
        } else {
            let typed = self.a_type(false)?;
            let name = self.name()?;
            if !several {
                self.emit_type(typed);
                self.bind(start, name, typed);
                if owner == Owner::Record {
                    self.field(start, name, typed);
                }
            }
        }
        if self.eat_equals() {
            self.expression()?;
        }
        Ok(())
    }

    /// A name with a declared type.
    fn bind(&mut self, start: usize, name: usize, typed: Typed) {
        self.bindings.push(RawBinding {
            position: self.byte_of(start),
            line: self.tok(start).line,
            name: self.txt(name).to_owned(),
            type_name: self.declared(typed.start, typed.end),
            declared: true,
        });
    }

    fn declared(&self, from: usize, to: usize) -> String {
        engine::declared_type(self.path, self.slice(from, to))
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    /// `a, b = 1, buffer[8]`: the last name and what it starts with. For the grammar a name
    /// without a value is its own value.
    fn declarators(&mut self) -> Bail<(usize, Shape)> {
        loop {
            let name = self.name()?;
            let mut shape = Shape::Other;
            let sized = self.at(b'[');
            if sized {
                self.arguments(b'[', b']')?;
            }
            if self.eat_equals() {
                shape = self.initializer()?;
                self.value(shape);
            } else if !sized {
                self.value(Shape::Name(name));
            }
            if !self.eat(b',') {
                return Ok((name, shape));
            }
        }
    }

    /// The value behind the `=` of a declaration.
    fn initializer(&mut self) -> Bail<Shape> {
        if self.at(b'{') {
            self.initializer_list()?;
            return Ok(Shape::Other);
        }
        self.expression()
    }

    /// Adds the definition that ends in front of the current token.
    fn define(
        &mut self,
        start: usize,
        name: usize,
        kind: SymKind,
        body: Option<usize>,
        listed: bool,
    ) -> Bail<()> {
        let last = self.pos.checked_sub(1).ok_or(())?;
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.tok(last).end as usize,
            name: self.txt(name).to_owned(),
            kind,
            name_byte: self.byte_of(name),
            body_start: body.map(|body| self.byte_of(body)),
            doc: self.doc_for(start, listed),
        });
        Ok(())
    }

    /// The comments directly above a definition, on lines without a gap. `listed`: a comma stands
    /// between it and its neighbor and is no part of either.
    fn doc_for(&self, start: usize, listed: bool) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut expected = self.tok(start).line;
        let mut full = self.sig[start];
        while full > 0 {
            full -= 1;
            let token = self.toks[full];
            let text = self
                .text
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                if listed && text == "," {
                    continue;
                }
                let global = self.globals.iter().find(|(_, last)| *last == full);
                let Some(&(first, _)) = global.filter(|_| token.line + 1 >= expected) else {
                    break;
                };
                full = first;
                expected = self.toks[first].line;
                continue;
            }
            let end_line = token.line + memchr::memchr_iter(b'\n', text.as_bytes()).count() as u32;
            if end_line + 1 < expected || text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            let bytes = self.text.as_bytes();
            if !engine::trails_code(bytes, token.start as usize, end_line, expected) {
                lines.push(super::strip_comment(text));
            }
            expected = token.line;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments in front of everything else.
    fn file_doc(&self) -> String {
        let lines: Vec<String> = self
            .toks
            .iter()
            .take_while(|token| matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .map(|token| {
                let text = self
                    .text
                    .get(token.start as usize..token.end as usize)
                    .unwrap_or_default();
                super::strip_comment(text.trim_start_matches("//!").trim_start_matches("/*!"))
            })
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }
}

/// Statements.
impl<'a> Skim<'a> {
    fn block(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        while !self.eat(b'}') {
            self.statement()?;
        }
        Ok(())
    }

    fn statement(&mut self) -> Bail<()> {
        self.deeper(Self::one_statement)
    }

    /// `(value)`
    fn head(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        self.inside(Self::expression)?;
        self.expect(b')')
    }

    fn one_statement(&mut self) -> Bail<()> {
        if self.at(b'{') {
            return self.block();
        }
        if self.eat(b';') {
            return Ok(());
        }
        if self.condition_word(self.pos) == Some("if") && !self.conditional_attributes() {
            return self.branches(true, Self::statement);
        }
        let start = self.pos;
        let next = start + 1;
        if self.is_word(start) {
            match self.txt(start) {
                "if" => {
                    // A chain of `else if` is a list and no nesting.
                    while self.eat_word("if") {
                        self.head()?;
                        self.statement()?;
                        if !self.eat_word("else") {
                            return Ok(());
                        }
                    }
                    return self.statement();
                }
                "while" | "lock" => {
                    self.pos += 1;
                    self.head()?;
                    return self.statement();
                }
                "do" => {
                    self.pos += 1;
                    self.statement()?;
                    self.expect_word("while")?;
                    self.head()?;
                    return self.expect(b';');
                }
                "for" => return self.for_statement(),
                "foreach" => return self.foreach(start),
                "switch" => return self.switch_statement(),
                "return" => {
                    self.pos += 1;
                    if !self.at(b';') {
                        let shape = self.expression()?;
                        self.value(shape);
                    }
                    return self.expect(b';');
                }
                "throw" => {
                    self.pos += 1;
                    if !self.at(b';') {
                        self.expression()?;
                    }
                    return self.expect(b';');
                }
                "break" | "continue" => {
                    self.pos += 1;
                    return self.expect(b';');
                }
                "goto" => {
                    self.pos += 1;
                    if !self.eat_word("default") {
                        self.eat_word("case");
                        self.expression()?;
                    }
                    return self.expect(b';');
                }
                "try" => return self.try_statement(),
                "fixed" => {
                    self.pos += 1;
                    self.expect(b'(')?;
                    let typed = self.a_type(false)?;
                    self.emit_type(typed);
                    self.declarators()?;
                    self.expect(b')')?;
                    return self.statement();
                }
                "using" if self.punct(next, b'(') => return self.using_statement(),
                "checked" | "unchecked" | "unsafe" if self.punct(next, b'{') => {
                    self.pos += 1;
                    return self.block();
                }
                "yield" if self.word_is(next, "break") => {
                    self.pos += 2;
                    return self.expect(b';');
                }
                "yield" if self.word_is(next, "return") => {
                    self.pos += 2;
                    self.expression()?;
                    return self.expect(b';');
                }
                "await" if self.word_is(next, "foreach") => {
                    self.pos += 1;
                    return self.foreach(start);
                }
                "await" if self.word_is(next, "using") => {
                    self.pos += 1;
                    if self.punct(next + 1, b'(') {
                        return self.using_statement();
                    }
                    self.pos += 1;
                    return self.local(start)?.then_some(()).ok_or(());
                }
                "using" => {
                    self.pos += 1;
                    return self.local(start)?.then_some(()).ok_or(());
                }
                _ => {}
            }
            if self.is_name(start) && self.at_colon(next) {
                self.pos += 2;
                return self.statement();
            }
        }
        self.attributes()?;
        let attributed = self.pos > start;
        let modified = self.modifiers(false).any;
        if self.local(start)? {
            return Ok(());
        }
        if attributed || modified {
            return Err(());
        }
        let shape = self.expression()?;
        matches!(shape, Shape::Call(_) | Shape::New(..) | Shape::Effect)
            .then_some(())
            .ok_or(())?;
        self.expect(b';')
    }

    /// A type in front of a name: a local variable or function starts here.
    fn typed_name(&mut self) -> Option<Typed> {
        let mark = self.mark();
        if let Ok(typed) = self.a_type(false)
            && self.is_name(self.pos)
        {
            let next = self.pos + 1;
            let declares =
                self.at_equals(next) || b",;(<".iter().any(|&byte| self.punct(next, byte));
            if declares {
                return Some(typed);
            }
        }
        self.back(&mark);
        None
    }

    /// The variables or the function declared here, whose statement starts at `start`.
    fn local(&mut self, start: usize) -> Bail<bool> {
        if self.at_word("var") && self.punct(self.pos + 1, b'(') {
            return self.deconstruction();
        }
        let Some(typed) = self.typed_name() else {
            return Ok(false);
        };
        let name = self.pos;
        if self.punct(name + 1, b'(') || self.punct(name + 1, b'<') {
            self.pos += 1;
            self.function(start, name, SymKind::Fn)?;
            return Ok(true);
        }
        self.emit_type(typed);
        let (last, shape) = self.declarators()?;
        self.expect(b';')?;
        // One binding per statement: the last declarator names it.
        match (typed.base, shape) {
            (Base::Var, Shape::New(from, to)) => {
                let made = Typed {
                    start: from,
                    end: to,
                    ..typed
                };
                self.bind(start, last, made);
            }
            (Base::Var, Shape::Call(callee)) => {
                let type_name = format!("{}()", facts::normalize_space(self.txt(callee)));
                self.bindings.push(RawBinding {
                    position: self.byte_of(start),
                    line: self.tok(start).line,
                    name: self.txt(last).to_owned(),
                    type_name,
                    declared: false,
                });
            }
            (Base::Var, _) => {}
            _ => self.bind(start, last, typed),
        }
        Ok(true)
    }

    /// `var (a, (b, _)) = value;`, but `var(a);` calls a method.
    fn deconstruction(&mut self) -> Bail<bool> {
        let close = self.matching(self.pos + 1)?;
        if !self.at_equals(close + 1) {
            return Ok(false);
        }
        self.pos += 1;
        self.designations()?;
        self.expect(b'=')?;
        let shape = self.expression()?;
        self.value(shape);
        self.expect(b';')?;
        Ok(true)
    }

    /// `(a, (b, _))`
    fn designations(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.expect(b'(')?;
            loop {
                if skim.at(b'(') {
                    skim.designations()?;
                } else {
                    skim.name()?;
                }
                if !skim.eat(b',') {
                    return skim.expect(b')');
                }
            }
        })
    }

    fn for_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expect(b'(')?;
        if let Some(typed) = self.typed_name() {
            self.emit_type(typed);
            self.declarators()?;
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

    fn foreach(&mut self, start: usize) -> Bail<()> {
        self.expect_word("foreach")?;
        self.expect(b'(')?;
        let mark = self.mark();
        let typed = self.a_type(false).ok();
        let named = self.is_name(self.pos) && self.word_is(self.pos + 1, "in");
        match typed {
            Some(typed) if named => {
                self.bind(start, self.pos, typed);
                self.pos += 1;
            }
            Some(Typed {
                base: Base::Var, ..
            }) if self.at(b'(') => self.designations()?,
            _ => {
                self.back(&mark);
                self.expression()?;
            }
        }
        self.expect_word("in")?;
        self.expression()?;
        self.expect(b')')?;
        self.statement()
    }

    fn using_statement(&mut self) -> Bail<()> {
        self.expect_word("using")?;
        self.expect(b'(')?;
        if let Some(typed) = self.typed_name() {
            self.emit_type(typed);
            self.declarators()?;
        } else {
            self.expression()?;
        }
        self.expect(b')')?;
        self.statement()
    }

    fn try_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        self.block()?;
        let mut handled = false;
        while self.eat_word("catch") {
            handled = true;
            if self.eat(b'(') {
                self.a_type(false)?;
                if !self.at(b')') {
                    self.name()?;
                }
                self.expect(b')')?;
            }
            if self.eat_word("when") {
                self.head()?;
            }
            self.block()?;
        }
        if self.eat_word("finally") {
            handled = true;
            self.block()?;
        }
        handled.then_some(()).ok_or(())
    }

    fn switch_statement(&mut self) -> Bail<()> {
        self.pos += 1;
        self.at(b'(').then_some(()).ok_or(())?;
        self.inside(Self::parenthesized)?;
        self.expect(b'{')?;
        while !self.eat(b'}') {
            self.label()?.then_some(()).ok_or(())?;
            while self.label()? {}
            while !self.at(b'}') && !self.label_ahead() {
                self.statement()?;
            }
        }
        Ok(())
    }

    fn label_ahead(&self) -> bool {
        self.at_word("case") || self.at_word("default") && self.at_colon(self.pos + 1)
    }

    /// `case Row row when row.big:` or `default:`
    fn label(&mut self) -> Bail<bool> {
        if !self.label_ahead() {
            return Ok(false);
        }
        if self.eat_word("case") {
            self.pattern(0)?;
            if self.eat_word("when") {
                self.expression()?;
            }
        } else {
            self.pos += 1;
        }
        self.expect(b':')?;
        Ok(true)
    }
}

/// Patterns.
impl<'a> Skim<'a> {
    /// Reads a pattern whose values stop at operators below `level`, and gives the name when it
    /// is one name alone.
    fn pattern(&mut self, level: u8) -> Bail<Option<usize>> {
        self.deeper(|skim| {
            skim.guarded(|skim| {
                let mut name = skim.joined_pattern(level)?;
                while skim.eat_word("or") {
                    skim.joined_pattern(level)?;
                    name = None;
                }
                Ok(name)
            })
        })
    }

    fn joined_pattern(&mut self, level: u8) -> Bail<Option<usize>> {
        let mut several = false;
        loop {
            let mut negated = false;
            while self.eat_word("not") {
                negated = true;
            }
            let single = self.one_pattern(level)?;
            let joined = self.eat_word("and");
            if !joined {
                // Only a pattern without `and` and `not` is a name alone.
                return Ok(single.filter(|_| !negated && !several));
            }
            several = true;
        }
    }

    fn one_pattern(&mut self, level: u8) -> Bail<Option<usize>> {
        let start = self.pos;
        let next = start + 1;
        if self.at(b'[') {
            self.list_pattern()?;
            self.designation();
            return Ok(None);
        }
        if self.at(b'{') {
            self.properties()?;
            self.designation();
            return Ok(None);
        }
        if self.at(b'(') {
            return self.parenthesized_pattern(level);
        }
        if self.at(b'<') || self.at(b'>') {
            self.pos += 1;
            if self.tok(start).end == self.tok(next).start {
                self.eat(b'=');
            }
            self.binary(SHIFT)?;
            return Ok(None);
        }
        if self.at_word("_") && !self.punct(next, b'.') {
            self.pos += 1;
            return Ok(None);
        }
        if self.at_word("var") && self.punct(next, b'(') {
            self.pos += 1;
            self.designations()?;
            return Ok(None);
        }
        let typed = self.is_name(start)
            || self.is_word(start) && is_predefined(self.txt(start))
            || self.at_word("delegate") && self.punct(next, b'*');
        // `nameof(Row)` and `int.MaxValue` are values.
        if typed && !(self.at_word("nameof") && self.punct(next, b'(')) {
            let mark = self.mark();
            if let Ok(typed) = self.a_type(true)
                && self.typed_pattern(start, typed)?
            {
                return Ok(None);
            }
            self.back(&mark);
        }
        let shape = self.binary(level)?;
        let calls = (start..self.pos).any(|index| self.punct(index, b'('));
        if !calls
            && (start..self.pos).any(|index| self.glued(index, "..") || self.punct(index, b'?'))
        {
            // No constant.
            return Err(());
        }
        if let Shape::Member = shape {
            // `not Kind.Big`: the grammar can take the path for a type.
            self.lost(start, self.pos);
        }
        match shape {
            Shape::Name(index) => Ok(Some(index)),
            _ => Ok(None),
        }
    }

    /// What follows the type of a pattern; false where the type is a value after all.
    fn typed_pattern(&mut self, start: usize, typed: Typed) -> Bail<bool> {
        if self.designation() {
            if typed.base != Base::Var {
                self.emit_plain(typed);
            }
            return Ok(true);
        }
        let positional = self.at(b'(') && typed.base != Base::Predefined;
        if positional {
            self.positions()?;
            self.emit_plain(typed);
            // The grammar reads a call when all parts could be arguments.
            self.lost(start, self.pos);
        }
        let named = self.at(b'{');
        if named {
            self.properties()?;
        }
        if positional || named {
            self.designation();
            return Ok(true);
        }
        Ok(typed.certain && !self.at(b'.'))
    }

    /// The name behind a pattern.
    fn designation(&mut self) -> bool {
        let found = self.is_name(self.pos) && !self.connects(self.pos);
        self.pos += usize::from(found);
        found
    }

    /// `(Row row, > 1)`, and whether it holds more or less than one pattern without a label.
    fn positions(&mut self) -> Bail<bool> {
        self.expect(b'(')?;
        let mut count = 0;
        let mut labeled = false;
        let mut names = Vec::new();
        while !self.at(b')') {
            labeled |= self.subpattern_label()?;
            names.extend(self.pattern(0)?);
            count += 1;
            if !self.eat(b',') {
                break;
            }
            if self.at(b')') {
                return Err(());
            }
        }
        self.expect(b')')?;
        let positional = count != 1 || labeled;
        if positional {
            for name in names {
                self.value(Shape::Name(name));
            }
        }
        Ok(positional)
    }

    /// `(Row or null)`, `(1, var b) pair` or `(int)1`
    fn parenthesized_pattern(&mut self, level: u8) -> Bail<Option<usize>> {
        let mark = self.mark();
        let cast = {
            self.pos += 1;
            let typed = self.a_type(false).is_ok() && self.eat(b')');
            typed
                && (matches!(self.tok(self.pos).kind, Tok::Number | Tok::Str | Tok::Rune)
                    || self.at(b'-')
                    || self.is_word(self.pos)
                        && (matches!(self.txt(self.pos), "null" | "default" | "true" | "false")
                            || self.is_name(self.pos) && !self.connects(self.pos)))
        };
        self.back(&mark);
        if cast {
            self.binary(level)?;
            return Ok(None);
        }
        let positional = self.positions()?;
        if positional {
            // The grammar reads a tuple when all parts could be values.
            self.lost(mark.pos, self.pos);
        }
        let named = self.at(b'{');
        if named {
            self.properties()?;
        }
        let designated = self.designation();
        let goes_on = self
            .operator()
            .is_some_and(|(_, operator)| operator >= level);
        if goes_on && !positional && !named && !designated {
            // `case (A + 1) * 2:`
            self.back(&mark);
            self.binary(level)?;
        }
        Ok(None)
    }

    /// `Name:` or `Owner.Name:` in front of a pattern.
    fn subpattern_label(&mut self) -> Bail<bool> {
        let mut index = self.pos;
        while self.is_name(index) && self.punct(index + 1, b'.') {
            index += 2;
        }
        if !self.is_name(index) || !self.at_colon(index + 1) {
            return Ok(false);
        }
        if index > self.pos {
            self.postfix()?;
        }
        self.pos = index + 2;
        Ok(true)
    }

    /// `{ Length: > 0, Owner.Name: "a" }`
    fn properties(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        while !self.eat(b'}') {
            self.subpattern_label()?.then_some(()).ok_or(())?;
            self.pattern(0)?;
            if !self.eat(b',') {
                return self.expect(b'}');
            }
        }
        Ok(())
    }

    /// `[1, .., var last]`
    fn list_pattern(&mut self) -> Bail<()> {
        self.expect(b'[')?;
        while !self.eat(b']') {
            if self.eat_glued("..") {
                if !self.at(b',') && !self.at(b']') {
                    // The grammar knows no `.. var rest`.
                    super::beyond_grammar();
                    self.pattern(0)?;
                }
            } else {
                self.pattern(0)?;
            }
            if !self.eat(b',') {
                return self.expect(b']');
            }
        }
        Ok(())
    }

    /// The pattern behind `is`.
    fn tested_pattern(&mut self) -> Bail<()> {
        let start = self.pos;
        if let Some(index) = self.pattern(SHIFT)? {
            // The grammar takes the name for a constant that is no use of anything.
            self.emit(RefKind::Type, index, None, NO_ARITY);
            self.lost(index, index + 1);
        }
        if self.operator().is_some() {
            // For the grammar the last value of a pattern goes on: `x is (Row && a)`.
            let last = self.pos - 1;
            if self.punct(last, b')') {
                self.lost(start, self.pos + 3);
            } else if !self.punct(last.saturating_sub(1), b'.') {
                self.lost(last, self.pos);
            }
        }
        Ok(())
    }
}

/// Expressions.
impl<'a> Skim<'a> {
    fn expression(&mut self) -> Bail<Shape> {
        self.deeper(|skim| {
            let tight = std::mem::replace(&mut skim.tight, false);
            let shape = skim.whole_expression()?;
            skim.tight = tight;
            Ok(shape)
        })
    }

    fn whole_expression(&mut self) -> Bail<Shape> {
        if self.lambda_ahead() {
            return self.lambda();
        }
        if self.query_ahead() {
            return self.query_expression();
        }
        let left = self.conditional()?;
        let length = self.assignment(self.pos);
        if length == 0 {
            return Ok(left);
        }
        match left {
            Shape::Name(_) | Shape::Member | Shape::Place | Shape::Tuple => {}
            // `row?.name = value` is younger than the grammar.
            Shape::Reached => super::beyond_grammar(),
            _ => return Err(()),
        }
        self.pos += length;
        let right = self.expression()?;
        self.value(right);
        Ok(Shape::Effect)
    }

    /// Length of the assignment operator at `index`.
    fn assignment(&self, index: usize) -> usize {
        if self.at_equals(index) {
            return 1;
        }
        COMPOUND
            .iter()
            .find(|operator| self.glued(index, operator))
            .map_or(0, |operator| operator.len())
    }

    fn conditional(&mut self) -> Bail<Shape> {
        let shape = self.binary(0)?;
        if self.assignment(self.pos) > 0 || !self.eat(b'?') {
            return Ok(shape);
        }
        self.expression()?;
        self.expect(b':')?;
        self.expression()?;
        Ok(Shape::Other)
    }

    /// The binary operator here: its length and level.
    fn operator(&self) -> Option<(usize, u8)> {
        if self.tok(self.pos).kind != Tok::Punct
            || self.assignment(self.pos) > 0
            || self.glued(self.pos, "->")
        {
            return None;
        }
        BINARY
            .iter()
            .find(|(operator, _)| self.glued(self.pos, operator))
            .map(|(operator, level)| (operator.len(), *level))
    }

    /// Operands of binary operators are values. Which operators bind first matters only in front
    /// of `is` and `as`: `a && b is Row` tests `b` and reads `a`.
    fn binary(&mut self, level: u8) -> Bail<Shape> {
        let mut shape = self.operand()?;
        let mut before: Option<u8> = None;
        let mut single = true;
        loop {
            let tests = self.at_word("is");
            if (tests || self.at_word("as")) && level <= RELATION {
                if before.is_some_and(|before| before >= RELATION) {
                    self.value(shape);
                }
                self.pos += 1;
                if tests {
                    self.tested_pattern()?;
                } else {
                    let typed = self.a_type(true)?;
                    self.emit_plain(typed);
                }
                shape = Shape::Other;
                single = false;
                continue;
            }
            let found = self.operator().filter(|&(_, found)| found >= level);
            let Some((length, found)) = found else {
                if before.is_some() {
                    self.value(shape);
                }
                return Ok(if single { shape } else { Shape::Other });
            };
            self.value(shape);
            let product = self.at(b'*');
            let left = self.pos - 1;
            self.pos += length;
            before = Some(found);
            single = false;
            shape = self.bound(Self::operand)?;
            if product && let Shape::Name(right) = shape {
                // `f(row * size)`: a pointer for the grammar.
                self.lost(left, left + 1);
                self.lost(right, right + 1);
            }
        }
    }

    /// Reads an operand behind an operator that binds it.
    fn bound<T>(&mut self, read: fn(&mut Self) -> Bail<T>) -> Bail<T> {
        let tight = std::mem::replace(&mut self.tight, true);
        let result = read(self)?;
        self.tight = tight;
        Ok(result)
    }

    /// `a`, `a..b`, `a switch { .. }`, `a with { .. }`
    fn operand(&mut self) -> Bail<Shape> {
        let mut shape = if self.glued(self.pos, "..") {
            Shape::Other
        } else {
            self.unary()?
        };
        while self.eat_glued("..") {
            if self.value_ahead(self.pos) {
                self.bound(Self::unary)?;
            }
            shape = Shape::Other;
        }
        loop {
            let body = self.punct(self.pos + 1, b'{');
            if body && self.eat_word("switch") {
                self.arms()?;
            } else if body && self.eat_word("with") {
                self.pairs()?;
            } else {
                return Ok(shape);
            }
            shape = Shape::Other;
        }
    }

    /// `{ Row row when row.big => 1, _ => 2 }`
    fn arms(&mut self) -> Bail<()> {
        self.inside(|skim| {
            skim.expect(b'{')?;
            while !skim.eat(b'}') {
                skim.pattern(0)?;
                if skim.eat_word("when") {
                    skim.guarded(Self::expression)?;
                }
                skim.eat_glued("=>").then_some(()).ok_or(())?;
                skim.expression()?;
                if !skim.eat(b',') {
                    return skim.expect(b'}');
                }
            }
            Ok(())
        })
    }

    /// `{ Name = value, .. }` of `with`.
    fn pairs(&mut self) -> Bail<()> {
        self.inside(|skim| {
            skim.expect(b'{')?;
            while !skim.eat(b'}') {
                skim.name()?;
                skim.eat_equals().then_some(()).ok_or(())?;
                skim.expression()?;
                if !skim.eat(b',') {
                    return skim.expect(b'}');
                }
            }
            Ok(())
        })
    }

    fn unary(&mut self) -> Bail<Shape> {
        if self.condition_word(self.pos) == Some("if") {
            self.branches(false, |skim| skim.expression().map(|_| ()))?;
            return Ok(Shape::Other);
        }
        if self.eat_word("await") {
            self.deeper(|skim| skim.bound(Self::unary))?;
            return Ok(Shape::Effect);
        }
        if self.eat_word("throw") || self.eat_word("ref") {
            self.expression()?;
            return Ok(Shape::Other);
        }
        if self.at(b'(') && self.cast()? {
            return Ok(Shape::Other);
        }
        if self.eat_glued("++") || self.eat_glued("--") {
            self.deeper(|skim| skim.bound(Self::unary))?;
            return Ok(Shape::Effect);
        }
        let place = self.at(b'*');
        let signed = b"+-!~&^*".iter().any(|&sign| self.at(sign));
        if !signed {
            return self.postfix();
        }
        if self.assignment(self.pos) > 0 || self.glued(self.pos, "&&") || self.glued(self.pos, "!=")
        {
            return Err(());
        }
        self.pos += 1;
        self.deeper(|skim| skim.bound(Self::unary))?;
        Ok(if place { Shape::Place } else { Shape::Other })
    }

    /// `(Row)value`: a type in parentheses in front of an operand. In front of a sign that is
    /// also a binary operator only what cannot be a value is a type: `(int)-1`, `(count) - 1`.
    fn cast(&mut self) -> Bail<bool> {
        let mark = self.mark();
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let typed = match self.a_type(false) {
            Ok(typed) if self.pos == close => typed,
            _ => {
                self.back(&mark);
                return Ok(false);
            }
        };
        self.pos += 1;
        let next = self.pos;
        let follows = match self.tok(next).kind {
            Tok::Punct => {
                self.at(b'(') || self.at(b'~') || self.at(b'!') && !self.glued(next, "!=")
            }
            _ => self.value_ahead(next),
        };
        if !follows && !(typed.certain && self.value_ahead(next)) {
            self.back(&mark);
            return Ok(false);
        }
        self.emit_plain(typed);
        if self.lambda_ahead() {
            self.lambda()?;
        } else if self.query_ahead() {
            self.query_expression()?;
        } else {
            self.deeper(|skim| skim.bound(Self::unary))?;
        }
        Ok(true)
    }

    /// The grammar reads `(a) - b` as a cast of `-b`, and `(a)[b]` as one of a list. `open` is the
    /// parenthesis that the reader took for a value, `from` the first name it reads differently.
    fn shadowed_cast(&mut self, from: usize, open: usize) -> Bail<()> {
        let next = self.pos;
        let list = self.at(b'[');
        let sign = b"+-*&^".iter().any(|&byte| self.at(byte)) || self.glued(next, "..");
        if !list && !sign || self.assignment(next) > 0 || self.glued(next, "->") {
            return Ok(());
        }
        // For the grammar the brackets of an array type can hold sizes.
        let mut plain = open + 1;
        while self.is_name(plain) && self.punct(plain + 1, b'.') {
            plain += 2;
        }
        let mut behind = plain + 1;
        while self.punct(behind, b'[') {
            behind = self.matching(behind)? + 1;
        }
        let typed = self.is_name(plain) && self.punct(behind, b')');
        if typed {
            let end = if list {
                self.matching(next)? + 1
            } else {
                next + 3
            };
            self.lost(from, end);
        }
        Ok(())
    }

    fn postfix(&mut self) -> Bail<Shape> {
        let mark = self.mark();
        let start = self.pos;
        let mut shape = self.primary()?;
        // Whether the grammar takes what stands in front of the chain into its objects.
        let mut crossed = false;
        loop {
            let end = self.pos;
            if self.glued(end, "..") {
                return Ok(shape);
            }
            // The dot can stand in the next line.
            let reached =
                self.punct(end, b'?') && self.punct(end + 1, b'.') && !self.glued(end + 1, "..");
            let element = self.element_reached();
            if reached || element {
                if self.tight {
                    crossed = true;
                    if let Shape::Name(index) = shape {
                        self.lost(index, index + 1);
                    }
                }
                self.pos += 1;
            }
            if self.eat(b'.') || self.eat_glued("->") {
                let name = self.name()?;
                let generic = self.generic_behind()?;
                if self.at(b'(') {
                    if self.typed_lambda_ahead() {
                        self.back(&mark);
                        return self.typed_lambda();
                    }
                    let environment = self.txt(name) == "GetEnvironmentVariable"
                        && matches!(shape, Shape::Name(index) if self.txt(index) == "Environment");
                    if environment {
                        if reached {
                            super::beyond_grammar();
                        }
                        self.environment(start);
                    }
                    let arity = self.arguments(b'(', b')')?;
                    self.emit(RefKind::Call, name, Some(self.receiver(start, end)), arity);
                    if crossed {
                        self.lost(name, name + 1);
                    }
                    shape = Shape::Effect;
                    continue;
                }
                if generic {
                    shape = Shape::Other;
                    continue;
                }
                let object = self.slice(start, end);
                let named = match shape {
                    _ if reached => false,
                    Shape::Name(_) => object.starts_with(|ch: char| ch.is_ascii_uppercase()),
                    Shape::Member => capital_path(object),
                    _ => false,
                };
                if named {
                    self.emit(
                        RefKind::Value,
                        name,
                        Some(self.receiver(start, end)),
                        NO_ARITY,
                    );
                }
                shape = if reached {
                    Shape::Reached
                } else {
                    Shape::Member
                };
            } else if self.at(b'[') {
                self.arguments(b'[', b']')?;
                shape = if element {
                    Shape::Reached
                } else {
                    Shape::Place
                };
            } else if self.at(b'(') {
                if self.typed_lambda_ahead() {
                    self.back(&mark);
                    return self.typed_lambda();
                }
                self.arguments(b'(', b')')?;
                shape = Shape::Effect;
            } else if self.eat_glued("++") || self.eat_glued("--") {
                shape = Shape::Effect;
            } else if self.at(b'!') && !self.glued(end, "!=") {
                self.pos += 1;
                shape = Shape::Other;
            } else {
                return Ok(shape);
            }
        }
    }

    /// `row?[0]`, but `a ? [b] : c` chooses a list.
    fn element_reached(&self) -> bool {
        let spaced = self
            .pos
            .checked_sub(1)
            .is_some_and(|before| self.tok(before).end < self.tok(self.pos).start);
        self.glued(self.pos, "?[")
            && self
                .matching(self.pos + 1)
                .is_ok_and(|close| !(spaced && self.at_colon(close + 1)))
    }

    /// Reads `<int, Row>` behind a name when it can hold nothing else: what follows decides, as
    /// in the language.
    fn generic_behind(&mut self) -> Bail<bool> {
        if !self.at(b'<') || self.glued(self.pos, "<=") || self.glued(self.pos, "<<") {
            return Ok(false);
        }
        let mark = self.mark();
        let typed = self.type_arguments().is_ok();
        let end = self.pos;
        if typed && self.at(b'=') && self.tok(end - 1).end == self.tok(end).start {
            // `f(a < b, c>=(d))` compares twice, which the grammar reads in another way.
            super::beyond_grammar();
        }
        let follows = b"()]}:;,.?|^&[".iter().any(|&byte| self.punct(end, byte))
            || self.glued(end, "==")
            || self.glued(end, "!=")
            || end >= self.sig.len();
        if typed && follows {
            if self.at(b'(') {
                // `make<Row>(a) + b`: for the grammar two comparisons with a cast.
                let close = self.matching(end)?;
                self.pos = close + 1;
                self.shadowed_cast(mark.pos - 1, end)?;
                self.pos = end;
            }
            return Ok(true);
        }
        self.back(&mark);
        if typed {
            // `f(a < b, c > d)`: for the grammar a declaration.
            self.lost(mark.pos - 1, end + 1);
        }
        Ok(false)
    }

    /// `Environment.GetEnvironmentVariable("NAME")` whose object starts at `start`.
    fn environment(&mut self, start: usize) {
        let mut index = self.pos + 1;
        if self.is_name(index) && self.at_colon(index + 1) {
            index += 2;
        }
        let text = self.txt(index);
        let alone = self.punct(index + 1, b',') || self.punct(index + 1, b')');
        if alone
            && self.tok(index).kind == Tok::Str
            && text.starts_with('"')
            && !text.starts_with("\"\"\"")
        {
            self.envs.push(RawEnv {
                byte: self.byte_of(start),
                line: self.tok(start).line,
                name: engine::unquote(text).to_owned(),
            });
        }
    }

    /// The arguments between two brackets and their number.
    fn arguments(&mut self, open: u8, close: u8) -> Bail<u8> {
        self.expect(open)?;
        if self.at(close) {
            // `a[]` is no element.
            self.pos += 1;
            return if open == b'(' { Ok(0) } else { Err(()) };
        }
        self.inside(|skim| {
            let mut count = 0u8;
            loop {
                let shape = skim.argument(false)?;
                skim.value(shape);
                count = count.saturating_add(1).min(NO_ARITY - 1);
                if !skim.eat(b',') {
                    skim.expect(close)?;
                    return Ok(count);
                }
            }
        })
    }

    /// `value`, `name: value`, `out var row`; in a tuple also `var row`.
    fn argument(&mut self, tuple: bool) -> Bail<Shape> {
        if self.is_name(self.pos) && self.at_colon(self.pos + 1) {
            // The label is a value for the query.
            self.value(Shape::Name(self.pos));
            self.pos += 2;
        }
        let passed = self.eat_word("out") || self.eat_word("in") || self.eat_word("ref");
        if passed || tuple {
            let mark = self.mark();
            // `(Row row)` alone is no tuple.
            let listed = passed || self.punct(mark.pos - 1, b',');
            if self.a_type(false).is_ok()
                && self.is_name(self.pos)
                && (self.punct(self.pos + 1, b',') || listed && self.punct(self.pos + 1, b')'))
            {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            self.back(&mark);
        }
        self.expression()
    }

    /// `(value)` or `(a, name: b)`
    fn parenthesized(&mut self) -> Bail<Shape> {
        let open = self.pos;
        self.expect(b'(')?;
        let labeled = self.is_name(self.pos) && self.at_colon(self.pos + 1);
        let first = self.argument(true)?;
        if !self.at(b',') {
            self.expect(b')')?;
            if labeled {
                return Err(());
            }
            self.shadowed_cast(open, open)?;
            return Ok(match first {
                Shape::Name(_) | Shape::Member | Shape::Place => Shape::Place,
                _ => Shape::Other,
            });
        }
        self.value(first);
        while self.eat(b',') {
            let shape = self.argument(true)?;
            self.value(shape);
        }
        self.expect(b')')?;
        Ok(Shape::Tuple)
    }

    fn primary(&mut self) -> Bail<Shape> {
        let start = self.pos;
        match self.tok(start).kind {
            Tok::Number | Tok::Str | Tok::Rune => {
                self.note_text(start);
                self.pos += 1;
                return Ok(Shape::Other);
            }
            Tok::RawStr => return self.interpolation(),
            Tok::Word => {}
            _ if self.at(b'(') => return self.inside(Self::parenthesized),
            _ if self.at(b'[') => return self.collection(),
            _ => return Err(()),
        }
        let word = self.txt(start);
        if word == "async" || self.glued(start + 1, "::") && word != "global" {
            // A name for the language and a keyword for the grammar, or `alias::Name` as a value.
            super::beyond_grammar();
        }
        if is_predefined(word) {
            // `int.Parse(..)`, `int (a) => ..`
            self.pos += 1;
            if self.typed_lambda_ahead() {
                self.pos = start;
                return self.typed_lambda();
            }
            return self.at(b'.').then_some(Shape::Other).ok_or(());
        }
        match word {
            "this" => {
                self.pos += 1;
                return Ok(Shape::Place);
            }
            "base" => {
                self.pos += 1;
                return (self.at(b'.') || self.at(b'['))
                    .then_some(Shape::Other)
                    .ok_or(());
            }
            "true" | "false" | "null" => {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            "new" => {
                self.pos += 1;
                return self.creation();
            }
            "typeof" | "sizeof" | "default" => {
                self.pos += 1;
                if word == "default" && !self.at(b'(') {
                    return Ok(Shape::Other);
                }
                self.expect(b'(')?;
                let typed = self.a_type(false)?;
                if word == "typeof" {
                    self.emit_plain(typed);
                }
                self.expect(b')')?;
                return Ok(Shape::Other);
            }
            "checked" | "unchecked" => {
                self.pos += 1;
                self.head()?;
                return Ok(Shape::Other);
            }
            "stackalloc" => {
                self.pos += 1;
                if self.array_ahead(self.pos) {
                    self.pos = self.matching(self.pos)? + 1;
                    self.initializer_list()?;
                } else {
                    self.type_path_or_word()?;
                    self.sizes()?;
                }
                return Ok(Shape::Other);
            }
            "delegate" => return self.anonymous(),
            _ => {}
        }
        let name = self.name()?;
        if self.eat_glued("::") {
            self.name()?;
            self.generic_behind()?;
            return Ok(Shape::Other);
        }
        let generic = self.generic_behind()?;
        if !self.at(b'(') || self.typed_lambda_ahead() {
            // The caller reads a lambda with its result type from the start.
            return Ok(if generic {
                Shape::Other
            } else {
                Shape::Name(name)
            });
        }
        let arity = self.arguments(b'(', b')')?;
        self.emit(RefKind::Call, name, None, arity);
        Ok(if generic {
            Shape::Effect
        } else {
            Shape::Call(name)
        })
    }

    /// `$"a {b,5:N2} c"`
    fn interpolation(&mut self) -> Bail<Shape> {
        self.inside(|skim| {
            let start = skim.pos;
            while skim.tok(skim.pos).kind == Tok::RawStr {
                skim.pos += 1;
                skim.expression()?;
                if skim.eat(b',') {
                    skim.expression()?;
                }
            }
            (skim.tok(skim.pos).kind == Tok::Str)
                .then_some(())
                .ok_or(())?;
            skim.note_text(start);
            skim.pos += 1;
            Ok(Shape::Other)
        })
    }

    /// The grammar loses its place at `$""` and at a `$@"..."` text that ends with a quote. The
    /// text starts at `start` and ends with the current token.
    fn note_text(&self, start: usize) {
        let open = self.txt(start);
        let signs = open.trim_start_matches(['$', '@']);
        let signs = &open[..open.len() - signs.len()];
        let quoted = signs.contains('@') && self.txt(self.pos).ends_with("\"\"\"");
        if signs.contains('$') && (quoted || open == "$\"\"") {
            super::beyond_grammar();
        }
    }

    /// `[a, ..b]`: its elements are no values for the query.
    fn collection(&mut self) -> Bail<Shape> {
        self.inside(|skim| {
            skim.expect(b'[')?;
            while !skim.eat(b']') {
                skim.expression()?;
                if !skim.eat(b',') {
                    skim.expect(b']')?;
                    break;
                }
            }
            Ok(Shape::Other)
        })
    }

    /// `{ 1, 2 }`, `{ Name = value, Rows = { a, b }, [key] = value }`
    fn initializer_list(&mut self) -> Bail<()> {
        self.deeper(|skim| skim.inside(Self::initializers))
    }

    fn initializers(&mut self) -> Bail<()> {
        self.expect(b'{')?;
        while !self.eat(b'}') {
            let assigned = if self.at(b'[') {
                let close = self.matching(self.pos)?;
                self.at_equals(close + 1)
            } else {
                self.is_name(self.pos) && self.at_equals(self.pos + 1)
            };
            if self.at(b'{') {
                self.initializer_list()?;
            } else if assigned {
                if self.at(b'[') {
                    self.arguments(b'[', b']')?;
                } else {
                    self.pos += 1;
                }
                self.pos += 1;
                let shape = self.initializer()?;
                self.value(shape);
            } else {
                self.expression()?;
            }
            if !self.eat(b',') {
                return self.expect(b'}');
            }
        }
        Ok(())
    }

    /// What `new` makes.
    fn creation(&mut self) -> Bail<Shape> {
        if self.at(b'{') {
            return self.anonymous_object();
        }
        if self.array_ahead(self.pos) {
            self.pos = self.matching(self.pos)? + 1;
            self.initializer_list()?;
            return Ok(Shape::Other);
        }
        if self.at(b'(') {
            let close = self.matching(self.pos)?;
            if !self.punct(close + 1, b'[') {
                self.arguments(b'(', b')')?;
                if self.at(b'{') {
                    self.initializer_list()?;
                }
                return Ok(Shape::Other);
            }
            // `new (int, string)[2]`
            self.tuple_type()?;
            self.sizes()?;
            return Ok(Shape::Other);
        }
        let from = self.pos;
        let base = self.type_path_or_word()?;
        let nullable = self.eat(b'?');
        while self.eat(b'*') {}
        let end = self.pos;
        if self.at(b'[') {
            self.sizes()?;
            return Ok(Shape::Other);
        }
        let arity = if self.at(b'(') {
            self.arguments(b'(', b')')?
        } else {
            self.at(b'{').then_some(NO_ARITY).ok_or(())?
        };
        if self.at(b'{') {
            self.initializer_list()?;
        }
        match base {
            _ if nullable => {}
            Base::Plain(index) | Base::Generic(index, _) => {
                self.emit(RefKind::Call, index, None, arity);
            }
            Base::Qualified(index, object) => {
                let object = self.receiver(from, object);
                self.emit(RefKind::Call, index, Some(object), arity);
            }
            _ => {}
        }
        Ok(Shape::New(from, end))
    }

    /// The type behind `new` and `stackalloc` without its arrays.
    fn type_path_or_word(&mut self) -> Bail<Base> {
        if self.is_word(self.pos) && is_predefined(self.txt(self.pos)) {
            self.pos += 1;
            return Ok(Base::Predefined);
        }
        self.type_path()
    }

    /// `[size, size][] { .. }`: the sizes are no values for the query.
    fn sizes(&mut self) -> Bail<()> {
        self.at(b'[').then_some(()).ok_or(())?;
        while self.at(b'[') {
            if self.array_ahead(self.pos) {
                self.pos = self.matching(self.pos)? + 1;
                continue;
            }
            self.pos += 1;
            self.inside(Self::expressions)?;
            self.expect(b']')?;
        }
        if self.at(b'{') {
            self.initializer_list()?;
        }
        Ok(())
    }

    /// `{ row.name, Count = 1 }`
    fn anonymous_object(&mut self) -> Bail<Shape> {
        self.inside(|skim| {
            skim.expect(b'{')?;
            while !skim.eat(b'}') {
                if skim.is_name(skim.pos) && skim.at_equals(skim.pos + 1) {
                    skim.pos += 2;
                }
                skim.expression()?;
                if !skim.eat(b',') {
                    skim.expect(b'}')?;
                    break;
                }
            }
            Ok(Shape::Other)
        })
    }
}

/// Lambdas and queries.
impl<'a> Skim<'a> {
    /// `=>` stands behind the parentheses here, and in front of them the result type of a lambda.
    fn typed_lambda_ahead(&self) -> bool {
        !self.guard
            && self.at(b'(')
            && self
                .matching(self.pos)
                .is_ok_and(|close| self.glued(close + 1, "=>"))
    }

    /// `row =>`, `(a, b) =>`, `async`, `static` or `[Mark]` in front of one, or a `delegate` with
    /// such a word.
    fn lambda_ahead(&self) -> bool {
        if self.guard {
            return false;
        }
        let mut index = self.pos;
        while self.punct(index, b'[')
            && let Ok(close) = self.matching(index)
        {
            index = close + 1;
        }
        let marked = index > self.pos;
        let words = index;
        while (self.word_is(index, "static") || self.word_is(index, "async"))
            && (self.is_word(index + 1) || self.punct(index + 1, b'('))
        {
            index += 1;
        }
        let parameters = if self.punct(index, b'(') {
            self.matching(index)
                .is_ok_and(|close| self.glued(close + 1, "=>"))
        } else {
            self.is_name(index) && self.glued(index + 1, "=>")
        };
        parameters
            || self.word_is(words, "static")
            || index > words && self.word_is(index, "delegate")
            || marked && self.is_name(index) && !self.connects(index)
    }

    fn lambda(&mut self) -> Bail<Shape> {
        self.attributes()?;
        while (self.at_word("static") || self.at_word("async")) && !self.glued(self.pos + 1, "=>") {
            self.pos += 1;
        }
        if self.at_word("delegate") && !self.punct(self.pos + 1, b'*') {
            return self.anonymous();
        }
        if self.is_name(self.pos) && self.glued(self.pos + 1, "=>") {
            self.pos += 1;
            return self.lambda_body();
        }
        if !self.typed_lambda_ahead() {
            self.a_type(false)?;
        }
        self.parameters(Owner::Lambda)?;
        self.lambda_body()
    }

    /// `Row (a) => ..`
    fn typed_lambda(&mut self) -> Bail<Shape> {
        self.a_type(false)?;
        self.parameters(Owner::Lambda)?;
        self.lambda_body()
    }

    fn lambda_body(&mut self) -> Bail<Shape> {
        self.eat_glued("=>").then_some(()).ok_or(())?;
        if self.at(b'{') {
            self.deeper(|skim| skim.inside(Self::block))?;
        } else {
            self.expression()?;
        }
        Ok(Shape::Other)
    }

    /// `delegate (Row row) { .. }`
    fn anonymous(&mut self) -> Bail<Shape> {
        self.expect_word("delegate")?;
        if self.at(b'(') {
            self.parameters(Owner::Method)?;
        }
        self.deeper(|skim| skim.inside(Self::block))?;
        Ok(Shape::Other)
    }

    /// `from row in rows` or `from Row row in rows`
    fn query_ahead(&mut self) -> bool {
        if !self.at_word("from") {
            return false;
        }
        let mark = self.mark();
        self.pos += 1;
        let found = self.query_variable().is_ok();
        self.back(&mark);
        found
    }

    /// `row in` or `Row row in`
    fn query_variable(&mut self) -> Bail<()> {
        if !(self.is_name(self.pos) && self.word_is(self.pos + 1, "in")) {
            self.a_type(false)?;
        }
        self.name()?;
        self.expect_word("in")
    }

    fn query_expression(&mut self) -> Bail<Shape> {
        let before = std::mem::replace(&mut self.query, true);
        loop {
            let word = self.txt(self.pos);
            self.pos += 1;
            match word {
                "from" => {
                    self.query_variable()?;
                    self.expression()?;
                }
                "let" => {
                    self.name()?;
                    self.eat_equals().then_some(()).ok_or(())?;
                    self.expression()?;
                }
                "where" => {
                    self.expression()?;
                }
                "join" => {
                    self.query_variable()?;
                    self.expression()?;
                    self.expect_word("on")?;
                    self.expression()?;
                    self.expect_word("equals")?;
                    self.expression()?;
                    if self.eat_word("into") {
                        self.name()?;
                    }
                }
                "orderby" => loop {
                    self.expression()?;
                    if !self.eat_word("ascending") {
                        self.eat_word("descending");
                    }
                    if !self.eat(b',') {
                        break;
                    }
                },
                "select" | "group" => {
                    self.expression()?;
                    if word == "group" {
                        self.expect_word("by")?;
                        self.expression()?;
                    }
                    if !self.eat_word("into") {
                        break;
                    }
                    self.name()?;
                }
                _ => return Err(()),
            }
        }
        self.query = before;
        Ok(Shape::Other)
    }
}

/// The facts of the file.
impl<'a> Skim<'a> {
    /// Keeps the strongest reference of each place, like the engine.
    fn fold(&mut self) -> Vec<RawRef> {
        fn priority(kind: RefKind) -> u8 {
            match kind {
                RefKind::Inherit | RefKind::Implement => 3,
                RefKind::Call => 2,
                RefKind::Value => 0,
                _ => 1,
            }
        }
        let mut emitted = std::mem::take(&mut self.emitted);
        emitted.sort_by_key(|raw| raw.byte);
        let mut folded: Vec<RawRef> = Vec::with_capacity(emitted.len());
        for raw in emitted {
            match folded.last_mut() {
                Some(known) if known.byte == raw.byte => {
                    if priority(raw.kind) >= priority(known.kind) {
                        *known = raw;
                    }
                }
                _ => folded.push(raw),
            }
        }
        folded
    }

    fn line_at(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    /// Definition text up to its body, or up to the first brace or line break, on one line.
    fn signature(&self, def: &RawDef) -> String {
        let whole = self.text.get(def.start..def.end).unwrap_or_default();
        let raw = match def.body_start {
            Some(body) => self.text.get(def.start..body).unwrap_or_default(),
            None => engine::first_header(whole),
        };
        let raw = engine::without_comments(raw);
        let raw = engine::without_directives(&raw);
        let header = engine::tidy_brackets(&facts::normalize_space(&raw));
        let header = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        facts::clip(&engine::compact_types(header, &def.name, 160), 160)
    }

    fn assemble(mut self) -> Parsed {
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let context = FileContext {
            path: self.path,
            package: self.package.as_deref(),
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            let parent = stack.last().copied();
            stack.push(index);
            let of_type = parent.filter(|&parent| symbols[parent].kind().is_type());
            let kind = match def.kind {
                // A function in a lambda of a field.
                SymKind::Fn if of_type.is_some() => SymKind::Method,
                kind => kind,
            };
            let owner = of_type
                .filter(|_| kind == SymKind::Method)
                .map_or_else(String::new, |parent| symbols[parent].name.to_string());
            let text = self.text.get(def.start..def.end).unwrap_or_default();
            let inherited = parent.map_or(0, |parent| symbols[parent].flags & facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name: &def.name,
                text,
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|parent| (symbols[parent].kind(), symbols[parent].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            // The engine puts a delegate on the line of its name.
            let first = if kind == SymKind::Alias {
                def.name_byte
            } else {
                def.start
            };
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.as_str().into(),
                parent: parent.and_then(|parent| u32::try_from(parent).ok()),
                owner: owner.into(),
                line: self.line_at(first),
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.signature(def).into(),
                doc: def.doc.as_str().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let scope_of = |position: usize| -> Option<u32> {
            let after = ranges.partition_point(|&(start, _)| start <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                    return u32::try_from(candidate).ok();
                }
                candidate = symbols[candidate].parent? as usize;
            }
        };
        let declared_at: HashSet<usize> = defs.iter().map(|def| def.name_byte).collect();
        let functions: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        // `String()` calls a method of the class, `String` stays the type of the platform.
        let methods: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Method))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut refs: Vec<Ref> = self
            .fold()
            .into_iter()
            .filter(|raw| {
                let builtin = raw.qualifier.is_none() && (self.hooks.builtin)(&raw.name);
                !declared_at.contains(&raw.byte)
                    && (!builtin
                        || functions.contains(raw.name.as_str())
                        || raw.kind == RefKind::Call && methods.contains(raw.name.as_str()))
            })
            .map(|raw| Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope: scope_of(raw.byte),
                line: raw.line,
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
        let mut bindings: Vec<Binding> = Vec::with_capacity(self.bindings.len());
        for raw in std::mem::take(&mut self.bindings) {
            if raw.type_name.is_empty() {
                continue;
            }
            bindings.push(Binding {
                scope: scope_of(raw.position),
                name: raw.name.into(),
                type_name: raw.type_name.into(),
                line: raw.line,
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: raw.declared,
            });
        }
        for (position, type_name) in std::mem::take(&mut self.returns) {
            let Some(scope) = scope_of(position) else {
                continue;
            };
            bindings.push(Binding {
                scope: Some(scope),
                name: String::new().into(),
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
            // A constant is a definition of its own, so its field belongs to what is around it.
            let mut owner = scope_of(field.position);
            while let Some(scope) = owner
                && !symbols[scope as usize].kind().is_type()
            {
                owner = symbols[scope as usize].parent;
            }
            let Some(owner) = owner else { continue };
            let name = FieldName::Text(field.name);
            match fields.iter_mut().rev().find(|group| group.owner == owner) {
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
            .filter(|env| !env.name.is_empty())
            .map(|env| EnvRead {
                name: env.name,
                scope: scope_of(env.byte),
                line: env.line,
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        engine::mark_local_exports(&imports, &mut symbols);
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                package: self.package,
                symbols,
                imports,
                refs,
                bindings,
                fields,
                envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-csharp"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle, mirroring the dispatch for a C# file: grammar pack plus the
    /// SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::CSharp, path, Some(source))
                .expect("C# pack");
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
            crate::extract::lang::lookup_for_source(FileType::CSharp, path, Some(source))
                .expect("C# pack");
        super::extract(path, source, false, true, &pack.hooks)
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = reader_parsed(path, source) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    /// One text per area. The mutation test grows with the square of their length.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        (
            "types.cs",
            "// License.\nusing System.Text;\nusing Rows = A.B<Row>;\nglobal using static A.B;\n[assembly: Mark(typeof(Row))]\n\n/// <summary>Holds rows.</summary>\nnamespace Shop.Core;\n\npublic abstract class Store<T, in U>(Row seed) : Base(seed), IStore<T>, X.IPart where T : class, new() where U : notnull;\nreadonly ref struct Span { }\ninternal interface IRow : IBase<Row> { void Run(); int Id { get; } }\n[Flags] public enum Kind : byte { None, /* one */ One = Seed, [Old] Two = 1 << 2, }\npublic delegate Row Make<T>(Row row) where T : Row;\n",
        ),
        (
            "members.cs",
            "class C : B {\n  public const int A = Max, D = 2; // both\n  // Shared.\n  public static readonly Row Empty = Seed;\n  private Row? _row; List<Row> a, b = c; fixed int buf[N];\n  static C() { }\n  /// Makes it.\n  [Fact] public C(Row a) : base(a, 1) { _row = a; }\n  ~C() => Free();\n  public Row this[int i, Row r] => rows[i];\n  public event Handler<Row> Done, Gone;\n  event Row Src.Done { add { On(value); } remove { } }\n  public static C operator +(C a, C b) => a;\n  public static implicit operator Row(C c) => c._row;\n  int X.IRow.Id { get; private set; } = Next;\n  Row IRow<Row>.Load<T>(ref Row a, params Row[] b) where T : Row { return a; }\n}\n",
        ),
        (
            "generics.cs",
            "class C {\n  Dictionary<string, List<Row>> map = new Dictionary<string, List<Row>>();\n  A.B<Row>.Part part; Row[] rows; (int, Row b) pair; int?[] n; global::A.B g;\n  void F() {\n    Load<Row>(a); x.Load<A.B>(b).Next<Row, int>(); Box<Row>.Make();\n    var ok = a < b && c > d; bool z = i < Row.Max;\n    F(G<A, B>(7), a < b); Row<int> r = null; var q = Get<Row[]>;\n  }\n  async Task<Row> G() => await Load<Row>();\n}\n",
        ),
        (
            "patterns.cs",
            "class C {\n  int F(object o) {\n    if (o is Row row && row.Id > Max) { }\n    if (o is null || o is not A.B b) { }\n    if (o is { Id: > 0 and < 9, Owner.Name: \"x\" } r) { }\n    switch (o) { case Row a when a.Ok: case 1: Run(a); break; case Kind.One or Kind.Two: break; case int[] b: default: return b; }\n    return o switch { Row { Id: 1 } => One, string s when s.Any(c => c) => a + b, [1, .., var e] => 2, var (h, i) => 3, <= 5 => 4, _ => throw new Bad() };\n  }\n}\n",
        ),
        (
            "queries.cs",
            "var q = from Row r in rows join s in t on r.Id equals s.Id into u where r.Id > min let k = r.Name orderby k, r.Id descending group r by k into g select new { g.Key, N = g.Count() };\nvar w = from a in b from c in Load(a) select Make(a, c);\n",
        ),
        (
            "lambdas.cs",
            "class C {\n  Func<int, int> f = x => x + 1;\n  void F() {\n    a.Do(b => c, (d, e) => { return d; }); g = static (int i, Row r) => r.Id;\n    h = async () => await k.Go(); p = delegate (Row r) { return r; }; q = delegate { };\n    b.Click += Save; b.Click += (_, e) => Run(e); m = [Mark] (n) => n; o = Row (t) => t;\n    int Local(Row r) => r.Id; static void L2<T>() where T : Row { }\n  }\n}\n",
        ),
        (
            "async.cs",
            "class C {\n  async Task F() {\n    await foreach (var x in y) Use(x);\n    await using var s = new Stream(p); using (var t = Open()) { } using var u = v;\n    try { await Go(x); } catch (Bad e) when (e.Id == Max) { throw; } finally { End(); }\n    foreach (Row r in rows) { yield return r; } foreach (var (k, v) in map) continue;\n    for (int i = 0, n = Max; i < n; i++) { } do { i--; } while (i > 0); lock (gate) { goto done; } done: Stop();\n    checked { a = b; } unsafe { fixed (byte* p = q) { *p = r; p->Run(); } }\n  }\n}\n",
        ),
        (
            "records.cs",
            "/** A point. */\npublic record Point(int X, [property: Mark] Row Y = null) : IRow { public int Z => X; }\nrecord struct Pair<T>(T A, T B);\nrecord class Empty;\nclass D { Point p = new(1, r) { Z = z }; Point q = p with { X = 2 }; }\n",
        ),
        (
            "top.cs",
            "using System;\nConsole.WriteLine(args.Length);\nvar app = new App(args) { Name = name, Rows = { a, b }, [key] = val };\nvar home = Environment.GetEnvironmentVariable(\"HOME\");\nvar made = Make(); (int a, var b) = Two(); var (c, d) = e; (x, y) = (y, x);\nRow r = Load(id: 5, out var o, ref p), t;\napp.Run();\n// Local.\nint Add(int l, int m) { return l; }\n[Mark] static void M() { }\nclass P { }\n",
        ),
        (
            "conditions.cs",
            "class C {\n#if NET && !OLD || (A == B)\n  void F() { }\n#elif X\n  void G() { }\n#else\n  int h;\n#endif\n#if A\n  [Old]\n#endif\n  void I() {\n#if DEBUG\n    Log(x);\n#endif\n#pragma warning disable CS1 // why\n    Run();\n  }\n#region Rest\n  /// Doc.\n  void J() { }\n#endregion\n}\nenum E { A,\n#if A\n  B\n#endif\n}\n",
        ),
        (
            "cut.cs",
            "class C\n#if A\n  : B\n#else\n  : D\n#endif\n{\n  void F() {\n    if (a) { Run(); }\n#if A\n    else { G(); }\n#endif\n  }\n}\n",
        ),
        (
            "strings.cs",
            "class C {\n  string a = $\"a {b} {c.D(e):N2} {f,-5}\", g = @\"C:\\\"\"x\", h = $@\"\\{i}\"\"z\", j = \"\"\"a \"b\" c\"\"\";\n  string k = $\"\"\"\n    {l[0]} \"\n    \"\"\", m = $$\"\"\"{n} {{o.P()}}\"\"\", q = \"SELECT id FROM rows WHERE id = 1\";\n  char r = '\\'', s = '\"'; double t = 1_0.5e-3 + .5f + 0xFFul; var u = \"x\"u8;\n}\n",
        ),
        (
            "values.cs",
            "class C {\n  void F() {\n    x = a ? b : c; y = a ?? b ?? new Row(); z = (Row)a; w = (int)-b; v = (a + b) * c; u = a as Row ?? d;\n    t = Row.Name; s = A.B.Row.Kind; r = a?.B?.C(d); q = a[b, ^1]; p = a[1..n]; o = [a, ..b]; n = -a + !b;\n    m = new[] { a, b }; l = new Row[n]; k = new int[,] { { 1 } }; j = stackalloc int[n]; i = nameof(Row);\n    h ??= g; f >>= 2; e = a! + b!.C(); c.D().E(F); this.G = H; base.I(J); d = default(Row); sizeof(int).ToString();\n    a.b++; --c; B = typeof(Row<,>); (a, b).Go(); int? K = L; ref Row M = ref N;\n  }\n}\n",
        ),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            for source in [(*source).to_owned(), format!("\u{feff}{source}")] {
                if !check(path, source.as_bytes())? {
                    return Err(format!("given up:\n{source}"));
                }
                let lines = source.replace('\n', "\r\n");
                if !check(path, lines.as_bytes())? {
                    return Err(format!("given up with CRLF:\n{source}"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.?:#$@", check)
    }

    /// References as `name kind`, with `<qualifier>` where one stands in front.
    fn references(source: &str) -> Vec<String> {
        let parsed = reader_parsed("x.cs", source.as_bytes()).expect("a readable file");
        let mut refs = parsed.facts.refs;
        refs.sort_by_key(|reference| reference.byte);
        refs.iter()
            .map(|reference| {
                let qualifier = reference.qualifier.as_ref();
                let object = qualifier.map_or_else(String::new, |object| format!("<{object}>"));
                format!("{} {:?}{object}", reference.name, reference.kind)
            })
            .collect()
    }

    /// Where the grammar misreads the language, the language counts.
    #[test]
    fn the_language_wins_over_the_grammar() {
        let cases: &[(&str, &[&str])] = &[
            ("x = a && b?.C();", &["a Value", "C Call<b>"]),
            ("x = !a?.B();", &["B Call<a>"]),
            ("x = (a) - b;", &["b Value"]),
            ("x = (a) && b;", &["b Value"]),
            ("x = (a)[b];", &["b Value"]),
            ("x = (Row)b;", &["Row Type"]),
            ("x = o is Row;", &["Row Type"]),
            ("x = o is Row && b is Part;", &["Row Type", "Part Type"]),
            ("x = o is not Row && b;", &["b Value"]),
            (
                "x = o is Row(1, Max) && b;",
                &["Row Type", "Max Value", "b Value"],
            ),
            (
                "x = make<Row>(a) + b;",
                &["make Call", "Row Type", "a Value", "b Value"],
            ),
            (
                "f(a < b, c > d);",
                &["f Call", "a Value", "b Value", "c Value", "d Value"],
            ),
            (
                "record A(int x) : B(x), IRow;",
                &["B Inherit", "x Value", "IRow Implement"],
            ),
            ("x = (out Row a) => a;", &["Row Type"]),
            ("a?.b = c;", &["c Value"]),
            ("x = $\"\"; y = $@\"{a}\"\"\"; Run();", &["Run Call"]),
        ];
        for (source, expected) in cases {
            assert_eq!(references(source), *expected, "{source}");
        }
    }

    /// Forms that are younger than the grammar.
    #[test]
    fn new_forms_are_read() {
        let source = "static class E {\n  extension(string text) {\n    public int Size() => text.Length;\n  }\n}\nclass C<T> where T : allows ref struct {\n  public void operator +=(int a) { }\n  bool F(int[] o) => o is [1, .. var rest];\n  int G() => 1;\n}\n";
        let parsed = reader_parsed("x.cs", source.as_bytes()).expect("a readable file");
        let symbols: Vec<String> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| format!("{}.{}", symbol.owner, symbol.name))
            .collect();
        assert_eq!(symbols, [".E", "E.Size", ".C", "C.F", "C.G"]);
    }

    #[test]
    fn invalid_files_are_given_up() {
        for source in [
            "class C { void F() { a b c; } }",
            "class C { void F() { x = ; } }",
            "class C { void F() { a.b; } }",
            "class C { int }",
            "class C {",
            "x = \"open;\n",
            "x = (Row row);",
            "#if A\nclass C {\n#endif\n",
            "#unknown\nclass C { }",
        ] {
            assert!(
                reader_parsed("x.cs", source.as_bytes()).is_none(),
                "{source}"
            );
        }
    }

    /// Public C# projects of the frozen corpus: MediatR and eShopOnWeb.
    const ROOTS: [&str; 2] = [
        ".cache/corpus-snapshots/1ad9cfc36a031755042786604a021f6eea09c7bd60945490ce698843bd2f3570",
        ".cache/corpus-snapshots/0d64e8cdcb84215b7192d39cc885083b39278afc5d140e976a68fad14161f817",
    ];

    fn corpus_files() -> Vec<PathBuf> {
        fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for path in entries.flatten().map(|entry| entry.path()) {
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|extension| extension == "cs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        for root in ROOTS {
            collect(Path::new(root), &mut files);
        }
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_files();
        if files.is_empty() {
            return Err("no C# corpus files".to_owned());
        }
        let mut identical = 0usize;
        for path in files.iter().take(limit) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            match check(&display, &source) {
                Ok(true) => identical += 1,
                Ok(false) => return Err(format!("given up: {display}")),
                Err(diff) => return Err(format!("{display}: {diff}")),
            }
        }
        eprintln!("corpus identical={identical}");
        Ok(())
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        corpus_matches(48)
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("cs", check);
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        corpus_matches(usize::MAX)
    }
}
