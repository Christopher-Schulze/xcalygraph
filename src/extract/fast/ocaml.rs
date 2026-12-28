//! OCaml reader: recursive descent over the tokens of `ocaml_tokens`, with the facts of the
//! tree-sitter engine (`queries/ocaml.scm`, `queries/ocaml_interface.scm`, the reads of
//! `tree_reads` and the names of `ocaml_scopes`), or `None` for the engine. It reads OCaml 4 and 5;
//! the extensions of Jane Street (`local_`, `#(..)`, kinds) stay with the engine. The differential
//! oracle in this file proves parity.

use super::lexer::{Tok, Token};
use super::ocaml_tokens::{self, Stream};
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind,
    Symbol,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use crate::extract::ocaml_scopes::{self, Place, Step};
use smallvec::SmallVec;

type Bail<T> = Result<T, ()>;

/// Extracts OCaml facts without a syntax tree, or returns `None` for the engine path.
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
    let toks = ocaml_tokens::tokens(text);
    if let Some(bad) = toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let code = ocaml_tokens::stream(text, &toks)?;
    let interface = path.ends_with(".mli");
    if interface && text.starts_with("#!") {
        super::beyond_grammar();
    }
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks: &toks,
        code: &code,
        pos: 0,
        next_attribute: 0,
        last: 0,
        interface,
        walked: true,
        failed: false,
        defs: Vec::new(),
        refs: Vec::new(),
        notes: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        steps: Vec::new(),
        parts: Vec::new(),
        closed_attributes: FastMap::default(),
        depth: 0,
    };
    if skim.parse_file().is_err() {
        super::given_up(skim.tok(skim.pos).map_or(u32::MAX, |token| token.start));
        return None;
    }
    let steps = std::mem::take(&mut skim.steps);
    let parts = std::mem::take(&mut skim.parts);
    let notes = std::mem::take(&mut skim.notes);
    let mut parsed = skim.assemble();
    crate::extract::declared_names::add(FileType::OCaml, source, &parsed.spans, &mut parsed.facts);
    let mut reader = Reader::new(&parsed.spans, &parsed.facts);
    for (known, token) in notes {
        let word = &text[token.start as usize..token.end as usize];
        if !reader.matters(word) {
            continue;
        }
        match known {
            Known::Read => reader.note(Role::Read, token.start, word, token.line),
            Known::Declared => reader.note(Role::Declared, token.start, word, token.line),
            Known::Member(owner) => {
                reader.member(owner, word, token.start, token.line);
            }
        }
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
    ocaml_scopes::bind(text, &mut parsed, steps, &parts);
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
    /// The line of the name where the engine takes that one.
    line: Option<u32>,
    /// The line that it starts on.
    row: u32,
    /// Where the body starts that the signature leaves out.
    body: Option<usize>,
    /// The token in front of which the comments stand that describe it.
    above: usize,
    /// It stands behind `and`.
    further: bool,
}

struct RawRef<'a> {
    kind: RefKind,
    name: &'a str,
    qualifier: Option<&'a str>,
    byte: usize,
    line: u32,
}

/// The part that a name plays, for the reads of constants.
enum Known<'a> {
    Read,
    Declared,
    Member(&'a str),
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy)]
enum Form<'a> {
    Value(Value<'a>),
    /// The token of a text.
    Text(usize),
    /// `fun .. -> ..`, `function ..`
    Function,
    /// `row.name`, `rows.(1)`: what `<-` can set.
    Element,
    /// `~x`, `~x:y`: a part of a tuple.
    Labelled,
    Other,
}

/// A name with the modules in front of it.
#[derive(Clone, Copy)]
struct Value<'a> {
    /// The token of the name; none for `( + )`.
    name: Option<usize>,
    path: Option<&'a str>,
    /// Its step, if its use counts.
    step: Option<usize>,
}

/// What a pattern is, as far as a definition needs to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// The token of a name.
    Name(usize),
    /// `( + )`: the token of the operator.
    Operator(usize),
    /// `a, b`: the last part that is a name.
    Tuple(Option<usize>),
    /// `(a, b)`
    Enclosed(Option<usize>),
    /// `Some`, which takes a pattern behind it.
    Constructor,
    /// `~x`, `~x:y`: a part of a tuple.
    Labelled,
    Other,
}

/// What a pattern binds: the text and the place of each name.
type Names<'a> = SmallVec<[(&'a str, usize); 2]>;

/// One binding of `let a = 1 and b = 2`.
struct Binding<'a> {
    start: usize,
    end: usize,
    /// Its first token.
    token: usize,
    shape: Shape,
    /// `let f x = ..`, `let f = fun x -> ..`
    function: bool,
    body: Option<usize>,
    names: Names<'a>,
}

/// `let rec a = .. and b = ..`
struct Bindings<'a> {
    recursive: bool,
    list: Vec<Binding<'a>>,
}

/// Where items stand.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    /// In a file or `struct .. end`, and whether other files can name them.
    Module(bool),
    /// In an attribute or an extension.
    Payload,
}

/// A module expression.
struct Module<'a> {
    /// The path of a module that has one: `Fmt`, `Make (Int)`, `(M : S)`.
    path: Option<&'a str>,
    /// Nothing but the path is written.
    plain: bool,
    /// `struct .. end`, also in brackets.
    structure: bool,
    /// The definition that is the only item of `struct .. end`.
    alone: Option<usize>,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    /// The tokens that are read now: those of the file or of an attribute.
    code: &'a Stream,
    pos: usize,
    next_attribute: usize,
    /// The token that was read last.
    last: usize,
    interface: bool,
    /// What is read holds uses of values. Types, patterns and attributes hold none.
    walked: bool,
    /// An attribute could not be read.
    failed: bool,
    defs: Vec<RawDef<'a>>,
    refs: Vec<RawRef<'a>>,
    notes: Vec<(Known<'a>, Token)>,
    imports: Vec<Import>,
    /// Name of a variable of the environment and the call that reads it.
    envs: Vec<(&'a str, usize)>,
    /// What binds and uses names, in the order of the scopes.
    steps: Vec<Step<'a>>,
    /// Start of each definition of several names and the end of the first.
    parts: Vec<(usize, usize)>,
    /// The last tokens of attributes with their first ones.
    closed_attributes: FastMap<usize, usize>,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "and"
            | "as"
            | "asr"
            | "assert"
            | "begin"
            | "class"
            | "constraint"
            | "do"
            | "done"
            | "downto"
            | "else"
            | "end"
            | "exception"
            | "external"
            | "false"
            | "for"
            | "fun"
            | "function"
            | "functor"
            | "if"
            | "in"
            | "include"
            | "inherit"
            | "initializer"
            | "land"
            | "lazy"
            | "let"
            | "lor"
            | "lsl"
            | "lsr"
            | "lxor"
            | "match"
            | "method"
            | "mod"
            | "module"
            | "mutable"
            | "new"
            | "nonrec"
            | "object"
            | "of"
            | "open"
            | "or"
            | "private"
            | "rec"
            | "sig"
            | "struct"
            | "then"
            | "to"
            | "true"
            | "try"
            | "type"
            | "val"
            | "virtual"
            | "when"
            | "while"
            | "with"
    )
}

/// How tightly an infix operator binds and whether it groups to the right.
fn infix(sign: &str, word: bool) -> Option<(u8, bool)> {
    if word {
        return match sign {
            "lsl" | "lsr" | "asr" => Some((9, true)),
            "mod" | "land" | "lor" | "lxor" => Some((8, false)),
            "or" => Some((2, true)),
            _ => None,
        };
    }
    let next = sign.as_bytes().get(1).copied().unwrap_or(0);
    match sign.as_bytes().first()? {
        _ if matches!(sign, "->" | "<-" | "|" | "|]" | ">]" | ">}") => None,
        b'*' if next == b'*' => Some((9, true)),
        b'*' | b'/' | b'%' => Some((8, false)),
        b'+' | b'-' => Some((7, false)),
        b':' if sign == "::" => Some((6, true)),
        b'@' | b'^' => Some((5, true)),
        b'&' if sign == "&" || sign == "&&" => Some((3, true)),
        b'|' if sign == "||" => Some((2, true)),
        b'=' | b'<' | b'>' | b'|' | b'&' | b'$' => Some((4, false)),
        b'!' if sign == "!=" => Some((4, false)),
        b',' => Some((1, true)),
        b':' if sign == ":=" => Some((0, true)),
        _ => None,
    }
}

