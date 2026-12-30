//! PHP without a syntax tree: a parser by recursive descent over the tokens. It states the facts
//! of the tree-sitter engine (`queries/php.scm`) or gives up; where the grammar is wrong, it
//! follows the language. The oracle in this file proves both over fixtures, mutations and the
//! laravel.io corpus.

use std::ops::Range;

use super::php_tokens::{self, Kind, Token, Word};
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

/// Signs between two values.
const OPERATORS: &[&str] = &[
    ".", "+", "-", "*", "/", "&&", "||", "??", "===", "!==", "==", "!=", "<", ">", "<=", ">=", "%",
    "|", "&", "^", "<<", ">>", "**", "<=>", "<>", "|>",
];

/// Signs that give a variable a value.
const ASSIGNMENTS: &[&str] = &[
    "=", ".=", "+=", "-=", "*=", "/=", "??=", "|=", "&=", "^=", "%=", "**=", "<<=", ">>=",
];

/// Signs in front of a value.
const PREFIXES: &[&str] = &["!", "-", "@", "+", "~"];

type Bail<T> = Result<T, ()>;

/// Extracts PHP facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    super::reader_starts();
    let read = match php_tokens::tokens(text) {
        Ok(read) => read,
        Err(byte) => {
            super::given_up(byte);
            return None;
        }
    };
    let mut line_starts: Vec<usize> = vec![0];
    line_starts.extend(memchr::memchr_iter(b'\n', source).map(|at| at + 1));
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks: &read.tokens,
        comments: &read.comments,
        pos: 0,
        line_starts,
        defs: Vec::new(),
        emitted: Vec::new(),
        bindings: Vec::new(),
        returns: Vec::new(),
        fields: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        package: None,
        anonymous: 0,
        depth: 0,
    };
    while skim.pos < skim.toks.len() {
        if skim.statement().is_err() {
            super::given_up(skim.byte_of(skim.pos) as u32);
            return None;
        }
    }
    let total = skim.defs.len()
        + skim.emitted.len()
        + skim.bindings.len()
        + skim.returns.len()
        + skim.fields.len()
        + skim.envs.len()
        + skim.imports.len();
    if total > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        crate::extract::sql::embedded_outside(text, read.comments, &mut parsed.facts);
    }
    Some(parsed)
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
}

struct RawField<'a> {
    position: usize,
    name: &'a str,
    type_name: String,
}

struct RawEnv<'a> {
    position: usize,
    name: &'a str,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    comments: &'a [Range<usize>],
    /// The token that is read next.
    pos: usize,
    line_starts: Vec<usize>,
    defs: Vec<RawDef>,
    /// References in reading order; `assemble` keeps the best one of each place.
    emitted: Vec<RawRef<'a>>,
    bindings: Vec<RawBinding<'a>>,
    /// Where a method starts and the type of its result.
    returns: Vec<(usize, String)>,
    fields: Vec<RawField<'a>>,
    envs: Vec<RawEnv<'a>>,
    imports: Vec<Import>,
    package: Option<String>,
    /// Classes without a name around the current place. No symbol owns their fields.
    anonymous: usize,
    depth: usize,
}

/// The bytes of a type or name.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

/// `A`, `\A\B` or `namespace\B`
#[derive(Clone, Copy)]
struct Path {
    /// The token of its last word.
    last: usize,
    /// It starts with `namespace`. The query leaves such names out.
    relative: bool,
    /// It is one word without `\`.
    single: bool,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy)]
enum Shape {
    /// What can get a value: `$a`, `$a->b`, `$a[0]`, `A::$b`, and calls, as in the grammar.
    Variable,
    /// A name that is no call. Its last word, when `::` behind it names a class.
    Name(Option<usize>),
    /// `A::B`
    Constant,
    /// `[$a, $b]`, an array or what gets its elements.
    List,
    /// `[, $a]`, which only gets elements.
    Holes,
    /// `list($a)`
    Listed,
    Array,
    Text,
    Grouped,
    /// `new A(1)` or `new class { .. }`, and the name of its class.
    New(Option<Span>),
    /// `new A`
    Bare(Option<Span>),
    Other,
}

impl Shape {
    /// It stands only where something gets a value.
    fn only_takes(self) -> bool {
        matches!(self, Self::Holes | Self::Listed)
    }
}

/// The values between two parentheses.
#[derive(Clone, Copy)]
struct Arguments {
    count: u8,
    /// The first value, when it is one token.
    first: Option<usize>,
}

// ---- tokens ----

impl<'a> Skim<'a> {
    fn kind(&self, index: usize) -> Option<Kind> {
        self.toks.get(index).map(|token| token.kind)
    }

    fn word(&self, index: usize) -> Word {
        self.toks.get(index).map_or(Word::None, |token| token.word)
    }

    fn text_of(&self, index: usize) -> &'a str {
        self.toks
            .get(index)
            .and_then(|token| self.text.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    /// The sign at `index`, or nothing for other tokens.
    fn sign(&self, index: usize) -> &'a str {
        if self.kind(index) == Some(Kind::Sign) {
            self.text_of(index)
        } else {
            ""
        }
    }

