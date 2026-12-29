//! Zig reader: recursive descent over the tokens of `zig_tokens`, with the facts of the
//! tree-sitter engine (`queries/zig.scm` and the reads of `tree_reads`), or `None` for the engine.
//! The differential oracle in this file proves parity.
//!
//! The grammar cuts some valid forms in its own way, and the facts follow it: a sign of a type
//! takes only the name behind it, so `*mod.Row` is the member `Row` of `*mod` and `!ready(x)` a
//! call of `!ready`; `try a + b` tries the sum. It knows no `struct {}` without members.

use super::lexer::{Tok, Token};
use super::zig_tokens;
use crate::domain::facts::{
    self, Binding, Coverage, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE, Ref, RefKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use smallvec::SmallVec;

type Bail<T> = Result<T, ()>;

/// Extracts Zig facts without a syntax tree, or returns `None` for the engine path.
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
    let toks = zig_tokens::tokens(source);
    if let Some(bad) = toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| token.kind != Tok::LineComment)
        .map(|(index, _)| index)
        .collect();
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks: &toks,
        sig,
        pos: 0,
        defs: Vec::new(),
        refs: Vec::new(),
        notes: Vec::new(),
        bindings: Vec::new(),
        fields: Vec::new(),
        imports: Vec::new(),
        depth: 0,
    };
    let read = skim.members(Container::File);
    if read.is_err() || skim.pos < skim.sig.len() {
        super::given_up(skim.tok(skim.pos).map_or(u32::MAX, |token| token.start));
        return None;
    }
    let mut notes = std::mem::take(&mut skim.notes);
    notes.sort_by_key(|(token, _)| token.start);
    let mut parsed = skim.assemble();
    let mut reader = Reader::new(&parsed.spans, &parsed.facts);
    for (token, note) in notes {
        let word = &text[token.start as usize..token.end as usize];
        if !reader.matters(word) {
            continue;
        }
        match note {
            Note::Read => reader.note(Role::Read, token.start, word, token.line),
            Note::Declared => reader.note(Role::Declared, token.start, word, token.line),
            Note::Member(owner) => {
                reader.member(owner, word, token.start, token.line);
            }
        }
    }
    let found = reader.finish(false);
    found.apply(&mut parsed.facts);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

struct RawDef {
    start: usize,
    end: usize,
    /// The token of the name.
    name: usize,
    kind: SymKind,
    /// Where the body of a function starts.
    body: Option<usize>,
    /// The comments that describe it stand in front of this token.
    above: usize,
}

struct RawRef<'a> {
    kind: RefKind,
    /// The token of the name.
    name: usize,
    qualifier: Option<&'a str>,
}

struct RawBinding {
    position: usize,
    line: u32,
    /// The token of the name.
    name: usize,
    type_name: String,
    declared: bool,
    call: bool,
}

struct RawField {
    position: usize,
    name: usize,
    type_name: String,
}

/// The part that a name plays, for the reads of constants.
enum Note<'a> {
    Read,
    Declared,
    /// The member of this name.
    Member(&'a str),
}

/// What an expression or a type is, as far as the places that read it need to know.
enum Kind<'a> {
    /// The token of a name.
    Name(usize),
    /// `object.name`: the token of the name.
    Member(Object<'a>, usize),
    /// First and last token of what is called, and the last text among the arguments.
    Call((usize, usize), Option<&'a str>),
    /// `Row{ .. }`: first and last token of the type.
    Made((usize, usize)),
    /// `.{ .name = "text" }`: the last such text, and the path of its `root_source_file`.
    List {
        text: Option<&'a str>,
        root: Option<&'a str>,
    },
    /// `*Row`: the names directly in it.
    Pointer(SmallVec<[usize; 2]>),
    /// `E!Row`, `!Row`: the name behind the sign.
    ErrorUnion(Option<usize>),
    /// `@import("path")`
    Import(&'a str),
    Struct,
    Enum,
    /// `"text"`
    Text(Option<&'a str>),
    /// A number or an operation: the value of a constant.
    Value,
    /// Brackets, an error set or a labeled block, which the grammar takes for no field type.
    Grouped,
    /// `undefined`: the grammar has no node for it.
    Nothing,
    Other,
}

/// What stands in front of `.name`.
enum Object<'a> {
    Nothing,
    Name(usize),
    Pointer(Option<usize>),
    Import(&'a str),
    Other,
}

struct Node<'a> {
    start: usize,
    end: usize,
    kind: Kind<'a>,
}

impl Node<'_> {
    fn name(&self) -> Option<usize> {
        match self.kind {
            Kind::Name(name) => Some(name),
            _ => None,
        }
    }
}

/// A part of a declaration or an assignment.
struct Part<'a> {
    node: Node<'a>,
    /// It is the type behind `:`.
    typed: bool,
}

type Parts<'a> = SmallVec<[Part<'a>; 3]>;

/// What members stand in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    File,
    Struct,
    Other,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    /// The tokens that are no comments.
    sig: Vec<usize>,
    pos: usize,
    defs: Vec<RawDef>,
    refs: Vec<RawRef<'a>>,
    notes: Vec<(Token, Note<'a>)>,
    bindings: Vec<RawBinding>,
    fields: Vec<RawField>,
    imports: Vec<Import>,
    depth: usize,
}

const MAX_DEPTH: usize = 200;

/// Levels of the operators in the grammar.
const BITS: u8 = 4;
const PRODUCT: u8 = 7;

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "addrspace"
            | "align"
            | "allowzero"
            | "and"
            | "anyframe"
            | "anytype"
            | "asm"
            | "break"
            | "callconv"
            | "catch"
            | "comptime"
            | "const"
            | "continue"
            | "defer"
            | "else"
            | "enum"
            | "errdefer"
            | "error"
            | "export"
            | "extern"
            | "fn"
            | "for"
            | "if"
            | "inline"
            | "linksection"
            | "noalias"
            | "noinline"
            | "nosuspend"
            | "opaque"
            | "or"
            | "orelse"
            | "packed"
            | "pub"
            | "resume"
            | "return"
            | "struct"
            | "suspend"
            | "switch"
            | "test"
            | "threadlocal"
            | "try"
            | "union"
            | "unreachable"
            | "var"
            | "volatile"
            | "while"
    )
}