/// `!`, `!!`, `~-`, `?!`
fn is_prefix(sign: &str) -> bool {
    sign.starts_with('!') && sign != "!=" || sign.len() > 1 && sign.starts_with(['~', '?'])
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.code.sig.get(index).map(|&token| &self.toks[token])
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index).map_or("", |token| self.slice(token))
    }

    fn slice(&self, token: &Token) -> &'a str {
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    /// The text of a token by its place in the list of all.
    fn word(&self, token: usize) -> &'a str {
        self.toks.get(token).map_or("", |token| self.slice(token))
    }

    fn byte_of(&self, token: usize) -> usize {
        self.toks
            .get(token)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    /// The token at the current place in the list of all.
    fn here(&self) -> usize {
        self.code
            .sig
            .get(self.pos)
            .copied()
            .unwrap_or(self.toks.len())
    }

    /// The end of what was read last.
    fn end(&self) -> usize {
        self.toks
            .get(self.last)
            .map_or(self.text.len(), |token| token.end as usize)
    }

    fn sign_is(&self, index: usize, sign: &str) -> bool {
        self.kind(index) == Some(Tok::Punct) && self.text_of(index) == sign
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.kind(index) == Some(Tok::Word) && self.text_of(index) == word
    }

    fn at(&self, sign: &str) -> bool {
        self.sign_is(self.pos, sign)
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    /// Reads the current token. The attributes in front of it belong to what it stands in.
    fn step(&mut self) -> usize {
        self.attributes();
        self.last = self.here();
        self.pos += 1;
        self.last
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.at(sign);
        if found {
            self.step();
        }
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        if found {
            self.step();
        }
        found
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    fn expect_word(&mut self, word: &str) -> Bail<()> {
        self.eat_word(word).then_some(()).ok_or(())
    }

    /// `row`, `_row`; `_` alone is no name.
    fn is_lower(&self, index: usize) -> bool {
        let word = self.text_of(index);
        self.kind(index) == Some(Tok::Word)
            && word != "_"
            && (word.starts_with(|ch: char| ch.is_lowercase() || matches!(ch, '_' | '\\')))
            && !is_keyword(word)
    }

    /// `Row`
    fn is_upper(&self, index: usize) -> bool {
        self.kind(index) == Some(Tok::Word) && self.text_of(index).starts_with(char::is_uppercase)
    }

    fn lower(&mut self) -> Bail<usize> {
        self.is_lower(self.pos).then_some(()).ok_or(())?;
        Ok(self.step())
    }

    fn upper(&mut self) -> Bail<usize> {
        self.is_upper(self.pos).then_some(()).ok_or(())?;
        Ok(self.step())
    }

    /// Two tokens without a gap between them: `~label:value`.
    fn touches(&self, index: usize) -> bool {
        let end = self.tok(index).map(|token| token.end);
        end.is_some() && end == self.tok(index + 1).map(|token| token.start)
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

    /// Reads what holds no uses of values.
    fn unwalked<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let walked = std::mem::replace(&mut self.walked, false);
        let result = read(self);
        self.walked = walked;
        result
    }

    /// Reads the attributes in front of the current token.
    fn attributes(&mut self) {
        while let Some(attribute) = self.code.attributes.get(self.next_attribute) {
            if attribute.before > self.pos {
                return;
            }
            let (code, pos, last) = (self.code, self.pos, self.last);
            let next = self.next_attribute + 1;
            self.code = &attribute.inside;
            self.pos = 0;
            self.next_attribute = 0;
            self.failed |= self
                .unwalked(|skim| {
                    skim.payload()?;
                    skim.attributes();
                    (skim.pos == skim.code.sig.len()).then_some(()).ok_or(())
                })
                .is_err();
            self.code = code;
            self.pos = pos;
            self.last = last;
            self.next_attribute = next;
            self.closed_attributes
                .insert(attribute.close, attribute.open);
        }
    }

    fn act(&mut self, step: Step<'a>) {
        if self.walked {
            self.steps.push(step);
        }
    }

    fn note(&mut self, known: Known<'a>, token: usize) {
        if let Some(&token) = self.toks.get(token) {
            self.notes.push((known, token));
        }
    }

    fn refer(&mut self, kind: RefKind, token: usize, qualifier: Option<&'a str>) {
        self.refs.push(RawRef {
            kind,
            name: self.word(token),
            qualifier,
            byte: self.byte_of(token),
            line: self.toks.get(token).map_or(0, |token| token.line),
        });
    }
}

// ---- attributes and extensions ----

impl<'a> Skim<'a> {
    /// `deriving show`, `default 5`, `test : int`, `map? Some x when x > 0`: a name and what is
    /// behind it.
    fn payload(&mut self) -> Bail<()> {
        self.annotation_name()?;
        self.act(Step::Enter);
        if self.eat(":") {
            if !self.closes() {
                if self.starts_signature() {
                    self.signature(Level::Payload)?;
                } else {
                    self.a_type()?;
                }
            }
        } else if self.eat("?") {
            self.pattern()?;
            if self.eat_word("when") {
                self.sequence()?;
            }
        } else {
            self.structure(Level::Payload)?;
        }
        self.act(Step::Leave);
        Ok(())
    }

    /// `ocaml.warning`; every word may stand there.
    fn annotation_name(&mut self) -> Bail<()> {
        loop {
            (self.kind(self.pos) == Some(Tok::Word))
                .then_some(())
                .ok_or(())?;
            self.step();
            if !self.eat(".") {
                return Ok(());
            }
        }
    }

    /// `%lwt` behind a word of the language.
    fn extended(&mut self) -> Bail<bool> {
        if !self.eat("%") {
            return Ok(false);
        }
        self.annotation_name()?;
        Ok(true)
    }

    /// `[%name payload]`, or `{%name|text|}`, which is one token.
    fn extension(&mut self) -> Bail<()> {
        if self.kind(self.pos) == Some(Tok::RawStr) {
            self.step();
            return Ok(());
        }
        self.step();
        self.deeper(Self::payload)?;
        self.expect("]")
    }

    fn at_extension(&self) -> bool {
        self.at("[%") || self.at_quoted("{%") && !self.at_quoted("{%%")
    }

    fn at_quoted(&self, open: &str) -> bool {
        self.kind(self.pos) == Some(Tok::RawStr) && self.text_of(self.pos).starts_with(open)
    }

    /// `[@@name payload]` behind an item.
    fn item_attributes(&mut self) -> Bail<()> {
        while self.eat("[@@") {
            self.unwalked(|skim| skim.deeper(Self::payload))?;
            self.expect("]")?;
        }
        Ok(())
    }

    /// `[@@@name payload]`, `[%%name payload]`, `{%%name|text|}` as an item; false for another one.
    fn loose_item(&mut self) -> Bail<bool> {
        if self.at("[@@@") {
            let open = self.step();
            self.unwalked(|skim| skim.deeper(Self::payload))?;
            self.expect("]")?;
            self.closed_attributes.insert(self.last, open);
            return Ok(true);
        }
        if self.at_quoted("{%%") || self.at("[%%") {
            self.extension()?;
            self.item_attributes()?;
            return Ok(true);
        }
        Ok(false)
    }
}

// ---- items ----

impl<'a> Skim<'a> {
    fn parse_file(&mut self) -> Bail<()> {
        if self.interface {
            self.signature(Level::Module(true))?;
        } else {
            self.structure(Level::Module(true))?;
        }
        self.attributes();
        let done = self.pos == self.code.sig.len() && !self.failed;
        done.then_some(()).ok_or(())
    }

    /// Items end at `end`, at the bracket of an extension or with the tokens.
    fn closes(&self) -> bool {
        self.pos >= self.code.sig.len() || self.at_word("end") || self.at("]")
    }

    /// The items of a structure. Returns the definition that is the only one, without a comment
    /// beside it.
    fn structure(&mut self, level: Level) -> Bail<Option<usize>> {
        let tight = self.here() == self.last + 1;
        let (mut count, mut alone) = (0, None);
        // An expression stands first or behind `;;`.
        let mut free = true;
        while !self.closes() {
            if self.eat(";;") {
                free = true;
                continue;
            }
            alone = self.deeper(|skim| skim.item(level, free))?;
            free = false;
            count += 1;
        }
        Ok(alone.filter(|_| tight && count == 1 && self.here() == self.last + 1))
    }

    fn signature(&mut self, level: Level) -> Bail<Option<usize>> {
        let tight = self.here() == self.last + 1;
        let (mut count, mut alone) = (0, None);
        while !self.closes() {
            if self.eat(";;") {
                continue;
            }
            alone = self.deeper(|skim| skim.specification(level))?;
            count += 1;
        }
        Ok(alone.filter(|_| tight && count == 1 && self.here() == self.last + 1))
    }

    /// The comments in front of a wrapper on the same line describe the only definition in it.
    fn lift(&mut self, alone: Option<usize>, wrapper: usize) -> Option<usize> {
        let index = alone?;
        if self.toks.get(wrapper)?.line != self.defs[index].row {
            return None;
        }
        self.defs[index].above = wrapper;
        Some(index)
    }

    /// One item of a structure, and its definition when it is one.
    fn item(&mut self, level: Level, free: bool) -> Bail<Option<usize>> {
        let start = self.here();
        if self.loose_item()? {
            return Ok(None);
        }
        if self.at("#") {
            self.directive()?;
            return Ok(None);
        }
        let shown = level == Level::Module(true);
        if self.at_let() && !self.at_local_item() {
            let from = self.steps.len();
            let bindings = self.bindings()?;
            if !self.at_word("in") {
                self.bind(from, start, &bindings, shown);
                return Ok(self.define_values(start, bindings.list, level));
            }
            free.then_some(()).ok_or(())?;
            self.bind(from, start, &bindings, false);
            self.define_values(start, bindings.list, Level::Payload);
            if self.walked {
                self.steps.insert(from, Step::Enter);
            }
            self.step();
            self.statements(1)?;
            self.item_attributes()?;
            return Ok(None);
        }
        let word = if self.kind(self.pos) == Some(Tok::Word) {
            self.text_of(self.pos)
        } else {
            ""
        };
        match word {
            "module" | "open" | "include" | "exception" | "external" | "type" | "class" => {
                self.local_item(shown)
            }
            _ => {
                free.then_some(()).ok_or(())?;
                self.sequence()?;
                self.item_attributes()?;
                Ok(None)
            }
        }
    }

    /// The items that may stand behind `let` as well.
    fn local_item(&mut self, shown: bool) -> Bail<Option<usize>> {
        let start = self.here();
        match self.text_of(self.pos) {
            "module" if self.word_is(self.behind_extension(), "type") => self.module_type_item(),
            "module" => self.modules(shown, true),
            "open" => {
                self.step();
                self.eat("!");
                self.extended()?;
                let module = self.module_expression(shown)?;
                self.item_attributes()?;
                if module.plain {
                    self.import(start, module.path);
                }
                self.act(Step::Open(module.path));
                Ok(self.lift(module.alone, start))
            }
            "include" => {
                self.step();
                self.extended()?;
                let module = self.module_expression(shown)?;
                self.item_attributes()?;
                if module.plain {
                    self.import(start, module.path);
                }
                self.act(Step::Include(module.path, shown));
                Ok(self.lift(module.alone, start))
            }
            "exception" => self.exception(),
            "external" => self.external(shown),
            "type" => self.unwalked(Self::types),
            "class" => self.classes(false),
            _ => Err(()),
        }
    }

    /// The place behind a word and its `%name.part`.
    fn behind_extension(&self) -> usize {
        let mut at = self.pos + 1;
        if self.sign_is(at, "%") {
            at += 2;
            while self.sign_is(at, ".") {
                at += 2;
            }
        }
        at
    }

    fn import(&mut self, start: usize, path: Option<&str>) {
        if let Some(path) = path {
            self.imports.push(Import {
                spec: engine::unquote(path).into(),
                line: self.toks.get(start).map_or(0, |token| token.line),
                ..Import::default()
            });
        }
    }

    /// `#use "topfind";;`
    fn directive(&mut self) -> Bail<()> {
        self.step();
        (self.kind(self.pos) == Some(Tok::Word))
            .then_some(())
            .ok_or(())?;
        self.step();
        match self.kind(self.pos) {
            Some(Tok::Str | Tok::RawStr | Tok::Number) => {
                self.step();
            }
            _ if self.at_word("true") || self.at_word("false") => {
                self.step();
            }
            _ if self.is_lower(self.pos) || self.is_upper(self.pos) => {
                self.path_expression()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn define(&mut self, start: usize, name: usize, kind: SymKind) -> usize {
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end(),
            name: self.word(name),
            kind,
            line: (kind == SymKind::Alias)
                .then(|| self.toks.get(name).map_or(0, |token| token.line)),
            row: self.toks.get(start).map_or(0, |token| token.line),
            body: None,
            above: start,
            further: false,
        });
        self.defs.len() - 1
    }

    /// Ends the first definition of a statement with it. `end` is where the first binding ends if
    /// there are several.
    fn finish(&mut self, start: usize, first: Option<usize>, end: Option<usize>) {
        if let Some(index) = first {
            self.defs[index].end = self.end();
        }
        if let Some(end) = end {
            self.parts.push((self.byte_of(start), end));
        }
    }

    /// `exception Missing of string`
    fn exception(&mut self) -> Bail<Option<usize>> {
        let start = self.step();
        self.extended()?;
        let name = self.unwalked(Self::constructor)?;
        self.item_attributes()?;
        // The interface query names no exceptions.
        Ok((!self.interface).then(|| self.define(start, name, SymKind::Alias)))
    }

    /// `external load : string -> t = "load"`
    fn external(&mut self, shown: bool) -> Bail<Option<usize>> {
        let start = self.step();
        self.extended()?;
        let name = self.value_name()?;
        self.expect(":")?;
        self.unwalked(Self::scheme)?;
        self.expect("=")?;
        let mut texts = 0;
        while matches!(self.kind(self.pos), Some(Tok::Str | Tok::RawStr)) {
            self.step();
            texts += 1;
        }
        (texts > 0).then_some(()).ok_or(())?;
        self.item_attributes()?;
        Ok(self.declare(start, name, shown))
    }

    /// `row` or `( + )`: the token of the name, none for an operator.
    fn value_name(&mut self) -> Bail<Option<usize>> {
        if self.at("(") {
            self.operator_name()?;
            return Ok(None);
        }
        self.lower().map(Some)
    }

    fn declare(&mut self, start: usize, name: Option<usize>, shown: bool) -> Option<usize> {
        let name = name?;
        self.note(Known::Declared, name);
        let place = self.place(start, start, name);
        self.act(if shown {
            Step::Define(place)
        } else {
            Step::Local(place.name)
        });
        Some(self.define(start, name, SymKind::Fn))
    }

    fn place(&self, item: usize, binding: usize, name: usize) -> Place<'a> {
        Place {
            name: self.word(name),
            starts: [
                self.byte_of(item),
                self.byte_of(binding),
                self.byte_of(name),
            ],
            line: self.toks.get(item).map_or(0, |token| token.line),
        }
    }

    fn starts_signature(&self) -> bool {
        self.at("[@@@")
            || self.at("[%%")
            || self.kind(self.pos) == Some(Tok::Word)
                && matches!(
                    self.text_of(self.pos),
                    "val"
                        | "external"
                        | "type"
                        | "exception"
                        | "module"
                        | "open"
                        | "include"
                        | "class"
                )
    }

    /// One item of a signature.
    fn specification(&mut self, level: Level) -> Bail<Option<usize>> {
        let start = self.here();
        if self.loose_item()? {
            return Ok(None);
        }
        let shown = level == Level::Module(true);
        self.starts_signature().then_some(()).ok_or(())?;
        match self.text_of(self.pos) {
            "val" => {
                self.step();
                self.extended()?;
                let name = self.value_name()?;
                self.expect(":")?;
                self.unwalked(Self::scheme)?;
                self.item_attributes()?;
                let index = self.declare(start, name, shown);
                // Only the interface query names values without a definition.
                if index.is_some() && !self.interface {
                    self.defs.pop();
                    return Ok(None);
                }
                Ok(index)
            }
            "open" => {
                self.step();
                self.eat("!");
                self.extended()?;
                let path = self.module_path(true)?;
                self.item_attributes()?;
                if self.interface {
                    self.import(start, Some(path));
                }
                Ok(None)
            }
            "include" => {
                self.step();
                self.extended()?;
                let alone = self.unwalked(Self::module_type)?;
                self.item_attributes()?;
                Ok(self.lift(alone, start))
            }
            "module" if !self.word_is(self.behind_extension(), "type") => {
                self.modules(shown, false)
            }
            "class" => self.classes(true),
            _ => self.local_item(shown),
        }
    }
}

// ---- modules ----

impl<'a> Skim<'a> {
    /// `module type Row = sig .. end`
    fn module_type_item(&mut self) -> Bail<Option<usize>> {
        let start = self.step();
        self.extended()?;
        self.expect_word("type")?;
        self.extended()?;
        (self.is_lower(self.pos) || self.is_upper(self.pos))
            .then_some(())
            .ok_or(())?;
        let name = self.step();
        let mut body = None;
        if self.eat("=") || self.eat(":=") {
            body = Some(self.byte_of(self.here()));
            self.unwalked(Self::module_type)?;
        }
        self.item_attributes()?;
        let index = self.define(start, name, SymKind::Iface);
        self.defs[index].body = body;
        Ok(Some(index))
    }

    /// `M`, `_`
    fn module_name(&mut self) -> Bail<usize> {
        if self.at_word("_") {
            return Ok(self.step());
        }
        self.upper()
    }

    /// `(X : S)`, `()`: a parameter of a functor stands here.
    fn at_module_parameter(&self) -> bool {
        self.at("(")
            && (self.sign_is(self.pos + 1, ")")
                || (self.is_upper(self.pos + 1) || self.word_is(self.pos + 1, "_"))
                    && self.sign_is(self.pos + 2, ":"))
    }

    fn module_parameters(&mut self) -> Bail<SmallVec<[&'a str; 2]>> {
        let mut names = SmallVec::new();
        while self.at_module_parameter() {
            self.step();
            if !self.at(")") {
                let name = self.module_name()?;
                names.push(self.word(name));
                self.expect(":")?;
                self.unwalked(Self::module_type)?;
            }
            self.expect(")")?;
        }
        Ok(names)
    }

    /// `module M (X : S) : T = struct .. end`, `module rec A : S = .. and B : T = ..`; in a
    /// signature `module M : S`, `module M = N`, `module M := N`.
    fn modules(&mut self, shown: bool, defines: bool) -> Bail<Option<usize>> {
        let start = self.step();
        self.extended()?;
        self.eat_word("rec");
        let (mut first, mut end) = (None, None);
        loop {
            let binding = if first.is_none() { start } else { self.here() };
            let index = self.module_binding(start, binding, shown, defines)?;
            self.defs[index].further = first.is_some();
            if first.is_none() {
                self.defs[index].body = None;
                first = Some(index);
            }
            if !self.at_word("and") {
                break;
            }
            end = end.or(Some(self.end()));
            self.step();
        }
        self.finish(start, first, end);
        Ok(first)
    }

    fn module_binding(
        &mut self,
        item: usize,
        binding: usize,
        shown: bool,
        defines: bool,
    ) -> Bail<usize> {
        let own = self.here();
        let name = self.module_name()?;
        let index = self.define(binding, name, SymKind::Mod);
        let from = self.steps.len();
        let place = self.place(item, own, name);
        self.act(Step::Items(place));
        for parameter in self.module_parameters()? {
            self.act(Step::Local(parameter));
        }
        let behind = self.steps.len();
        let (mut structure, mut path) = (false, None);
        if self.eat(":") {
            // The modules of an interface have a signature.
            structure = !defines && self.at_word("sig");
            if structure {
                self.module_type()?;
            } else {
                self.unwalked(Self::module_type)?;
            }
        } else if !defines && !self.at("=") && !self.at(":=") {
            return Err(());
        }
        if defines {
            self.expect("=")?;
            self.defs[index].body = Some(self.byte_of(self.here()));
            let module = self.module_expression(true)?;
            structure = module.structure;
            path = module.path;
        } else if self.eat("=") || self.eat(":=") {
            self.defs[index].body = Some(self.byte_of(self.here()));
            path = Some(self.module_path(true)?);
        }
        self.item_attributes()?;
        self.defs[index].end = self.end();
        if structure {
            self.act(Step::Leave);
            let place = self.place(item, own, name);
            self.act(Step::Module(place, shown));
        } else {
            self.steps.drain(from..behind);
            let name = self.word(name);
            self.act(Step::Alias(name, path, shown));
        }
        Ok(index)
    }
}

impl<'a> Skim<'a> {
    /// `A.B`, and `F (X).B` where a functor may be applied. Returns its text.
    fn module_path(&mut self, applied: bool) -> Bail<&'a str> {
        let start = self.byte_of(self.here());
        self.upper()?;
        loop {
            if applied && self.at("(") && self.is_upper(self.pos + 1) {
                self.step();
                self.deeper(|skim| skim.module_path(true))?;
                self.expect(")")?;
            } else if self.at(".") && self.is_upper(self.pos + 1) {
                self.step();
                self.step();
            } else {
                break;
            }
        }
        Ok(&self.text[start..self.end()])
    }

    /// The items of `struct .. end` are defined around it if they are `shown`.
    fn module_expression(&mut self, shown: bool) -> Bail<Module<'a>> {
        self.deeper(|skim| skim.applied_module(shown))
    }

    fn applied_module(&mut self, shown: bool) -> Bail<Module<'a>> {
        let mut module = self.simple_module(shown)?;
        while self.at("(") {
            self.step();
            if !self.at(")") {
                self.module_in_brackets(false)?;
            }
            self.expect(")")?;
            module = Module {
                plain: false,
                structure: false,
                alone: None,
                ..module
            };
        }
        Ok(module)
    }

    fn simple_module(&mut self, shown: bool) -> Bail<Module<'a>> {
        let start = self.here();
        let mut module = Module {
            path: None,
            plain: false,
            structure: false,
            alone: None,
        };
        if self.is_upper(self.pos) {
            module.path = Some(self.module_path(false)?);
            module.plain = true;
        } else if self.eat_word("struct") {
            self.act(Step::Enter);
            let alone = self.structure(Level::Module(shown))?;
            self.expect_word("end")?;
            self.act(Step::Leave);
            module.structure = true;
            module.alone = self.lift(alone, start);
        } else if self.eat_word("functor") {
            self.act(Step::Enter);
            self.at_module_parameter().then_some(()).ok_or(())?;
            for parameter in self.module_parameters()? {
                self.act(Step::Local(parameter));
            }
            self.expect("->")?;
            self.module_expression(false)?;
            self.act(Step::Leave);
        } else if self.eat("(") {
            let inner = self.module_in_brackets(shown)?;
            self.expect(")")?;
            module = Module {
                plain: false,
                ..inner
            };
        } else if self.at_extension() {
            self.act(Step::Enter);
            self.extension()?;
            self.act(Step::Leave);
        } else {
            return Err(());
        }
        Ok(module)
    }

    /// `M`, `M : S`, `val m : S` behind the bracket.
    fn module_in_brackets(&mut self, shown: bool) -> Bail<Module<'a>> {
        if self.eat_word("val") {
            self.act(Step::Enter);
            self.expression()?;
            self.act(Step::Leave);
            for sign in [":", ":>"] {
                if self.eat(sign) {
                    self.unwalked(Self::module_type)?;
                }
            }
            return Ok(Module {
                path: None,
                plain: false,
                structure: false,
                alone: None,
            });
        }
        let mut module = self.module_expression(shown)?;
        if self.eat(":") {
            self.unwalked(Self::module_type)?;
            module.alone = None;
        }
        Ok(module)
    }

    /// `S`, `sig .. end`, `(X : S) -> T`, `S with type t = int`. Returns the only definition of a
    /// signature.
    fn module_type(&mut self) -> Bail<Option<usize>> {
        self.deeper(Self::constrained_module_type)
    }

    fn constrained_module_type(&mut self) -> Bail<Option<usize>> {
        let start = self.here();
        let mut alone = None;
        if self.at_word("functor") || self.at_module_parameter() {
            self.eat_word("functor");
            self.at_module_parameter().then_some(()).ok_or(())?;
            self.module_parameters()?;
            self.expect("->")?;
            self.module_type()?;
            return Ok(None);
        }
        if self.eat_word("sig") {
            alone = self.signature(Level::Module(true))?;
            self.expect_word("end")?;
            alone = self.lift(alone, start);
        } else if self.eat_word("module") {
            self.expect_word("type")?;
            self.expect_word("of")?;
            self.unwalked(|skim| skim.module_expression(false))?;
        } else if self.eat("(") {
            self.module_type()?;
            self.expect(")")?;
        } else if self.at_extension() {
            self.extension()?;
        } else if self.is_upper(self.pos) {
            self.module_path(true)?;
            if self.eat(".") {
                self.lower()?;
            }
        } else {
            self.lower()?;
        }
        loop {
            if self.eat("->") {
                self.module_type()?;
                return Ok(None);
            }
            if !self.eat_word("with") {
                return Ok(alone);
            }
            alone = None;
            self.constraint()?;
            while self.at_word("and")
                && (self.word_is(self.pos + 1, "type") || self.word_is(self.pos + 1, "module"))
            {
                self.step();
                self.constraint()?;
            }
        }
    }

    fn defines(&mut self) -> bool {
        self.eat("=") || self.eat(":=")
    }

    /// `type 'a t = int`, `module M := N`, `module type S = T` behind `with`.
    fn constraint(&mut self) -> Bail<()> {
        if self.eat_word("module") {
            if self.eat_word("type") {
                if self.is_upper(self.pos) {
                    self.module_path(true)?;
                    if self.eat(".") {
                        self.lower()?;
                    }
                } else {
                    self.lower()?;
                }
                self.defines().then_some(()).ok_or(())?;
                return self.module_type().map(|_| ());
            }
            self.module_path(false)?;
            self.defines().then_some(()).ok_or(())?;
            return self.module_path(true).map(|_| ());
        }
        self.expect_word("type")?;
        self.type_parameters()?;
        self.type_path()?;
        self.defines().then_some(()).ok_or(())?;
        self.eat_word("private");
        self.a_type()?;
        self.type_constraints()
    }
}