    fn byte_of(&self, index: usize) -> usize {
        self.toks
            .get(index)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn end_of(&self, index: usize) -> usize {
        self.toks
            .get(index)
            .map_or(self.text.len(), |token| token.end as usize)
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

    fn is(&self, index: usize, sign: &str) -> bool {
        self.sign(index) == sign
    }

    fn is_word(&self, index: usize) -> bool {
        self.kind(index) == Some(Kind::Word)
    }

    fn is_variable(&self, index: usize) -> bool {
        self.kind(index) == Some(Kind::Variable)
    }

    fn at(&self, sign: &str) -> bool {
        self.is(self.pos, sign)
    }

    fn at_word(&self, word: Word) -> bool {
        self.word(self.pos) == word
    }

    fn at_html(&self) -> bool {
        self.kind(self.pos) == Some(Kind::Html)
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.at(sign);
        self.pos += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: Word) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    fn expect_word(&mut self, word: Word) -> Bail<()> {
        self.eat_word(word).then_some(()).ok_or(())
    }

    fn variable(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_variable(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// Any word, even one that means something elsewhere: `$a->list`, `const NEW = 1`.
    fn any_word(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_word(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// `;`, which `?>` stands for as well.
    fn terminator(&mut self) -> Bail<()> {
        (self.eat(";") || self.at_html()).then_some(()).ok_or(())
    }

    /// Where the source goes on behind the bracket that opens at `index`.
    fn after(&self, index: usize) -> usize {
        let mut depth = 0usize;
        for at in index..self.toks.len() {
            match self.sign(at) {
                "(" | "[" | "{" | "#[" => depth += 1,
                ")" | "]" | "}" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return at + 1;
                    }
                }
                _ => {}
            }
        }
        self.toks.len()
    }

    /// Behind the attributes at `index`.
    fn after_attributes(&self, mut index: usize) -> usize {
        while self.is(index, "#[") {
            index = self.after(index);
        }
        index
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

    // ---- facts ----

    fn emit(&mut self, kind: RefKind, index: usize, qualifier: Option<Span>, arity: u8) {
        let qualifier = qualifier
            .map(|span| facts::clip_receiver(self.source(span), facts::QUALIFIER_TEXT_BUDGET));
        self.emitted.push(RawRef {
            byte: self.byte_of(index),
            kind,
            name: self.text_of(index),
            qualifier,
            arity,
        });
    }

    /// Adds the definition from the token at `start` to the last one read.
    fn define(&mut self, start: usize, name: usize, kind: SymKind, body: Option<usize>) {
        let span = self.span(start);
        self.defs.push(RawDef {
            start: span.start,
            end: span.end,
            name,
            kind,
            body: body.map(|body| self.byte_of(body)),
            doc: self.doc_for(start),
        });
    }

    fn field(&mut self, start: usize, name: usize, typed: Span) {
        // The class around a class without a name does not have its fields.
        if self.anonymous == 0 {
            self.fields.push(RawField {
                position: self.byte_of(start),
                name: self.text_of(name).trim_start_matches('$'),
                type_name: engine::field_type(self.path, self.source(typed)),
            });
        }
    }

    /// The variable of the environment that the text at `index` names.
    fn environment_name(&self, index: usize) -> Option<&'a str> {
        let text = self.text_of(index);
        let quoted = |quote: char| text.strip_prefix(quote)?.strip_suffix(quote);
        let name = match self.kind(index)? {
            Kind::Text => {
                quoted('\'').filter(|name| !name.contains(r"\\") && !name.contains(r"\'"))
            }
            Kind::Part => quoted('"').filter(|name| !name.contains(['\\', '$'])),
            _ => None,
        };
        name.filter(|name| !name.is_empty())
    }

    /// The comments directly above the token at `index`, as the engine reads them.
    fn doc_for(&self, index: usize) -> String {
        let start = self.byte_of(index);
        let mut expected = self.line_at(start);
        self.note_outer_comment(index, expected);
        let mut lines: Vec<String> = Vec::new();
        for comment in self.comments_before(index) {
            let text = self
                .text
                .get(comment.start..comment.end)
                .unwrap_or_default();
            let last = self.line_at(comment.end.saturating_sub(1).max(comment.start));
            let trails =
                |end: u32| engine::trails_code(self.text.as_bytes(), comment.start, end, expected);
            let behind = self.text.get(comment.end..).unwrap_or_default();
            if php_tokens::ends_open(text)
                && (behind.starts_with('\n') || behind.starts_with("\r\n"))
                && (last + 2 == expected || trails(last) != trails(last + 1))
            {
                // The grammar takes the line break into the comment and moves its end.
                super::beyond_grammar();
            }
            if last + 1 < expected || text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            if !trails(last) {
                lines.push(super::strip_comment(text));
            }
            expected = self.line_at(comment.start);
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments between the token at `index` and the one in front of it, last first.
    fn comments_before(&self, index: usize) -> impl Iterator<Item = &'a Range<usize>> + use<'a> {
        let start = self.byte_of(index);
        let low = index.checked_sub(1).map_or(0, |before| self.end_of(before));
        let end = self
            .comments
            .partition_point(|comment| comment.start < start);
        self.comments
            .get(..end)
            .unwrap_or_default()
            .iter()
            .rev()
            .take_while(move |comment| comment.start >= low)
    }

    /// `/* of a */ { function f() {} }`: the engine takes the comment in front of a block for the
    /// only definition in its first line.
    fn note_outer_comment(&self, index: usize, line: u32) {
        let mut outer = index;
        loop {
            if self.comments_before(outer).next().is_some() {
                if outer != index {
                    super::beyond_grammar();
                }
                return;
            }
            let Some(before) = outer.checked_sub(1).filter(|&before| {
                let opens = matches!(self.sign(before), "{" | ":")
                    || matches!(
                        self.word(before),
                        Word::Else | Word::Finally | Word::Namespace
                    );
                opens && self.line_at(self.byte_of(before)) == line
            }) else {
                return;
            };
            outer = before;
        }
    }
}

// ---- names, types and parameters ----

impl<'a> Skim<'a> {
    fn class_path(&mut self) -> Bail<Path> {
        let start = self.pos;
        let relative = self.at_word(Word::Namespace) && self.is(start + 1, "\\");
        self.pos += usize::from(relative);
        if !self.eat("\\") && relative {
            return Err(());
        }
        let first = self.any_word()?;
        let mut last = first;
        // `use A\{B, C}`
        while self.at("\\") && !self.is(self.pos + 1, "{") {
            self.pos += 1;
            last = self.any_word()?;
        }
        let word = Word::of(self.text_of(last));
        let single = start == last;
        if single {
            if word.is_hard() && word != Word::Static {
                return Err(());
            }
        } else if !self.at("\\") {
            let head = Word::of(self.text_of(start));
            let keeps = word.is_reserved() || word.is_type() && word != Word::Array;
            let opens = head.is_hard()
                || head.is_reserved()
                || matches!(
                    head,
                    Word::Enum
                        | Word::False
                        | Word::Null
                        | Word::Parent
                        | Word::SelfType
                        | Word::True
                );
            if last > first && keeps || !relative && opens {
                // `A\Match`, `List\Row`: names since PHP 8, for the grammar still words of their
                // own.
                super::beyond_grammar();
            }
        }
        Ok(Path {
            last,
            relative,
            single,
        })
    }

    /// `self`, `static` and `parent` name no class of their own.
    fn is_own(&self, path: Path) -> bool {
        path.single && self.word(path.last).is_own()
    }

    /// A name behind `extends`, `implements` or `use`.
    fn base(&mut self, kind: RefKind) -> Bail<()> {
        let path = self.class_path()?;
        if !path.relative {
            self.emit(kind, path.last, None, 0);
        }
        Ok(())
    }

    fn bases(&mut self, kind: RefKind) -> Bail<()> {
        self.base(kind)?;
        while self.eat(",") {
            self.base(kind)?;
        }
        Ok(())
    }

    /// `?Row`, `A|B|null`, `A&B`, `(A&B)|null`
    fn a_type(&mut self) -> Bail<Span> {
        let start = self.pos;
        if self.eat("?") {
            self.named_type()?;
            return Ok(self.span(start));
        }
        self.alternative()?;
        if self.joins_type() {
            while self.joins_type() {
                self.pos += 1;
                self.named_type()?;
            }
        } else {
            while self.eat("|") {
                self.alternative()?;
            }
        }
        Ok(self.span(start))
    }

    /// The `&` stands between two types and not in front of a parameter.
    fn joins_type(&self) -> bool {
        let next = self.pos + 1;
        self.at("&")
            && !self.is(self.pos - 1, ")")
            && !self.is_variable(next)
            && !matches!(self.sign(next), "..." | "&")
    }

    fn alternative(&mut self) -> Bail<()> {
        if !self.eat("(") {
            return self.named_type();
        }
        self.named_type()?;
        self.expect("&")?;
        self.named_type()?;
        while self.eat("&") {
            self.named_type()?;
        }
        self.expect(")")
    }

    fn named_type(&mut self) -> Bail<()> {
        let word = self.word(self.pos);
        let path = if matches!(word, Word::Array | Word::Callable) {
            self.pos += 1;
            Path {
                last: self.pos - 1,
                relative: false,
                single: true,
            }
        } else {
            self.class_path()?
        };
        if path.relative {
            return Ok(());
        }
        if !path.single || !word.is_type() && !word.is_own() {
            self.emit(RefKind::Type, path.last, None, NO_ARITY);
            return Ok(());
        }
        let plain = self
            .text_of(path.last)
            .bytes()
            .all(|byte| byte.is_ascii_lowercase());
        let any_case = matches!(
            word,
            Word::Callable | Word::False | Word::Iterable | Word::Mixed | Word::True | Word::Void
        );
        if !plain && !any_case || word == Word::Never {
            // `String` is the type `string`, for the grammar the name of a class.
            super::beyond_grammar_at(self.byte_of(path.last));
        }
        Ok(())
    }

    /// `#[A, B\C(1)] #[D]`. The query leaves their names out.
    fn attributes(&mut self) -> Bail<()> {
        while self.eat("#[") {
            loop {
                self.class_path()?;
                if self.at("(") {
                    self.arguments()?;
                }
                if !self.eat(",") || self.at("]") {
                    break;
                }
            }
            self.expect("]")?;
        }
        Ok(())
    }

    /// `public static`, `protected(set)`: the tokens from the first one on.
    fn modifiers(&mut self) -> Range<usize> {
        let start = self.pos;
        while self.word(self.pos).is_modifier() {
            let word = self.pos;
            self.pos += 1;
            if self.word(word).is_visibility()
                && self.at("(")
                && self.word(word + 2) == Word::Set
                && self.is(word + 3, ")")
                && self.end_of(word + 3) - self.end_of(word) == "(set)".len()
            {
                self.pos += 3;
            }
        }
        start..self.pos
    }

    /// `(int $a, private ?Row $b = null, C &...$c)`
    fn parameters(&mut self) -> Bail<()> {
        self.expect("(")?;
        while !self.eat(")") {
            self.parameter()?;
            if !self.eat(",") {
                return self.expect(")");
            }
        }
        Ok(())
    }

    fn parameter(&mut self) -> Bail<()> {
        let start = self.pos;
        self.attributes()?;
        let modifiers = self.modifiers();
        let promoted = !modifiers.is_empty();
        if promoted {
            self.note_promotion(modifiers)?;
        }
        let typed = if self.is_variable(self.pos) || matches!(self.sign(self.pos), "&" | "...") {
            None
        } else {
            Some(self.a_type()?)
        };
        let reference = self.eat("&");
        let variadic = self.eat("...");
        let name = self.variable()?;
        if let Some(typed) = typed.filter(|_| !variadic) {
            if !promoted {
                let type_name = engine::declared_type(self.path, self.source(typed))
                    .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned());
                self.bindings.push(RawBinding {
                    position: self.byte_of(start),
                    name: self.text_of(name),
                    type_name,
                });
            } else if !reference {
                self.field(start, name, typed);
            }
        }
        if !variadic && self.eat("=") {
            self.value()?;
        }
        if promoted && self.at("{") {
            self.deeper(Self::property_hooks)?;
        }
        Ok(())
    }

    /// The grammar knows `private readonly`, but neither `readonly private` nor `readonly` or
    /// `final` alone.
    fn note_promotion(&self, modifiers: Range<usize>) -> Bail<()> {
        let mut visible = false;
        let mut fixed = false;
        for word in modifiers.map(|index| self.word(index)) {
            match word {
                Word::Readonly => {
                    if !visible || fixed {
                        super::beyond_grammar();
                    }
                    fixed = true;
                }
                Word::Final => super::beyond_grammar(),
                Word::Abstract | Word::Static | Word::Var => return Err(()),
                word if word.is_visibility() => {
                    if fixed {
                        super::beyond_grammar();
                    }
                    visible = true;
                }
                // `(set)`
                _ => {}
            }
        }
        Ok(())
    }

    /// `{ get => $this->a; final set(int $b) { .. } }`
    fn property_hooks(&mut self) -> Bail<()> {
        self.expect("{")?;
        while !self.eat("}") {
            self.attributes()?;
            self.eat_word(Word::Final);
            self.eat("&");
            let name = self.any_word()?;
            if self.word(name) == Word::None || self.word(name).is_reserved() {
                return Err(());
            }
            if self.at("(") {
                self.parameters()?;
            }
            if self.eat("=>") {
                self.value()?;
                self.terminator()?;
            } else if self.at("{") {
                self.block()?;
            } else {
                self.terminator()?;
            }
        }
        Ok(())
    }
}

// ---- expressions ----

impl<'a> Skim<'a> {
    /// An expression that is a value, unlike `[, $a]`.
    fn value(&mut self) -> Bail<Shape> {
        self.valued(true)
    }

    fn valued(&mut self, words: bool) -> Bail<Shape> {
        match self.expression(words)? {
            Shape::Holes | Shape::Listed => Err(()),
            shape => Ok(shape),
        }
    }

    /// Values with operators between them. Their order of precedence changes no fact, only
    /// `and`, `or` and `xor` end what `=` takes: they belong to it if `words` is set.
    fn expression(&mut self, words: bool) -> Bail<Shape> {
        self.deeper(|skim| {
            let mut shape = skim.operand()?;
            loop {
                let next = match skim.word(skim.pos) {
                    Word::And | Word::Or | Word::Xor if words => {
                        skim.pos += 1;
                        skim.operand()?
                    }
                    Word::Instanceof => {
                        skim.pos += 1;
                        skim.class_name()?;
                        Shape::Other
                    }
                    _ if skim.eat("?") => {
                        if !skim.eat(":") {
                            skim.value()?;
                            skim.expect(":")?;
                        }
                        skim.operand()?
                    }
                    _ if OPERATORS.contains(&skim.sign(skim.pos)) => {
                        skim.pos += 1;
                        skim.operand()?
                    }
                    _ => return Ok(shape),
                };
                if shape.only_takes() || next.only_takes() {
                    return Err(());
                }
                shape = Shape::Other;
            }
        })
    }

    /// One value with what stands in front of it, or an assignment.
    fn operand(&mut self) -> Bail<Shape> {
        let mut prefixed = false;
        loop {
            match self.word(self.pos) {
                Word::Include
                | Word::IncludeOnce
                | Word::Print
                | Word::Require
                | Word::RequireOnce
                | Word::Throw => self.pos += 1,
                Word::Yield => {
                    if self.yields()? {
                        return Ok(Shape::Other);
                    }
                }
                Word::Fn | Word::Function | Word::Static => {
                    let Some(ends) = self.closure()? else {
                        break;
                    };
                    if ends {
                        return Ok(Shape::Other);
                    }
                }
                _ if self.at("#[") => {
                    if self.closure()?.ok_or(())? {
                        return Ok(Shape::Other);
                    }
                }
                _ if self.at_cast() => {
                    if self.word(self.pos + 1) == Word::Void {
                        super::beyond_grammar();
                    }
                    self.pos += 3;
                }
                _ if PREFIXES.contains(&self.sign(self.pos)) => self.pos += 1,
                _ => break,
            }
            prefixed = true;
        }
        if self.eat_word(Word::Clone) {
            if PREFIXES.contains(&self.sign(self.pos)) || self.at_cast() {
                super::beyond_grammar();
            }
            if self.at("(") && !self.only_groups(self.pos) {
                self.arguments()?;
            } else {
                self.deeper(Self::operand)?;
            }
            return Ok(Shape::Other);
        }
        if self.eat("++") || self.eat("--") {
            return match self.chain()? {
                Shape::Variable => Ok(Shape::Other),
                _ => Err(()),
            };
        }
        let start = self.pos;
        let shape = self.chain()?;
        match shape {
            Shape::Variable if self.eat("++") || self.eat("--") => return Ok(Shape::Other),
            Shape::Variable if ASSIGNMENTS.contains(&self.sign(self.pos)) => {
                self.assignment(start)?;
                return Ok(Shape::Other);
            }
            Shape::List | Shape::Holes | Shape::Listed if self.eat("=") => {
                self.valued(false)?;
                return Ok(Shape::Other);
            }
            Shape::Holes | Shape::Listed if prefixed => return Err(()),
            _ => {}
        }
        Ok(if prefixed { Shape::Other } else { shape })
    }

    /// `(int)`
    fn at_cast(&self) -> bool {
        self.at("(") && self.word(self.pos + 1).is_cast() && self.is(self.pos + 2, ")")
    }

    /// From the sign behind the variable at `start` on.
    fn assignment(&mut self, start: usize) -> Bail<()> {
        let plain = self.pos == start + 1 && self.is_variable(start) && self.at("=");
        let equals = self.eat("=");
        self.pos += usize::from(!equals);
        if equals && self.eat("&") {
            return match self.chain()? {
                Shape::Variable | Shape::New(_) | Shape::Bare(_) => Ok(()),
                _ => Err(()),
            };
        }
        let value = self.valued(false)?;
        if let Shape::New(Some(class)) | Shape::Bare(Some(class)) = value
            && plain
        {
            self.bindings.push(RawBinding {
                position: self.byte_of(start),
                name: self.text_of(start),
                type_name: engine::type_name(self.source(class)),
            });
        }
        Ok(())
    }

    /// `yield`, `yield $a`, `yield $a => $b`; false for `yield from`, whose value follows.
    fn yields(&mut self) -> Bail<bool> {
        let start = self.pos;
        self.pos += 1;
        let next = self.text_of(self.pos);
        let from = next
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case("from"));
        if self.is_word(self.pos) && from && next.len() > 4 {
            // `yield fromCache()`: the grammar cuts the word.
            super::beyond_grammar();
        }
        if self.eat_word(Word::From) {
            let gap = self.end_of(start)..self.byte_of(self.pos - 1);
            if self.text.get(gap) != Some(" ") {
                super::beyond_grammar();
            }
            return Ok(false);
        }
        let ends = self.pos == self.toks.len()
            || self.at_html()
            || self.at_word(Word::As)
            || matches!(self.sign(self.pos), ";" | ")" | "," | "]");
        if !ends {
            self.valued(false)?;
            if self.eat("=>") {
                self.valued(false)?;
            }
        }
        Ok(true)
    }

    /// `function () { .. }`, or `fn () =>` in front of its value. Nothing for another start; true
    /// if the function ends here.
    fn closure(&mut self) -> Bail<Option<bool>> {
        let mut keyword = self.after_attributes(self.pos);
        keyword += usize::from(self.word(keyword) == Word::Static);
        let short = match self.word(keyword) {
            // Older versions know functions of this name.
            Word::Fn if self.is(keyword + 1, "(") || self.is(keyword + 1, "&") => true,
            Word::Function => false,
            _ => return Ok(None),
        };
        self.attributes()?;
        self.pos = keyword + 1;
        self.eat("&");
        self.parameters()?;
        if !short && self.eat_word(Word::Use) {
            self.expect("(")?;
            loop {
                self.eat("&");
                self.variable()?;
                if !self.eat(",") || self.at(")") {
                    break;
                }
            }
            self.expect(")")?;
        }
        if self.eat(":") {
            self.a_type()?;
        }
        if short {
            self.expect("=>")?;
        } else {
            self.block()?;
        }
        Ok(Some(!short))
    }

    /// `clone ($a)`: one plain value stands in the parentheses that open at `open`.
    fn only_groups(&self, open: usize) -> bool {
        let close = self.after(open) - 1;
        let mut at = open + 1;
        if matches!(self.sign(at), "..." | "&") || self.is(at + 1, ":") {
            return false;
        }
        while at < close {
            at = match self.sign(at) {
                "," => return false,
                "(" | "[" | "{" | "#[" => self.after(at),
                _ => at + 1,
            };
        }
        true
    }

    /// A value and what is read, called or looked up on it.
    fn chain(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let mut shape = self.primary()?;
        loop {
            if matches!(shape, Shape::Other | Shape::Bare(_)) || shape.only_takes() {
                return Ok(shape);
            }
            let receiver = self.span(start);
            let plain = self.pos == start + 1;
            shape = match self.sign(self.pos) {
                "[" => {
                    self.pos += 1;
                    if !self.eat("]") {
                        let index = self.pos;
                        self.value()?;
                        self.expect("]")?;
                        if plain && self.pos == index + 2 {
                            self.environment_index(start, index);
                        }
                    }
                    Shape::Variable
                }
                "{" if matches!(shape, Shape::Variable) => {
                    // `$a{0}` until PHP 7.
                    super::beyond_grammar();
                    self.pos += 1;
                    self.value()?;
                    self.expect("}")?;
                    Shape::Variable
                }
                "->" | "?->" => {
                    self.pos += 1;
                    let member = self.member()?;
                    if self.at("(") {
                        self.member_call(member, receiver)?;
                    }
                    Shape::Variable
                }
                "::" => {
                    self.pos += 1;
                    self.static_member(shape, receiver)?
                }
                "(" if matches!(
                    shape,
                    Shape::Variable
                        | Shape::Grouped
                        | Shape::Text
                        | Shape::Array
                        | Shape::List
                        | Shape::New(_)
                ) =>
                {
                    self.arguments()?;
                    Shape::Variable
                }
                _ => return Ok(shape),
            };
        }
    }

    /// `$_ENV['NAME']`
    fn environment_index(&mut self, start: usize, index: usize) {
        if matches!(self.text_of(start), "$_ENV" | "$_SERVER")
            && let Some(name) = self.environment_name(index)
        {
            self.envs.push(RawEnv {
                position: self.byte_of(start),
                name: engine::unquote(name),
            });
        }
    }

    fn member_call(&mut self, member: Option<usize>, receiver: Span) -> Bail<()> {
        let arguments = self.arguments()?;
        if let Some(member) = member {
            self.emit(RefKind::Call, member, Some(receiver), arguments.count);
        }
        Ok(())
    }

    /// Behind `::`.
    fn static_member(&mut self, shape: Shape, receiver: Span) -> Bail<Shape> {
        if self.is_variable(self.pos) || self.at("$") {
            self.simple_variable()?;
            if self.at("(") {
                self.arguments()?;
            }
            return Ok(Shape::Variable);
        }
        let member = self.member()?;
        if self.at("(") {
            self.member_call(member, receiver)?;
            return Ok(Shape::Variable);
        }
        if let Shape::Name(Some(class)) = shape {
            self.emit(RefKind::Type, class, None, NO_ARITY);
        }
        Ok(Shape::Constant)
    }

    /// `name`, `$name` or `{'a' . $b}`: the token of a plain name.
    fn member(&mut self) -> Bail<Option<usize>> {
        if self.is_word(self.pos) {
            return self.any_word().map(Some);
        }
        if !self.eat("{") {
            self.simple_variable()?;
            return Ok(None);
        }
        let start = self.pos;
        self.value()?;
        self.expect("}")?;
        if self.pos == start + 2 && self.is_word(start) {
            // `$a->{NAME}()` calls what the constant holds; the query takes it for the method.
            super::beyond_grammar_at(self.byte_of(start));
        }
        Ok(None)
    }

    /// `$a`, `$$a`, `${'a' . $b}`
    fn simple_variable(&mut self) -> Bail<()> {
        while self.eat("$") {
            if self.eat("{") {
                self.value()?;
                return self.expect("}");
            }
        }
        self.variable().map(|_| ())
    }

    fn primary(&mut self) -> Bail<Shape> {
        let start = self.pos;
        match self.kind(start).ok_or(())? {
            Kind::Variable => {
                self.pos += 1;
                Ok(Shape::Variable)
            }
            Kind::Number => {
                self.pos += 1;
                Ok(Shape::Other)
            }
            Kind::Text => {
                self.pos += 1;
                Ok(Shape::Text)
            }
            Kind::Part => self.interpolated(),
            Kind::Html => Err(()),
            Kind::Sign => match self.sign(start) {
                "$" => self.simple_variable().map(|()| Shape::Variable),
                "[" => {
                    self.pos += 1;
                    self.elements("]", false)
                }
                "(" => {
                    self.pos += 1;
                    self.value()?;
                    self.expect(")")?;
                    Ok(Shape::Grouped)
                }
                "\\" => self.name(),
                _ => Err(()),
            },
            Kind::Word => self.word_value(),
        }
    }

    fn word_value(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let next = start + 1;
        let called = self.is(next, "(");
        let scoped = self.is(next, "::");
        match self.word(start) {
            Word::New => return self.creation(),
            Word::Array if called => {
                self.pos += 2;
                return match self.elements(")", false)? {
                    Shape::Holes => Err(()),
                    _ => Ok(Shape::Array),
                };
            }
            Word::List if called => {
                self.pos += 2;
                return match self.elements(")", true)? {
                    Shape::Array => Err(()),
                    _ => Ok(Shape::Listed),
                };
            }
            Word::Match if called && self.is(self.after(next), "{") => {
                self.matches()?;
                return Ok(Shape::Other);
            }
            Word::False | Word::Null | Word::True if !called => {
                self.pos += 1;
                return Ok(Shape::Other);
            }
            Word::Empty | Word::Eval | Word::Isset if !called => return Err(()),
            Word::Die | Word::Empty | Word::Eval | Word::Exit | Word::Isset => {
                self.pos += 1;
                let path = Path {
                    last: start,
                    relative: false,
                    single: true,
                };
                return self.named(start, path);
            }
            Word::Static if !scoped => return Err(()),
            Word::Fn | Word::Match | Word::Readonly => {
                // Names of functions and classes before PHP 8.
                (called || scoped).then_some(()).ok_or(())?;
                super::beyond_grammar();
            }
            Word::Parent | Word::SelfType if !scoped => super::beyond_grammar(),
            _ => {}
        }
        self.name()
    }

    fn name(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let path = self.class_path()?;
        self.named(start, path)
    }

    /// Behind a name that starts at `start`: a call or the name itself.
    fn named(&mut self, start: usize, path: Path) -> Bail<Shape> {
        if !self.at("(") {
            let class = !path.relative && !self.is_own(path);
            return Ok(Shape::Name(class.then_some(path.last)));
        }
        let arguments = self.arguments()?;
        if path.relative {
            return Ok(Shape::Variable);
        }
        self.emit(RefKind::Call, path.last, None, arguments.count);
        // `getenv('A')`, `\getenv('A')`, and `env('A')` of Laravel and Symfony.
        let function = self.text_of(path.last);
        if (path.single || path.last == start + 1)
            && matches!(function, "getenv" | "env")
            && let Some(name) = arguments
                .first
                .and_then(|first| self.environment_name(first))
            && (function == "getenv" || is_environment_name(name))
        {
            self.envs.push(RawEnv {
                position: self.byte_of(start),
                name: engine::unquote(name),
            });
        }
        Ok(Shape::Variable)
    }

    /// `".. {$a->b()} .."` and the text behind `<<<NAME`.
    fn interpolated(&mut self) -> Bail<Shape> {
        let first = self.text_of(self.pos);
        if first.starts_with('}') {
            return Err(());
        }
        loop {
            let part = self.text_of(self.pos);
            self.pos += 1;
            if !part.ends_with('{') {
                break;
            }
            let next = self.pos + 1;
            if part.ends_with("${")
                && self.is_word(self.pos)
                && (self.is(next, "[") || self.kind(next) == Some(Kind::Part))
            {
                // `${name}` and `${name[0]}`: any word is the name of a variable.
                self.pos += 1;
                if self.eat("[") {
                    self.value()?;
                    self.expect("]")?;
                }
            } else {
                self.value()?;
            }
            if self.kind(self.pos) != Some(Kind::Part) || !self.text_of(self.pos).starts_with('}') {
                return Err(());
            }
        }
        // Nothing can be read from the output of a command.
        Ok(if first.starts_with('`') {
            Shape::Other
        } else {
            Shape::Text
        })
    }

    /// `($a, ...$b, name: $c)`
    fn arguments(&mut self) -> Bail<Arguments> {
        self.expect("(")?;
        let mut count = 0usize;
        let mut first = None;
        while !self.eat(")") {
            count += 1;
            if self.eat("...") {
                if !matches!(self.sign(self.pos), ")" | ",") {
                    self.value()?;
                }
            } else if let Some(single) = self.argument()? {
                if self.is_variable(single) {
                    self.emit(RefKind::Value, single, None, NO_ARITY);
                }
                if count == 1 {
                    first = Some(single);
                }
            }
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        Ok(Arguments {
            count: u8::try_from(count).unwrap_or(NO_ARITY - 1),
            first,
        })
    }

    /// The token of a value that is only one.
    fn argument(&mut self) -> Bail<Option<usize>> {
        if self.is_word(self.pos) && self.is(self.pos + 1, ":") {
            if matches!(
                self.word(self.pos),
                Word::Clone
                    | Word::Include
                    | Word::IncludeOnce
                    | Word::List
                    | Word::New
                    | Word::Print
                    | Word::Require
                    | Word::RequireOnce
                    | Word::Yield
            ) {
                // `f(new: 1)`
                super::beyond_grammar();
            }
            self.pos += 2;
        }
        self.eat("&");
        let start = self.pos;
        if self.at("?") && matches!(self.sign(start + 1), ")" | ",") {
            self.pos += 1;
        } else {
            self.value()?;
        }
        Ok((self.pos == start + 1).then_some(start))
    }

    /// The elements of an array or of `list(..)`, up to its end.
    fn elements(&mut self, close: &str, listed: bool) -> Bail<Shape> {
        let mut some = false;
        let mut takes = true;
        let mut holes = false;
        while !self.eat(close) {
            if self.eat(",") {
                holes = true;
                continue;
            }
            some = true;
            if self.eat("...") {
                self.value()?;
                takes = false;
            } else {
                match self.element()? {
                    Shape::Variable => {}
                    // Both forms do not mix.
                    Shape::Listed if !listed => return Err(()),
                    Shape::List | Shape::Holes if listed => return Err(()),
                    Shape::List | Shape::Listed => {}
                    Shape::Holes => holes = true,
                    _ => takes = false,
                }
            }
            if !self.eat(",") {
                self.expect(close)?;
                break;
            }
        }
        match (holes, some && takes) {
            (true, false) if some => Err(()),
            (true, _) => Ok(Shape::Holes),
            (false, true) => Ok(Shape::List),
            (false, false) => Ok(Shape::Array),
        }
    }

    /// `$a`, `&$a`, `'k' => $a`, `'k' => &$a`: what the value is.
    fn element(&mut self) -> Bail<Shape> {
        if self.at("&") {
            return self.reference();
        }
        let shape = self.expression(true)?;
        if !self.at("=>") {
            return Ok(shape);
        }
        if shape.only_takes() {
            return Err(());
        }
        self.pos += 1;
        if self.at("&") {
            return self.reference();
        }
        self.expression(true)
    }

    /// `&$a`
    fn reference(&mut self) -> Bail<Shape> {
        self.expect("&")?;
        match self.chain()? {
            Shape::Variable => Ok(Shape::Variable),
            _ => Err(()),
        }
    }

    /// `match ($a) { 1, 2 => 'b', default => c() }`
    fn matches(&mut self) -> Bail<()> {
        self.pos += 1;
        self.condition()?;
        self.expect("{")?;
        while !self.eat("}") {
            if self.at_word(Word::Default) && matches!(self.sign(self.pos + 1), "=>" | ",") {
                self.pos += 1;
                if self.eat(",") {
                    super::beyond_grammar();
                }
            } else {
                loop {
                    self.value()?;
                    if !self.eat(",") || self.at("=>") {
                        break;
                    }
                }
            }
            self.expect("=>")?;
            self.value()?;
            if !self.eat(",") {
                return self.expect("}");
            }
        }
        Ok(())
    }

    /// `new A(1)`, `new $a->b`, `new class(1) extends B { .. }`
    fn creation(&mut self) -> Bail<Shape> {
        self.pos += 1;
        let mut keyword = self.after_attributes(self.pos);
        while matches!(
            self.word(keyword),
            Word::Abstract | Word::Final | Word::Readonly
        ) {
            keyword += 1;
        }
        if self.word(keyword) == Word::Class {
            self.attributes()?;
            self.pos = keyword + 1;
            if self.at("(") {
                self.arguments()?;
            }
            if self.eat_word(Word::Extends) {
                self.base(RefKind::Inherit)?;
            }
            if self.eat_word(Word::Implements) {
                self.bases(RefKind::Implement)?;
            }
            self.anonymous += 1;
            self.members(false)?;
            self.anonymous -= 1;
            return Ok(Shape::New(None));
        }
        if self.at_word(Word::Readonly) {
            super::beyond_grammar();
        }
        let start = self.pos;
        let path = self.class_name()?.filter(|path| !path.relative);
        let span = path.map(|_| self.span(start));
        let arguments = if self.at("(") {
            Some(self.arguments()?.count)
        } else {
            None
        };
        if let Some(path) = path {
            let name = self.text_of(path.last);
            if self.is_own(path) && name.bytes().any(|byte| byte.is_ascii_uppercase()) {
                // `new Self`: the query takes it for the name of a class.
                super::beyond_grammar_at(self.byte_of(path.last));
            } else {
                self.emit(
                    RefKind::Call,
                    path.last,
                    None,
                    arguments.unwrap_or(NO_ARITY),
                );
            }
        }
        Ok(if arguments.is_some() {
            Shape::New(span)
        } else {
            Shape::Bare(span)
        })
    }

    /// Behind `new` and `instanceof`: a name, or a variable without a call.
    fn class_name(&mut self) -> Bail<Option<Path>> {
        if self.eat("(") {
            self.value()?;
            self.expect(")")?;
            return Ok(None);
        }
        if self.is_variable(self.pos) || self.at("$") {
            self.simple_variable()?;
        } else {
            let path = self.class_path()?;
            if !self.at_static_property() {
                return Ok(Some(path));
            }
        }
        loop {
            if self.eat("[") {
                if !self.eat("]") {
                    self.value()?;
                    self.expect("]")?;
                }
            } else if self.eat("->") || self.eat("?->") {
                self.member()?;
            } else if self.at_static_property() {
                self.pos += 1;
                self.simple_variable()?;
            } else {
                return Ok(None);
            }
        }
    }

    /// `::$a`
    fn at_static_property(&self) -> bool {
        let next = self.pos + 1;
        self.at("::") && (self.is_variable(next) || self.is(next, "$"))
    }
}

/// `APP_ENV`
fn is_environment_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_uppercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

// ---- declarations ----

impl<'a> Skim<'a> {
    /// The name of a class, interface, trait or enum.
    fn type_name(&mut self) -> Bail<usize> {
        let name = self.any_word()?;
        let word = self.word(name);
        if word == Word::None || word.is_hard() {
            return Err(());
        }
        if word.is_reserved() || word.is_type() {
            // Older versions allow `class String` and `class Match`.
            super::beyond_grammar();
        }
        Ok(name)
    }

    /// A class, interface, trait, enum or function. `start` is at its attributes. False when
    /// there is none.
    fn declaration(&mut self, start: usize) -> Bail<bool> {
        let first = self.word(self.pos);
        let modified = matches!(first, Word::Abstract | Word::Final)
            || first == Word::Readonly
                && matches!(
                    self.word(self.pos + 1),
                    Word::Abstract | Word::Class | Word::Final
                );
        if modified {
            self.modifiers();
        }
        let keyword = self.word(self.pos);
        if modified && keyword != Word::Class {
            return Err(());
        }
        let next = self.pos + 1;
        let kind = match keyword {
            Word::Class => SymKind::Class,
            Word::Interface => SymKind::Iface,
            Word::Trait => SymKind::Trait,
            Word::Enum
                if self.is_word(next)
                    && !matches!(
                        self.word(next),
                        Word::And
                            | Word::Extends
                            | Word::Implements
                            | Word::Instanceof
                            | Word::Or
                            | Word::Xor
                    ) =>
            {
                SymKind::Enum
            }
            Word::Function
                if !self.is(next, "(") && !(self.is(next, "&") && self.is(next + 1, "(")) =>
            {
                self.function(start)?;
                return Ok(true);
            }
            _ => return Ok(false),
        };
        self.pos += 1;
        let name = self.type_name()?;
        if kind == SymKind::Enum && self.eat(":") {
            let backing = self.any_word()?;
            if !matches!(self.word(backing), Word::Int | Word::String) {
                return Err(());
            }
            if !matches!(self.text_of(backing), "int" | "string") {
                super::beyond_grammar();
            }
        }
        if self.eat_word(Word::Extends) {
            match kind {
                SymKind::Class => self.base(RefKind::Inherit)?,
                SymKind::Iface => self.bases(RefKind::Inherit)?,
                _ => return Err(()),
            }
        }
        if matches!(kind, SymKind::Class | SymKind::Enum) && self.eat_word(Word::Implements) {
            self.bases(RefKind::Implement)?;
        }
        let body = self.pos;
        let anonymous = std::mem::take(&mut self.anonymous);
        self.members(kind == SymKind::Enum)?;
        self.anonymous = anonymous;
        self.define(start, name, kind, Some(body));
        Ok(true)
    }

    fn function(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        self.eat("&");
        let name = self.any_word()?;
        let word = self.word(name);
        if word == Word::None || word.is_hard() {
            return Err(());
        }
        if word.is_reserved() {
            super::beyond_grammar();
        }
        self.parameters()?;
        let result = if self.eat(":") {
            Some(self.a_type()?)
        } else {
            None
        };
        let body = self.pos;
        self.block()?;
        self.define(start, name, SymKind::Fn, Some(body));
        self.returned(start, result);
        Ok(())
    }

    /// The body of a class, interface or trait, or of an enum.
    fn members(&mut self, in_enum: bool) -> Bail<()> {
        self.expect("{")?;
        while !self.eat("}") {
            let start = self.pos;
            self.attributes()?;
            if self.pos == start && self.eat_word(Word::Use) {
                self.traits()?;
                continue;
            }
            if in_enum && self.eat_word(Word::Case) {
                let name = self.any_word()?;
                if self.eat("=") {
                    self.value()?;
                }
                self.terminator()?;
                self.define(start, name, SymKind::Const, None);
                continue;
            }
            let modified = !self.modifiers().is_empty();
            if self.eat_word(Word::Const) {
                self.class_constants(start)?;
            } else if self.eat_word(Word::Function) {
                self.method(start)?;
            } else if modified && !in_enum {
                self.properties(start)?;
            } else {
                return Err(());
            }
        }
        Ok(())
    }

    fn method(&mut self, start: usize) -> Bail<()> {
        let reference = self.eat("&");
        let name = self.any_word()?;
        if reference && self.word(name).is_reserved() {
            super::beyond_grammar();
        }
        self.parameters()?;
        let result = if self.eat(":") {
            Some(self.a_type()?)
        } else {
            None
        };
        let body = self.at("{").then_some(self.pos);
        if body.is_some() {
            self.block()?;
        } else {
            self.terminator()?;
        }
        self.define(start, name, SymKind::Method, body);
        self.returned(start, result);
        Ok(())
    }

    /// The declared result of the function or method that starts at `start`.
    fn returned(&mut self, start: usize, result: Option<Span>) {
        if let Some(result) = result {
            let type_name = engine::result_type(self.path, self.source(result));
            self.returns.push((self.byte_of(start), type_name));
        }
    }

    /// `private ?Row $a = null, $b;` behind its modifiers. The engine knows one name for each
    /// declaration, the last.
    fn properties(&mut self, start: usize) -> Bail<()> {
        let typed = if self.is_variable(self.pos) {
            None
        } else {
            Some(self.a_type()?)
        };
        let mut name = self.variable()?;
        if self.eat("=") {
            self.value()?;
        }
        let single = !self.at(",");
        while self.eat(",") {
            name = self.variable()?;
            if self.eat("=") {
                self.value()?;
            }
        }
        if let Some(typed) = typed {
            self.field(start, name, typed);
        }
        if single && self.at("{") {
            return self.property_hooks();
        }
        self.terminator()
    }

    /// `const int A = 1, B = 2;` of a class behind `const`.
    fn class_constants(&mut self, start: usize) -> Bail<()> {
        let typed = !self.is(self.pos + 1, "=");
        if typed {
            self.a_type()?;
        } else if matches!(self.word(self.pos), Word::Namespace)
            || matches!(
                self.word(self.pos),
                Word::Callable
                    | Word::False
                    | Word::Iterable
                    | Word::Mixed
                    | Word::True
                    | Word::Void
            )
            || matches!(
                self.text_of(self.pos),
                "array" | "bool" | "float" | "int" | "null" | "object" | "string"
            )
        {
            // `const null = 1;`: the grammar takes the name for a type.
            super::beyond_grammar();
        }
        self.constants(start, |word| {
            if word == Word::Class {
                return Err(());
            }
            Ok(typed && word.is_reserved())
        })
    }

    /// `const A = 1, B = 2;` outside of classes, behind `const`.
    fn file_constants(&mut self, start: usize) -> Bail<()> {
        self.constants(start, |word| {
            if word == Word::None || word.is_hard() {
                return Err(());
            }
            Ok(word.is_reserved() || word.is_type())
        })
    }

    /// Names with values. `is_beyond` tells whether the grammar rejects a name. The engine knows
    /// one name for each declaration, the last.
    fn constants(&mut self, start: usize, is_beyond: impl Fn(Word) -> Bail<bool>) -> Bail<()> {
        loop {
            let name = self.any_word()?;
            if is_beyond(self.word(name))? {
                super::beyond_grammar();
            }
            self.expect("=")?;
            self.value()?;
            if !self.eat(",") {
                self.terminator()?;
                self.define(start, name, SymKind::Const, None);
                return Ok(());
            }
        }
    }

    /// `use A, B { B::f insteadof A; g as protected h; }` behind `use`.
    fn traits(&mut self) -> Bail<()> {
        self.bases(RefKind::Implement)?;
        if !self.eat("{") {
            return self.terminator();
        }
        while !self.eat("}") {
            self.adaptation()?;
        }
        Ok(())
    }

    fn adaptation(&mut self) -> Bail<()> {
        let word = self.word(self.pos);
        let scoped = self.is(self.pos + 1, "::");
        if !scoped && (word.is_own() || matches!(word, Word::Array | Word::Namespace | Word::New)) {
            super::beyond_grammar();
        }
        if word.is_hard() && !scoped {
            // Any word is the name of a method.
            self.pos += 1;
        } else {
            let path = self.class_path()?;
            if self.eat("::") {
                if !path.relative && !self.is_own(path) {
                    self.emit(RefKind::Type, path.last, None, NO_ARITY);
                }
                self.any_word()?;
                if self.eat_word(Word::Insteadof) {
                    return self.excluded();
                }
            } else if !path.single {
                return Err(());
            }
        }
        self.expect_word(Word::As)?;
        let word = self.word(self.pos);
        let visible = word.is_modifier() && word != Word::Var;
        if visible {
            self.pos += 1;
            if !word.is_visibility() {
                super::beyond_grammar();
            }
        }
        if self.is_word(self.pos) {
            if self.word(self.pos).is_reserved() {
                super::beyond_grammar();
            }
            self.pos += 1;
        } else if !visible {
            return Err(());
        }
        self.terminator()
    }

    /// The traits behind `insteadof`. The grammar knows one plain name.
    fn excluded(&mut self) -> Bail<()> {
        let mut path = self.class_path()?;
        while self.eat(",") {
            path.single = false;
            self.class_path()?;
        }
        if !path.single {
            super::beyond_grammar();
        }
        self.terminator()
    }

    /// `use A\B as C, D;`, `use function A\b;`, `use A\{B, const C};` behind `use`.
    fn import(&mut self, start: usize) -> Bail<()> {
        self.import_kind();
        self.imported()?;
        if self.eat("\\") {
            self.expect("{")?;
            loop {
                self.import_kind();
                self.imported()?;
                if !self.eat(",") {
                    break;
                }
                if self.at("}") {
                    super::beyond_grammar();
                    break;
                }
            }
            self.expect("}")?;
        } else {
            while self.eat(",") {
                self.import_kind();
                self.imported()?;
            }
        }
        self.terminator()?;
        let span = self.span(start);
        match self.hooks.expand_import {
            ImportExpansion::Text(expand) => {
                let line = self.line_at(span.start);
                self.imports.extend(expand(self.source(span), line, false));
            }
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            ImportExpansion::Tree(_) => return Err(()),
        }
        Ok(())
    }

    fn import_kind(&mut self) {
        if matches!(self.word(self.pos), Word::Const | Word::Function)
            && !self.is(self.pos + 1, "\\")
        {
            self.pos += 1;
        }
    }

    fn imported(&mut self) -> Bail<()> {
        if self.class_path()?.relative {
            return Err(());
        }
        if self.eat_word(Word::As) {
            let alias = self.any_word()?;
            if self.word(alias) == Word::None || self.word(alias).is_hard() {
                return Err(());
            }
            if self.word(alias).is_reserved() {
                super::beyond_grammar();
            }
        }
        Ok(())
    }
}

// ---- statements ----

impl<'a> Skim<'a> {
    fn block(&mut self) -> Bail<()> {
        self.expect("{")?;
        while !self.eat("}") {
            self.statement()?;
        }
        Ok(())
    }

    /// Statements up to one of the words, which is read next.
    fn until(&mut self, ends: &[Word]) -> Bail<()> {
        while !ends.contains(&self.word(self.pos)) {
            self.statement()?;
        }
        Ok(())
    }

    /// The body of a loop: a statement, or `: .. endfor;`.
    fn body(&mut self, end: Word) -> Bail<()> {
        if !self.eat(":") {
            return self.single();
        }
        self.until(&[end])?;
        self.pos += 1;
        self.terminator()
    }

    /// One statement as a body. The grammar does not take `?>` for one.
    fn single(&mut self) -> Bail<()> {
        if self.at_html() {
            super::beyond_grammar();
        }
        self.statement()
    }

    fn condition(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.value()?;
        self.expect(")")
    }

    fn values(&mut self) -> Bail<()> {
        self.value()?;
        while self.eat(",") {
            self.value()?;
        }
        Ok(())
    }

    fn simple_statement(&mut self) -> Bail<()> {
        self.value()?;
        self.terminator()
    }

    fn statement(&mut self) -> Bail<()> {
        self.deeper(Self::any_statement)
    }

    fn any_statement(&mut self) -> Bail<()> {
        let start = self.pos;
        match self.kind(start).ok_or(())? {
            Kind::Html => return self.html(),
            Kind::Word => {}
            _ => {
                if self.eat(";") {
                    return Ok(());
                }
                if self.at("{") {
                    return self.block();
                }
                if self.at("#[") {
                    return self.attributed();
                }
                return self.simple_statement();
            }
        }
        let next = start + 1;
        let word = self.word(start);
        let joined = self.is(next, "\\") && (!word.is_hard() || word == Word::Namespace);
        if word == Word::None || joined || self.is(next, "::") {
            if matches!(word, Word::Enum | Word::Fn | Word::Match | Word::Readonly) {
                super::beyond_grammar();
            }
            return self.simple_statement();
        }
        if self.is(next, ":") && !matches!(word, Word::Default | Word::Else) {
            return self.label(word);
        }
        if matches!(
            word,
            Word::Abstract
                | Word::Class
                | Word::Enum
                | Word::Final
                | Word::Function
                | Word::Interface
                | Word::Readonly
                | Word::Trait
        ) && self.declaration(start)?
        {
            return Ok(());
        }
        self.pos += 1;
        match word {
            Word::If => self.branches(),
            Word::While => {
                self.condition()?;
                self.body(Word::Endwhile)
            }
            Word::Do => {
                self.single()?;
                self.expect_word(Word::While)?;
                self.condition()?;
                self.terminator()
            }
            Word::For => {
                self.expect("(")?;
                for end in [";", ";", ")"] {
                    if !self.at(end) {
                        self.values()?;
                    }
                    self.expect(end)?;
                }
                self.body(Word::Endfor)
            }
            Word::Foreach => self.each(),
            Word::Switch => self.switch(),
            Word::Break | Word::Continue | Word::Return => {
                if !self.at(";") && !self.at_html() {
                    self.value()?;
                }
                self.terminator()
            }
            Word::Echo => {
                self.values()?;
                self.terminator()
            }
            Word::Exit => self.exit(start),
            Word::Unset if self.at("(") => self.unset(),
            Word::Global => {
                self.simple_variable()?;
                while self.eat(",") {
                    self.simple_variable()?;
                }
                self.terminator()
            }
            Word::Static if self.is_variable(self.pos) => {
                loop {
                    self.variable()?;
                    if self.eat("=") {
                        self.value()?;
                    }
                    if !self.eat(",") {
                        break;
                    }
                }
                self.terminator()
            }
            Word::Try => self.attempt(),
            Word::Goto => {
                self.any_word()?;
                self.terminator()
            }
            Word::Const => self.file_constants(start),
            Word::Namespace => self.namespace(),
            Word::Use => self.import(start),
            Word::Declare => self.declare(),
            Word::HaltCompiler => {
                self.expect("(")?;
                self.expect(")")?;
                self.terminator()?;
                // What follows is no code; the grammar reads on.
                super::beyond_grammar();
                self.pos = self.toks.len();
                Ok(())
            }
            _ => {
                if word == Word::Enum {
                    // A function or constant of this name.
                    super::beyond_grammar();
                }
                self.pos = start;
                self.simple_statement()
            }
        }
    }

    /// `?> .. <?php`, and the values behind `<?=`.
    fn html(&mut self) -> Bail<()> {
        let echoes = self.text_of(self.pos).ends_with("<?=");
        self.pos += 1;
        if !echoes {
            return Ok(());
        }
        self.value()?;
        if self.at(",") {
            // The grammar reads one value.
            super::beyond_grammar();
        }
        while self.eat(",") {
            self.value()?;
        }
        self.terminator()
    }

    /// A declaration or function behind attributes.
    fn attributed(&mut self) -> Bail<()> {
        let start = self.pos;
        let keyword = self.after_attributes(start);
        let next = keyword + 1;
        let closure = match self.word(keyword) {
            Word::Fn | Word::Static => true,
            Word::Function => self.is(next, "(") || self.is(next, "&") && self.is(next + 1, "("),
            _ => false,
        };
        if closure {
            return self.simple_statement();
        }
        self.attributes()?;
        if self.eat_word(Word::Const) {
            return self.file_constants(start);
        }
        self.declaration(start)?.then_some(()).ok_or(())
    }

    /// `name:`
    fn label(&mut self, word: Word) -> Bail<()> {
        if word.is_hard() || word.is_reserved() {
            return Err(());
        }
        if matches!(
            word,
            Word::Enum | Word::False | Word::Null | Word::Parent | Word::SelfType | Word::True
        ) {
            super::beyond_grammar();
        }
        self.pos += 2;
        Ok(())
    }

    /// Behind `if`.
    fn branches(&mut self) -> Bail<()> {
        self.condition()?;
        loop {
            if self.eat(":") {
                return self.colon_branches();
            }
            self.single()?;
            if self.eat_word(Word::Elseif) {
                self.condition()?;
                // Both forms do not mix.
                if self.at(":") {
                    return Err(());
                }
            } else if self.eat_word(Word::Else) {
                if !self.eat_word(Word::If) {
                    return self.single();
                }
                self.condition()?;
            } else {
                return Ok(());
            }
        }
    }

    /// `.. elseif ($a): .. else: .. endif;`
    fn colon_branches(&mut self) -> Bail<()> {
        const ENDS: &[Word] = &[Word::Elseif, Word::Else, Word::Endif];
        self.until(ENDS)?;
        while self.eat_word(Word::Elseif) {
            self.condition()?;
            self.expect(":")?;
            self.until(ENDS)?;
        }
        if self.eat_word(Word::Else) {
            self.expect(":")?;
            self.until(&[Word::Endif])?;
        }
        self.expect_word(Word::Endif)?;
        self.terminator()
    }

    /// `($a as $b => [$c, $d]) ..` behind `foreach`.
    fn each(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.value()?;
        self.expect_word(Word::As)?;
        let reference = self.at("&");
        self.target()?;
        if !reference && self.eat("=>") {
            self.target()?;
        }
        self.expect(")")?;
        self.body(Word::Endforeach)
    }

    fn target(&mut self) -> Bail<()> {
        if self.at("&") {
            return self.reference().map(|_| ());
        }
        match self.expression(true)? {
            Shape::Variable | Shape::List | Shape::Holes | Shape::Listed => Ok(()),
            _ => Err(()),
        }
    }

    /// `($a) { case 1: .. default: .. }` or `($a): .. endswitch;` behind `switch`.
    fn switch(&mut self) -> Bail<()> {
        self.condition()?;
        let colon = self.eat(":");
        if !colon {
            self.expect("{")?;
        }
        if self.at_html() && !self.text_of(self.pos).ends_with("<?=") {
            self.pos += 1;
        } else if self.eat(";") {
            super::beyond_grammar();
        }
        loop {
            if colon && self.eat_word(Word::Endswitch) {
                return self.terminator();
            }
            if !colon && self.eat("}") {
                return Ok(());
            }
            if self.eat_word(Word::Case) {
                self.value()?;
            } else {
                self.expect_word(Word::Default)?;
            }
            if self.at_html() {
                super::beyond_grammar();
            } else if !self.eat(":") {
                self.expect(";")?;
            }
            while !self.at("}")
                && !matches!(
                    self.word(self.pos),
                    Word::Case | Word::Default | Word::Endswitch
                )
            {
                self.statement()?;
            }
        }
    }

    /// Behind `exit` at the start of a statement. The grammar has a statement for it, so it is no
    /// call there.
    fn exit(&mut self, start: usize) -> Bail<()> {
        let end = if self.at("(") {
            self.after(self.pos)
        } else {
            self.pos
        };
        if !self.is(end, ";") && self.kind(end) != Some(Kind::Html) {
            // `exit(1) or f();`
            super::beyond_grammar();
            self.pos = start;
            return self.simple_statement();
        }
        if self.eat("(") && !self.eat(")") {
            self.value()?;
            self.expect(")")?;
        }
        self.terminator()
    }

    /// `($a, $b[0]);` behind `unset`.
    fn unset(&mut self) -> Bail<()> {
        self.expect("(")?;
        loop {
            match self.expression(true)? {
                Shape::Variable => {}
                _ => return Err(()),
            }
            if !self.eat(",") || self.at(")") {
                break;
            }
        }
        self.expect(")")?;
        self.terminator()
    }

    /// `{ .. } catch (A | B $c) { .. } finally { .. }` behind `try`.
    fn attempt(&mut self) -> Bail<()> {
        self.block()?;
        let mut handled = false;
        while self.eat_word(Word::Catch) {
            handled = true;
            self.expect("(")?;
            loop {
                let path = self.class_path()?;
                if !path.relative {
                    self.emit(RefKind::Type, path.last, None, NO_ARITY);
                }
                if !self.eat("|") {
                    break;
                }
            }
            if self.is_variable(self.pos) {
                self.pos += 1;
            }
            self.expect(")")?;
            self.block()?;
        }
        if self.eat_word(Word::Finally) {
            return self.block();
        }
        handled.then_some(()).ok_or(())
    }

    /// `A\B;`, `A\B { .. }` or `{ .. }` behind `namespace`.
    fn namespace(&mut self) -> Bail<()> {
        if self.is_word(self.pos) {
            let start = self.pos;
            self.pos += 1;
            while self.eat("\\") {
                self.any_word()?;
            }
            if self.package.is_none() {
                let name = self.source(self.span(start));
                self.package = Some(engine::unquote(name).to_owned());
            }
            if !self.at("{") {
                return self.terminator();
            }
        }
        self.block()
    }

    /// `(strict_types=1);` behind `declare`.
    fn declare(&mut self) -> Bail<()> {
        self.expect("(")?;
        let first = self.pos;
        loop {
            let name = self.any_word()?;
            let known = matches!(self.text_of(name), "encoding" | "strict_types" | "ticks");
            if !known || name > first {
                super::beyond_grammar();
            }
            self.expect("=")?;
            let literal = match self.kind(self.pos) {
                Some(Kind::Number | Kind::Text) => true,
                Some(Kind::Part) => !self.text_of(self.pos).ends_with('{'),
                _ => matches!(self.word(self.pos), Word::False | Word::Null | Word::True),
            };
            literal.then_some(()).ok_or(())?;
            self.pos += 1;
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        if self.at_html() {
            return Ok(());
        }
        self.body(Word::Enddeclare)
    }
}

// ---- facts of the file ----

impl<'a> Skim<'a> {
    /// Stronger references win at the same place.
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
            let in_type = parent.is_some_and(|parent| symbols[parent].kind().is_type());
            // A function that a method of the class declares has the method around it.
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
                declared: true,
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
            (a.line, &a.name, &a.type_name, a.scope, a.value_byte).cmp(&(
                b.line,
                &b.name,
                &b.type_name,
                b.scope,
                b.value_byte,
            ))
        });
        bindings.dedup();
        let fields = self.owned_fields(&symbols, scope_of);
        let mut envs: Vec<EnvRead> = std::mem::take(&mut self.envs)
            .into_iter()
            .map(|raw| EnvRead {
                name: raw.name.to_owned(),
                scope: scope_of(raw.position),
                line: self.line_at(raw.position),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| (a.line, &a.name, a.scope).cmp(&(b.line, &b.name, b.scope)));
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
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

    /// The fields of each class in the order of the source.
    fn owned_fields(
        &mut self,
        symbols: &[Symbol],
        scope_of: impl Fn(usize) -> Option<u32>,
    ) -> Vec<Fields> {
        let mut raw_fields = std::mem::take(&mut self.fields);
        raw_fields.sort_by_key(|field| field.position);
        let mut fields: Vec<Fields> = Vec::new();
        for field in raw_fields {
            // A promoted parameter stands in the constructor, whose class has the field.
            let mut owner = scope_of(field.position);
            while let Some(symbol) = owner.and_then(|owner| symbols.get(owner as usize)) {
                if symbol.kind().is_type() {
                    break;
                }
                owner = symbol.parent;
            }
            let Some(owner) = owner else {
                continue;
            };
            let name = FieldName::Text(field.name.to_owned());
            match fields.iter_mut().rfind(|known| known.owner == owner) {
                Some(known) => {
                    known.names.push(name);
                    known.types.push(field.type_name);
                }
                None => fields.push(Fields {
                    owner,
                    names: vec![name],
                    types: vec![field.type_name],
                }),
            }
        }
        fields
    }
}

#[cfg(all(test, feature = "lang-php"))]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::{FieldName, RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a PHP file: grammar pack plus
    /// the SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Result<Parsed, String> {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Php, path, Some(source))
                .ok_or("no PHP pack")?;
        let post_parse = [crate::extract::sql::post_parse as engine::PostParse];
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

    fn reader_parsed(path: &str, source: &[u8]) -> Result<Option<Parsed>, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Php, path, Some(source))
                .ok_or("no PHP pack")?;
        Ok(super::extract(path, source, false, true, &pack.hooks))
    }

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = reader_parsed(path, source)? else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, source)?) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    /// One area each, and short: the mutation test costs the square of the length.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("empty.php", ""),
        ("text.php", "no code at all {{{ \"'\n"),
        (
            "namespace.php",
            "<?php\nnamespace App\\Store;\nuse App\\Row;\nuse \\A\\B as C, D;\nuse App\\{Base, Rows\\Row as R};\nuse function App\\helpers\\format;\nuse const App\\LIMIT;\nconst LIMIT = MAX, NEXT = Row::ID;\n",
        ),
        (
            "blocks.php",
            "<?php\nnamespace A { class B {} }\nnamespace { function c() { function d() {} } }\n",
        ),
        (
            "class.php",
            "<?php\n/** Rows. More. */\nfinal class Repo extends \\A\\Base implements B, C\\D {\n  use E, F { F::g insteadof E; h as protected i; E::j as k; }\n  const A = B, C = 'c';\n  public const ?Row D = self::A;\n  private ?Row $a = null, $b;\n  public static int|string $c = 1;\n  var $d;\n}\n",
        ),
        (
            "methods.php",
            "<?php\nabstract class A {\n  // Finds.\n  #[Route('/a', b: C::D)]\n  public function find(int $id, A|B|null $a = null, self &$b, C ...$c): ?Row { return $this->db->row($id); }\n  abstract protected function &e(\n    D $d\n  ): static;\n  private function __construct(private readonly Repo $f, protected ?G $g = new G(1)) {}\n}\n",
        ),
        (
            "hooks.php",
            "<?php\nclass A {\n  public private(set) Row $a { get => $this->b(...); final set(Row $c) { $this->a = f($c); } }\n  abstract public int $d { get; }\n}\n",
        ),
        (
            "kinds.php",
            "<?php\ninterface A extends B, C\\D { const E = 1; public function f(G $h): I; }\ntrait J { private static K $l; }\nenum M: string implements N { case O = 'o'; /** P. */ case P = self::Q; const Q = 'q'; public static function r(): self { return self::O; } }\n",
        ),
        (
            "nameless.php",
            "<?php\nclass A { function b() { return new class($c) extends B implements C { use D; private E $e; function __construct(private F $f) {} function g(H $h) {} }; } private I $i; }\n",
        ),
        (
            "closures.php",
            "<?php\n$a = function (Row $b) use ($c, &$d): ?E { return $b->f($c); };\n$g = static fn&(int $h): F => $h->i();\nf(fn() => new J, static function () {});\n#[K] fn() => 1;\n",
        ),
        (
            "calls.php",
            "<?php\nf($a, $b->c, ...$d);\n\\A\\g(h: $a, i: 1);\n$a->b($c)?->d()->e;\nA\\B::c(\"x\")::d($e);\n$f['g']['h']->i(j($k), );\n$l($a)($b);\n'm'($n);\n[$o, 'p']($q);\nstatic::r(...);\n$s->$t($u);\n$v::{$w}();\n(clone $x)->y();\n",
        ),
        (
            "new.php",
            "<?php\n$a = new Row($b);\n$c = new \\A\\Row and f();\n$d = new Row ?: 1;\n$e = $f = new self;\n$g->h = new $i->j($k);\n$l = (new Row)->m();\n$n = new Row()->o($p);\n$q = new ($r)($s);\n$t = clone new U;\n",
        ),
        (
            "constants.php",
            "<?php\n$a = [Row::class => A\\B::C, 'd' => \\E::F->g, self::H, $i::J];\n$k = Row::$l['m'];\n$n = $o instanceof Row && !$p instanceof $q->r;\n",
        ),
        (
            "lists.php",
            "<?php\n[$a, 'b' => [$c, , $d->e]] = f();\nlist(, $a[0]) = [$b, &$c, ...$d];\nforeach ($a->b() as $c => ['d' => $e, 'f' => [$g]]) h($c);\nforeach ($a as list('i' => list($i))): j($i); endforeach;\nforeach ($a as &$b);\n",
        ),
        (
            "operators.php",
            "<?php\n$a = !$b && $c = d() or $e;\n$f .= $g ? h($i) : ($j ?: -1.5) . 'k';\n$l ??= $m <=> 0x1F | $n ** 2;\n$o = &$p->q;\n++$r->s; $t[]--;\n$u = (int) $v->w() + @$x['y'];\nprint $z |> f(...);\n",
        ),
        (
            "match.php",
            "<?php\n$a = match (true) { $b, $c->d() => f($e), default => throw new G('h'), };\n",
        ),
        (
            "branches.php",
            "<?php\nif ($a) b(); elseif ($c) { d(); } else if ($e) f(); else g();\nif ($a): b(); elseif ($c): d(); else: e(); endif;\nswitch ($a) { case B::C: d(); break; case $e ? 1 : 2; default: f(); }\nswitch ($a): case 1: return; endswitch;\n",
        ),
        (
            "loops.php",
            "<?php\nfor ($i = 0, $j = f(); $i < $j; $i++) g($i);\nfor (;;): break 2; endfor;\nwhile (a($b)) { continue; }\nwhile ($c): endwhile;\ndo { d(); } while (e());\n",
        ),
        (
            "statements.php",
            "<?php\ndeclare(strict_types=1);\nfunction &a(B $b) { global $c; static $d = 1, $e; goto f; f: unset($c, $d->e); yield; yield $b => g(); yield from h(); }\ntry { i(); } catch (\\A\\B | C $e) { j($e); } catch (D) {} finally { k(); }\necho $a, l();\nexit(1);\n$a or exit(m());\n",
        ),
        (
            "strings.php",
            "<?php\n$a = \"b $c[0] $c[d] $c->d {$e->f(\"g{$h}\")} ${i} \\{$j}\" . 'k\\'l';\n$m = `ls {$n->o()}`;\n",
        ),
        (
            "heredoc.php",
            "<?php\nf(<<<A\n  b {$c->d($e)}\n  A1 $f\n  A, $g);\n$h = <<<'I'\n$j->k()\nI;\n",
        ),
        (
            "template.php",
            "<a <?= $b->c() ?>>\n<?php if ($d): ?>\n it's <?php e() ?>\n<?php else: ?><?php endif // f ?>\n<?php while (g()) { ?> h <?php } ?>\n",
        ),
        (
            "comments.php",
            "<?php\n// Trails nothing.\n# Of a.\nfunction a() {} // Of a as well.\nfunction b() {}\n/* Of c. */ function c() {}\n\n// Of none.\n\nfunction d() {}\n//! Of the file.\nfunction e() {}\n",
        ),
        (
            "tests/RowTest.php",
            "<?php\nclass RowTest extends TestCase {\n  public function testRow() { $this->db->query('select id from users'); }\n  #[Test] protected function row() {}\n}\n",
        ),
        (
            "environment.php",
            "<?php\n$a = getenv('APP_ENV');\n$b = env('APP_KEY', 1) ?? env('name');\n$c = $_SERVER['HOST'] . $_ENV['HOME'] . $d['NO'];\n$e = $f->env('NO');\n",
        ),
    ];

    const BAIL_FIXTURES: &[&str] = &[
        "<?php\nclass {\n",
        "<?php\n$x = 'open\n",
        "<?php\nf()\n",
        "<?php\n[$a, , $b];\n",
        "<?php\nf($a $b);\n",
        "<?php\n$a = $b? ->c;\n",
        "<?php\nif ($a): b(); }\n",
        "<?php\n$a = \"$b['c']\";\n",
        "<?php\nfunction a(static $b) {}\n",
        "<?php\n1 = $a;\n",
        "<?php\nclass A { $b; }\n",
        "<?php\n$ a = 1;\n",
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
        for source in BAIL_FIXTURES {
            if reader_parsed("a.php", source.as_bytes())?.is_some() {
                failures.push(format!("read, but no PHP: {source}"));
            }
        }
        if failures.is_empty() {
            return Ok(());
        }
        Err(failures.join("\n"))
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<>.,?:$&|\\#/*-!", check)
    }

    /// The facts of a file that the reader has to take.
    fn read(source: &str) -> Result<Parsed, String> {
        reader_parsed("a.php", source.as_bytes())?.ok_or_else(|| format!("given up: {source}"))
    }

    fn symbols(source: &str) -> Result<Vec<String>, String> {
        let parsed = read(source)?;
        let symbols = parsed.facts.symbols.iter();
        Ok(symbols.map(|symbol| symbol.name.to_string()).collect())
    }

    /// Name and qualifier of each reference of a kind.
    fn references(source: &str, kind: RefKind) -> Result<Vec<String>, String> {
        let parsed = read(source)?;
        let refs = parsed.facts.refs.iter();
        Ok(refs
            .filter(|reference| reference.kind == kind)
            .map(|reference| match reference.qualifier {
                Some(qualifier) => format!("{qualifier}.{}", reference.name),
                None => reference.name.to_string(),
            })
            .collect())
    }

    /// The grammar takes the last word of these names for a keyword.
    #[test]
    fn names_hold_any_word() -> Result<(), String> {
        let source = "<?php\nuse A\\String;\nA\\Match::a();\nnew \\B\\Null();\nList\\C::d();\nnew class extends E\\Print {};\n";
        assert_eq!(
            references(source, RefKind::Call)?,
            ["A\\Match.a", "Null", "List\\C.d"]
        );
        assert_eq!(references(source, RefKind::Inherit)?, ["Print"]);
        let parsed = read(source)?;
        let names: Vec<&str> = parsed.facts.imports[0]
            .names
            .iter()
            .map(|name| name.as_str())
            .collect();
        assert_eq!(names, ["String"]);
        Ok(())
    }

    /// Before PHP 7 and 8 these words were free.
    #[test]
    fn older_names_are_names() -> Result<(), String> {
        let source = "<?php\nclass Object {}\nclass Match { function a() { return $b{0}; } }\nfunction match($c, $d) {}\nmatch($c, $d);\n";
        assert_eq!(symbols(source)?, ["Object", "Match", "a", "match"]);
        assert_eq!(references(source, RefKind::Call)?, ["match"]);
        Ok(())
    }

    /// Types have no case, so `String` is no class; `new Self` creates the class around it.
    #[test]
    fn built_in_types_are_no_classes() -> Result<(), String> {
        let source =
            "<?php\nfunction a(String $b, ?INT $c, NULL|Row $d): SELF { return new Self; }\n";
        assert_eq!(references(source, RefKind::Type)?, ["Row"]);
        assert!(references(source, RefKind::Call)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_constant_names_no_method() -> Result<(), String> {
        let source = "<?php\n$a->{NAME}($b);\nA::{NAME}();\n";
        assert!(references(source, RefKind::Call)?.is_empty());
        assert_eq!(references(source, RefKind::Value)?, ["$b"]);
        Ok(())
    }

    /// `readonly` promotes a parameter without the help of `public`.
    #[test]
    fn promoted_parameters_are_fields() -> Result<(), String> {
        let source =
            "<?php\nclass A { function __construct(readonly B $b, final public C $c, D $d) {} }\n";
        let parsed = read(source)?;
        let fields = &parsed.facts.fields[0];
        assert_eq!(
            fields.names,
            ["b", "c"].map(|name| FieldName::Text(name.to_owned()))
        );
        assert_eq!(fields.types, ["B", "C"]);
        assert_eq!(parsed.facts.bindings.len(), 1);
        Ok(())
    }

    /// Facts behind forms that the grammar rejects.
    #[test]
    fn the_language_wins_over_the_grammar() -> Result<(), String> {
        for (source, calls) in [
            ("<?= a(), b() ?>\n", vec!["a", "b"]),
            ("<?xml version=\"1.0\"?>\n<?php a();\n", vec!["a"]),
            ("<?php exit(1) or a();\n", vec!["a", "exit"]),
            ("<?php yield fromCache();\n", vec!["fromCache"]),
            ("<?php yield\nfrom a();\n", vec!["a"]),
            ("<?php match (1) { default, => a() };\n", vec!["a"]),
            ("<?php clone -a();\n", vec!["a"]),
            ("<?php (void) a();\n", vec!["a"]),
            ("<?php a(new: b());\n", vec!["b", "a"]),
            ("<?php if (a()) ?> b\n<?php c();\n", vec!["a", "c"]),
            (
                "<?php switch (1) { case a() ?> <?php b(); }\n",
                vec!["a", "b"],
            ),
            ("<?php declare(ticks=1, encoding='a'); b();\n", vec!["b"]),
            ("<?php \"$b[class] {$c->d()}\";\n", vec!["$c.d"]),
            ("<?php a(); __halt_compiler(); b( '\n", vec!["a"]),
            ("<?php a(); // Why?", vec!["a"]),
            ("<?php #?\na();\n", vec!["a"]),
            ("<?php b<<<A\n{$b->c()}\nA;\n", vec!["$b.c"]),
        ] {
            let mut found = references(source, RefKind::Call)?;
            found.sort();
            let mut calls = calls;
            calls.sort_unstable();
            assert_eq!(found, calls, "{source}");
        }
        Ok(())
    }

    #[test]
    fn traits_yield_to_several_others() -> Result<(), String> {
        let source = "<?php\nclass A { use B, C, D { B::e insteadof C, \\D; e as final; } }\n";
        assert_eq!(references(source, RefKind::Implement)?, ["B", "C", "D"]);
        assert_eq!(references(source, RefKind::Type)?, ["B"]);
        Ok(())
    }

    /// The grammar takes the line break behind a `?` into the comment, which then reaches further.
    #[test]
    fn a_question_does_not_document_what_is_far_away() -> Result<(), String> {
        let parsed = read("<?php\n// Why?\n\nfunction a() {}\n// Why not?\nfunction b() {}\n")?;
        let docs: Vec<&str> = parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| &*symbol.doc)
            .collect();
        assert_eq!(docs, ["", "Why not?"]);
        Ok(())
    }

    /// `queries/php.scm` once took the value for the name, the environment only from single
    /// quotes, and gave the fields of a class without a name to the class around it.
    #[test]
    fn names_values_and_owners_are_told_apart() -> Result<(), String> {
        assert_eq!(symbols("<?php\nconst A = B;\n")?, ["A"]);
        let parsed = read("<?php\n$a = \\getenv(\"HOME\") . $_ENV[\"USER\"] . getenv(\"A$b\");\n")?;
        let names: Vec<&str> = parsed
            .facts
            .envs
            .iter()
            .map(|read| read.name.as_str())
            .collect();
        assert_eq!(names, ["HOME", "USER"]);
        let source = "<?php\nclass A { function b() { new class { public C $c; }; } }\n";
        assert!(read(source)?.facts.fields.is_empty());
        Ok(())
    }

    #[test]
    fn signatures_and_owners_are_whole() -> Result<(), String> {
        let parsed = read(
            "<?php\nclass A {\n  #[B]\n  public static function c(\n    int $d,\n  ): ?E {}\n}\n",
        )?;
        let method = &parsed.facts.symbols[1];
        assert_eq!(method.kind, Some(SymKind::Method));
        assert_eq!(method.owner, "A");
        assert_eq!(
            method.signature,
            "#[B] public static function c(int $d): ?E"
        );
        Ok(())
    }

    /// Nested code ends the reader before it ends the stack.
    #[test]
    fn deep_nesting_is_given_up() -> Result<(), String> {
        for (open, close) in [
            ("[", "]"),
            ("(", ")"),
            ("clone ", ""),
            ("{", "}"),
            ("!(", ")"),
        ] {
            let depth = 20_000;
            let value = format!("{}$a{};", open.repeat(depth), close.repeat(depth));
            assert!(reader_parsed("a.php", format!("<?php {value}\n").as_bytes())?.is_none());
        }
        Ok(())
    }

    /// The public PHP corpora of the evaluation: laravel.io and a smaller framework.
    fn corpus_php_files() -> Vec<PathBuf> {
        let snapshots = PathBuf::from(".cache/corpus-snapshots");
        let mut pending: Vec<PathBuf> = std::fs::read_dir(&snapshots)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("source/source"))
            .filter(|root| root.join("composer.json").is_file())
            .collect();
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            } else if path.extension().is_some_and(|extension| extension == "php") {
                files.push(path);
            }
        }
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_php_files();
        if files.is_empty() {
            return Err("no PHP corpus files under .cache/corpus-snapshots".to_owned());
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
        crate::extract::fast::support::probe("php", check);
    }
}