/// Types that the grammar knows by name; `f80` and `c_char` are plain names for it.
fn is_builtin_type(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "f16"
            | "f32"
            | "f64"
            | "f128"
            | "void"
            | "type"
            | "anyerror"
            | "anyopaque"
            | "anytype"
            | "noreturn"
            | "isize"
            | "usize"
            | "comptime_int"
            | "comptime_float"
            | "c_short"
            | "c_ushort"
            | "c_int"
            | "c_uint"
            | "c_long"
            | "c_ulong"
            | "c_longlong"
            | "c_ulonglong"
            | "c_longdouble"
    ) || word.strip_prefix(['i', 'u']).is_some_and(|bits| {
        bits.starts_with(|ch: char| matches!(ch, '1'..='9'))
            && bits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// `Row` and `RowList`, not `ROW`: a name that holds a type.
fn names_type(name: &str) -> bool {
    name.starts_with(|ch: char| ch.is_ascii_uppercase())
        && name.contains(|ch: char| ch.is_ascii_lowercase())
}

/// What stands between the quotes, behind the last escape as the grammar cuts it; `None` for `""`.
fn content(text: &str) -> Option<&str> {
    let inside = text.get(1..text.len().checked_sub(1)?)?;
    // `\\\\` is one escape.
    let mut found = None;
    let mut at = 0;
    while let Some(next) = inside[at..].find('\\') {
        found = Some(at + next);
        at = (at + next + 2).min(inside.len());
        if !inside.is_char_boundary(at) {
            return None;
        }
    }
    let last = match found {
        None => inside,
        Some(at) => {
            let escape = &inside[at + 1..];
            let length = match escape.as_bytes().first()? {
                b'x' => {
                    1 + escape[1..]
                        .bytes()
                        .take_while(u8::is_ascii_hexdigit)
                        .count()
                }
                b'u' => escape.find('}')? + 1,
                _ => 1,
            };
            &escape[length..]
        }
    };
    (!last.is_empty()).then_some(last)
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.sig.get(index).map(|&token| &self.toks[token])
    }

    fn token_kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.tok(index)
            .and_then(|token| self.text.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    /// The source from the token `first` to the token `last`.
    fn span(&self, (first, last): (usize, usize)) -> &'a str {
        self.text
            .get(self.byte_of(first)..self.end_of(last))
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

    fn line_of(&self, index: usize) -> u32 {
        self.tok(index).map_or(0, |token| token.line)
    }

    fn sign_is(&self, index: usize, sign: &str) -> bool {
        self.token_kind(index) == Some(Tok::Punct) && self.text_of(index) == sign
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.token_kind(index) == Some(Tok::Word) && self.text_of(index) == word
    }

    fn at(&self, sign: &str) -> bool {
        self.sign_is(self.pos, sign)
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.at(sign);
        self.pos += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    /// `row`, `@"any name"`; no `@import` and no keyword.
    fn is_name(&self, index: usize) -> bool {
        let text = self.text_of(index);
        self.token_kind(index) == Some(Tok::Word)
            && (!text.starts_with('@') || text.starts_with("@\""))
            && !is_keyword(text)
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// A label in front of one of these words or of `{`: `done: while (true) {`.
    fn labels(&self, words: &[&str]) -> bool {
        self.is_name(self.pos)
            && self.sign_is(self.pos + 1, ":")
            && (self.sign_is(self.pos + 2, "{") && words.is_empty()
                || words.iter().any(|word| self.word_is(self.pos + 2, word)))
    }

    fn node(&self, start: usize, kind: Kind<'a>) -> Node<'a> {
        Node {
            start,
            end: self.pos - 1,
            kind,
        }
    }

    fn note(&mut self, name: usize, note: Note<'a>) {
        // The grammar spells `@"row"` with a text, which reads nothing.
        if let Some(&token) = self.tok(name)
            && !self.text_of(name).starts_with('@')
        {
            self.notes.push((token, note));
        }
    }

    fn declare(&mut self, name: usize) {
        self.note(name, Note::Declared);
    }

    /// A name that is no more than a value or a type here.
    fn used(&mut self, node: &Node) {
        if let Some(name) = node.name() {
            self.note(name, Note::Read);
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
}

// ---- declarations ----

impl<'a> Skim<'a> {
    /// The members up to the closing brace or the end of the file; whether there are some.
    fn members(&mut self, container: Container) -> Bail<bool> {
        let first = self.pos;
        while self.pos < self.sig.len() && !self.at("}") {
            let start = self.pos;
            let next = self.text_of(start + 1);
            let word = match self.token_kind(start) {
                Some(Tok::Word) => self.text_of(start),
                _ => "",
            };
            match word {
                "test" => self.test()?,
                "comptime" if next == "{" => {
                    self.pos += 1;
                    self.block()?;
                }
                // Up to Zig 0.14.
                "usingnamespace" | "pub"
                    if word == "usingnamespace" && !matches!(next, ":" | "," | "=" | "}")
                        || next == "usingnamespace" =>
                {
                    self.pos += 1 + usize::from(word == "pub");
                    self.value()?;
                    self.expect(";")?;
                }
                "pub" | "const" | "var" | "threadlocal" | "export" | "fn" | "noinline" => {
                    self.member(container)?;
                }
                "extern" if !matches!(next, "struct" | "union" | "enum" | "opaque") => {
                    self.member(container)?;
                }
                "inline" if !matches!(next, "for" | "while") => self.member(container)?,
                _ => {
                    self.field()?;
                    if !self.eat(",") && !self.at("}") && self.pos < self.sig.len() {
                        return Err(());
                    }
                }
            }
        }
        Ok(self.pos > first)
    }

    /// `test "opens" { .. }`, `test open { .. }`, `test { .. }`
    fn test(&mut self) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        let named = self.token_kind(self.pos) == Some(Tok::Str) || self.is_name(self.pos);
        self.pos += usize::from(named);
        self.block()?;
        if named {
            self.define(start, start + 1, SymKind::Fn, None, start);
        }
        Ok(())
    }

    /// `pub const limit: u8 = 5;`, `extern "c" fn open(path: Path) c_int;`
    fn member(&mut self, container: Container) -> Bail<()> {
        let start = self.pos;
        self.eat_word("pub");
        if self.eat_word("extern") {
            self.pos += usize::from(self.token_kind(self.pos) == Some(Tok::Str));
        } else if !self.eat_word("export") && !self.eat_word("inline") {
            self.eat_word("noinline");
        }
        if self.eat_word("fn") {
            return self.function(start);
        }
        self.eat_word("threadlocal");
        let constant = self.at_word("const");
        let mut parts = Parts::new();
        self.header(&mut parts)?;
        if self.eat("=") {
            let node = self.value()?;
            parts.push(Part { node, typed: false });
        }
        self.expect(";")?;
        self.variable(start, start, &parts, Some((container, constant)));
        Ok(())
    }

    fn define(
        &mut self,
        start: usize,
        name: usize,
        kind: SymKind,
        body: Option<usize>,
        above: usize,
    ) {
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end_of(self.pos - 1),
            name,
            kind,
            body,
            above,
        });
    }

    /// Behind `fn` of the declaration that starts at `start`.
    fn function(&mut self, start: usize) -> Bail<()> {
        let name = self.is_name(self.pos).then_some(self.pos);
        self.pos += usize::from(name.is_some());
        let result = self.prototype()?;
        self.type_refs(&result, false);
        let body = if self.eat(";") {
            None
        } else {
            let body = self.byte_of(self.pos);
            self.block()?;
            Some(body)
        };
        if let Some(name) = name {
            self.define(start, name, SymKind::Fn, body, start);
        }
        Ok(())
    }

    /// `(self: *Row, comptime T: type, ...) callconv(.c) !void`; the type of the result.
    fn prototype(&mut self) -> Bail<Node<'a>> {
        self.expect("(")?;
        while !self.eat(")") {
            if !self.eat("...") {
                self.parameter()?;
            }
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        for word in ["align", "addrspace", "linksection", "callconv"] {
            self.attribute(word)?;
        }
        let result = self.a_type()?;
        self.used(&result);
        Ok(result)
    }

    fn parameter(&mut self) -> Bail<()> {
        let start = self.pos;
        if !self.eat_word("noalias") {
            self.eat_word("comptime");
        }
        let name = (self.is_name(self.pos) && self.sign_is(self.pos + 1, ":")).then_some(self.pos);
        if let Some(name) = name {
            if !is_builtin_type(self.text_of(name)) {
                self.declare(name);
            }
            self.pos += 2;
        }
        let node = self.a_type()?;
        self.used(&node);
        self.type_refs(&node, true);
        let written = self.span((node.start, node.end));
        if let Some(name) = name
            && !matches!(node.kind, Kind::Nothing)
            && !written.contains("Self")
            && !written.contains("@This")
        {
            self.bindings.push(RawBinding {
                position: self.byte_of(start),
                line: self.line_of(start),
                name,
                type_name: self.declared_type(written),
                declared: true,
                call: false,
            });
        }
        Ok(())
    }

    fn declared_type(&self, written: &str) -> String {
        engine::declared_type(self.path, written)
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    /// `T`, `*T`, `mod.T` and for a parameter `*mod.T`: uses of these types.
    fn type_refs(&mut self, node: &Node<'a>, parameter: bool) {
        let (name, qualifier) = match &node.kind {
            Kind::Name(name) => (*name, None),
            Kind::Pointer(names) => {
                for &name in names {
                    self.refer(RefKind::Type, name, None);
                }
                return;
            }
            Kind::Member(Object::Name(owner), name) => (*name, Some(*owner)),
            Kind::Member(Object::Pointer(Some(owner)), name) if parameter => (*name, Some(*owner)),
            _ => return,
        };
        let qualifier = qualifier.map(|owner| self.text_of(owner));
        self.refer(RefKind::Type, name, qualifier);
    }

    fn refer(&mut self, kind: RefKind, name: usize, qualifier: Option<&'a str>) {
        self.refs.push(RawRef {
            kind,
            name,
            qualifier,
        });
    }

    /// `name: Row align(4) = .{}`, `Row` in a tuple, `red = 1` in an enum.
    fn field(&mut self) -> Bail<()> {
        let start = self.pos;
        self.eat_word("comptime");
        let word = self.token_kind(self.pos) == Some(Tok::Word);
        let name = (word && self.sign_is(self.pos + 1, ":")).then_some(self.pos);
        if name.is_some() {
            self.is_name(self.pos).then_some(()).ok_or(())?;
            self.pos += 2;
        }
        let node = self.a_type()?;
        if matches!(node.kind, Kind::Grouped) {
            super::beyond_grammar();
        }
        if let Some(name) = name {
            self.used(&node);
            let written = self.span((node.start, node.end));
            let plain = !["null", "undefined", "true", "false"].contains(&self.text_of(name));
            if plain && !matches!(node.kind, Kind::Nothing) {
                self.fields.push(RawField {
                    position: self.byte_of(start),
                    name,
                    type_name: engine::field_type(self.path, written),
                });
            }
        }
        self.attribute("align")?;
        if self.eat("=") {
            self.value()?;
        }
        Ok(())
    }

    /// `align(4)`; whether it stands here.
    fn attribute(&mut self, word: &str) -> Bail<bool> {
        if !self.eat_word(word) {
            return Ok(false);
        }
        self.bracketed()?;
        Ok(true)
    }

    /// `(value)` behind a word.
    fn bracketed(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.value()?;
        self.expect(")")
    }

    /// `const name: Row align(4)` in front of `=`, `,` or `;`.
    fn header(&mut self, parts: &mut Parts<'a>) -> Bail<()> {
        if !self.eat_word("const") && !self.eat_word("var") {
            return Err(());
        }
        let name = self.name()?;
        self.declare(name);
        parts.push(Part {
            node: self.node(name, Kind::Name(name)),
            typed: false,
        });
        if self.eat(":") {
            let node = self.a_type()?;
            self.used(&node);
            parts.push(Part { node, typed: true });
        }
        for word in ["align", "addrspace", "linksection"] {
            let start = self.pos;
            if self.attribute(word)? {
                let node = self.node(start, Kind::Other);
                parts.push(Part { node, typed: false });
            }
        }
        Ok(())
    }

    /// The facts of a declaration or an assignment that ends with the token in front. The
    /// patterns of the query name the last plain name in front of what they look for, so
    /// `const row: Row = open();` binds `Row`; `member` holds the container and whether it is
    /// `const`.
    fn variable(
        &mut self,
        start: usize,
        above: usize,
        parts: &[Part<'a>],
        member: Option<(Container, bool)>,
    ) {
        let kept = matches!(member, Some((Container::File | Container::Struct, _)));
        let varies = kept && matches!(member, Some((_, false)));
        let fixed = kept && !varies;
        // `row = rows.next;` declares nothing.
        let Some(Kind::Name(first)) = parts.first().map(|part| &part.node.kind) else {
            return;
        };
        let declares = *first > 0 && matches!(self.text_of(*first - 1), "const" | "var");
        let mut name = None;
        let mut value_name = None;
        let mut definition = None;
        let mut import: Option<Import> = None;
        let mut binding = RawBinding {
            position: self.byte_of(start),
            line: self.line_of(start),
            name: start,
            type_name: String::new(),
            declared: false,
            call: false,
        };
        for part in parts {
            if let Kind::Name(found) = part.node.kind {
                // `var total: Size = first;`: the first name is the one declared.
                if let Some(name) = name {
                    if part.typed {
                        binding.name = name;
                        binding.type_name = self.declared_type(self.text_of(found));
                        binding.declared = true;
                    }
                    continue;
                }
                name = Some(found);
                if !names_type(self.text_of(found)) {
                    value_name = Some(found);
                }
                if varies {
                    definition = Some((SymKind::Var, found));
                }
                continue;
            }
            let Some(name) = name else { continue };
            if part.typed && !matches!(part.node.kind, Kind::Nothing) {
                binding.name = name;
                binding.type_name = self.declared_type(self.span((part.node.start, part.node.end)));
                binding.declared = true;
            }
            match &part.node.kind {
                Kind::Struct if declares => definition = Some((SymKind::Struct, name)),
                Kind::Enum if declares => definition = Some((SymKind::Enum, name)),
                Kind::Made(made) => {
                    binding.name = name;
                    binding.type_name = engine::type_name(self.span(*made));
                    binding.declared = true;
                }
                Kind::Call(callee, _) => {
                    binding.name = name;
                    binding.type_name = crate::domain::typescript_text::called(self.span(*callee));
                    binding.call = true;
                    binding.declared = false;
                }
                Kind::Import(path) if declares => self.import(&mut import, start, name, path, None),
                Kind::Member(Object::Import(path), member) if declares => {
                    self.import(&mut import, start, name, path, Some(*member));
                }
                Kind::Member(Object::Name(owner), member) if declares => {
                    let path = self.text_of(*owner);
                    self.import(&mut import, start, name, path, Some(*member));
                }
                _ => {}
            }
        }
        // `const limit = 5;`: the value stands directly in front of the semicolon.
        if fixed
            && parts
                .iter()
                .any(|part| part.typed && !matches!(part.node.kind, Kind::Name(_)))
        {
            // `const keywords: Map(Tag) = .init(..)`: the query can take the type for the value.
            super::beyond_grammar();
        }
        let last = parts
            .iter()
            .rfind(|part| !matches!(part.node.kind, Kind::Nothing));
        if fixed
            && !self.comment_before(self.pos - 1)
            && let Some(name) = value_name
            && last.is_some_and(|part| {
                matches!(
                    part.node.kind,
                    Kind::Text(_)
                        | Kind::Value
                        | Kind::Made(_)
                        | Kind::List { .. }
                        | Kind::Call(..)
                )
            })
        {
            definition = Some((SymKind::Const, name));
        }
        if let Some((kind, name)) = definition {
            self.define(start, name, kind, None, above);
        }
        self.imports.extend(import);
        if !binding.type_name.is_empty() {
            self.bindings.push(binding);
        }
    }

    /// Adds to the import that the declaration at `start` makes.
    fn import(
        &self,
        import: &mut Option<Import>,
        start: usize,
        alias: usize,
        path: &str,
        member: Option<usize>,
    ) {
        let import = import.get_or_insert_with(|| Import {
            line: self.line_of(start),
            ..Import::default()
        });
        import.spec = engine::unquote(path).into();
        import.alias = Some(self.text_of(alias).into());
        if let Some(member) = member {
            let name = Name::from(self.text_of(member));
            if !import.names.contains(&name) {
                import.names.push(name);
            }
        }
    }

    /// A comment stands directly in front of this token.
    fn comment_before(&self, index: usize) -> bool {
        index > 0 && index < self.sig.len() && self.sig[index] - self.sig[index - 1] > 1
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    fn block(&mut self) -> Bail<()> {
        self.expect("{")?;
        while !self.eat("}") {
            self.deeper(|skim| skim.statement(true))?;
        }
        Ok(())
    }

    /// `{ .. }` or `done: { .. }`; whether one stands here.
    fn some_block(&mut self) -> Bail<bool> {
        if self.labels(&[]) {
            self.pos += 2;
        } else if !self.at("{") {
            return Ok(false);
        }
        self.block()?;
        Ok(true)
    }

    /// One statement; behind `else` it declares nothing.
    fn statement(&mut self, declares: bool) -> Bail<()> {
        if self.some_block()? {
            return Ok(());
        }
        if self.labels(&["for", "while", "inline", "switch"]) {
            self.pos += 2;
        }
        let start = self.pos;
        let word = match self.token_kind(start) {
            Some(Tok::Word) => self.text_of(start),
            _ => "",
        };
        match word {
            "comptime" => {
                self.pos += 1;
                if self.some_block()? {
                    return Ok(());
                }
                let above = if self.line_of(self.pos) == self.line_of(start) {
                    start
                } else {
                    self.pos
                };
                self.declaration(above, declares)
            }
            "defer" | "suspend" | "nosuspend" | "errdefer" => {
                self.pos += 1;
                if word == "errdefer" {
                    self.payload()?;
                }
                if self.some_block()? {
                    return Ok(());
                }
                self.assignable()?;
                self.expect(";")
            }
            "if" => {
                self.pos += 1;
                self.bracketed()?;
                self.payload()?;
                self.branches()
            }
            "for" | "while" | "inline" => {
                self.loop_head()?;
                self.branches()
            }
            "switch" => self.switch(),
            _ => self.declaration(start, declares),
        }
    }

    /// The body of `if` or a loop, and its `else`.
    fn branches(&mut self) -> Bail<()> {
        if !self.some_block()? {
            self.assignable()?;
            if self.eat(";") {
                return Ok(());
            }
            self.at_word("else").then_some(()).ok_or(())?;
        }
        if self.eat_word("else") {
            self.payload()?;
            return self.deeper(|skim| skim.statement(false));
        }
        Ok(())
    }

    /// `const a, var b = pair();`, `row.size += 1;`, `open();`; comments in front of the token
    /// `above` describe what it declares.
    fn declaration(&mut self, above: usize, declares: bool) -> Bail<()> {
        let start = self.pos;
        let mut parts = Parts::new();
        let mut declared = false;
        loop {
            if self.at_word("const") || self.at_word("var") {
                declares.then_some(()).ok_or(())?;
                declared = true;
                self.header(&mut parts)?;
            } else {
                let node = self.value()?;
                parts.push(Part { node, typed: false });
            }
            if !self.eat(",") {
                break;
            }
        }
        let single = parts.len() == 1 && !declared;
        if single && self.eat(";") {
            return Ok(());
        }
        if !self.eat("=") {
            (single && self.eat_assignment()).then_some(()).ok_or(())?;
        }
        let node = self.value()?;
        parts.push(Part { node, typed: false });
        self.expect(";")?;
        self.variable(start, above, &parts, None);
        Ok(())
    }

    fn eat_assignment(&mut self) -> bool {
        let found = self.token_kind(self.pos) == Some(Tok::Punct)
            && matches!(
                self.text_of(self.pos),
                "=" | "*="
                    | "*%="
                    | "*|="
                    | "/="
                    | "%="
                    | "+="
                    | "+%="
                    | "+|="
                    | "-="
                    | "-%="
                    | "-|="
                    | "<<="
                    | "<<|="
                    | ">>="
                    | "&="
                    | "^="
                    | "|="
            );
        self.pos += usize::from(found);
        found
    }

    /// `row.size = 1` where no declaration can stand.
    fn assignable(&mut self) -> Bail<()> {
        self.value()?;
        if self.eat_assignment() {
            self.value()?;
        }
        Ok(())
    }

    /// `|row|`, `|*row, index|`
    fn payload(&mut self) -> Bail<()> {
        if !self.eat("|") {
            return Ok(());
        }
        loop {
            self.eat("*");
            let name = self.name()?;
            self.declare(name);
            if !self.eat(",") || self.at("|") {
                return self.expect("|");
            }
        }
    }

    /// `inline for (rows, 0..) |row, index|`, `while (next()) |row| : (size += 1)`
    fn loop_head(&mut self) -> Bail<()> {
        self.eat_word("inline");
        if self.eat_word("while") {
            self.bracketed()?;
            self.payload()?;
            if self.eat(":") {
                self.expect("(")?;
                self.assignable()?;
                self.expect(")")?;
            }
            return Ok(());
        }
        self.eat_word("for").then_some(()).ok_or(())?;
        self.expect("(")?;
        loop {
            self.value()?;
            if self.eat("..") && !self.at(",") && !self.at(")") {
                self.value()?;
            }
            if !self.eat(",") || self.at(")") {
                break;
            }
        }
        self.expect(")")?;
        self.at("|").then_some(()).ok_or(())?;
        self.payload()
    }

    /// `switch (row) { .a, .b => |value| open(value), 1...3 => {}, inline else => {} }`
    fn switch(&mut self) -> Bail<()> {
        self.pos += 1;
        self.bracketed()?;
        self.expect("{")?;
        while !self.eat("}") {
            self.eat_word("inline");
            if !self.eat_word("else") {
                loop {
                    self.value()?;
                    if self.eat("...") {
                        self.value()?;
                    }
                    if !self.eat(",") || self.at("=>") {
                        break;
                    }
                }
            }
            self.expect("=>")?;
            self.payload()?;
            self.assignable()?;
            if !self.eat(",") {
                return self.expect("}");
            }
        }
        Ok(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// An expression whose value is read here.
    fn value(&mut self) -> Bail<Node<'a>> {
        let node = self.operation(1)?;
        self.used(&node);
        Ok(node)
    }

    /// Operands with operators of at least this level between them.
    fn operation(&mut self, lowest: u8) -> Bail<Node<'a>> {
        let mut left = self.deeper(Self::operand)?;
        while let Some((length, level)) = self.operator().filter(|&(_, level)| level >= lowest) {
            self.used(&left);
            let catches = self.at_word("catch");
            self.pos += length;
            // `catch` takes everything of its level behind it.
            let next = if catches {
                self.payload()?;
                level
            } else {
                level + 1
            };
            let right = self.deeper(|skim| skim.operation(next))?;
            self.used(&right);
            let kind = if catches { Kind::Other } else { Kind::Value };
            left = self.node(left.start, kind);
        }
        Ok(left)
    }

    /// The number of tokens of the operator here, and its level.
    fn operator(&self) -> Option<(usize, u8)> {
        let text = self.text_of(self.pos);
        let level = match self.token_kind(self.pos)? {
            Tok::Word => match text {
                "or" => 1,
                "and" => 2,
                "orelse" | "catch" => BITS,
                _ => return None,
            },
            Tok::Punct => match text {
                "==" | "!=" | "<" | ">" | "<=" | ">=" => 3,
                "&" | "^" | "|" => BITS,
                "<<" | ">>" | "<<|" => 5,
                "+" | "-" | "++" | "+%" | "-%" | "+|" | "-|" => 6,
                "*" if self.sign_is(self.pos + 1, "*")
                    && self.end_of(self.pos) == self.byte_of(self.pos + 1) =>
                {
                    return Some((2, PRODUCT));
                }
                "*" | "/" | "%" | "*%" | "*|" | "||" => PRODUCT,
                _ => return None,
            },
            _ => return None,
        };
        Some((1, level))
    }

    fn operand(&mut self) -> Bail<Node<'a>> {
        let start = self.pos;
        match self.token_kind(start).ok_or(())? {
            Tok::Punct => match self.text_of(start) {
                "-" | "-%" | "~" | "&" => self.signed(),
                "!" if self.negates(start + 1) => self.signed(),
                "{" => {
                    self.block()?;
                    Ok(self.node(start, Kind::Other))
                }
                _ => self.suffixed(true),
            },
            Tok::Word => match self.text_of(start) {
                "try" => {
                    self.pos += 1;
                    let inner = self.operation(BITS)?;
                    self.used(&inner);
                    Ok(self.node(start, Kind::Other))
                }
                "if" => {
                    self.pos += 1;
                    self.bracketed()?;
                    self.payload()?;
                    self.choices()?;
                    Ok(self.node(start, Kind::Value))
                }
                "for" | "while" | "inline" => {
                    self.loop_head()?;
                    self.choices()?;
                    Ok(self.node(start, Kind::Other))
                }
                "return" | "break" | "continue" => {
                    let jumps = !self.at_word("return");
                    self.pos += 1;
                    if jumps && self.at(":") && self.is_name(self.pos + 1) {
                        self.pos += 2;
                    }
                    if !self.ends() {
                        self.value()?;
                    }
                    Ok(self.node(start, Kind::Other))
                }
                "comptime" | "nosuspend" | "resume" => {
                    self.pos += 1;
                    self.value()?;
                    Ok(self.node(start, Kind::Other))
                }
                "asm" => {
                    self.assembly()?;
                    Ok(self.node(start, Kind::Other))
                }
                _ if self.labels(&["for", "while", "inline"]) => {
                    self.pos += 2;
                    self.loop_head()?;
                    self.choices()?;
                    Ok(self.node(start, Kind::Other))
                }
                _ => self.suffixed(true),
            },
            _ => self.suffixed(true),
        }
    }

    /// `-row`, `&rows[0]`: the sign takes everything up to the next operator.
    fn signed(&mut self) -> Bail<Node<'a>> {
        let start = self.pos;
        self.pos += 1;
        let inner = self.deeper(Self::operand)?;
        self.used(&inner);
        Ok(self.node(start, Kind::Value))
    }

    /// `!` in front of what starts no type: `!try open()`. Else the grammar reads the type of an
    /// error union, `!ready`.
    fn negates(&self, index: usize) -> bool {
        match self.token_kind(index) {
            Some(Tok::Punct) => {
                matches!(self.text_of(index), "-" | "-%" | "~" | "&" | "{")
                    || self.sign_is(index, "!") && self.negates(index + 1)
            }
            Some(Tok::Word) => matches!(
                self.text_of(index),
                "try"
                    | "if"
                    | "for"
                    | "while"
                    | "inline"
                    | "comptime"
                    | "nosuspend"
                    | "resume"
                    | "return"
                    | "break"
                    | "continue"
                    | "asm"
            ),
            _ => false,
        }
    }

    /// Nothing follows `return` or `break` here.
    fn ends(&self) -> bool {
        match self.token_kind(self.pos) {
            None => true,
            Some(Tok::Punct) => {
                matches!(self.text_of(self.pos), ";" | "," | ")" | "}" | "]" | ":")
            }
            Some(Tok::Word) => {
                ["else", "catch", "orelse", "and", "or"].contains(&self.text_of(self.pos))
            }
            _ => false,
        }
    }

    /// The value of `if` or a loop, and the one behind `else`.
    fn choices(&mut self) -> Bail<()> {
        self.value()?;
        if self.eat_word("else") {
            self.payload()?;
            self.value()?;
        }
        Ok(())
    }

    /// `asm volatile ("..." : [out] "=r" (-> usize) : [in] "r" (row) : .{ .memory = true })`
    fn assembly(&mut self) -> Bail<()> {
        self.pos += 1;
        self.eat_word("volatile");
        self.expect("(")?;
        self.value()?;
        for output in [true, false] {
            if !self.eat(":") {
                return self.expect(")");
            }
            while self.eat("[") {
                let name = self.name()?;
                self.note(name, Note::Read);
                self.expect("]")?;
                self.texts()?;
                self.expect("(")?;
                if output && self.eat("->") {
                    let node = self.a_type()?;
                    self.used(&node);
                } else if output {
                    let name = self.name()?;
                    self.note(name, Note::Read);
                } else {
                    self.value()?;
                }
                self.expect(")")?;
                if !self.eat(",") {
                    break;
                }
            }
        }
        if self.eat(":") && !self.at(")") {
            if self.token_kind(self.pos) == Some(Tok::Str) {
                // Up to Zig 0.14, and all that the grammar knows.
                loop {
                    self.texts()?;
                    if !self.eat(",") || self.at(")") {
                        break;
                    }
                }
            } else {
                super::beyond_grammar();
                self.value()?;
            }
        }
        self.expect(")")
    }

    /// `"text"` or the lines of a `\\text`.
    fn texts(&mut self) -> Bail<()> {
        match self.token_kind(self.pos) {
            Some(Tok::Str) => self.pos += 1,
            Some(Tok::RawStr) => {
                while self.token_kind(self.pos) == Some(Tok::RawStr) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        Ok(())
    }

    /// A type where no `{ .. }` can belong to it.
    fn a_type(&mut self) -> Bail<Node<'a>> {
        self.deeper(|skim| {
            let start = skim.pos;
            if skim.eat_word("comptime") {
                let node = skim.a_type()?;
                skim.used(&node);
                return Ok(skim.node(start, Kind::Other));
            }
            if !skim.eat_word("if") {
                return skim.suffixed(false);
            }
            skim.bracketed()?;
            skim.payload()?;
            let node = skim.a_type()?;
            skim.used(&node);
            if skim.eat_word("else") {
                skim.payload()?;
                let node = skim.a_type()?;
                skim.used(&node);
            }
            Ok(skim.node(start, Kind::Other))
        })
    }

    /// A name, value or type with its signs, and everything behind it: `rows[1].open("x").*`.
    /// `filled`: `Row{ .. }` can follow.
    fn suffixed(&mut self, filled: bool) -> Bail<Node<'a>> {
        let mut node = self.deeper(Self::tight)?;
        let start = node.start;
        loop {
            if self.at("!") {
                node = self.error_union(node)?;
            } else if self.at(".")
                && self.end_of(self.pos) == self.byte_of(self.pos + 1)
                && (self.sign_is(self.pos + 1, "*") || self.sign_is(self.pos + 1, "?"))
            {
                self.used(&node);
                self.pos += 2;
                node = self.node(start, Kind::Other);
            } else if self.at(".") && self.is_name(self.pos + 1) {
                self.used(&node);
                let name = self.pos + 1;
                self.pos += 2;
                let object = match node.kind {
                    Kind::Name(owner) => {
                        self.note(name, Note::Member(self.text_of(owner)));
                        Object::Name(owner)
                    }
                    Kind::Pointer(names) => Object::Pointer(names.last().copied()),
                    Kind::Import(path) => Object::Import(path),
                    _ => Object::Other,
                };
                node = self.node(start, Kind::Member(object, name));
            } else if self.eat("[") {
                self.used(&node);
                self.value()?;
                if self.eat("..") && !self.at("]") && !self.at(":") {
                    self.value()?;
                }
                if self.eat(":") {
                    self.value()?;
                }
                self.expect("]")?;
                node = self.node(start, Kind::Other);
            } else if self.at("(") {
                node = self.call(node)?;
            } else if filled && self.at("{") {
                self.used(&node);
                let made = (node.start, node.end);
                self.list()?;
                return Ok(self.node(start, Kind::Made(made)));
            } else {
                return Ok(node);
            }
        }
    }

    fn call(&mut self, callee: Node<'a>) -> Bail<Node<'a>> {
        let start = self.pos;
        self.pos += 1;
        let module = match callee.kind {
            Kind::Name(name) | Kind::ErrorUnion(Some(name)) => {
                self.refer(RefKind::Call, name, None);
                false
            }
            Kind::Member(ref object, name) => {
                if !matches!(object, Object::Nothing) {
                    let object = self.span((callee.start, name - 2));
                    self.refer(RefKind::Call, name, Some(object));
                }
                self.text_of(name) == "addModule"
            }
            _ => false,
        };
        let mut text = None;
        while !self.eat(")") {
            let argument = self.value()?;
            match argument.kind {
                Kind::Text(content) => text = content.or(text),
                // `b.addModule("name", .{ .root_source_file = b.path("src/x.zig") })`
                Kind::List {
                    root: Some(path), ..
                } if module => {
                    if let Some(alias) = text {
                        self.imports.push(Import {
                            spec: engine::unquote(path).into(),
                            alias: Some(alias.into()),
                            line: self.line_of(callee.start),
                            reexport: true,
                            ..Import::default()
                        });
                    }
                }
                _ => {}
            }
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        Ok(self.node(callee.start, Kind::Call((callee.start, start - 1), text)))
    }

    /// `{ .name = "a", .root_source_file = b.path("c") }`, `{ 1, 2 }`
    fn list(&mut self) -> Bail<Kind<'a>> {
        let (mut text, mut root) = (None, None);
        self.expect("{")?;
        while !self.eat("}") {
            let named =
                self.at(".") && self.is_name(self.pos + 1) && self.sign_is(self.pos + 2, "=");
            let name = self.pos + 1;
            self.pos += if named { 3 } else { 0 };
            let value = self.value()?;
            if named {
                match value.kind {
                    Kind::Text(content) => text = content.or(text),
                    Kind::Call(_, path) | Kind::List { text: path, .. }
                        if self.text_of(name) == "root_source_file" =>
                    {
                        root = path.or(root);
                    }
                    _ => {}
                }
            }
            if !self.eat(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(Kind::List { text, root })
    }

    /// `E!Row` behind `E`
    fn error_union(&mut self, error: Node<'a>) -> Bail<Node<'a>> {
        self.used(&error);
        self.pos += 1;
        let inner = self.behind_sign(false)?;
        self.used(&inner);
        Ok(self.node(error.start, Kind::ErrorUnion(inner.name())))
    }

    /// What a sign of a type takes. The grammar has `?if (a) Row else void`, but no such pointer.
    fn behind_sign(&mut self, optional: bool) -> Bail<Node<'a>> {
        if !self.at_word("if") && !self.at_word("comptime") {
            return self.deeper(Self::tight);
        }
        if !optional {
            super::beyond_grammar();
        }
        let node = self.a_type()?;
        self.cut_in_two_ways(&node);
        Ok(node)
    }

    /// The grammar can also read `fn () mod.Row` as the member `Row` of `fn () mod`; the reader
    /// takes the type as Zig does.
    fn cut_in_two_ways(&self, node: &Node) {
        if node.end > node.start {
            for index in node.start..=node.end {
                super::beyond_grammar_at(self.byte_of(index));
            }
        }
    }

    /// The signs of a type with the one name, value or type directly behind them: `?*mod` of
    /// `?*mod.Row`, as the grammar cuts it.
    fn tight(&mut self) -> Bail<Node<'a>> {
        let start = self.pos;
        let node = if self.eat("?") {
            let inner = self.behind_sign(true)?;
            self.used(&inner);
            self.node(start, Kind::Other)
        } else if self.eat("!") {
            let inner = self.behind_sign(false)?;
            self.used(&inner);
            self.node(start, Kind::ErrorUnion(inner.name()))
        } else if self.eat("*") {
            self.pointer(start, SmallVec::new())?
        } else if self.eat("[") {
            self.brackets(start)?
        } else if self.eat_word("anyframe") {
            if self.eat("->") {
                let inner = self.behind_sign(false)?;
                self.used(&inner);
                self.node(start, Kind::Other)
            } else {
                self.node(start, Kind::Nothing)
            }
        } else {
            self.atom()?
        };
        if self.at("!") {
            return self.error_union(node);
        }
        Ok(node)
    }

    /// Behind `*` or `[*]`; `names` are those that the brackets hold.
    fn pointer(&mut self, start: usize, mut names: SmallVec<[usize; 2]>) -> Bail<Node<'a>> {
        self.modifiers(&mut names)?;
        let inner = self.behind_sign(false)?;
        self.used(&inner);
        names.extend(inner.name());
        Ok(self.node(start, Kind::Pointer(names)))
    }

    /// `align(4:0:1) const volatile`, with the names among the numbers.
    fn modifiers(&mut self, names: &mut SmallVec<[usize; 2]>) -> Bail<()> {
        loop {
            if self.eat_word("align") {
                self.expect("(")?;
                loop {
                    names.extend(self.value()?.name());
                    if !self.eat(":") {
                        break;
                    }
                }
                self.expect(")")?;
            } else if !self.attribute("addrspace")?
                && !self.eat_word("const")
                && !self.eat_word("volatile")
                && !self.eat_word("allowzero")
            {
                return Ok(());
            }
        }
    }

    /// Behind `[`: `[*]Row`, `[*:0]u8`, `[]Row`, `[:0]u8`, `[4]Row`, `[4:0]u8`.
    fn brackets(&mut self, start: usize) -> Bail<Node<'a>> {
        let mut names = SmallVec::new();
        if self.eat("*") {
            if self.eat(":") {
                names.extend(self.value()?.name());
            } else {
                self.eat_word("c");
            }
            self.expect("]")?;
            return self.pointer(start, names);
        }
        let counted = !self.at("]") && !self.at(":");
        if counted {
            self.value()?;
        }
        if self.eat(":") {
            self.value()?;
        }
        self.expect("]")?;
        if !counted {
            self.modifiers(&mut names)?;
        }
        let inner = self.behind_sign(false)?;
        self.used(&inner);
        Ok(self.node(start, Kind::Other))
    }

    fn atom(&mut self) -> Bail<Node<'a>> {
        let start = self.pos;
        let kind = match self.token_kind(start).ok_or(())? {
            Tok::Number | Tok::Rune => {
                self.pos += 1;
                Kind::Value
            }
            Tok::Str => {
                self.pos += 1;
                Kind::Text(content(self.text_of(start)))
            }
            Tok::RawStr => {
                self.texts()?;
                Kind::Text(None)
            }
            Tok::Punct if self.eat("(") => {
                self.value()?;
                self.expect(")")?;
                Kind::Grouped
            }
            Tok::Punct if self.eat(".") => {
                if self.at("{") {
                    self.list()?
                } else {
                    let name = self.name()?;
                    Kind::Member(Object::Nothing, name)
                }
            }
            Tok::Word => return self.word(),
            _ => return Err(()),
        };
        Ok(self.node(start, kind))
    }

    fn word(&mut self) -> Bail<Node<'a>> {
        let start = self.pos;
        let word = self.text_of(start);
        if word.starts_with('@') && !word.starts_with("@\"") {
            return self.builtin();
        }
        if self.labels(&[]) {
            self.pos += 2;
            self.block()?;
            return Ok(self.node(start, Kind::Grouped));
        }
        if self.labels(&["switch"]) {
            self.pos += 2;
        }
        let kind = match self.text_of(self.pos) {
            "true" | "false" => {
                self.pos += 1;
                Kind::Value
            }
            "null" | "undefined" | "unreachable" => {
                self.pos += 1;
                Kind::Nothing
            }
            // A name in front of Zig 0.17, which the grammar takes it for.
            "bitpack"
                if ["struct", "union"]
                    .iter()
                    .any(|word| self.word_is(self.pos + 1, word)) =>
            {
                super::beyond_grammar();
                self.pos += 1;
                self.container()?
            }
            "extern" | "packed" => {
                self.pos += 1;
                self.container()?
            }
            "struct" | "enum" | "union" | "opaque" => self.container()?,
            "error" => {
                self.pos += 1;
                if self.eat(".") {
                    self.name()?;
                    Kind::Other
                } else {
                    self.expect("{")?;
                    while !self.eat("}") {
                        self.name()?;
                        if !self.eat(",") {
                            self.expect("}")?;
                            break;
                        }
                    }
                    Kind::Grouped
                }
            }
            "fn" => {
                self.pos += 1;
                if self.is_name(self.pos) {
                    self.note(self.pos, Note::Read);
                    self.pos += 1;
                }
                let result = self.prototype()?;
                self.cut_in_two_ways(&result);
                Kind::Other
            }
            "switch" => {
                self.switch()?;
                Kind::Other
            }
            // A type for the grammar and a keyword for Zig.
            "anytype" => {
                self.pos += 1;
                Kind::Other
            }
            _ => {
                // Zig has no such keywords since 0.11, the grammar still does.
                if matches!(word, "async" | "await") {
                    super::beyond_grammar();
                }
                let name = self.name()?;
                if is_builtin_type(word) {
                    Kind::Other
                } else {
                    Kind::Name(name)
                }
            }
        };
        Ok(self.node(start, kind))
    }

    /// `@import("std")`, `@as(u8, size)`
    fn builtin(&mut self) -> Bail<Node<'a>> {
        let start = self.pos;
        self.pos += 1;
        self.expect("(")?;
        let mut path = None;
        while !self.eat(")") {
            if let Kind::Text(content) = self.value()?.kind {
                path = content.or(path);
            }
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        let kind = match path {
            Some(path) if self.text_of(start) == "@import" => Kind::Import(path),
            _ => Kind::Other,
        };
        Ok(self.node(start, kind))
    }

    /// `struct { .. }`, `enum(u8) { .. }`, `union(enum) { .. }`, `opaque { .. }`
    fn container(&mut self) -> Bail<Kind<'a>> {
        let word = self.text_of(self.pos);
        let (container, kind) = match word {
            "struct" => (Container::Struct, Kind::Struct),
            "enum" => (Container::Other, Kind::Enum),
            "union" | "opaque" => (Container::Other, Kind::Struct),
            _ => return Err(()),
        };
        self.pos += 1;
        if word != "opaque" && self.at("(") {
            if word == "union" && self.word_is(self.pos + 1, "enum") {
                self.pos += 2;
                if self.at("(") {
                    self.bracketed()?;
                }
                self.expect(")")?;
            } else {
                self.bracketed()?;
            }
        }
        self.expect("{")?;
        if !self.members(container)? {
            super::beyond_grammar();
        }
        self.expect("}")?;
        Ok(kind)
    }
}

// ---- facts ----

impl Skim<'_> {
    fn slice(&self, token: &Token) -> &str {
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    /// The comment lines directly above a token, as the engine takes them.
    fn doc(&self, above: usize) -> String {
        let from = above.checked_sub(1).map_or(0, |last| self.sig[last] + 1);
        let mut expected = self.line_of(above);
        let mut lines: Vec<String> = Vec::new();
        for comment in self.toks[from..self.sig[above]].iter().rev() {
            let text = self.slice(comment);
            if comment.line + 1 < expected || text.starts_with("//!") {
                break;
            }
            let start = comment.start as usize;
            if !engine::trails_code(self.text.as_bytes(), start, comment.line, expected) {
                lines.push(super::strip_comment(text));
            }
            expected = comment.line;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments that open the file.
    fn file_doc(&self) -> String {
        let first = self.sig.first().copied().unwrap_or(self.toks.len());
        let lines: Vec<String> = self.toks[..first]
            .iter()
            .map(|comment| super::strip_comment(self.slice(comment).trim_start_matches("//!")))
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }

    fn signature(&self, def: &RawDef, name: &str) -> String {
        let text = |end: usize| self.text.get(def.start..end).unwrap_or_default();
        let raw = match def.body {
            Some(body) => text(body),
            None => {
                let whole = text(def.end);
                whole.split(['{', '\n']).next().unwrap_or_default()
            }
        };
        let header = engine::tidy_brackets(&facts::normalize_space(raw));
        let written = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        facts::clip(&engine::compact_parameters(written, name, 160), 160)
    }

    fn symbols(&self, line_at: impl Fn(usize) -> u32) -> Vec<Symbol> {
        let context = FileContext {
            path: self.path,
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut around: Vec<usize> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            while around
                .last()
                .is_some_and(|&top| self.defs[top].end <= def.start)
            {
                around.pop();
            }
            let parent = around.last().copied();
            around.push(index);
            let holder = parent.filter(|&at| symbols[at].kind().is_type());
            let kind = if def.kind == SymKind::Fn && holder.is_some() {
                SymKind::Method
            } else {
                def.kind
            };
            let owner = holder
                .filter(|_| kind == SymKind::Method)
                .map(|at| symbols[at].name)
                .unwrap_or_default();
            let name = self.text_of(def.name);
            let inherited = parent.map_or(0, |at| symbols[at].flags & facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name,
                text: self.text.get(def.start..def.end).unwrap_or_default(),
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|at| (symbols[at].kind(), symbols[at].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            symbols.push(Symbol {
                kind: Some(kind),
                name: name.into(),
                parent: parent.and_then(|at| u32::try_from(at).ok()),
                owner,
                line: line_at(def.start),
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.signature(def, name).into(),
                doc: self.doc(def.above).into(),
                exported,
                flags,
                ..Symbol::default()
            });
        }
        symbols
    }

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let mut line_starts: Vec<usize> = vec![0];
        line_starts.extend(memchr::memchr_iter(b'\n', self.text.as_bytes()).map(|at| at + 1));
        let line_at = |byte: usize| line_starts.partition_point(|&start| start <= byte) as u32;
        let spans: Vec<(usize, usize)> = self.defs.iter().map(|def| (def.start, def.end)).collect();
        let symbols = self.symbols(line_at);
        let scope_of = |byte: usize| -> Option<u32> {
            let mut candidate = spans
                .partition_point(|&(start, _)| start <= byte)
                .checked_sub(1)?;
            while byte >= spans[candidate].1 {
                candidate = symbols[candidate].parent? as usize;
            }
            u32::try_from(candidate).ok()
        };
        let declared: FastSet<usize> = self.defs.iter().map(|def| def.name).collect();
        let functions: FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind() == SymKind::Fn)
            .map(|symbol| symbol.name.as_str())
            .collect();
        let mut refs: Vec<Ref> = Vec::with_capacity(self.refs.len());
        for raw in &self.refs {
            let name = self.text_of(raw.name);
            let builtin = raw.qualifier.is_none() && (self.hooks.builtin)(name);
            if declared.contains(&raw.name) || builtin && !functions.contains(name) {
                continue;
            }
            let byte = self.byte_of(raw.name);
            refs.push(Ref {
                kind: raw.kind,
                name: name.into(),
                qualifier: raw.qualifier.map(|object| {
                    Name::from(facts::clip_space(object, facts::QUALIFIER_TEXT_BUDGET))
                }),
                scope: scope_of(byte),
                line: self.line_of(raw.name),
                byte: u32::try_from(byte).unwrap_or(NO_BYTE),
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
        let mut bindings: Vec<Binding> = self
            .bindings
            .iter()
            .filter(|raw| !raw.type_name.is_empty())
            .map(|raw| Binding {
                scope: scope_of(raw.position),
                name: self.text_of(raw.name).into(),
                type_name: if raw.call {
                    format!("{}()", raw.type_name).into()
                } else {
                    raw.type_name.as_str().into()
                },
                line: raw.line,
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: raw.declared,
            })
            .collect();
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
        self.fields.sort_by_key(|field| field.position);
        let mut fields: Vec<Fields> = Vec::new();
        for field in &self.fields {
            // The innermost type around the field.
            let mut owner = scope_of(field.position);
            while let Some(index) = owner
                && !symbols[index as usize].kind().is_type()
            {
                owner = symbols[index as usize].parent;
            }
            let Some(owner) = owner else { continue };
            let name = FieldName::Text(self.text_of(field.name).to_owned());
            match fields.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(name);
                    group.types.push(field.type_name.clone());
                }
                None => fields.push(Fields {
                    owner,
                    names: vec![name],
                    types: vec![field.type_name.clone()],
                }),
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
            spans,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-zig"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The engine side of the oracle with the passes that the dispatch gives a Zig file, in front
    /// of `zig_values`, which both paths share.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Zig, path, Some(source))
                .expect("Zig pack");
        let reads = crate::extract::tree_reads::hook(FileType::Zig).expect("reads of Zig");
        let post_parse = [reads, crate::extract::sql::post_parse];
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

    fn read(source: &str) -> Option<Parsed> {
        let (pack, _, _) = crate::extract::lang::lookup_for_source(
            FileType::Zig,
            "a.zig",
            Some(source.as_bytes()),
        )
        .expect("Zig pack");
        super::extract("a.zig", source.as_bytes(), false, true, &pack.hooks)
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Zig, path, Some(source))
                .expect("Zig pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)) {
            None => Ok(true),
            Some(difference) => Err(format!("{path}: {difference}")),
        }
    }

    const FIXTURES: &[(&str, &str)] = &[
        ("empty.zig", ""),
        (
            "imports.zig",
            "//! Sells rows.\nconst std = @import(\"std\");\nconst Row = @import(\"row.zig\").Row;\nconst Store = shop.Store;\nconst mem = std.mem.Allocator;\nconst data = @embedFile(\"a.txt\");\nusingnamespace @import(\"c.zig\");\n",
        ),
        (
            "constants.zig",
            "/// The limit.\npub const limit: u32 = 5; // rows\nconst MAX = limit + 1;\nconst size: Size = -2;\nconst Name = \"a\";\nconst low = if (a) 1 else 2;\nvar total: u8 = 0;\nvar rows = [_]u8{ 1, 2 };\nconst text =\n    \\\\a \"b\n    \\\\c\n;\nconst none = null;\n",
        ),
        (
            "types.zig",
            "/// A row.\nconst Row = struct {\n    id: u32 = 1,\n    next: ?*mod.Row,\n    last: ?if (big) Row else void = null,\n    const cap = 8;\n    var used: u8 = 0;\n    /// Opens.\n    pub fn open(self: *Row, a: mod.T, b: *mod.T) !void { self.shut(a, b); }\n};\nconst Kind = enum(u8) { a, b = 2, _ };\nconst Any = union(enum) { row: Row, none };\n",
        ),
        (
            "container.zig",
            "id: u32,\nname: []const u8 = \"\",\n\nconst Self = @This();\n\nfn load(self: *const Self, comptime T: type, _: anytype) T { return self.get(T); }\n",
        ),
        (
            "functions.zig",
            "extern \"c\" fn close(fd: c_int, ...) c_int;\nexport fn a() align(4) callconv(.c) void {}\nfn b(x: *align(N) T, y: [*:0]u8, z: [2]T) error{A}!*T { return x; }\ninline fn c(f: *const fn (T) void) E!T { f(1); }\ntest \"adds\" { c(b); }\ntest a { a(); }\ncomptime { a(); }\n",
        ),
        (
            "locals.zig",
            "fn f() void {\n    var s = mod.T{ .a = 1 };\n    const t: mod.T = make(s);\n    const u = T.init(s, .{ .b = s });\n    const a, var b: u8 = pair();\n    s = u.next;\n    b += a.c;\n    _ = t;\n    comptime var i = 0;\n    s.x = f(i);\n}\n",
        ),
        (
            "calls.zig",
            "fn f() void {\n    if (!ready(a) and !b.c(d)) return;\n    a.b(c)[1].d.*.e(g).?.h();\n    const x = try a.b() catch |err| c(err);\n    const y = @as(T, z).w(1);\n    const v = q[i + 1 .. n].r();\n    return x.p(y) orelse u(v);\n}\n",
        ),
        (
            "flow.zig",
            "fn f() void {\n    for (rows, 0..) |*row, i| row.open(i) else shut();\n    while (it.next()) |x| : (n += 1) { use(x); }\n    if (a) |b| { c(b); } else |e| switch (e) { else => {} }\n    defer a.deinit();\n    errdefer |e| log(e);\n    if (a) b = c else d = e;\n}\n",
        ),
        (
            "switches.zig",
            "fn f() u8 {\n    const r = blk: { break :blk g(1); };\n    done: switch (r) { .a, .b => |v| h(v), 1...3 => continue :done .a, inline else => |t, u| k(t, u), }\n    return switch (r) { 'a' => x, else => unreachable };\n}\n",
        ),
        (
            "reads.zig",
            "const limit = 5;\nfn f(xs: Row, n: u8) u8 {\n    for (xs) |limit| use(limit);\n    var y: [limit]u8 = undefined;\n    if (n > limit) return Row.MAX;\n    use(.limit, y, @\"limit\");\n    return -limit;\n}\n",
        ),
        (
            "build.zig",
            "pub fn build(b: *std.Build) void {\n    const m = b.addModule(\"shop\", .{ .root_source_file = b.path(\"src/shop.zig\") });\n    _ = b.addModule(\"old\", .{ .root_source_file = .{ .path = \"src/old.zig\" } });\n    m.link(\"SELECT id FROM rows\");\n}\n",
        ),
        (
            "nested.zig",
            "fn List(comptime T: type) type {\n    return struct {\n        items: []T,\n        const Node = struct { value: T };\n        fn get(self: @This()) T { return self.items[0]; }\n    };\n}\nfn g() void { const S = struct { a: u8 }; S.b(); }\n",
        ),
        (
            "assembly.zig",
            "fn f() void {\n    asm volatile (\"nop\" : [o] \"=r\" (-> usize) : [i] \"r\" (g(1)) : \"memory\");\n    const x = a ++ b ** c +% d;\n    const p = &rows[0];\n    const q = 0x1.8p3 - 1_000 << '\\n';\n}\n",
        ),
    ];

    const GIVEN_UP: &[&str] = &[
        "const x = 1\n",
        "fn f() void {\n",
        "const x = \"a\n;\n",
        "const x = a b;\n",
        "fn f() void { x; const y; }\n",
        "const S = struct { a: u8 b: u8 };\n",
        "fn f() void { if (a) b }\n",
        "const x = 1__0;\n",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for source in GIVEN_UP {
            if check("a.zig", source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"{}[]()'\";=.,:*!&|", check)
    }

    /// Forms that the grammar rejects still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for source in [
            "const S = struct {};\nconst x = load();\n",
            "const S = opaque {};\nconst x = load();\n",
            "const S = struct { a: (T), b: error{A} = load() };\n",
            "fn f() void { asm (\"\" : : : .{ .memory = true }); load(); }\n",
        ] {
            let parsed = read(source).ok_or_else(|| format!("given up: {source}"))?;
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

    /// http.zig
    const ROOT: &str = ".cache/corpus-snapshots/9e4da03a7dfe5837e8d22f5be22c542c1c32c6c902baba27fd6f7205857bc134/source/source";

    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "zig") {
                files.push(path);
            }
        }
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    #[test]
    #[ignore = "needs the local corpus snapshot; run with --ignored"]
    fn corpus_matches_engine() -> Result<(), String> {
        let mut files = Vec::new();
        collect(Path::new(ROOT), &mut files);
        if files.is_empty() {
            return Err(format!("no Zig corpus files under {ROOT}"));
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
        probe("zig", check);
    }
}