// ---- classes ----

impl<'a> Skim<'a> {
    /// `class virtual ['a] row x = object .. end and ..`, `class type row = object .. end`
    /// In a signature, `specified`, a class has a type and no value.
    fn classes(&mut self, specified: bool) -> Bail<Option<usize>> {
        let start = self.step();
        self.extended()?;
        if self.eat_word("type") {
            self.extended()?;
            loop {
                self.class_head()?;
                self.expect("=")?;
                self.unwalked(Self::class_type)?;
                self.item_attributes()?;
                if !self.eat_word("and") {
                    return Ok(None);
                }
            }
        }
        let (mut first, mut end) = (None, None);
        loop {
            let binding = if first.is_none() { start } else { self.here() };
            self.act(Step::Enter);
            let name = self.class_head()?;
            let mut body = None;
            if specified {
                self.expect(":")?;
                self.unwalked(Self::class_type)?;
            } else {
                self.parameters()?;
                if self.eat(":") {
                    self.unwalked(Self::class_type)?;
                }
                self.expect("=")?;
                body = Some(self.byte_of(self.here()));
                self.class_expression()?;
            }
            self.item_attributes()?;
            self.act(Step::Leave);
            // The interface query names no classes.
            if !self.interface {
                let index = self.define(binding, name, SymKind::Class);
                if first.is_some() {
                    self.defs[index].body = body;
                    self.defs[index].further = true;
                }
                first = first.or(Some(index));
            }
            if !self.at_word("and") {
                break;
            }
            end = end.or(Some(self.end()));
            self.step();
        }
        self.finish(start, first, end);
        Ok(first)
    }

    /// `virtual ['a, 'b] row`
    fn class_head(&mut self) -> Bail<usize> {
        self.eat_word("virtual");
        if self.eat("[") {
            loop {
                self.type_parameter()?;
                if !self.eat(",") {
                    break;
                }
            }
            self.expect("]")?;
        }
        self.lower()
    }

    /// `M.row`, `row`: a class stands here and no type in front of an arrow.
    fn at_class_path(&self) -> bool {
        let mut at = self.pos;
        while self.is_upper(at) && self.sign_is(at + 1, ".") {
            at += 2;
        }
        self.is_lower(at)
            && !(self.is_lower(at + 1)
                || self.is_upper(at + 1)
                || ["->", "*", "#"]
                    .iter()
                    .any(|sign| self.sign_is(at + 1, sign))
                || at == self.pos && self.sign_is(at + 1, ":"))
    }

    /// `#row` behind a type. The grammar takes `int#row` for a type `int#`.
    fn class_of_type(&mut self) -> Bail<()> {
        let glued = self.toks.get(self.last).map(|token| token.end)
            == self.tok(self.pos).map(|token| token.start);
        let before = self.byte_of(self.last);
        self.step();
        self.class_path()?;
        if glued {
            super::beyond_grammar_at(before);
            super::beyond_grammar_at(self.byte_of(self.last));
        }
        Ok(())
    }

    fn class_path(&mut self) -> Bail<()> {
        if self.is_upper(self.pos) {
            self.module_path(true)?;
            self.expect(".")?;
        }
        self.lower().map(|_| ())
    }

    fn class_type(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            let inherited = skim.at("[")
                && !["`", "|"]
                    .iter()
                    .any(|sign| skim.sign_is(skim.pos + 1, sign));
            if skim.eat_word("object") {
                return skim.object_type_body();
            }
            if skim.at_word("let") {
                skim.step();
                skim.at_word("open").then_some(()).ok_or(())?;
                skim.local_item(false)?;
                skim.expect_word("in")?;
                return skim.class_type();
            }
            if skim.at_extension() {
                return skim.extension();
            }
            if inherited {
                skim.step();
                skim.type_list()?;
                skim.expect("]")?;
                return skim.class_path();
            }
            if skim.at_class_path() {
                return skim.class_path();
            }
            skim.argument_type()?;
            skim.expect("->")?;
            skim.class_type()
        })
    }

    /// `(self : 'a) method x : int .. end` behind `object`.
    fn object_type_body(&mut self) -> Bail<()> {
        if self.eat("(") {
            self.a_type()?;
            self.expect(")")?;
        }
        while !self.eat_word("end") {
            if self.loose_item()? {
                continue;
            }
            let word = self.text_of(self.pos);
            matches!(word, "inherit" | "val" | "method" | "constraint")
                .then_some(())
                .ok_or(())?;
            self.step();
            match word {
                "inherit" => self.class_type()?,
                "constraint" => self.equal_types()?,
                _ => {
                    self.extended()?;
                    while ["mutable", "virtual", "private"]
                        .iter()
                        .any(|word| self.at_word(word))
                    {
                        self.step();
                    }
                    self.lower()?;
                    self.expect(":")?;
                    self.scheme()?;
                }
            }
            self.item_attributes()?;
        }
        Ok(())
    }

    fn class_expression(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            if skim.at_word("fun") {
                skim.step();
                skim.extended()?;
                skim.act(Step::Enter);
                (skim.parameters()? > 0).then_some(()).ok_or(())?;
                skim.expect("->")?;
                skim.class_expression()?;
                skim.act(Step::Leave);
                return Ok(());
            }
            if skim.at_word("let") {
                skim.let_head()?;
                skim.class_expression()?;
                skim.act(Step::Leave);
                return Ok(());
            }
            skim.simple_class()?;
            while skim.starts_argument() {
                skim.argument()?;
            }
            Ok(())
        })
    }

    fn simple_class(&mut self) -> Bail<()> {
        if self.at_word("object") {
            return self.object();
        }
        if self.at_extension() {
            return self.extension();
        }
        if self.eat("[") {
            self.unwalked(Self::type_list)?;
            self.expect("]")?;
            return self.class_path();
        }
        if self.eat("(") {
            self.class_expression()?;
            if self.eat(":") {
                self.unwalked(Self::class_type)?;
            }
            return self.expect(")");
        }
        self.class_path()
    }

    /// `object (self) inherit row as super val mutable x = 1 method m y = x + y end`
    fn object(&mut self) -> Bail<()> {
        let open = self.step();
        self.extended()?;
        self.act(Step::Enter);
        let mut tight = self.here() == self.last + 1;
        if self.eat("(") {
            tight = false;
            let mut names = Names::new();
            self.unwalked(|skim| skim.pattern_into(&mut names))?;
            if self.eat(":") {
                self.unwalked(Self::a_type)?;
            }
            self.expect(")")?;
            self.locals(&names);
        }
        let (mut count, mut alone) = (0, None);
        while !self.at_word("end") {
            alone = self.deeper(Self::field)?;
            count += 1;
        }
        if tight && count == 1 && self.here() == self.last + 1 {
            self.lift(alone, open);
        }
        self.step();
        self.act(Step::Leave);
        Ok(())
    }

    /// One part of an object, and its method when it is one.
    fn field(&mut self) -> Bail<Option<usize>> {
        if self.loose_item()? {
            return Ok(None);
        }
        let start = self.here();
        let word = self.text_of(self.pos);
        matches!(
            word,
            "inherit" | "val" | "method" | "constraint" | "initializer"
        )
        .then_some(())
        .ok_or(())?;
        self.step();
        let mut method = None;
        match word {
            "inherit" => {
                self.eat("!");
                self.extended()?;
                self.class_expression()?;
                if self.eat_word("as") {
                    let name = self.lower()?;
                    self.note(Known::Declared, name);
                    self.item_attributes()?;
                    self.act(Step::Local(self.word(name)));
                }
            }
            "constraint" => self.unwalked(Self::equal_types)?,
            "initializer" => {
                self.extended()?;
                self.sequence()?;
            }
            _ => {
                self.eat("!");
                self.extended()?;
                while self.at_word("mutable")
                    || self.at_word("virtual")
                    || word == "method" && self.at_word("private")
                {
                    self.step();
                }
                let name = self.lower()?;
                let mut body = None;
                if word == "method" {
                    self.act(Step::Enter);
                    self.parameters()?;
                }
                self.binding_type()?;
                if self.eat("=") {
                    body = Some(self.byte_of(self.here()));
                    self.sequence()?;
                }
                self.item_attributes()?;
                if word == "method" {
                    self.act(Step::Leave);
                    let index = self.define(start, name, SymKind::Method);
                    self.defs[index].body = body;
                    method = Some(index);
                } else {
                    self.act(Step::Local(self.word(name)));
                }
            }
        }
        self.item_attributes()?;
        Ok(method)
    }

    fn equal_types(&mut self) -> Bail<()> {
        self.a_type()?;
        self.expect("=")?;
        self.a_type()
    }

    /// `: 'a. 'a -> t :> u` behind a name and its parameters.
    fn binding_type(&mut self) -> Bail<()> {
        if self.eat(":") {
            self.unwalked(Self::scheme)?;
        }
        if self.eat(":>") {
            self.unwalked(Self::a_type)?;
        }
        Ok(())
    }
}

// ---- types ----

impl<'a> Skim<'a> {
    /// `type 'a t = A | B of 'a and u = { x : int }`, `type t += C`
    fn types(&mut self) -> Bail<Option<usize>> {
        let start = self.step();
        self.extended()?;
        self.eat_word("nonrec");
        let (mut first, mut end) = (None, None);
        let mut several = false;
        loop {
            let binding = if several { self.here() } else { start };
            let index = self.type_binding(binding)?;
            if let Some(index) = index.filter(|_| several) {
                self.defs[index].further = true;
            } else if let Some(index) = index {
                self.defs[index].body = None;
                first = Some(index);
            }
            if !self.at_word("and") {
                break;
            }
            several = true;
            end = end.or(Some(self.end()));
            self.step();
        }
        self.finish(start, first, end);
        Ok(first)
    }

    fn type_binding(&mut self, start: usize) -> Bail<Option<usize>> {
        self.type_parameters()?;
        if self.is_upper(self.pos) || self.sign_is(self.pos + 1, "+=") {
            self.type_path()?;
            self.expect("+=")?;
            self.eat_word("private");
            self.variants()?;
            self.item_attributes()?;
            return Ok(None);
        }
        let name = self.lower()?;
        let mut body = None;
        if self.eat("=") || self.eat(":=") {
            self.eat_word("private");
            body = Some(self.byte_of(self.here()));
            if !self.representation()? {
                self.a_type()?;
                if self.eat("=") {
                    self.eat_word("private");
                    body = Some(self.byte_of(self.here()));
                    self.representation()?.then_some(()).ok_or(())?;
                }
            }
        }
        self.type_constraints()?;
        self.item_attributes()?;
        let index = self.define(start, name, SymKind::Alias);
        self.defs[index].body = body;
        Ok(Some(index))
    }

    fn type_constraints(&mut self) -> Bail<()> {
        while self.eat_word("constraint") {
            self.equal_types()?;
        }
        Ok(())
    }

    /// `'a`, `(+'a, -'b)`, `_`
    fn type_parameters(&mut self) -> Bail<()> {
        if self.at("(") {
            self.step();
            loop {
                self.type_parameter()?;
                if !self.eat(",") {
                    break;
                }
            }
            return self.expect(")");
        }
        let variance = ["'", "+", "-", "!", "+!", "-!", "!+", "!-"];
        if self.at_word("_") || variance.iter().any(|sign| self.at(sign)) {
            self.type_parameter()?;
        }
        Ok(())
    }

    fn type_parameter(&mut self) -> Bail<()> {
        while ["+", "-", "!", "+!", "-!", "!+", "!-"]
            .iter()
            .any(|sign| self.at(sign))
        {
            self.step();
        }
        if self.eat_word("_") {
            return Ok(());
        }
        self.type_variable()
    }

    fn type_variable(&mut self) -> Bail<()> {
        self.expect("'")?;
        (self.is_lower(self.pos) || self.is_upper(self.pos))
            .then_some(())
            .ok_or(())?;
        self.step();
        Ok(())
    }

    /// `A | B of int`, `{ x : int }`, `..`; false if a type stands here.
    fn representation(&mut self) -> Bail<bool> {
        if self.at("{") {
            self.record_type()?;
        } else if self.eat("..") {
        } else if self.at("|") || self.starts_constructor() {
            self.variants()?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// `A`, `( :: )`, `()`, `[]`, `true` as a constructor and no path of a type.
    fn starts_constructor(&self) -> bool {
        let next = self.pos + 1;
        self.is_upper(self.pos) && !self.sign_is(next, ".") && !self.sign_is(next, "(")
            || self.at_word("true")
            || self.at_word("false")
            || self.at("(") && (self.sign_is(next, ")") || self.sign_is(next, "::"))
            || self.at("[") && self.sign_is(next, "]")
    }

    fn variants(&mut self) -> Bail<()> {
        if self.eat("|") && !self.starts_constructor() {
            // `type t = |` has no value.
            return Ok(());
        }
        loop {
            self.constructor()?;
            if !self.eat("|") {
                return Ok(());
            }
        }
    }

    /// `A`, `( :: )`, `()`, `[]`: the token of its name.
    fn constructor_name(&mut self) -> Bail<usize> {
        self.starts_constructor().then_some(()).ok_or(())?;
        let mut name = self.step();
        if self.word(name) == "[" {
            self.expect("]")?;
        } else if self.word(name) == "(" {
            if self.eat("::") {
                name = self.last;
            }
            self.expect(")")?;
        }
        Ok(name)
    }

    /// `A`, `B of int * t`, `C : int -> t`, `D = M.E`. Returns the token of the name.
    fn constructor(&mut self) -> Bail<usize> {
        let name = self.constructor_name()?;
        if self.eat("=") {
            if self.is_upper(self.pos) {
                self.module_path(false)?;
            } else {
                self.constructor_name()?;
            }
        } else if self.eat_word("of") {
            self.fields_of_constructor()?;
        } else if self.eat(":") {
            self.quantifiers()?;
            let record = self.at("{");
            self.fields_of_constructor()?;
            if self.at("->") {
                self.step();
                self.simple_type()?;
            } else if record {
                return Err(());
            }
        }
        Ok(name)
    }

    fn fields_of_constructor(&mut self) -> Bail<()> {
        if self.at("{") {
            return self.record_type();
        }
        loop {
            self.simple_type()?;
            if !self.eat("*") {
                return Ok(());
            }
        }
    }

    fn record_type(&mut self) -> Bail<()> {
        self.expect("{")?;
        loop {
            self.eat_word("mutable");
            self.lower()?;
            self.expect(":")?;
            self.scheme()?;
            if !self.eat(";") || self.at("}") {
                break;
            }
        }
        self.expect("}")
    }

    /// `'a 'b.`, `type a b.`
    fn quantifiers(&mut self) -> Bail<()> {
        if self.at_word("type") {
            self.step();
            self.lower()?;
            while self.is_lower(self.pos) {
                self.step();
            }
            return self.expect(".");
        }
        let mut at = self.pos;
        while self.sign_is(at, "'") {
            at += 2;
        }
        if at > self.pos && self.sign_is(at, ".") {
            while !self.at(".") {
                self.type_variable()?;
            }
            self.step();
        }
        Ok(())
    }

    /// A type behind its quantifiers.
    fn scheme(&mut self) -> Bail<()> {
        self.quantifiers()?;
        self.a_type()
    }

    fn a_type(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            loop {
                skim.argument_type()?;
                if !skim.eat("->") {
                    break;
                }
            }
            while skim.eat_word("as") {
                skim.type_variable()?;
            }
            Ok(())
        })
    }

    fn type_list(&mut self) -> Bail<()> {
        loop {
            self.a_type()?;
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    /// `int * string`, `label:int`, `?label:int` in front of an arrow or alone.
    fn argument_type(&mut self) -> Bail<()> {
        let mut labels = 0;
        if self.at("?") {
            self.step();
            self.lower()?;
            self.expect(":")?;
            labels += 1;
        }
        let mut count = 0;
        loop {
            if self.is_lower(self.pos) && self.sign_is(self.pos + 1, ":") {
                self.step();
                self.step();
                labels += 1;
            }
            self.simple_type()?;
            count += 1;
            if !self.eat("*") {
                break;
            }
        }
        // A label stands in front of an arrow or in a tuple.
        (labels == 0 || count > 1 || self.at("->"))
            .then_some(())
            .ok_or(())
    }

    /// `M.t`, `t`: notes the use of the type.
    fn type_path(&mut self) -> Bail<()> {
        let mut path = None;
        if self.is_upper(self.pos) {
            path = Some(self.module_path(true)?);
            self.expect(".")?;
        }
        let name = self.lower()?;
        self.refer(RefKind::Type, name, path);
        Ok(())
    }

    /// `int`, `'a list`, `(int, string) M.t`, `[ `A | `B ]`, `< m : int >`, `#row`
    fn simple_type(&mut self) -> Bail<()> {
        let mut several = false;
        if self.at("'") {
            self.type_variable()?;
        } else if self.eat_word("_") {
        } else if self.eat("(") {
            if self.eat_word("module") {
                self.extended()?;
                if self.is_upper(self.pos) && self.sign_is(self.pos + 1, ":") {
                    self.step();
                    self.step();
                }
                self.module_type()?;
            } else {
                self.quantifiers()?;
                self.a_type()?;
                while self.eat(",") {
                    several = true;
                    self.a_type()?;
                }
            }
            self.expect(")")?;
        } else if self.at("<") {
            self.object_type()?;
        } else if self.at("[") || self.at("[>") || self.at("[<") {
            self.variant_type()?;
        } else if self.at("#") {
            self.step();
            self.class_path()?;
        } else if self.at_extension() {
            self.extension()?;
        } else {
            self.path_of_type()?;
        }
        loop {
            if self.is_lower(self.pos) && !self.sign_is(self.pos + 1, ":")
                || self.is_upper(self.pos)
            {
                self.type_path()?;
            } else if self.at("#") {
                self.class_of_type()?;
            } else {
                return (!several).then_some(()).ok_or(());
            }
            several = false;
        }
    }

    /// `M.t`, or `M.(t)` which opens the module for the type.
    fn path_of_type(&mut self) -> Bail<()> {
        let mut at = self.pos;
        while self.is_upper(at) && self.sign_is(at + 1, ".") {
            at += 2;
        }
        if at == self.pos || self.is_lower(at) || self.is_upper(at) {
            return self.type_path();
        }
        self.module_path(false)?;
        self.expect(".")?;
        (self.at("(") || self.at("[") || self.at("[<") || self.at("[>"))
            .then_some(())
            .ok_or(())?;
        self.deeper(Self::simple_type)
    }

    /// `< name : string; .. >`
    fn object_type(&mut self) -> Bail<()> {
        self.step();
        while !self.at(">") {
            if self.eat("..") {
                break;
            }
            if self.is_lower(self.pos) && self.sign_is(self.pos + 1, ":") {
                self.step();
                self.step();
                self.scheme()?;
            } else {
                self.simple_type()?;
            }
            if !self.eat(";") {
                break;
            }
        }
        self.expect(">")
    }

    /// `[ `A of int | t ]`, `[> `A ]`, `[< `A | `B > `A ]`
    fn variant_type(&mut self) -> Bail<()> {
        let open = self.step();
        if self.word(open) == "[>" && self.eat("]") {
            return Ok(());
        }
        let led = self.eat("|");
        let (mut count, mut tags) = (0, 0);
        loop {
            if self.at("`") {
                self.tag()?;
                tags += 1;
                if self.eat_word("of") {
                    self.eat("&");
                    self.a_type()?;
                    while self.eat("&") {
                        self.a_type()?;
                    }
                }
            } else {
                self.a_type()?;
            }
            count += 1;
            if !self.eat("|") {
                break;
            }
        }
        // `[ t ]` lists a type of a class.
        if self.word(open) == "[" && count == 1 && tags == 0 && !led {
            return Err(());
        }
        if self.word(open) == "[<" && self.eat(">") {
            self.tag()?;
            while self.at("`") {
                self.tag()?;
            }
        }
        self.expect("]")
    }

    /// `` `A ``
    fn tag(&mut self) -> Bail<()> {
        self.expect("`")?;
        (self.is_lower(self.pos) || self.is_upper(self.pos))
            .then_some(())
            .ok_or(())?;
        self.step();
        Ok(())
    }
}

// ---- patterns ----

impl<'a> Skim<'a> {
    /// A pattern whose names do not matter.
    fn pattern(&mut self) -> Bail<()> {
        let mut names = Names::new();
        self.unwalked(|skim| skim.pattern_into(&mut names).map(|_| ()))
    }

    fn locals(&mut self, names: &Names<'a>) {
        for &(name, _) in names.iter().rev() {
            self.act(Step::Local(name));
        }
    }

    fn bind_name(&mut self, names: &mut Names<'a>, token: usize) {
        names.push((self.word(token), token));
        self.note(Known::Declared, token);
    }

    /// `a, Some b :: c | d as e`. What it binds goes to `names` in the order of the text.
    fn pattern_into(&mut self, names: &mut Names<'a>) -> Bail<Shape> {
        self.deeper(|skim| skim.patterns(names))
    }

    fn patterns(&mut self, names: &mut Names<'a>) -> Bail<Shape> {
        // The part between the last commas, the last part that is a name, the commas.
        let (mut part, mut last, mut commas) = (self.pattern_part(names)?, None, 0);
        let mut choice = false;
        loop {
            // A label stands in a tuple only.
            if part == Shape::Labelled && !self.at(",") && (commas == 0 || self.goes_on()) {
                return Err(());
            }
            if self.eat(",") {
                if let Shape::Name(name) = part {
                    last = Some(name);
                }
                commas += 1;
                if self.eat("..") {
                    part = Shape::Other;
                } else {
                    part = self.pattern_part(names)?;
                }
            } else if self.eat("::") {
                self.pattern_part(names)?;
                part = Shape::Other;
            } else if self.eat("|") {
                self.pattern_part(names)?;
                choice = true;
            } else if self.eat_word("as") {
                if self.at("(") {
                    let (open, _) = self.operator_name()?;
                    names.push((self.between(open), open));
                } else {
                    let name = self.lower()?;
                    self.bind_name(names, name);
                }
                (part, last, commas, choice) = (Shape::Other, None, 0, false);
            } else {
                break;
            }
        }
        if let (Shape::Name(name), true) = (part, commas > 0) {
            last = Some(name);
        }
        Ok(if choice {
            Shape::Other
        } else if commas > 0 {
            Shape::Tuple(last)
        } else {
            part
        })
    }

    /// The pattern behind the last comma takes more in.
    fn goes_on(&self) -> bool {
        self.at("::") || self.at("|")
    }

    /// The text from a token to the last one that was read.
    fn between(&self, open: usize) -> &'a str {
        self.text
            .get(self.byte_of(open)..self.end())
            .unwrap_or_default()
    }

    /// What a constructor or a word in front takes in; a label is none.
    fn operand_of_pattern(&mut self, names: &mut Names<'a>) -> Bail<()> {
        let shape = self.deeper(|skim| skim.pattern_part(names))?;
        (shape != Shape::Labelled).then_some(()).ok_or(())
    }

    /// `Some x`, `lazy x`, `` `A x ``, `~label:x`, `effect E, k` or a simple pattern.
    fn pattern_part(&mut self, names: &mut Names<'a>) -> Bail<Shape> {
        if self.eat("~") {
            if self.eat("(") {
                let name = self.lower()?;
                names.push((self.word(name), name));
                self.expect(":")?;
                self.a_type()?;
                self.expect(")")?;
                return Ok(Shape::Labelled);
            }
            let touches = self.touches(self.pos);
            let name = self.lower()?;
            if touches && self.eat(":") {
                self.simple_pattern(names)?;
            } else {
                names.push((self.word(name), name));
            }
            return Ok(Shape::Labelled);
        }
        if self.at_word("lazy") || self.at_word("exception") {
            self.step();
            self.extended()?;
            self.operand_of_pattern(names)?;
            return Ok(Shape::Other);
        }
        if self.at_word("effect") && self.starts_pattern(self.pos + 1) {
            self.step();
            self.operand_of_pattern(names)?;
            self.expect(",")?;
            self.simple_pattern(names)?;
            return Ok(Shape::Other);
        }
        let tag = self.at("`");
        let shape = self.simple_pattern(names)?;
        let constructor = tag || shape == Shape::Constructor;
        if constructor && self.at("(") && self.word_is(self.pos + 1, "type") {
            self.new_types()?;
            self.operand_of_pattern(names)?;
            return Ok(Shape::Other);
        }
        if constructor && (self.starts_pattern(self.pos) || self.at_word("lazy")) {
            self.operand_of_pattern(names)?;
        }
        Ok(if shape == Shape::Constructor {
            Shape::Other
        } else {
            shape
        })
    }

    /// `(type a b)`
    fn new_types(&mut self) -> Bail<()> {
        self.step();
        self.step();
        self.lower()?;
        while self.is_lower(self.pos) {
            self.step();
        }
        self.expect(")")
    }

    fn starts_pattern(&self, index: usize) -> bool {
        match self.kind(index) {
            Some(Tok::Number | Tok::Str | Tok::Rune) => true,
            Some(Tok::RawStr) => !self.text_of(index).starts_with("{%%"),
            Some(Tok::Word) => {
                self.is_lower(index)
                    || self.is_upper(index)
                    || matches!(self.text_of(index), "_" | "true" | "false")
            }
            Some(Tok::Punct) => matches!(
                self.text_of(index),
                "(" | "[" | "[|" | "[:" | "{" | "`" | "#" | "[%" | "-" | "+"
            ),
            _ => false,
        }
    }

    /// `1`, `-1`, `'a'`, `"text"`: whether one was read.
    fn constant(&mut self) -> Bail<bool> {
        let signed = self.at("-") || self.at("+");
        if signed {
            self.step();
            (self.kind(self.pos) == Some(Tok::Number))
                .then_some(())
                .ok_or(())?;
        }
        let found = matches!(
            self.kind(self.pos),
            Some(Tok::Number | Tok::Str | Tok::Rune | Tok::RawStr)
        );
        if found {
            self.step();
        }
        Ok(found)
    }

    fn simple_pattern(&mut self, names: &mut Names<'a>) -> Bail<Shape> {
        if self.at_extension() {
            self.extension()?;
            return Ok(Shape::Other);
        }
        if self.at_quoted("{%%") {
            return Err(());
        }
        if self.constant()? {
            if self.eat("..") {
                self.constant()?.then_some(()).ok_or(())?;
            }
            return Ok(Shape::Other);
        }
        if self.is_lower(self.pos) {
            let name = self.step();
            self.bind_name(names, name);
            return Ok(Shape::Name(name));
        }
        if self.is_upper(self.pos) {
            self.module_path(false)?;
            if !self.eat(".") {
                return Ok(Shape::Constructor);
            }
            // `M.(a, b)`, `M.[a]`
            if self.at("(") && self.sign_is(self.pos + 1, "::") {
                self.constructor_name()?;
                return Ok(Shape::Constructor);
            }
            ["(", "[", "[|", "[:", "{"]
                .iter()
                .any(|sign| self.at(sign))
                .then_some(())
                .ok_or(())?;
            if self.at("(") && !self.sign_is(self.pos + 1, ")") {
                self.step();
                self.pattern_into(names)?;
                self.expect(")")?;
            } else {
                self.deeper(|skim| skim.simple_pattern(names))?;
            }
            return Ok(Shape::Other);
        }
        if self.eat_word("_") || self.eat_word("true") || self.eat_word("false") {
            return Ok(Shape::Other);
        }
        match self.text_of(self.pos) {
            "`" => self.tag()?,
            "#" => {
                self.step();
                self.type_path()?;
            }
            "(" => return self.pattern_in_brackets(names),
            "[" => self.pattern_list(names, "]")?,
            "[|" => self.pattern_list(names, "|]")?,
            "[:" => self.pattern_list(names, ":]")?,
            "{" => self.record_pattern(names)?,
            _ => return Err(()),
        }
        Ok(Shape::Other)
    }

    fn pattern_list(&mut self, names: &mut Names<'a>, close: &str) -> Bail<()> {
        self.step();
        if self.eat(close) {
            return Ok(());
        }
        loop {
            self.pattern_into(names)?;
            if !self.eat(";") || self.at(close) {
                break;
            }
        }
        self.expect(close)
    }

    /// `()`, `( + )`, `( :: )`, `(module M : S)`, `(a : int)`, `(a, b)`
    fn pattern_in_brackets(&mut self, names: &mut Names<'a>) -> Bail<Shape> {
        if self.at_operator_name() {
            let (open, operator) = self.operator_name()?;
            names.push((self.between(open), open));
            return Ok(Shape::Operator(operator));
        }
        if self.sign_is(self.pos + 1, "::") {
            self.constructor_name()?;
            return Ok(Shape::Constructor);
        }
        self.step();
        if self.eat(")") {
            return Ok(Shape::Other);
        }
        if self.eat_word("module") {
            self.extended()?;
            let name = self.module_name()?;
            names.push((self.word(name), name));
            if self.eat(":") {
                self.module_type()?;
            }
            self.expect(")")?;
            return Ok(Shape::Other);
        }
        let inner = self.pattern_into(names)?;
        let typed = self.eat(":");
        if typed {
            self.scheme()?;
        }
        self.expect(")")?;
        Ok(match inner {
            Shape::Tuple(last) if !typed => Shape::Enclosed(last),
            _ => Shape::Other,
        })
    }

    /// `{ name; size = n; M.row : int = r; _ }`
    fn record_pattern(&mut self, names: &mut Names<'a>) -> Bail<()> {
        self.step();
        loop {
            if self.eat_word("_") {
                self.eat(";");
                break;
            }
            if self.is_upper(self.pos) {
                self.module_path(false)?;
                self.expect(".")?;
            }
            let name = self.lower()?;
            if self.eat(":") {
                self.a_type()?;
            }
            if self.eat("=") {
                self.pattern_into(names)?;
            } else {
                self.bind_name(names, name);
            }
            if !self.eat(";") || self.at("}") {
                break;
            }
        }
        self.expect("}")
    }

    /// `( + )`, `( .%[] )`, `( let* )` stand here.
    fn at_operator_name(&self) -> bool {
        let next = self.pos + 1;
        if !self.at("(") {
            return false;
        }
        let sign = self.text_of(next);
        match self.kind(next) {
            Some(Tok::Word) => infix(sign, true).is_some() && self.sign_is(next + 1, ")"),
            Some(Tok::Punct) if is_index(sign) => true,
            Some(Tok::Punct) => {
                let named = match infix(sign, false) {
                    Some(_) => !matches!(sign, "::" | ","),
                    None => {
                        is_prefix(sign)
                            || sign.len() > 1 && sign.starts_with('#')
                            || sign.starts_with("let")
                            || sign.starts_with("and")
                    }
                };
                named && self.sign_is(next + 1, ")")
            }
            _ => false,
        }
    }

    /// The tokens of the bracket and of the operator.
    fn operator_name(&mut self) -> Bail<(usize, usize)> {
        self.at_operator_name().then_some(()).ok_or(())?;
        let open = self.step();
        let operator = self.step();
        if is_index(self.word(operator)) {
            let close = match self.text_of(self.pos) {
                "(" => ")",
                "[" => "]",
                "{" => "}",
                _ => return Err(()),
            };
            self.step();
            if self.eat(";") {
                self.eat("..");
            }
            self.expect(close)?;
            self.eat("<-");
        }
        self.expect(")")?;
        Ok((open, operator))
    }
}

/// `.%`, `.@!`: an index operator.
fn is_index(sign: &str) -> bool {
    sign.len() > 1 && sign.starts_with('.') && sign != ".."
}

// ---- functions and values ----

impl<'a> Skim<'a> {
    /// The parameters of a function; types like `(type a)` do not count.
    fn parameters(&mut self) -> Bail<usize> {
        let mut count = 0;
        loop {
            if self.at("(") && self.word_is(self.pos + 1, "type") {
                self.new_types()?;
            } else if self.at("~") || self.at("?") || self.starts_pattern(self.pos) {
                self.deeper(Self::parameter)?;
                count += 1;
            } else {
                return Ok(count);
            }
        }
    }

    /// `x`, `~x`, `?x:y`, `~(x : int)`, `?(x = 1)`, `?x:(Some y = z)`
    fn parameter(&mut self) -> Bail<()> {
        let mut names = Names::new();
        if self.eat("~") || self.eat("?") {
            if self.at("(") {
                self.step();
                let name = self.lower()?;
                self.bind_name(&mut names, name);
                if self.eat(":") {
                    self.unwalked(Self::scheme)?;
                }
                if self.eat("=") {
                    self.sequence()?;
                }
                self.expect(")")?;
            } else {
                let touches = self.touches(self.pos);
                let name = self.lower()?;
                if !(touches && self.eat(":")) {
                    self.bind_name(&mut names, name);
                } else if self.at("(") && !self.at_operator_name() {
                    self.default_value(&mut names)?;
                } else {
                    self.unwalked(|skim| skim.simple_pattern(&mut names))?;
                }
            }
        } else {
            self.unwalked(|skim| skim.simple_pattern(&mut names))?;
        }
        self.locals(&names);
        Ok(())
    }

    /// `(Some y : t = z)` behind a label, or any pattern in brackets.
    fn default_value(&mut self, names: &mut Names<'a>) -> Bail<()> {
        if self.sign_is(self.pos + 1, ")")
            || self.sign_is(self.pos + 1, "::")
            || self.word_is(self.pos + 1, "module")
        {
            return self.unwalked(|skim| skim.simple_pattern(names)).map(|_| ());
        }
        self.step();
        self.unwalked(|skim| {
            skim.pattern_into(names)?;
            if skim.eat(":") {
                skim.scheme()?;
            }
            Ok(())
        })?;
        if self.eat("=") {
            self.sequence()?;
        }
        self.expect(")")
    }

    /// `let`, `let*`
    fn at_let(&self) -> bool {
        self.at_word("let")
            || self.kind(self.pos) == Some(Tok::Punct) && self.text_of(self.pos).starts_with("let")
    }

    /// `let open M in`, `let module M = .. in`
    fn at_local_item(&self) -> bool {
        self.at_word("let")
            && matches!(
                self.text_of(self.behind_extension()),
                "module" | "open" | "exception" | "external" | "type" | "class"
            )
    }

    /// `let rec f x = .. and g y = ..`, up to the word behind it.
    fn bindings(&mut self) -> Bail<Bindings<'a>> {
        let mut found = Bindings {
            recursive: false,
            list: Vec::new(),
        };
        let operator = self.kind(self.pos) == Some(Tok::Punct);
        let start = self.step();
        let mut punned = operator;
        if operator {
            self.use_operator(start);
        } else {
            punned = self.extended()?;
            found.recursive = self.eat_word("rec");
        }
        loop {
            let binding = self.binding(punned)?;
            found.list.push(binding);
            let joined = self.kind(self.pos) == Some(Tok::Punct)
                && self.text_of(self.pos).starts_with("and");
            if joined && operator {
                let sign = self.step();
                self.use_operator(sign);
            } else if !joined && !operator && self.at_word("and") {
                self.step();
            } else {
                return Ok(found);
            }
        }
    }

    /// `f x : int = ..`, `(a, b) = ..`; `x` alone where an extension or operator gives its value.
    fn binding(&mut self, punned: bool) -> Bail<Binding<'a>> {
        let token = self.here();
        let start = self.byte_of(token);
        self.act(Step::Enter);
        let mut names = Names::new();
        let next = self.pos + 1;
        let named = self.at_operator_name()
            || self.is_lower(self.pos)
                && ![",", "|", "::"].iter().any(|sign| self.sign_is(next, sign))
                && !self.word_is(next, "as");
        let mut count = 0;
        let shape = if named {
            let shape = self.unwalked(|skim| skim.simple_pattern(&mut names))?;
            count = self.parameters()?;
            shape
        } else {
            (!self.at_word("exception")).then_some(()).ok_or(())?;
            self.unwalked(|skim| skim.pattern_into(&mut names))?
        };
        self.binding_type()?;
        let (mut body, mut function) = (None, count > 0);
        if self.eat("=") {
            body = Some(self.byte_of(self.here()));
            function |= matches!(self.sequence()?, Form::Function);
        } else if !punned || count > 0 {
            return Err(());
        }
        self.item_attributes()?;
        self.act(Step::Leave);
        Ok(Binding {
            start,
            end: self.end(),
            token,
            shape,
            function,
            body,
            names,
        })
    }

    /// Binds the names behind their values, or in front of them where they are recursive. `from`
    /// is the step in front of the statement, `item` its first token.
    fn bind(&mut self, from: usize, item: usize, bindings: &Bindings<'a>, shown: bool) {
        if !self.walked {
            return;
        }
        let mut steps = Vec::new();
        for binding in &bindings.list {
            for &(name, token) in binding.names.iter().rev() {
                let module = name == "_" || name.starts_with(char::is_uppercase);
                if shown && !module {
                    let place = self.place(item, binding.token, token);
                    steps.push(Step::Define(Place { name, ..place }));
                } else {
                    steps.push(Step::Local(name));
                }
            }
        }
        if bindings.recursive {
            drop(self.steps.splice(from..from, steps));
        } else {
            self.steps.extend(steps);
        }
    }

    /// The definitions of a `let` in a file or a structure. Returns the first one.
    fn define_values(
        &mut self,
        start: usize,
        list: Vec<Binding<'a>>,
        level: Level,
    ) -> Option<usize> {
        let end = (list.len() > 1).then(|| list[0].end);
        let mut first = None;
        if level != Level::Payload && !self.interface {
            for (at, binding) in list.iter().enumerate() {
                let (name, kind) = match binding.shape {
                    Shape::Name(name) if binding.function => (name, SymKind::Fn),
                    Shape::Name(name) => (name, SymKind::Const),
                    Shape::Operator(name) => (name, SymKind::Fn),
                    Shape::Tuple(Some(name)) | Shape::Enclosed(Some(name)) => {
                        (name, SymKind::Const)
                    }
                    _ => continue,
                };
                if at == 0 {
                    first = Some(self.define(start, name, kind));
                    continue;
                }
                let index = self.define(binding.token, name, kind);
                let def = &mut self.defs[index];
                def.start = binding.start;
                def.end = binding.end;
                def.body = binding.body;
                def.further = true;
            }
        }
        self.finish(start, first, end);
        first
    }

    fn use_operator(&mut self, token: usize) {
        let step = Step::Value {
            name: self.word(token),
            byte: self.byte_of(token),
            path: None,
            called: true,
        };
        self.act(step);
    }

    fn called(&mut self, step: Option<usize>) {
        if let Some(Step::Value { called, .. }) = step.and_then(|at| self.steps.get_mut(at)) {
            *called = true;
        }
    }

    /// Notes the use of a value whose name starts at `token`.
    fn use_value(&mut self, name: &'a str, token: usize, path: Option<&'a str>) -> Option<usize> {
        let byte = self.byte_of(token);
        self.act(Step::Value {
            name,
            byte,
            path,
            called: false,
        });
        self.walked.then(|| self.steps.len() - 1)
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// `a; b; let c = d in e`
    fn sequence(&mut self) -> Bail<Form<'a>> {
        self.deeper(|skim| skim.statements(0))
    }

    /// The same behind `lets` open scopes. What follows a `let` belongs to it up to the end.
    fn statements(&mut self, mut lets: usize) -> Bail<Form<'a>> {
        let mut form;
        let mut alone = lets == 0;
        loop {
            if self.at_let() {
                self.let_head()?;
                lets += 1;
                alone = false;
                continue;
            }
            form = self.expression()?;
            if !self.eat(";") {
                break;
            }
            alone = false;
            let extended = self.extended()?;
            if !self.starts_expression() {
                if extended {
                    return Err(());
                }
                break;
            }
        }
        for _ in 0..lets {
            self.act(Step::Leave);
        }
        Ok(if alone { form } else { Form::Other })
    }

    /// `let .. in` with an open scope behind it.
    fn let_head(&mut self) -> Bail<()> {
        let start = self.here();
        self.act(Step::Enter);
        if self.at_local_item() {
            self.step();
            self.extended()?;
            self.local_item(false)?;
        } else {
            let from = self.steps.len();
            let bindings = self.bindings()?;
            self.bind(from, start, &bindings, false);
            self.define_values(start, bindings.list, Level::Payload);
        }
        self.expect_word("in")
    }

    /// A value starts here that needs no brackets as an argument.
    fn starts_simple(&self) -> bool {
        let text = self.text_of(self.pos);
        match self.kind(self.pos) {
            Some(Tok::Number | Tok::Str | Tok::Rune) => true,
            Some(Tok::RawStr) => !text.starts_with("{%%"),
            Some(Tok::Word) => {
                self.is_lower(self.pos)
                    || self.is_upper(self.pos)
                    || matches!(text, "_" | "true" | "false" | "begin" | "object" | "new")
            }
            Some(Tok::Punct) => {
                matches!(text, "(" | "[" | "[|" | "[:" | "{" | "{<" | "`" | "[%") || is_prefix(text)
            }
            _ => false,
        }
    }

    fn starts_argument(&self) -> bool {
        self.starts_simple() || self.at("~") || self.at("?")
    }

    fn starts_expression(&self) -> bool {
        let text = self.text_of(self.pos);
        self.starts_simple()
            || self.at_let()
            || self.at("~")
            || self.kind(self.pos) == Some(Tok::Word)
                && matches!(
                    text,
                    "if" | "match"
                        | "try"
                        | "fun"
                        | "function"
                        | "while"
                        | "for"
                        | "assert"
                        | "lazy"
                )
            || ["-", "+", "-.", "+."].iter().any(|sign| self.at(sign))
    }

    fn expression(&mut self) -> Bail<Form<'a>> {
        self.deeper(Self::operation)
    }

    /// Operands with operators between them. Only the operands of `|>` and `@@` need to know
    /// which operator holds them.
    fn operation(&mut self) -> Bail<Form<'a>> {
        // The operator in front of the operand.
        let mut before: Option<(&str, u8)> = None;
        loop {
            let form = self.operand()?;
            let word = self.kind(self.pos) == Some(Tok::Word);
            let known = word || self.kind(self.pos) == Some(Tok::Punct);
            let sign = self.text_of(self.pos);
            let after = infix(sign, word).filter(|_| known);
            if let Form::Value(value) = form {
                let level = after.map_or(0, |(level, _)| level);
                if before.is_some_and(|(sign, own)| sign == "|>" && level <= own) {
                    self.called(value.step);
                    self.call(value);
                } else if sign == "@@" && before.is_none_or(|(_, own)| own <= level) {
                    self.called(value.step);
                }
            }
            if matches!(form, Form::Labelled) {
                let left = before.is_none_or(|(_, level)| level <= 1);
                let tuple = sign == "," || before.is_some_and(|(sign, _)| sign == ",");
                let right = after.is_none_or(|(level, _)| level <= 1);
                (left && right && tuple).then_some(()).ok_or(())?;
            }
            let Some((level, _)) = after else {
                return Ok(if before.is_none() { form } else { Form::Other });
            };
            let token = self.step();
            if sign != "::" && sign != "," {
                self.use_operator(token);
            }
            before = Some((sign, level));
        }
    }

    fn call(&mut self, value: Value<'a>) {
        if let Some(name) = value.name.filter(|_| !self.interface) {
            self.refer(RefKind::Call, name, value.path);
        }
    }

    /// What stands between two operators.
    fn operand(&mut self) -> Bail<Form<'a>> {
        let mut signed = false;
        while ["-", "+", "-.", "+."].iter().any(|sign| self.at(sign)) {
            self.step();
            signed = true;
        }
        if self.at("~") {
            return self.labelled_part();
        }
        if self.at_let() {
            self.sequence()?;
            return Ok(Form::Other);
        }
        let word = if self.kind(self.pos) == Some(Tok::Word) {
            self.text_of(self.pos)
        } else {
            ""
        };
        let form = match word {
            "if" => self.condition()?,
            "match" | "try" => {
                self.step();
                self.extended()?;
                self.sequence()?;
                self.expect_word("with")?;
                self.cases()?;
                Form::Other
            }
            "function" => {
                self.step();
                self.extended()?;
                self.cases()?;
                Form::Function
            }
            "fun" => {
                self.step();
                self.extended()?;
                self.act(Step::Enter);
                let from = self.pos;
                self.parameters()?;
                (self.pos > from).then_some(()).ok_or(())?;
                if self.eat(":") {
                    self.unwalked(Self::simple_type)?;
                }
                self.expect("->")?;
                self.sequence()?;
                self.act(Step::Leave);
                Form::Function
            }
            "while" => {
                self.step();
                self.extended()?;
                self.sequence()?;
                self.repeated()?;
                Form::Other
            }
            "for" => {
                self.step();
                self.extended()?;
                self.act(Step::Enter);
                let mut names = Names::new();
                self.unwalked(|skim| skim.simple_pattern(&mut names))?;
                self.expect("=")?;
                self.sequence()?;
                (self.eat_word("to") || self.eat_word("downto"))
                    .then_some(())
                    .ok_or(())?;
                self.sequence()?;
                self.locals(&names);
                self.repeated()?;
                self.act(Step::Leave);
                Form::Other
            }
            "assert" | "lazy" => {
                self.step();
                self.extended()?;
                self.simple()?;
                Form::Other
            }
            _ => self.application()?,
        };
        Ok(if signed { Form::Other } else { form })
    }

    /// `do .. done`
    fn repeated(&mut self) -> Bail<()> {
        self.expect_word("do")?;
        if !self.at_word("done") {
            self.sequence()?;
        }
        self.expect_word("done")
    }

    /// `~x`, `~x:y`, `~(x : int)` as a part of a tuple.
    fn labelled_part(&mut self) -> Bail<Form<'a>> {
        self.step();
        if self.eat("(") {
            self.lower()?;
            self.expect(":")?;
            self.unwalked(Self::a_type)?;
            self.expect(")")?;
        } else {
            let touches = self.touches(self.pos);
            self.lower()?;
            if touches && self.eat(":") {
                self.simple()?;
            }
        }
        Ok(Form::Labelled)
    }

    fn condition(&mut self) -> Bail<Form<'a>> {
        while self.eat_word("if") {
            self.extended()?;
            self.sequence()?;
            self.expect_word("then")?;
            self.expression()?;
            if !self.eat_word("else") {
                return Ok(Form::Other);
            }
        }
        self.expression()?;
        Ok(Form::Other)
    }

    /// `| Some x when ready x -> x | None -> .`
    fn cases(&mut self) -> Bail<()> {
        self.eat("|");
        loop {
            self.act(Step::Enter);
            let mut names = Names::new();
            self.unwalked(|skim| skim.pattern_into(&mut names))?;
            self.locals(&names);
            if self.eat_word("when") {
                self.sequence()?;
            }
            self.expect("->")?;
            if !self.eat(".") {
                self.sequence()?;
            }
            self.act(Step::Leave);
            if !self.eat("|") {
                return Ok(());
            }
        }
    }

    /// `f x ~label:y`, `Some x`, or a value alone.
    fn application(&mut self) -> Bail<Form<'a>> {
        let start = self.here();
        let head = self.simple()?;
        if matches!(head, Form::Element) && self.eat("<-") {
            self.expression()?;
            return Ok(Form::Other);
        }
        if !self.starts_argument() {
            return Ok(head);
        }
        let mut reads = false;
        if let Form::Value(value) = head {
            self.called(value.step);
            self.call(value);
            let system = value
                .path
                .is_some_and(|path| path.rsplit('.').next().map(str::trim) == Some("Sys"));
            reads = system
                && value
                    .name
                    .is_some_and(|name| self.word(name).starts_with("getenv"));
        }
        let mut variable = None;
        while self.starts_argument() {
            match self.argument()? {
                Some(Form::Value(value)) => {
                    if let Some(name) = value.name.filter(|_| !self.interface) {
                        self.refer(RefKind::Value, name, value.path);
                    }
                }
                Some(Form::Text(text)) => variable = Some(text),
                _ => {}
            }
        }
        if let Some(text) = variable.filter(|_| reads && !self.interface) {
            let content = self.word(text);
            let content = &content[1..content.len() - 1];
            if !content.is_empty() {
                self.envs.push((content, start));
            }
        }
        Ok(Form::Other)
    }

    /// An argument; nothing for one with a label.
    fn argument(&mut self) -> Bail<Option<Form<'a>>> {
        if !self.at("~") && !self.at("?") {
            return self.simple().map(Some);
        }
        self.step();
        let bracket = self.eat("(");
        let touches = self.touches(self.pos);
        let label = self.lower()?;
        if bracket {
            (self.at(":") || self.at(":>")).then_some(()).ok_or(())?;
            self.binding_type()?;
            self.expect(")")?;
        } else if touches && self.eat(":") {
            self.simple()?;
            return Ok(None);
        }
        self.note(Known::Read, label);
        self.use_value(self.word(label), label, None);
        Ok(None)
    }

    /// `a.b.(c)#d`
    fn simple(&mut self) -> Bail<Form<'a>> {
        self.deeper(|skim| {
            let mut form = skim.dotted()?;
            loop {
                let sign = skim.text_of(skim.pos);
                if skim.kind(skim.pos) != Some(Tok::Punct) || !sign.starts_with('#') {
                    return Ok(form);
                }
                skim.step();
                if sign == "#" {
                    let method = skim.lower()?;
                    if !skim.interface {
                        skim.refer(RefKind::Call, method, None);
                    }
                    form = skim.behind(Form::Other)?;
                } else {
                    skim.dotted()?;
                    form = Form::Other;
                }
            }
        })
    }

    fn dotted(&mut self) -> Bail<Form<'a>> {
        let form = self.primary()?;
        self.behind(form)
    }

    /// `.name`, `.M.name`, `.(i)`, `.[i]`, `.{i}`, `.%(i)` behind a value.
    fn behind(&mut self, mut form: Form<'a>) -> Bail<Form<'a>> {
        loop {
            let sign = self.text_of(self.pos);
            let punct = self.kind(self.pos) == Some(Tok::Punct);
            if !punct || sign != "." && !is_index(sign) {
                return Ok(form);
            }
            self.step();
            let mut indexed = is_index(sign);
            if !indexed && self.is_upper(self.pos) {
                self.module_path(false)?;
                if is_index(self.text_of(self.pos)) {
                    self.step();
                    indexed = true;
                } else {
                    self.expect(".")?;
                    self.is_lower(self.pos).then_some(()).ok_or(())?;
                }
            }
            form = Form::Element;
            if !indexed && self.is_lower(self.pos) {
                self.step();
                continue;
            }
            let close = match self.text_of(self.pos) {
                "(" => ")",
                "[" => "]",
                "{" => "}",
                _ => return Err(()),
            };
            self.step();
            self.sequence()?;
            self.expect(close)?;
        }
    }

    fn primary(&mut self) -> Bail<Form<'a>> {
        let start = self.pos;
        match self.kind(start).ok_or(())? {
            Tok::Str => return Ok(Form::Text(self.step())),
            Tok::Number | Tok::Rune => {
                self.step();
                return Ok(Form::Other);
            }
            Tok::RawStr => {
                (!self.at_quoted("{%%")).then_some(()).ok_or(())?;
                self.step();
                return Ok(Form::Other);
            }
            Tok::Word => return self.word_expression(),
            _ => {}
        }
        let sign = self.text_of(start);
        if is_prefix(sign) {
            let token = self.step();
            self.use_operator(token);
            self.deeper(Self::primary)?;
            return Ok(Form::Other);
        }
        match sign {
            "`" => self.tag()?,
            "[%" => self.extension()?,
            "(" => return self.brackets(),
            "[" => self.list("]")?,
            "[|" => self.list("|]")?,
            "[:" => self.list(":]")?,
            "{" => self.record()?,
            "{<" => self.object_copy()?,
            _ => return Err(()),
        }
        Ok(Form::Other)
    }

    fn word_expression(&mut self) -> Bail<Form<'a>> {
        if self.is_lower(self.pos) {
            // `size <- 1` sets a variable of an object.
            if self.sign_is(self.pos + 1, "<-") {
                self.step();
                return Ok(Form::Element);
            }
            return self.path_expression();
        }
        if self.is_upper(self.pos) {
            return self.path_expression();
        }
        match self.text_of(self.pos) {
            "_" | "true" | "false" => {
                self.step();
            }
            "object" => self.object()?,
            "new" => {
                self.step();
                self.extended()?;
                self.class_path()?;
            }
            "begin" => {
                self.step();
                self.extended()?;
                if !self.at_word("end") {
                    self.sequence()?;
                }
                self.expect_word("end")?;
            }
            _ => return Err(()),
        }
        Ok(Form::Other)
    }

    /// `row`, `M.row`, `M.( + )`, `M.N`, `M.(row + 1)`
    fn path_expression(&mut self) -> Bail<Form<'a>> {
        let mut path = None;
        if self.is_upper(self.pos) {
            path = Some(self.module_path(false)?);
            // Behind a constructor nothing but a value or a bracket follows a point.
            if !self.eat(".") {
                return Ok(Form::Other);
            }
        }
        if self.is_lower(self.pos) {
            let name = self.step();
            self.note(path.map_or(Known::Read, Known::Member), name);
            let step = self.use_value(self.word(name), name, path);
            return Ok(Form::Value(Value {
                name: Some(name),
                path,
                step,
            }));
        }
        if self.at_operator_name() {
            let (open, _) = self.operator_name()?;
            let step = self.use_value(self.between(open), open, path);
            return Ok(Form::Value(Value {
                name: None,
                path,
                step,
            }));
        }
        if self.at("(") && self.sign_is(self.pos + 1, "::") {
            self.constructor_name()?;
            return Ok(Form::Other);
        }
        ["(", "[", "[|", "[:", "{", "{<"]
            .iter()
            .any(|sign| self.at(sign))
            .then_some(())
            .ok_or(())?;
        self.act(Step::Enter);
        self.act(Step::Open(path));
        // `M.(a : t)` is none, unlike `(a : t)`.
        let next = self.pos + 1;
        if self.at("(") && !self.sign_is(next, ")") && !self.word_is(next, "module") {
            self.step();
            self.sequence()?;
            self.expect(")")?;
        } else {
            self.deeper(Self::primary)?;
        }
        self.act(Step::Leave);
        Ok(Form::Other)
    }

    /// `()`, `( + )`, `( :: )`, `(module M : S)`, `(a : t :> u)`, `(a; b)`
    fn brackets(&mut self) -> Bail<Form<'a>> {
        if self.at_operator_name() {
            return self.path_expression();
        }
        if self.sign_is(self.pos + 1, "::") {
            self.constructor_name()?;
            return Ok(Form::Other);
        }
        self.step();
        if self.eat(")") {
            return Ok(Form::Other);
        }
        if self.eat_word("module") {
            self.extended()?;
            self.module_expression(false)?;
            if self.eat(":") {
                self.unwalked(Self::module_type)?;
            }
        } else {
            self.sequence()?;
            self.binding_type()?;
        }
        self.expect(")")?;
        Ok(Form::Other)
    }

    /// `[a; b]`, `[| a; b |]`
    fn list(&mut self, close: &str) -> Bail<()> {
        self.step();
        if self.eat(close) {
            return Ok(());
        }
        loop {
            self.expression()?;
            if !self.eat(";") || self.at(close) {
                break;
            }
        }
        self.expect(close)
    }

    /// `{ row with name = "a"; M.size; ready : bool = true }`
    fn record(&mut self) -> Bail<()> {
        self.step();
        let mut at = self.pos;
        while self.is_upper(at) && self.sign_is(at + 1, ".") {
            at += 2;
        }
        let field = self.is_lower(at)
            && ["=", ";", "}", ":", ":>"]
                .iter()
                .any(|sign| self.sign_is(at + 1, sign));
        if !field {
            self.simple()?;
            self.expect_word("with")?;
        }
        loop {
            if self.is_upper(self.pos) {
                self.module_path(false)?;
                self.expect(".")?;
            }
            let name = self.lower()?;
            self.binding_type()?;
            if self.eat("=") {
                self.expression()?;
            } else {
                self.note(Known::Read, name);
                self.use_value(self.word(name), name, None);
            }
            if !self.eat(";") || self.at("}") {
                break;
            }
        }
        self.expect("}")
    }

    /// `{< size = 1; name >}`
    fn object_copy(&mut self) -> Bail<()> {
        self.step();
        while !self.at(">}") {
            self.lower()?;
            if self.eat("=") {
                self.expression()?;
            }
            if !self.eat(";") {
                break;
            }
        }
        self.expect(">}")
    }
}

// ---- facts ----

impl Skim<'_> {
    /// The comments directly above a definition, as the engine takes them.
    fn doc(&self, def: &RawDef, line_at: impl Fn(usize) -> u32) -> String {
        let mut expected = self.toks.get(def.above).map_or(0, |token| token.line);
        let mut lines: Vec<String> = Vec::new();
        let mut at = def.above;
        while at > 0 {
            at -= 1;
            let token = &self.toks[at];
            let end_line = line_at((token.end as usize).saturating_sub(1));
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                if end_line + 1 < expected {
                    break;
                }
                let start = token.start as usize;
                if !engine::trails_code(self.text.as_bytes(), start, end_line, expected) {
                    lines.push(super::strip_comment(self.slice(token)));
                }
                expected = token.line;
            } else if let Some(&open) = self.closed_attributes.get(&at) {
                // `[@@@warning "-32"]` stands between a comment and what it describes.
                if end_line + 1 < expected {
                    break;
                }
                expected = self.toks[open].line;
                at = open;
            } else {
                let sign = self.slice(token);
                if sign != ";;" && !(def.further && sign == "and") {
                    break;
                }
            }
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments that open the file.
    fn file_doc(&self) -> String {
        let lines: Vec<String> = self
            .toks
            .iter()
            .take_while(|token| matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .map(|token| super::strip_comment(self.slice(token)))
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }

    fn header(&self, def: &RawDef, kind: SymKind) -> String {
        let text = |end: usize| self.text.get(def.start..end).unwrap_or_default();
        let whole = text(def.end);
        let raw = match def.body {
            Some(body) => text(body),
            None => whole.split(['{', '\n']).next().unwrap_or_default(),
        };
        let prefix = (self.hooks.signature_prefix)(kind, whole);
        let written = engine::tidy_brackets(&facts::normalize_space(raw));
        let written = written
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        let written = format!("{prefix}{written}");
        facts::clip(&engine::compact_parameters(&written, def.name, 160), 160)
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
            let typed = parent.filter(|&at| symbols[at].kind().is_type());
            // A function in a signature is a method of it.
            let kind = if def.kind == SymKind::Fn && typed.is_some() {
                SymKind::Method
            } else {
                def.kind
            };
            let owner = typed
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
                line: def.line.unwrap_or(def.row),
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.header(def, kind).into(),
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
            .filter(|symbol| {
                let module = |parent: u32| symbols[parent as usize].kind() == SymKind::Mod;
                symbol.kind() == SymKind::Fn
                    || symbol.kind() == SymKind::Method && symbol.parent.is_some_and(module)
            })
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
                qualifier: raw
                    .qualifier
                    .map(|path| Name::from(facts::clip_space(path, facts::QUALIFIER_TEXT_BUDGET))),
                scope: scope_of(raw.byte),
                line: raw.line,
                byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                arity: NO_ARITY,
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
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .map(|&(name, token)| {
                let byte = self.byte_of(token);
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

#[cfg(all(test, feature = "lang-ocaml"))]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle with the passes that the dispatch gives an OCaml file.
    fn engine_parsed(path: &str, source: &[u8]) -> Result<Parsed, String> {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::OCaml, path, Some(source))
                .ok_or("no OCaml pack")?;
        let reads = crate::extract::tree_reads::hook(FileType::OCaml).ok_or("no reads of OCaml")?;
        let post_parse = [
            reads,
            crate::extract::ocaml_scopes::post_parse,
            crate::extract::sql::post_parse,
        ];
        Ok(engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        ))
    }

    fn read(path: &str, source: &[u8]) -> Result<Option<Parsed>, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::OCaml, path, Some(source))
                .ok_or("no OCaml pack")?;
        Ok(super::extract(path, source, false, true, &pack.hooks))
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
        ("empty.ml", ""),
        (
            "values.ml",
            "(* Rows. *)\nopen Util\n(** Limits it. Twice. *)\nlet limit = 10 (* of all *)\nlet a, b = 1, limit and (c, d) = 2, 3\nlet load ?(size = limit) ~path x : int = Row.find path (size + x)\nlet f = fun x -> x |> load ~path:a |> M.g\nlet ( >>= ) x f = f x\nlet none (type a) = function None -> . | Some (x : a) -> x\n",
        ),
        (
            "recursive.ml",
            "let rec even n = n = 0 || odd (n - 1)\n(* Odd. *)\nand odd n = not (even n) [@@inline]\nlet x = let rec go i = if i > 9 then i else go (i + 1) in go 0\nlet y = let a = x and b = a in a; b;\n",
        ),
        (
            "modules.ml",
            "module M = struct let one = 1 end\nmodule F (X : S) (_ : T) () = struct\n  include X\n  type t = X.t\nend\nmodule A = F (M) (struct let two = one end) ()\nmodule B = Fmt.Dump\nmodule C : sig val z : int end = (B : S)\nlet z = A.t M.one B.pp\n",
        ),
        (
            "signatures.ml",
            "module type S = sig\n  type t\n  val load : t -> M.t\n  module X : S with type t = int and module Y := Z\n  external c : int -> t = \"c\"\n  include module type of struct let y = 1 end\nend\nmodule type T = functor (X : S) -> (S) with type u = X.t\n",
        ),
        (
            "local.ml",
            "let f x =\n  let open Row in\n  let module N = struct let one = x end in\n  let exception Stop in\n  N.(one + M.(x)) + M.[ x ] + of_row M.{ a; b = c }\nlet g (module K : S) m = let module P = (val m : S) in K.go (module K : S)\n",
        ),
        (
            "types.ml",
            "type 'a t = A | B of 'a * int list | C : { x : int } -> 'b t [@@deriving show]\nand (+'a, -'b) u = { mutable name : string; run : 'c. 'c -> 'c }\ntype v = Row.t = private D of (int, string) Hashtbl.t\ntype w += E of < size : int; .. > | F\ntype z = [ `A of int & t | `B ] constraint 'a = [> `C ]\ntype nonrec m = ?a:int -> b:M(X).t -> (int -> #c) as 'q\nexception Gone of string\n",
        ),
        (
            "matches.ml",
            "let f x = match x with\n  | (a, Some b) | (b, Some a) when a > b -> a\n  | { M.name; size = n; _ }, (`Tag | `Row n) -> n\n  | 'a'..'z' :: _ as l -> l\n  | lazy x | exception Not_found -> try x with _ -> -1\n  | [| 1; -2 |] | M.(A) | #row | \"s\" -> begin end\n",
        ),
        (
            "loops.ml",
            "let () =\n  for i = 0 to n - 1 do a.(i) <- b.[i]; c.{i, 1} done;\n  while !go do go := false; r.x <- r.M.y done;\n  if a then b else if c then d; e.%(1) <- f\n",
        ),
        (
            "operators.ml",
            "let x = a :: b @ c ^ d && e || f, g\nlet y = f @@ g @@ h 1 + 2 * 3 ** 4 mod -5\nlet z = a <> b |> k = ( + ) 1 (M.( * ) 2 3)\nlet w = !r.x#m ~-1 lsl 2\nlet v = x == y; x := y, z\n",
        ),
        (
            "objects.ml",
            "class virtual ['a] row size : object end = object (self)\n  inherit base size as super\n  val mutable x = size\n  method private get y = x + y; self#set\n  method virtual set : int -> unit\n  initializer x <- 1\nend\nlet o = object method m = {< x = 1 >} end\nlet n = new M.row 1\n",
        ),
        (
            "binding.ml",
            "let f () =\n  let* x = load () and+ y = g in\n  let+ z = x in\n  let%lwt a = y in\n  x >>= fun r -> let b = r in b\n",
        ),
        (
            "extensions.ml",
            "[@@@warning \"-32\"]\nlet%test _ = f [%expr g x] [@a h y]\n[%%sql {|SELECT id FROM rows|}]\nlet x = [%e? Some y when z] + {%ext|text|}\nlet q = \"SELECT id FROM rows\" (* \"SELECT id FROM none\" *)\n",
        ),
        (
            "texts.ml",
            "let a = \"a\\n\\065\\x41\\\n  b%d\" ^ {sql|a \" b|sql} ^ {||}\nlet b = 'a', '\\'', '\\n', 0xFFL, 1_000, 1.5e-3\n(* '\"' \"*)\" {|*)|} (* in *) *)\nlet c' = b\n",
        ),
        (
            "environment.ml",
            "let home = Sys.getenv \"HOME\"\nlet f x = Stdlib.Sys.getenv_opt \"X\" |> g; Sys.argv \"Y\"\n",
        ),
        (
            "documents.ml",
            "(* First.\n   More. *)\n\nmodule M = struct\n  (* One. *)\n  let a = 1\n\n  (* Far. *)\n\n  let b = 2\n  (* Two. *)\n  [@@@ocaml.text]\n  type t = int (* behind *)\n  let c = 3\nend\n(* Alone. *)\ninclude struct let d = 4 end\n",
        ),
        (
            "script.ml",
            "#!/usr/bin/env ocaml\n#use \"topfind\";;\n#require \"unix\";;\nprint_endline \"a\";;\nlet x = 1 in x;;\nfoo x\nlet y = 2\n",
        ),
        (
            "files.mli",
            "(** Files. *)\nopen Row\n(** Loads. *)\nval load : ?a:int -> t list\nval ( + ) : int -> int\nmodule M : sig val x : int end\nmodule N = Fmt\nmodule type S = sig val y : N.t end\ninclude S with type t := int\ntype t = A and u = B\nexception E\nclass c : int -> object method m : int end\nexternal f : int -> int = \"f\" [@@noalloc]\n",
        ),
    ];

    const GIVEN_UP: &[(&str, &str)] = &[
        ("x.ml", "let x = \n"),
        ("x.ml", "let x = (1\n"),
        ("x.ml", "let x = \"a\n"),
        ("x.ml", "let x = 1 (* a\n"),
        ("x.ml", "let f x = match x with\n"),
        ("x.ml", "let x = 1 2 then\n"),
        ("x.ml", "type t = int print ()\n"),
        ("x.ml", "let x\n"),
        ("x.ml", "let x = f [@a (]\n"),
        ("x.mli", "let x = 1\n"),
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
        mutations_agree(FIXTURES, b"{}[]()'\";=<.,:-|~", check)
    }

    /// The calls, the uses of values and the types that a source names, in the order of the text.
    fn names(path: &str, source: &str, kind: RefKind) -> Result<Vec<String>, String> {
        let parsed = read(path, source.as_bytes())?.ok_or_else(|| format!("given up: {source}"))?;
        let mut refs: Vec<_> = parsed.facts.refs.iter().collect();
        refs.sort_by_key(|reference| reference.byte);
        Ok(refs
            .iter()
            .filter(|reference| reference.kind == kind)
            .map(|reference| reference.name.to_string())
            .collect())
    }

    /// Forms that the grammar rejects or reads in another way still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for (path, source, kind, expected) in [
            // An unknown escape is a warning of the compiler.
            (
                "a.ml",
                "let x = Str.regexp \"\\d+\" |> load\n",
                RefKind::Call,
                &["regexp", "load"][..],
            ),
            (
                "a.mli",
                "#!/usr/bin/env ocaml\nval x : int\n",
                RefKind::Type,
                &["int"],
            ),
            // `row#base` is a class behind a type and no type `row#`.
            (
                "a.ml",
                "type t = row#base * int\n",
                RefKind::Type,
                &["row", "int"],
            ),
        ] {
            let found = names(path, source, kind)?;
            if found != expected {
                return Err(format!("{source}: {found:?}"));
            }
        }
        Ok(())
    }

    /// `a <> b` and `f ^^ g` apply neither side; parameters of classes and methods hide the values
    /// of the file.
    #[test]
    fn compared_values_are_no_calls() -> Result<(), String> {
        let source = "let limit = 1\nlet low = 2\nlet x = low <> limit\nlet y = low ^^ limit\nlet run = low\nlet z = 1 |> run\nclass c low = object method m limit = low + limit end\n";
        let calls = names("a.ml", source, RefKind::Call)?;
        if calls != ["run"] {
            return Err(format!("{calls:?}"));
        }
        let parsed = read("a.ml", source.as_bytes())?.ok_or("given up")?;
        let hidden = parsed
            .facts
            .refs
            .iter()
            .any(|reference| reference.line == 7 && reference.kind == RefKind::Value);
        if hidden {
            return Err(format!("{:?}", parsed.facts.refs));
        }
        Ok(())
    }

    /// Every type, module and class behind `and` is a definition of its own.
    #[test]
    fn definitions_behind_and_are_kept() -> Result<(), String> {
        let source = "type a = A of b\nand b = B of a\nmodule rec M : S = struct let x = 1 end\nand N : S = struct let y = 2 end\nclass c = object end\nand d = object end\n";
        let parsed = read("a.ml", source.as_bytes())?.ok_or("given up")?;
        let known: Vec<(SymKind, &str, u32, u32, &str)> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| {
                (
                    symbol.kind(),
                    symbol.name.as_str(),
                    symbol.line,
                    symbol.end_line,
                    symbol.signature.as_str(),
                )
            })
            .collect();
        let expected = [
            (SymKind::Alias, "a", 1, 1, "type a = A of b"),
            (SymKind::Alias, "b", 2, 2, "and b"),
            (
                SymKind::Mod,
                "M",
                3,
                3,
                "module rec M : S = struct let x = 1 end",
            ),
            (SymKind::Const, "x", 3, 3, "let x = 1"),
            (SymKind::Mod, "N", 4, 4, "and N : S"),
            (SymKind::Const, "y", 4, 4, "let y = 2"),
            (SymKind::Class, "c", 5, 5, "class c = object end"),
            (SymKind::Class, "d", 6, 6, "and d"),
        ];
        if known == expected {
            Ok(())
        } else {
            Err(format!("{known:?}"))
        }
    }

    /// The `uri` library.
    const ROOT: &str = ".cache/corpus-snapshots/a45caefd2c1e1a90e15981787bc0b4ac6254695e23a8c057b384c8a65d35c003/source/source";

    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "ml" || extension == "mli")
            {
                files.push(path);
            }
        }
    }

    /// Every file is read, with the facts of the engine.
    #[test]
    #[ignore = "needs the local corpus snapshots; run with --ignored"]
    fn corpus_matches_engine() -> Result<(), String> {
        let mut files = Vec::new();
        collect(Path::new(ROOT), &mut files);
        if files.is_empty() {
            return Err("no OCaml corpus files".to_owned());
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
        probe("ml", check);
        probe("mli", check);
    }
}
