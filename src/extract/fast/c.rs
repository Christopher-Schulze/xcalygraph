//! C and C++ reader: one recursive descent over `c_tokens` that states the facts of the tree-sitter
//! engine (`queries/c.scm`, `queries/cpp.scm`) without a syntax tree, or gives the file up to the
//! engine. `cpp` tells the languages apart; C++ adds to C and never takes away. So does `objc`, which
//! goes with either; what it adds stands in `objc`.
//!
//! No macro is expanded, so the reader follows how macros are written: a call without a semicolon
//! is a statement or the head of a loop, an unknown word in front of a type is an attribute.
//! Conditions follow `c_branches`. The grammar knows few of these forms and answers with an error
//! or, worse, with a function named like the macro; the reader notes them with `beyond_grammar`.
//!
//! Where words alone do not decide, the grammar's choice stands: `a * b;` declares, `a(b);` calls,
//! `(a)(b)` casts, `A a(b);` declares a function.

mod objc;

use super::c_branches::{self, Mark, Plan, Taken};
use super::c_tokens;
use super::lexer::{Tok, Token};
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY,
    NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use crate::extract::constant_reads::Role;
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};
use smallvec::SmallVec;
use std::ops::Range;

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

/// Nesting that the reader follows before it leaves the file to the engine.
const MAX_DEPTH: usize = 200;

/// Tokens that the reader goes back over, for each token of the file and at least: nested calls that
/// fit no reading at first would otherwise be read again on every level. The 1,236 C and C++ files
/// of eight public packages go back over 0.8 of their tokens at most.
const MOST_REREAD: usize = 16;
const LEAST_REREAD: usize = 1 << 16;

/// Conditions that a file may turn out to cut before the reader gives it up.
const MAX_RETREATS: usize = 32;

/// No bracket belongs to this one.
const ALONE: u32 = u32::MAX;

type Bail<T> = Result<T, ()>;

#[derive(Clone, Copy)]
struct Language {
    cpp: bool,
    objc: bool,
}

/// Extracts C facts without a syntax tree, or returns `None` (bail) for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    let language = Language {
        cpp: false,
        objc: false,
    };
    read(
        path,
        source,
        capture_identities,
        capture_sql,
        hooks,
        language,
    )
}

/// The same for C++, CUDA and Metal.
#[cfg(feature = "lang-cpp")]
pub fn extract_cpp(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    let read = |cpp| {
        let language = Language { cpp, objc: false };
        read(
            path,
            source,
            capture_identities,
            capture_sql,
            hooks,
            language,
        )
    };
    read(true).or_else(|| {
        // A word of C++ such as `template` can be a name in a header of C.
        let parsed = path.ends_with(".h").then(|| read(false)).flatten()?;
        super::beyond_grammar();
        Some(parsed)
    })
}

/// The same for Objective-C. Its grammar knows no C++, so a `.mm` file or a header is read as
/// Objective-C++ only where it is no Objective-C or names a type with a word of C++.
#[cfg(feature = "lang-objc")]
pub fn extract_objc(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    let read = |cpp| {
        let language = Language { cpp, objc: true };
        read(
            path,
            source,
            capture_identities,
            capture_sql,
            hooks,
            language,
        )
    };
    let plain = read(false);
    if path.ends_with(".m") {
        return plain;
    }
    // `class Row;` is a variable of the type `class` to C.
    let foreign = plain.as_ref().is_none_or(|parsed| {
        parsed.facts.bindings.iter().any(|binding| {
            matches!(
                &*binding.type_name,
                "class" | "namespace" | "typename" | "using"
            )
        })
    });
    if !foreign {
        return plain;
    }
    let parsed = read(true).or(plain)?;
    super::beyond_grammar();
    Some(parsed)
}

fn read(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
    language: Language,
) -> Option<Parsed> {
    let Language { cpp, objc } = language;
    if capture_identities {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    super::reader_starts();
    let read = c_tokens::read(source, cpp, objc);
    if read.beyond {
        super::beyond_grammar();
    }
    let mut line_starts: Vec<usize> = vec![0];
    line_starts.extend(memchr::memchr_iter(b'\n', source).map(|at| at + 1));
    let mut skim = Skim {
        text,
        path,
        hooks,
        cpp,
        objc,
        toks: read.tokens,
        plan: Plan {
            conditions: Vec::new(),
            events: Vec::new(),
            dropped: Vec::new(),
        },
        sig: Vec::new(),
        class: Vec::new(),
        match_of: Vec::new(),
        events: Vec::new(),
        lines: Vec::new(),
        line_starts,
        pos: 0,
        far: 0,
        reread: 0,
        depth: 0,
        angle: false,
        constraint: false,
        owner: None,
        local: false,
        current: None,
        strange: 0,
        misreads: Vec::new(),
        doubtful: None,
        templates: FastMap::default(),
        no_template: FastSet::default(),
        defs: Vec::new(),
        emitted: Vec::new(),
        deep: None,
        bindings: Vec::new(),
        returns: Vec::new(),
        fields: Vec::new(),
        envs: Vec::new(),
        roles: Vec::new(),
        within: Within::Value,
        written: Written::default(),
    };
    if skim.file().is_err() {
        super::given_up(skim.tok(skim.far).start);
        return None;
    }
    let total = skim.defs.len()
        + skim.emitted.len()
        + skim.bindings.len()
        + skim.returns.len()
        + skim.fields.len()
        + skim.envs.len();
    if total > MAX_MATCHES {
        return None;
    }
    #[cfg(feature = "lang-objc")]
    let mut roles = std::mem::take(&mut skim.roles);
    #[cfg(feature = "lang-objc")]
    roles.append(&mut skim.written.roles);
    let mut parsed = skim.assemble();
    #[cfg(feature = "lang-objc")]
    if objc {
        objc::read_constants(text, roles, &mut parsed);
    }
    if capture_sql {
        crate::extract::sql::embedded_outside(text, read.comments, &mut parsed.facts);
    }
    Some(parsed)
}

/// What a token is, as far as words alone tell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    /// A name of the program, a macro included.
    Name,
    /// `int`: the types that the grammar has a word for.
    Primitive,
    /// `unsigned`
    Size,
    Storage,
    Qualifier,
    /// `__stdcall`
    Convention,
    /// `__attribute__`
    Attribute,
    Declspec,
    Asm,
    /// `struct`, `class`, `enum`
    Tag,
    /// Opens a statement.
    Statement,
    /// `true`, `NULL`
    Literal,
    /// `and`
    Operator,
    /// Any other keyword.
    Key,
    /// `@interface`
    Object,
    Number,
    Text,
    Character,
    Sign,
    /// Broken text, or behind the last token.
    Bad,
}

fn class_of(word: &str, cpp: bool, objc: bool) -> Class {
    match word {
        "bool" | "char" | "int" | "float" | "double" | "void" | "size_t" | "ssize_t"
        | "ptrdiff_t" | "intptr_t" | "uintptr_t" | "charptr_t" | "nullptr_t" | "max_align_t"
        | "int8_t" | "int16_t" | "int32_t" | "int64_t" | "uint8_t" | "uint16_t" | "uint32_t"
        | "uint64_t" | "char8_t" | "char16_t" | "char32_t" | "char64_t" => Class::Primitive,
        "signed" | "unsigned" | "long" | "short" | "__signed__" | "__signed" => Class::Size,
        "extern" | "static" | "register" | "inline" | "__inline" | "__inline__"
        | "__forceinline" | "thread_local" | "__thread" | "_Thread_local" => Class::Storage,
        "auto" if !cpp => Class::Storage,
        "const" | "constexpr" | "volatile" | "restrict" | "__restrict__" | "__restrict"
        | "__extension__" | "_Atomic" | "_Noreturn" | "noreturn" | "_Nonnull" | "_Nullable"
        | "_Null_unspecified" | "__const" | "__const__" | "__volatile" | "__volatile__"
        | "_Complex" | "__complex__" | "__unaligned" | "_unaligned" | "__uptr" | "__sptr" => {
            Class::Qualifier
        }
        "mutable" | "constinit" | "consteval" if cpp => Class::Qualifier,
        "__cdecl" | "__clrcall" | "__stdcall" | "__fastcall" | "__thiscall" | "__vectorcall" => {
            Class::Convention
        }
        "__attribute__" | "__attribute" => Class::Attribute,
        "__declspec" => Class::Declspec,
        "asm" | "__asm__" | "__asm" => Class::Asm,
        "struct" | "union" | "enum" => Class::Tag,
        "class" if cpp => Class::Tag,
        "if" | "else" | "while" | "do" | "for" | "switch" | "case" | "default" | "return"
        | "break" | "continue" | "goto" | "__try" | "__except" | "__finally" | "__leave" => {
            Class::Statement
        }
        "try" | "catch" | "throw" | "co_return" | "co_yield" if cpp => Class::Statement,
        "true" | "TRUE" | "false" | "FALSE" | "NULL" | "nullptr" => Class::Literal,
        "and" | "or" | "xor" | "bitand" | "bitor" | "not_eq" | "and_eq" | "or_eq" | "xor_eq"
            if cpp =>
        {
            Class::Operator
        }
        "typedef" | "sizeof" | "alignof" | "_Alignof" | "__alignof__" | "__alignof"
        | "_alignof" | "alignas" | "_Alignas" | "offsetof" | "_Generic" => Class::Key,
        "auto" | "co_await" | "concept" | "decltype" | "delete" | "explicit" | "friend"
        | "namespace" | "new" | "noexcept" | "not" | "compl" | "operator" | "private"
        | "protected" | "public" | "requires" | "static_assert" | "template" | "this"
        | "typename" | "using" | "virtual"
            if cpp =>
        {
            Class::Key
        }
        _ if objc => objc::added_class(word),
        _ => Class::Name,
    }
}

/// `MEM_STATIC`, `_unused_`: written like a macro.
fn is_macro_like(word: &str) -> bool {
    // `$DESCRIPTOR` of VMS
    let word = word.trim_start_matches('$');
    word.starts_with('_')
        || word.len() > 2
            && word
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        || word
            .split_once('_')
            .is_some_and(|(first, _)| first.len() > 2 && is_macro_like(first))
}

/// `absl_nonnull`, `_Nullable`: annotations of pointers that many projects define for themselves.
fn is_nullability(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    ["nonnull", "nullable", "nullability"]
        .iter()
        .any(|part| word.contains(part))
}

/// Words that stand for the type of their argument.
fn is_typeof(word: &str) -> bool {
    matches!(
        word,
        "typeof" | "__typeof__" | "__typeof" | "typeof_unqual" | "__typeof_unqual__" | "_BitInt"
    )
}

struct RawDef {
    start: usize,
    end: usize,
    name: String,
    owner: String,
    kind: SymKind,
    name_byte: usize,
    /// Where the body starts.
    body: Option<usize>,
    doc: String,
    /// The selector of a method.
    identity: Option<String>,
}

struct RawRef {
    kind: RefKind,
    name: Name,
    qualifier: Option<Name>,
    byte: usize,
    line: u32,
    arity: u8,
    /// The selector of a message.
    identity: Option<String>,
}

struct RawBinding {
    position: usize,
    line: u32,
    name: String,
    type_name: String,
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

/// The facts of preprocessor lines. They do not depend on what is read around them.
#[derive(Default)]
struct Written {
    beyond: bool,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    imports: Vec<Import>,
    roles: Vec<(Token, Role)>,
}

/// Where a line of a condition stands among the tokens that are read.
struct Turn {
    at: usize,
    condition: usize,
    mark: Mark,
    /// Where the condition closes.
    until: usize,
    /// An item began here, so the grammar takes it.
    placed: bool,
}

/// A condition that is open around an item.
#[derive(Clone, Copy)]
struct Around {
    condition: usize,
    until: usize,
}

type Conditions = SmallVec<[Around; 4]>;

/// Where a value stands in a message: a word behind it may belong to the selector.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Within {
    /// In no message, or in brackets inside of one.
    Value,
    Receiver,
    Argument,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    cpp: bool,
    objc: bool,
    toks: Vec<Token>,
    plan: Plan,
    /// The tokens that are read: all but comments, preprocessor lines and dropped branches.
    sig: Vec<u32>,
    class: Vec<Class>,
    match_of: Vec<u32>,
    events: Vec<Turn>,
    /// The other preprocessor lines by the token behind them, and whether an item began there.
    lines: Vec<(usize, bool)>,
    line_starts: Vec<usize>,
    /// The token that is read next, as an index into `sig`.
    pos: usize,
    /// The last token that any attempt reached.
    far: usize,
    /// Tokens that were given back so far.
    reread: usize,
    depth: usize,
    /// `>` closes template arguments here.
    angle: bool,
    /// A brace opens a body here and no value.
    constraint: bool,
    /// The class whose members are read.
    owner: Option<usize>,
    /// Inside of a function body.
    local: bool,
    /// Result type of the function that is read, for `return row;`.
    current: Option<(String, Option<String>)>,
    /// The last `(name)` in front of a sign that could be a cast as well.
    doubtful: Option<usize>,
    /// Where the template starts whose declaration starts at a token.
    templates: FastMap<usize, usize>,
    /// Signs `<` that open no template arguments.
    no_template: FastSet<usize>,
    defs: Vec<RawDef>,
    /// References in reading order; `fold` keeps the best one of each place.
    emitted: Vec<RawRef>,
    /// The last name behind two or more scopes, `std::chrono::now`: its scopes, the name and the
    /// token behind it. Only a call of it is a reference.
    deep: Option<[usize; 4]>,
    bindings: Vec<RawBinding>,
    returns: Vec<(usize, String)>,
    fields: Vec<RawField>,
    envs: Vec<RawEnv>,
    /// What the names of Objective-C do, for the reads of constants; the last note of a name counts.
    roles: Vec<(Token, Role)>,
    within: Within,
    written: Written,
    /// Forms so far that the language or its macros allow and the grammar rejects.
    strange: usize,
    /// Places of references that the grammar loses or takes for something else.
    misreads: Vec<usize>,
}

/// Everything after an attempt that did not fit is taken back.
#[derive(Clone, Copy)]
struct Before {
    pos: usize,
    depth: usize,
    angle: bool,
    constraint: bool,
    owner: Option<usize>,
    defs: usize,
    emitted: usize,
    bindings: usize,
    returns: usize,
    fields: usize,
    envs: usize,
    roles: usize,
    within: Within,
    local: bool,
    strange: usize,
    misreads: usize,
}

/// What stands around an item, as far as variables are declared there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Directly in the file, in `#ifdef` outside of functions, or in a namespace.
    Listed,
    /// In the file, in a branch that declares no variables for the query.
    File,
    Block,
}

/// What a type is, as far as the query tells types apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Base {
    /// `Row`
    Plain(usize),
    /// `ns::Row` with the tokens of `ns`.
    Scoped(usize, usize, usize),
    /// `::Row`
    Global(usize),
    /// `struct Row`
    Struct(usize),
    /// `id<Row>` with its first protocol.
    Conforms(usize),
    /// `typeof(row)` with the tokens of its operand.
    Typeof(usize, usize),
    /// `auto`, `decltype(auto)`
    Auto,
    /// `int`, `struct Row`, `typename T::Row`: no value is written like this.
    Certain,
    /// `Box<Row>`, `a::b::Row`
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Typed {
    start: usize,
    /// Behind the last token.
    end: usize,
    base: Base,
    /// It cannot be read as a value.
    certain: bool,
}

/// The words in front of a declarator.
struct Specs {
    start: usize,
    typed: Option<Typed>,
    is_static: bool,
    /// `const` behind `static`.
    constant: bool,
    /// Which words the grammar does not take in front of a declaration without a body.
    convention: bool,
}

/// One layer around the name of a declarator, the outermost first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wrap {
    Pointer,
    /// The sign `^` of Objective-C.
    Block,
    Reference,
    /// `plain`: the parameters are bare words, which could be arguments as well. `first`: the
    /// type of the first one.
    Function {
        plain: bool,
        first: Option<usize>,
    },
    Array,
    Parenthesis,
    Attribute,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Core {
    /// Without a name: `int *`.
    Nothing,
    Name(usize),
    /// `Type::name`
    Path(Path),
    /// `[a, b]`, a word of the language in a typedef, `(Row::*f)`
    Other,
}

struct Declarator {
    wraps: SmallVec<[Wrap; 4]>,
    core: Core,
    /// `T... rest`
    pack: bool,
}

/// What a declarator names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Named {
    Nothing,
    Function,
    Value,
    /// A value that is called: `int (*run)(int)`.
    Callable,
}

impl Declarator {
    /// The layer next to the name decides: `int (*run)(int)` is a pointer. A name in brackets only
    /// calls a macro as often as it declares.
    fn named(&self) -> Named {
        let mut layers = self.wraps.iter().filter(|wrap| **wrap != Wrap::Attribute);
        if layers.clone().next() == Some(&Wrap::Parenthesis) || self.core == Core::Nothing {
            return Named::Nothing;
        }
        let function = |wrap: &Wrap| matches!(wrap, Wrap::Function { .. });
        let calls = self
            .wraps
            .iter()
            .any(|wrap| function(wrap) || *wrap == Wrap::Block);
        match layers.rfind(|wrap| **wrap != Wrap::Parenthesis) {
            Some(nearest) if function(nearest) => Named::Function,
            _ if calls => Named::Callable,
            _ => Named::Value,
        }
    }

    /// The token of the name of a value.
    fn value(&self) -> Option<usize> {
        match self.core {
            Core::Name(name) if matches!(self.named(), Named::Value | Named::Callable) => {
                Some(name)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Name,
    /// `name<..>`
    Template,
    Destructor,
    Operator,
    /// `operator bool`, up to its parameters.
    Cast,
}

/// `a::b<c>::name`
#[derive(Clone, Copy, PartialEq, Eq)]
struct Path {
    start: usize,
    /// Behind the last token.
    end: usize,
    /// Separators `::`, a leading one included.
    levels: u32,
    /// Tokens of the last scope.
    scope: Option<(usize, usize)>,
    /// The last scope is a single word.
    named: bool,
    last: Last,
    /// The token of the last name.
    name: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plain,
    Field,
    Typedef,
    Parameter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Init {
    Nothing,
    Value(Shape),
    /// `(a, b)`
    Arguments,
    /// `{a, b}`
    List,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Name(usize),
    /// `scope::name` with the tokens of the scope.
    Scoped(usize, usize, usize),
    /// `name<..>`
    Template(usize),
    TemplateScoped(usize, usize, usize),
    /// `&name`, `*name`
    Address(usize),
    AddressScoped(usize, usize, usize),
    /// `*` or `&` in front of anything else.
    Pointer,
    /// `object.name` with the tokens of the object.
    Field(usize, usize, usize),
    /// Another member: `a.b<c>`.
    Member,
    Index,
    /// `name(..)`
    Call(usize),
    /// `new Row(..)` with the tokens of the type.
    New(usize, usize),
    /// `"text"`
    Text,
    /// `a + b`
    Binary,
    /// `a = b`
    Assigned,
    /// `(a)`, `a.b()`: more that can be assigned to.
    Place,
    /// `1`, `!a`: nothing that can be assigned to.
    Fixed,
    Other,
}

/// Where a value stands. Each place counts other shapes as reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Argument,
    /// A list in braces, or the value of a designator in it.
    Element,
    Assigned,
    /// `return`, `case`, an initializer, an operand, a branch of `?:`.
    Bare,
}

/// Tokens.
impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Token {
        match self.sig.get(index) {
            Some(&full) => self.toks[full as usize],
            None => Token {
                kind: Tok::Punct,
                start: self.text.len() as u32,
                end: self.text.len() as u32,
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

    fn class(&self, index: usize) -> Class {
        self.class.get(index).copied().unwrap_or(Class::Bad)
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index).start as usize
    }

    /// Behind the last byte of the token in front of `index`.
    fn end_before(&self, index: usize) -> usize {
        index
            .checked_sub(1)
            .map_or(0, |last| self.tok(last).end as usize)
    }

    /// The source of the tokens from `from` to in front of `to`.
    fn slice(&self, from: usize, to: usize) -> &'a str {
        self.text
            .get(self.byte_of(from)..self.end_before(to))
            .unwrap_or_default()
    }

    fn at_end(&self) -> bool {
        self.pos >= self.sig.len()
    }

    fn is_name(&self, index: usize) -> bool {
        self.class(index) == Class::Name
    }

    /// A name behind `::`: `std::size_t` is one, though the grammar has a word for `size_t`.
    fn is_part(&self, index: usize) -> bool {
        self.is_name(index)
            || self.class(index) == Class::Primitive && self.txt(index).ends_with("_t")
    }

    fn sign(&self, index: usize, sign: &str) -> bool {
        self.class(index) == Class::Sign && self.txt(index) == sign
    }

    fn at(&self, sign: &str) -> bool {
        self.sign(self.pos, sign)
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.tok(index).kind == Tok::Word && self.txt(index) == word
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

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// The token stands right behind the one in front of it.
    fn glued(&self, index: usize) -> bool {
        self.byte_of(index) == self.end_before(index)
    }

    /// The token starts a later line than the one in front of it ends.
    fn on_new_line(&self, index: usize) -> bool {
        let (from, to) = (self.end_before(index), self.byte_of(index));
        self.text
            .as_bytes()
            .get(from..to)
            .is_some_and(|gap| memchr::memchr(b'\n', gap).is_some())
    }

    fn matching(&self, index: usize) -> Bail<usize> {
        match self.match_of.get(index) {
            Some(&matching) if matching != ALONE => Ok(matching as usize),
            _ => Err(()),
        }
    }

    /// `[[` of an attribute at `index`.
    fn opens_attribute(&self, index: usize) -> bool {
        let opens = self.sign(index, "[") && self.sign(index + 1, "[") && self.glued(index + 1);
        if !(opens && self.objc) {
            return opens;
        }
        // `[[row next] name]`
        let inner = self.matching(index + 1);
        inner.is_ok_and(|inner| self.matching(index) == Ok(inner + 1))
    }

    fn mark(&self) -> Before {
        Before {
            pos: self.pos,
            depth: self.depth,
            angle: self.angle,
            constraint: self.constraint,
            owner: self.owner,
            defs: self.defs.len(),
            emitted: self.emitted.len(),
            bindings: self.bindings.len(),
            returns: self.returns.len(),
            fields: self.fields.len(),
            envs: self.envs.len(),
            roles: self.roles.len(),
            within: self.within,
            local: self.local,
            strange: self.strange,
            misreads: self.misreads.len(),
        }
    }

    fn back(&mut self, before: &Before) {
        self.far = self.far.max(self.pos);
        self.reread += self.pos.saturating_sub(before.pos);
        self.pos = before.pos;
        self.depth = before.depth;
        self.angle = before.angle;
        self.constraint = before.constraint;
        self.owner = before.owner;
        self.defs.truncate(before.defs);
        self.emitted.truncate(before.emitted);
        self.bindings.truncate(before.bindings);
        self.returns.truncate(before.returns);
        self.fields.truncate(before.fields);
        self.envs.truncate(before.envs);
        self.roles.truncate(before.roles);
        self.within = before.within;
        self.local = before.local;
        self.strange = before.strange;
        self.misreads.truncate(before.misreads);
    }

    /// Whether the file was read over too often; every try fails from then on, so that the reader
    /// gives the file up at once.
    fn is_spent(&self) -> bool {
        self.reread > LEAST_REREAD.max(self.toks.len() * MOST_REREAD)
    }

    /// `read`, or nothing at all when it does not fit.
    fn attempt<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Option<T> {
        if self.is_spent() {
            return None;
        }
        let before = self.mark();
        let found = read(self).ok();
        if found.is_none() {
            self.back(&before);
        }
        found
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        if self.depth >= MAX_DEPTH || self.is_spent() {
            return Err(());
        }
        self.depth += 1;
        let result = read(self);
        self.depth -= 1;
        result
    }

    /// Reads inside brackets, where `>` compares again.
    fn enclosed<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        let (angle, constraint) = (self.angle, self.constraint);
        (self.angle, self.constraint) = (false, false);
        let within = std::mem::replace(&mut self.within, Within::Value);
        let result = self.deeper(read);
        (self.angle, self.constraint) = (angle, constraint);
        self.within = within;
        result
    }

    fn emit(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
        let token = self.tok(index);
        self.emitted.push(RawRef {
            kind,
            name: self.txt(index).into(),
            qualifier: qualifier.map(Into::into),
            byte: token.start as usize,
            line: token.line,
            arity,
            identity: None,
        });
    }

    fn type_of(&mut self, index: usize) {
        self.emit(RefKind::Type, index, None, NO_ARITY);
    }

    fn value_of(&mut self, index: usize) {
        self.emit(RefKind::Value, index, None, NO_ARITY);
    }

    fn qualifier(&self, from: usize, to: usize) -> Option<String> {
        Some(facts::clip_space(
            self.slice(from, to),
            facts::QUALIFIER_TEXT_BUDGET,
        ))
    }

    /// The grammar reads these tokens in another way, so a test does not compare their references.
    fn misread(&mut self, from: usize, to: usize) {
        for index in from..to {
            if self.tok(index).kind == Tok::Word {
                self.misreads.push(self.byte_of(index));
            }
        }
    }

    /// Notes a form that the grammar rejects.
    fn beyond(&mut self) {
        self.strange += 1;
    }
}

/// Preprocessor lines and branches.
impl<'a> Skim<'a> {
    /// Chooses the branches and prepares the tokens that are read.
    fn prepare(&mut self, forced: &FastMap<usize, Taken>, skipped: &[Range<usize>]) -> Bail<()> {
        self.plan = c_branches::plan(self.text, &self.toks, forced, skipped, self.cpp, self.objc)
            .ok_or(())?;
        self.sig.clear();
        self.class.clear();
        self.events.clear();
        self.lines.clear();
        self.no_template.clear();
        self.written = Written::default();
        self.sig.reserve(self.toks.len());
        self.class.reserve(self.toks.len());
        let mut dropped = 0;
        let mut event = 0;
        for index in 0..self.toks.len() {
            let token = self.toks[index];
            while self
                .plan
                .dropped
                .get(dropped)
                .is_some_and(|range| range.end <= index)
            {
                dropped += 1;
            }
            if self
                .plan
                .dropped
                .get(dropped)
                .is_some_and(|range| range.start <= index)
            {
                continue;
            }
            let class = match token.kind {
                Tok::LineComment => continue,
                Tok::BlockComment if !token.bad => continue,
                Tok::Regex => {
                    if let Some(found) = self
                        .plan
                        .events
                        .get(event)
                        .filter(|found| found.token == index)
                    {
                        self.events.push(Turn {
                            at: self.sig.len(),
                            condition: found.condition,
                            mark: found.mark,
                            until: usize::MAX,
                            placed: false,
                        });
                        event += 1;
                    }
                    self.line(index)?;
                    continue;
                }
                _ if token.bad => Class::Bad,
                Tok::Word => class_of(
                    self.text
                        .get(token.start as usize..token.end as usize)
                        .unwrap_or_default(),
                    self.cpp,
                    self.objc,
                ),
                Tok::Number => Class::Number,
                Tok::Str | Tok::RawStr => Class::Text,
                Tok::Rune => Class::Character,
                _ => Class::Sign,
            };
            self.sig.push(index as u32);
            self.class.push(class);
        }
        let mut closes: FastMap<usize, usize> = FastMap::default();
        for event in self.events.iter_mut().rev() {
            if event.mark == Mark::Closes {
                closes.insert(event.condition, event.at);
            }
            event.until = closes.get(&event.condition).copied().unwrap_or(event.at);
        }
        self.pair();
        Ok(())
    }

    /// Finds the partner of every bracket. A brace also ends what is still open inside of it.
    fn pair(&mut self) {
        self.match_of = vec![ALONE; self.sig.len()];
        let bytes = self.text.as_bytes();
        let mut stack: Vec<(usize, u8)> = Vec::new();
        for index in 0..self.sig.len() {
            if self.class[index] != Class::Sign {
                continue;
            }
            let sign = bytes[self.byte_of(index)];
            let opener = match sign {
                b'(' | b'[' | b'{' => {
                    stack.push((index, sign));
                    continue;
                }
                b')' => b'(',
                b']' => b'[',
                b'}' => b'{',
                _ => continue,
            };
            if sign == b'}'
                && let Some(brace) = stack.iter().rposition(|&(_, sign)| sign == b'{')
            {
                stack.truncate(brace + 1);
            }
            if let Some(&(open, _)) = stack.last().filter(|&&(_, sign)| sign == opener) {
                stack.pop();
                self.match_of[open] = index as u32;
                self.match_of[index] = open as u32;
            }
        }
    }

    /// The facts of one preprocessor line.
    fn line(&mut self, index: usize) -> Bail<()> {
        let token = self.toks[index];
        let start = token.start as usize;
        let line = self.text.get(start..token.end as usize).unwrap_or_default();
        let (word, rest) = c_branches::directive(line);
        let offset = token.end as usize - rest.len();
        // What stands between the last sign of the line and its line break.
        let end = self.line_end(token.end as usize);
        let gap = &self.text[token.end as usize..end.unwrap_or(self.text.len())];
        let ended = end.is_some();
        let blank = !gap.trim_end_matches('\r').is_empty();
        match word {
            "if" | "elif" => {
                let asked = c_branches::expression(rest, offset, self.cpp).ok_or(())?;
                if asked.beyond {
                    self.written.beyond = true;
                }
                for used in asked.uses {
                    let arity = used
                        .arguments
                        .map(|count| u8::try_from(count).unwrap_or(NO_ARITY - 1));
                    self.written.refs.push(RawRef {
                        kind: if arity.is_some() {
                            RefKind::Call
                        } else {
                            RefKind::Value
                        },
                        name: Name::new(&self.text[used.bytes.clone()]),
                        qualifier: None,
                        line: self.line_at(used.bytes.start),
                        byte: used.bytes.start,
                        arity: arity.unwrap_or(NO_ARITY),
                        identity: None,
                    });
                }
                if self.objc {
                    self.condition_roles(rest, offset);
                }
                return Ok(());
            }
            "ifdef" | "ifndef" | "elifdef" | "elifndef" | "else" | "endif" => {
                let rest = without_comments(rest);
                let mut words = rest.split_whitespace();
                if word.ends_with("def") {
                    let name = words.next().ok_or(())?;
                    if !name.bytes().all(c_tokens::is_word_byte) {
                        return Err(());
                    }
                }
                // `#endif NAME` was usual before comments were.
                if words.next().is_some() {
                    self.written.beyond = true;
                }
                return Ok(());
            }
            _ => {}
        }
        self.lines.push((self.sig.len(), false));
        // The grammar needs the line break right behind the last sign of these lines.
        if !ended {
            self.written.beyond = true;
        }
        match word {
            "include" | "import" | "include_next" | "embed" => {
                let written = rest.trim_start();
                let path = match written.as_bytes().first() {
                    Some(b'"') => written[1..].find('"').map(|end| end + 2),
                    Some(b'<') => written.find('>').map(|end| end + 1),
                    Some(&first) if !c_tokens::is_word_byte(first) => None,
                    _ => {
                        // `#include ROW_HEADER`, `#include HEADER(row)`
                        let length = written
                            .bytes()
                            .position(|byte| !c_tokens::is_word_byte(byte))
                            .unwrap_or(written.len());
                        let behind = written[length..].trim_start();
                        let arguments = if behind.starts_with('(') {
                            behind.rfind(')').map_or(0, |close| close + 1)
                        } else {
                            0
                        };
                        let known = arguments > 0 || !behind.starts_with(['.', '/', '<', '"']);
                        let gap = written.len() - length - behind.len();
                        (length > 0 && known).then_some(if arguments > 0 {
                            length + gap + arguments
                        } else {
                            length
                        })
                    }
                };
                let path = path.and_then(|end| written.get(..end)).ok_or(())?;
                let tail = without_comments(&written[path.len()..]);
                if blank || !tail.trim().is_empty() {
                    self.written.beyond = true;
                }
                if (word == "include" || word == "import" && self.objc)
                    && let ImportExpansion::Text(expand) = self.hooks.expand_import
                {
                    let imports = expand(path, token.line, false);
                    self.written.imports.extend(imports);
                }
            }
            "define" => self.define(index, rest, offset, blank)?,
            // `#  // why` is a line without a directive.
            "" if without_comments(rest).trim().is_empty() => self.written.beyond = true,
            "" => return Err(()),
            "undef" | "pragma" | "error" | "warning" | "line" | "ident" | "sccs" | "assert"
            | "unassert" => {
                self.written.beyond |= blank && rest.trim().is_empty();
            }
            // `# 12 "row.c"` of a preprocessor
            _ if word.bytes().all(|byte| byte.is_ascii_digit()) => {}
            _ => return Err(()),
        }
        Ok(())
    }

    /// The line break behind `from` that no backslash hides.
    fn line_end(&self, from: usize) -> Option<usize> {
        let mut at = from;
        loop {
            at += self.text[at..].find('\n')?;
            if !self.text[..at].trim_end_matches('\r').ends_with('\\') {
                return Some(at);
            }
            at += 1;
        }
    }

    fn define(&mut self, index: usize, rest: &str, offset: usize, blank: bool) -> Bail<()> {
        let token = self.toks[index];
        let written = rest.trim_start_matches([' ', '\t', '\\', '\r', '\n']);
        let length = written
            .bytes()
            .position(|byte| byte.is_ascii() && !c_tokens::is_word_byte(byte))
            .unwrap_or(written.len());
        let name = &written[..length];
        if name.is_empty() || name.starts_with(|first: char| first.is_ascii_digit()) {
            return Err(());
        }
        let mut value = &written[length..];
        if let Some(parameters) = value.strip_prefix('(') {
            let (parameters, behind) = parameters.split_once(')').ok_or(())?;
            value = behind;
            let parameters = without_comments(parameters);
            if parameters.contains(',')
                && parameters
                    .split(',')
                    .any(|parameter| parameter.trim().is_empty())
            {
                return Err(());
            }
            let known = parameters.split(',').all(|parameter| {
                let parameter = parameter.trim();
                parameter == "..." || parameter.bytes().all(c_tokens::is_word_byte)
            });
            // `args...` of GNU
            if !known {
                self.written.beyond = true;
            }
        }
        let bare = without_comments(value);
        let comment = value.trim_end().ends_with("*/");
        // Blanks behind an empty macro let the grammar take the next line for its value.
        if blank && (bare.trim().is_empty() || comment) {
            self.written.beyond = true;
        }
        // The grammar pairs a slash with the byte behind it, the line break included.
        let slashes = value.len() - value.trim_end_matches('/').len();
        if slashes % 2 == 1 && !comment {
            self.written.beyond = true;
        }
        let inner = value.find("*/").is_some_and(|at| {
            !value[at + 2..]
                .trim_matches([' ', '\t', '\\', '\r', '\n'])
                .is_empty()
        });
        if inner || bare.contains(['"', '\'']) && value.contains("/*") {
            self.written.beyond = true;
        }
        let end = self
            .line_end(token.end as usize)
            .map_or(self.text.len(), |at| at + 1);
        self.written.defs.push(RawDef {
            start: token.start as usize,
            end,
            name: name.to_owned(),
            owner: String::new(),
            kind: SymKind::Macro,
            name_byte: offset + (rest.len() - written.len()),
            body: None,
            doc: self.doc_above(index, false),
            identity: None,
        });
        Ok(())
    }

    /// Follows the lines of conditions in front of the item that starts here. `open` holds the
    /// conditions that were opened among these items. True when there was such a line.
    fn turns(&mut self, open: &mut Conditions) -> bool {
        let mut turned = false;
        // A condition that closed inside of an item: `#ifdef A extern "C" { #endif`.
        open.retain(|around| around.until >= self.pos);
        let from = self.events.partition_point(|event| event.at < self.pos);
        for event in &mut self.events[from..] {
            if event.at != self.pos {
                break;
            }
            event.placed = true;
            turned = true;
            match event.mark {
                Mark::Opens => open.push(Around {
                    condition: event.condition,
                    until: event.until,
                }),
                Mark::Turns | Mark::Closes => {
                    let current = open
                        .last()
                        .is_some_and(|around| around.condition == event.condition);
                    if !current {
                        // The other end stands inside of an item.
                        event.placed = false;
                        continue;
                    }
                    if event.mark == Mark::Closes {
                        open.pop();
                    }
                }
            }
        }
        let from = self.lines.partition_point(|&(at, _)| at < self.pos);
        for line in &mut self.lines[from..] {
            if line.0 != self.pos {
                break;
            }
            line.1 = true;
        }
        turned
    }

    fn file(&mut self) -> Bail<()> {
        let mut forced: FastMap<usize, Taken> = FastMap::default();
        let mut skipped: Vec<Range<usize>> = Vec::new();
        self.prepare(&forced, &skipped)?;
        let mut open = Conditions::new();
        // The last choice that was tried, with what it replaced and how far the reader came.
        let mut tried: Option<(usize, Option<Taken>, usize)> = None;
        let mut hopeless: FastSet<usize> = FastSet::default();
        let mut retreats = 0;
        loop {
            let (before, around) = (self.mark(), open.clone());
            self.turns(&mut open);
            if self.at_end() {
                break;
            }
            self.far = self.pos;
            if self.item(Place::Listed).is_ok() && !self.is_spent() {
                (tried, retreats) = (None, 0);
                continue;
            }
            if self.is_spent() {
                return Err(());
            }
            // Some condition in this item cuts more than it seemed to.
            self.far = self.far.max(self.pos);
            let far = self.full(self.far);
            let first = self.full(before.pos);
            retreats += 1;
            if retreats > MAX_RETREATS {
                return Err(());
            }
            let mut next = None;
            if let Some((condition, previous, reached)) = tried.take()
                && far <= reached
            {
                // That did not help: another branch, or the condition as it was.
                next = self.other_branch(before.pos, condition);
                if next.is_some() {
                    tried = Some((condition, previous, reached));
                } else {
                    hopeless.insert(condition);
                    match previous {
                        Some(previous) => forced.insert(condition, previous),
                        None => forced.remove(&condition),
                    };
                }
            }
            if next.is_none() {
                next = self.retreat(before.pos, first, far, &hopeless);
            }
            if let Some((condition, taken)) = next {
                let previous = forced.insert(condition, taken);
                if tried.is_none() {
                    tried = Some((condition, previous, far));
                }
            } else {
                // The rest of the branch that the item stands in is left out. A condition with one
                // branch is a guard around the file more often than not.
                let around = open.last().map(|around| around.condition).ok_or(())?;
                let condition = &self.plan.conditions[around];
                if condition.branches < 2 && !condition.dead {
                    return Err(());
                }
                let end = self
                    .plan
                    .events
                    .iter()
                    .find(|event| event.condition == around && event.token > first)
                    .ok_or(())?;
                skipped.push(first..end.token);
            }
            self.back(&before);
            self.prepare(&forced, &skipped)?;
            open = around;
            open.retain(|around| self.plan.conditions[around.condition].taken == Taken::All);
        }
        let cut = |condition: &c_branches::Condition| condition.taken != Taken::All;
        if self.strange > 0
            || !skipped.is_empty()
            || self.written.beyond
            || self.plan.conditions.iter().any(cut)
            || self.events.iter().any(|event| !event.placed)
            || self.lines.iter().any(|&(_, placed)| !placed)
        {
            super::beyond_grammar();
        }
        for &place in &self.misreads {
            super::beyond_grammar_at(place);
        }
        Ok(())
    }

    /// The place of a token that is read among all tokens.
    fn full(&self, index: usize) -> usize {
        self.sig
            .get(index)
            .map_or(self.toks.len(), |&full| full as usize)
    }

    /// The condition between the tokens `first` and `far` that is read in another way next: the
    /// nearest one with several branches keeps one, then the nearest one at all keeps the next.
    fn retreat(
        &self,
        item: usize,
        first: usize,
        far: usize,
        hopeless: &FastSet<usize>,
    ) -> Option<(usize, Taken)> {
        let in_first = |condition: usize| {
            !self.plan.events.iter().any(|event| {
                event.condition == condition && event.mark == Mark::Turns && event.token < first
            })
        };
        let nearest = |wanted: &dyn Fn(usize, &c_branches::Condition) -> Option<Taken>| {
            let conditions = self.plan.conditions.iter().enumerate().rev();
            conditions
                .filter(|(at, condition)| {
                    // The condition may open in front of the item.
                    condition.start <= far
                        && !hopeless.contains(at)
                        && !c_branches::is_dropped(&self.plan.dropped, condition.start)
                        && self.reaches(*at, first)
                })
                .find_map(|(at, condition)| Some((at, wanted(at, condition)?)))
        };
        nearest(&|at, condition| {
            (condition.taken == Taken::All
                && condition.branches > 1
                && (self.opens_behind(item, condition) || in_first(at)))
            .then_some(Taken::Only(0))
        })
        .or_else(|| {
            nearest(&|_, condition| match condition.taken {
                _ if !self.opens_behind(item, condition) => None,
                Taken::All => Some(Taken::Nothing),
                Taken::Only(kept) if kept + 1 < condition.branches => Some(Taken::Only(kept + 1)),
                Taken::Only(_) | Taken::Nothing => None,
            })
        })
    }

    /// Whether no token in front of the item stands in the condition: what was read stays as it is.
    fn opens_behind(&self, item: usize, condition: &c_branches::Condition) -> bool {
        self.sig
            .partition_point(|&at| (at as usize) < condition.start)
            >= item
    }

    /// The branch of a cut condition behind the one that is read.
    fn other_branch(&self, item: usize, condition: usize) -> Option<(usize, Taken)> {
        let known = self.plan.conditions.get(condition)?;
        let Taken::Only(kept) = known.taken else {
            return None;
        };
        let next = if kept + 1 < known.branches {
            Taken::Only(kept + 1)
        } else {
            Taken::Nothing
        };
        self.opens_behind(item, known).then_some((condition, next))
    }

    /// Whether the condition is still open at the token `first` or opens behind it.
    fn reaches(&self, condition: usize, first: usize) -> bool {
        let opened = &self.plan.conditions[condition];
        opened.start >= first
            || self.plan.events.iter().any(|event| {
                event.condition == condition && event.mark == Mark::Closes && event.token >= first
            })
    }
}

/// The text without its comments; a backslash that joins lines counts as a blank.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let Some(at) = rest.find('/') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with("//") {
            break;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            out.push(' ');
            rest = comment.split_once("*/").map_or("", |(_, behind)| behind);
        } else {
            out.push('/');
            rest = &rest[1..];
        }
    }
    out.replace("\\\n", " ").replace("\\\r\n", " ")
}

/// Attributes and other words around declarations.
impl<'a> Skim<'a> {
    /// `__attribute__((..))`, `__declspec(..)` or `[[..]]` when one stands here.
    fn attribute(&mut self) -> Bail<bool> {
        match self.class(self.pos) {
            Class::Attribute if self.objc && !self.txt(self.pos).starts_with("__attribute") => {
                self.annotation()?;
            }
            Class::Attribute => {
                self.pos += 1;
                self.expect("(")?;
                if !self.at("(") {
                    return Err(());
                }
                self.arguments(true)?;
                self.expect(")")?;
            }
            Class::Declspec => {
                self.pos += 1;
                let close = self.matching(self.pos)?;
                if !self.at("(") {
                    return Err(());
                }
                if !(close == self.pos + 2 && self.is_name(self.pos + 1)) {
                    self.beyond();
                }
                self.pos = close + 1;
            }
            _ if self.opens_attribute(self.pos) => {
                let close = self.matching(self.pos)?;
                self.pos += 2;
                if self.eat_word("using") {
                    self.beyond();
                    self.pos += 1;
                    self.expect(":")?;
                }
                if self.at("]") {
                    self.beyond();
                }
                while !self.at("]") {
                    // Any word names an attribute: `const`, `noreturn`.
                    self.any_word()?;
                    if self.eat("::") || self.at(":") && self.sign(self.pos + 1, ":") {
                        self.pos += if self.at(":") { 2 } else { 0 };
                        self.any_word()?;
                    }
                    if self.at("(") {
                        self.arguments(true)?;
                    }
                    if self.eat("...") {
                        self.beyond();
                    }
                    if !self.eat(",") && !self.at("]") {
                        return Err(());
                    }
                }
                self.pos = close + 1;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn any_word(&mut self) -> Bail<()> {
        if self.tok(self.pos).kind != Tok::Word {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    fn attributes(&mut self) -> Bail<()> {
        while self.attribute()? {}
        Ok(())
    }

    /// Reads a macro that the grammar does not take here: `WINAPI`, `ALIGNED(8)`.
    fn stray_macro(&mut self) -> Bail<()> {
        let name = self.name()?;
        self.beyond();
        if self.at("(") {
            let arity = self.arguments(true)?;
            self.emit(RefKind::Call, name, None, arity);
        } else {
            self.value_of(name);
        }
        Ok(())
    }

    /// Behind the brackets that open at `index`, or `index`. From a closing one no way leads back:
    /// a loop over the words of `{ __declspec }` would never end.
    fn behind_brackets(&self, index: usize) -> usize {
        match self.matching(index) {
            Ok(close) if close > index => close + 1,
            _ => index,
        }
    }

    /// Behind the template arguments that open at `index`, or `None`. Only brackets count.
    fn behind_angles(&self, index: usize) -> Option<usize> {
        let mut at = index + 1;
        let mut open = 1usize;
        while open > 0 {
            match self.class(at) {
                Class::Bad => return None,
                Class::Sign => match self.txt(at) {
                    "<" => open += 1,
                    ">" => open -= 1,
                    "(" | "[" | "{" => {
                        at = self.matching(at).ok()?;
                    }
                    ")" | "]" | "}" | ";" => return None,
                    _ => {}
                },
                _ => {}
            }
            at += 1;
        }
        Some(at)
    }

    /// Whether the words from `index` on are a type with a declared name behind it.
    fn names_type(&self, index: usize) -> bool {
        let mut at = index + usize::from(self.sign(index, "::"));
        loop {
            if !(self.is_name(at) || at > index && self.is_part(at)) {
                return false;
            }
            at += 1;
            if (self.cpp || self.objc) && self.sign(at, "<") {
                match self.behind_angles(at) {
                    Some(behind) => at = behind,
                    None => return false,
                }
            }
            if !(self.cpp && self.sign(at, "::")) {
                break;
            }
            at += 1;
        }
        match self.class(at) {
            Class::Name => {
                // `row FOO;` behind a type: the macro belongs to the name.
                let end = if self.sign(at + 1, "(") {
                    self.behind_brackets(at + 1)
                } else {
                    at + 1
                };
                let trailing = is_macro_like(self.txt(at))
                    && !is_macro_like(self.txt(index))
                    && (self.sign(end, ";") || self.sign(end, "=") || self.sign(end, ","));
                !trailing
            }
            Class::Qualifier
            | Class::Convention
            | Class::Primitive
            | Class::Size
            | Class::Tag
            | Class::Storage => true,
            Class::Key => self.txt(at) == "operator",
            Class::Sign => match self.txt(at) {
                "*" => true,
                "&" | "&&" => self.cpp,
                "(" => {
                    // `LUA_API number (lua_tonumber)(int id);`
                    let guarded = index > 0
                        && is_macro_like(self.txt(index - 1))
                        && self.is_name(at + 1)
                        && self.sign(at + 2, ")");
                    (guarded || self.wraps_declarator(at + 1))
                        && self
                            .matching(at)
                            .is_ok_and(|close| self.sign(close + 1, "("))
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether the word at `index` stands in front of the type and is none itself:
    /// `API int f();`, `LOCAL row *f();`, `ALIGNED(8) int a;`.
    /// `_Nullable` and the like follow a type.
    fn at_nullability(&self, index: usize) -> bool {
        self.class(index) == Class::Qualifier
            && (self.txt(index).starts_with("_Nu") || self.word_is(index, "_Nonnull"))
    }

    fn is_specifier_macro(&self, index: usize) -> bool {
        let mut at = index + 1;
        if self.sign(at, "(") {
            if is_typeof(self.txt(index)) {
                return false;
            }
            at = self.behind_brackets(at);
        }
        // `BOOL CALLBACK run(..)`: only these macros of Windows follow the type.
        if matches!(
            self.txt(at),
            "WINAPI" | "CALLBACK" | "APIENTRY" | "PASCAL" | "STDMETHODCALLTYPE" | "WINAPIV"
        ) {
            return false;
        }
        let first = at;
        loop {
            // `Row _Nullable load(int id)`: such a word follows a type.
            if self.at_nullability(at) {
                return false;
            }
            match self.class(at) {
                Class::Storage | Class::Qualifier => at += 1,
                Class::Attribute | Class::Declspec => at = self.behind_brackets(at + 1),
                // `PRINTF(1) CHECKED(2) const char *load(..)`
                Class::Name if self.sign(at + 1, "(") && is_macro_like(self.txt(at)) => {
                    let behind = self.behind_brackets(at + 1);
                    if !matches!(
                        self.class(behind),
                        Class::Storage
                            | Class::Qualifier
                            | Class::Primitive
                            | Class::Size
                            | Class::Tag
                    ) {
                        break;
                    }
                    at = behind;
                }
                _ => break,
            }
            if at > first + 64 {
                return false;
            }
        }
        match self.class(at) {
            // `typedef __int32 int32_t;`
            Class::Primitive if self.txt(at).ends_with("_t") => {
                !(self.sign(at + 1, ";") || self.sign(at + 1, ","))
            }
            Class::Primitive | Class::Size | Class::Tag => true,
            Class::Key => {
                matches!(
                    self.txt(at),
                    "typename" | "decltype" | "virtual" | "explicit"
                ) || self.at_auto(at) && is_macro_like(self.txt(index))
            }
            // `nullable Row row;`: of three names the first is no type, but `Row API load(` has one.
            Class::Name => {
                // `(nullable Row *)` has two names in front of its sign.
                let marked = self.sign(at + 1, "*") && (!self.local || self.sign(index - 1, "("));
                if is_macro_like(self.txt(index))
                    && is_macro_like(self.txt(at))
                    && !self.sign(at + 1, "(")
                    && self.is_specifier_macro(at)
                {
                    // `NODISCARD INLINE auto size()`
                    return true;
                }
                // In a function three plain words in a row are more likely a mistake.
                let named =
                    self.is_name(at + 1) && (!self.local || is_nullability(self.txt(index)));
                // `API number (tonumber)(int id);`
                let called = is_macro_like(self.txt(index)) && self.sign(at + 1, "(");
                let third = (named || marked || called)
                    && (!is_macro_like(self.txt(at)) || is_macro_like(self.txt(index)));
                self.names_type(at) && (at > first || third || self.is_sure_macro(index))
            }
            // `API ::ns::row *next();`, but never `ns::row`
            Class::Sign => {
                self.txt(at) == "::"
                    && !self.glued(at)
                    && self.names_type(at)
                    && self.is_sure_macro(index)
            }
            _ => false,
        }
    }

    /// `Sortable auto row`: a plain word in front is a concept.
    fn at_auto(&self, index: usize) -> bool {
        self.txt(index) == "auto"
    }

    /// Inside of functions `a b c;` is no declaration unless `a` is written like a macro.
    fn is_sure_macro(&self, index: usize) -> bool {
        !self.local || is_macro_like(self.txt(index))
    }

    /// `alignas(8)`
    fn alignment(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expect("(")?;
        self.enclosed(|skim| {
            let value = skim.attempt(|skim| {
                skim.expression()?;
                skim.at(")").then_some(()).ok_or(())
            });
            if value.is_none() {
                skim.type_name()?;
            }
            skim.expect(")")
        })
    }

    /// The words in front of a declarator: `static const unsigned int`. `typed` is missing in front
    /// of constructors.
    fn specifiers(&mut self) -> Bail<Specs> {
        let mut specs = Specs {
            start: self.pos,
            typed: None,
            is_static: false,
            constant: false,
            convention: false,
        };
        loop {
            let index = self.pos;
            let word = self.txt(index);
            let typed = specs.typed.is_some();
            match self.class(index) {
                Class::Storage => {
                    specs.is_static |= word == "static";
                    if word == "_Thread_local" {
                        self.beyond();
                    }
                    self.pos += 1;
                }
                Class::Qualifier if word == "_Atomic" && self.sign(index + 1, "(") && !typed => {
                    self.beyond();
                    self.pos += 2;
                    self.enclosed(Self::type_name)?;
                    self.expect(")")?;
                    specs.typed = Some(self.certain(index));
                }
                Class::Qualifier => {
                    specs.constant |= word.starts_with("const");
                    if !matches!(
                        word,
                        "const"
                            | "constexpr"
                            | "volatile"
                            | "restrict"
                            | "__restrict__"
                            | "__extension__"
                            | "_Atomic"
                            | "_Noreturn"
                            | "noreturn"
                            | "_Nonnull"
                            | "mutable"
                            | "constinit"
                            | "consteval"
                    ) && !(self.objc && objc::is_known_qualifier(word))
                    {
                        self.beyond();
                    }
                    self.pos += 1;
                }
                Class::Convention => {
                    specs.convention = true;
                    if !typed || self.objc {
                        self.beyond();
                    }
                    self.pos += 1;
                }
                Class::Attribute | Class::Declspec => {
                    self.attribute()?;
                }
                Class::Primitive if !typed => {
                    self.pos += 1;
                    while self.class(self.pos) == Class::Size {
                        self.pos += 1;
                    }
                    specs.typed = Some(self.certain(index));
                }
                Class::Size if !typed => specs.typed = Some(self.sized()?),
                Class::Tag if !typed => specs.typed = Some(self.tag()?),
                Class::Key => match word {
                    "virtual" => {
                        if typed {
                            self.beyond();
                        }
                        self.pos += 1;
                    }
                    "alignas" | "_Alignas" => self.alignment()?,
                    "explicit" if !typed => {
                        self.pos += 1;
                        if self.at("(") {
                            self.pos += 1;
                            self.enclosed(Self::expression)?;
                            self.expect(")")?;
                        }
                    }
                    "auto" | "typename" | "decltype" if !typed => {
                        specs.typed = Some(self.typed()?);
                    }
                    "auto" if self.constrained(specs.typed) => {
                        // `Sortable auto row`
                        self.pos += 1;
                        if let Some(typed) = specs.typed.as_mut() {
                            typed.end = self.pos;
                            typed.base = Base::Auto;
                            typed.certain = true;
                        }
                    }
                    _ => break,
                },
                Class::Name if !typed => {
                    if !self.is_object_type(index) && self.is_specifier_macro(index) {
                        self.stray_macro()?;
                    } else {
                        specs.typed = Some(self.typed()?);
                    }
                }
                Class::Sign if self.opens_attribute(index) => {
                    self.attribute()?;
                }
                Class::Sign if word == "::" && !typed => specs.typed = Some(self.typed()?),
                _ => break,
            }
        }
        Ok(specs)
    }

    /// Whether the type can be a concept in front of `auto`.
    fn constrained(&self, typed: Option<Typed>) -> bool {
        typed.is_some_and(|typed| typed.end == self.pos && !typed.certain)
    }

    fn certain(&self, start: usize) -> Typed {
        Typed {
            start,
            end: self.pos,
            base: Base::Certain,
            certain: true,
        }
    }

    /// `unsigned long int`, `unsigned row`
    fn sized(&mut self) -> Bail<Typed> {
        let start = self.pos;
        while self.class(self.pos) == Class::Size {
            if self.txt(self.pos).starts_with("__") {
                self.beyond();
            }
            self.pos += 1;
        }
        let mut next = self.pos;
        while self.class(next) == Class::Qualifier {
            next += 1;
        }
        if self.class(next) == Class::Primitive && !self.txt(next).ends_with("_t") {
            self.pos = next + 1;
        } else if self.class(next) == Class::Size {
            self.beyond();
            self.pos = next + 1;
        } else if next == self.pos && self.is_name(next) {
            // `unsigned word a`: the type names something, `unsigned a` declares it.
            let behind = next + 1;
            // `(unsigned __int64)`, `Limits<unsigned __int64>`
            let ends = [")", ">", ","].iter().any(|sign| self.sign(behind, sign));
            let sized = ends && self.txt(next).starts_with('_');
            if self.is_part(behind) && !is_macro_like(self.txt(behind))
                || self.sign(behind, "*")
                || sized
            {
                self.type_of(next);
                self.pos = behind;
            }
        }
        while self.class(self.pos) == Class::Size {
            self.pos += 1;
        }
        Ok(self.certain(start))
    }

    /// A type that starts with a name, `auto`, `typename` or `decltype`.
    fn typed(&mut self) -> Bail<Typed> {
        let start = self.pos;
        if self.is_object_type(start) {
            return self.object_type();
        }
        if self.at_object_typeof() {
            return self.object_typeof();
        }
        if self.cpp {
            if self.eat_word("auto") {
                let mut typed = self.certain(start);
                typed.base = Base::Auto;
                return Ok(typed);
            }
            if self.eat_word("typename") {
                self.typed()?;
                return Ok(self.certain(start));
            }
            if self.at_word("decltype") {
                let close = self.matching(start + 1)?;
                if !self.sign(close + 1, "::") {
                    let deduced = self.decltype()?;
                    let mut typed = self.certain(start);
                    if deduced {
                        typed.base = Base::Auto;
                    }
                    return Ok(typed);
                }
            }
        }
        if self.is_name(start) && self.sign(start + 1, "(") {
            // `typeof(a) b`, `ROW_OF(a) *b`; on the next line another statement begins.
            let next = self.matching(start + 1)? + 1;
            let named = match self.class(next) {
                Class::Name => !matches!(self.txt(next), "final" | "override"),
                Class::Qualifier => !self.cpp,
                Class::Sign => {
                    (!self.cpp || is_macro_like(self.txt(start))) && self.txt(next) == "*"
                }
                _ => false,
            };
            if is_typeof(self.txt(start)) || named && !self.on_new_line(next) {
                // Only the grammar of C has such types.
                if self.cpp {
                    self.beyond();
                }
                return self.macro_type();
            }
        }
        let path = self.path(true)?;
        self.name_type(path)?;
        // `NSArray<Row *>`; the path of C++ has read these already.
        let generic = self.objc && self.at("<") && self.attempt(Self::object_arguments).is_some();
        let base = match (path.last, path.levels, path.scope) {
            _ if generic => Base::Other,
            (Last::Name, 0, _) => Base::Plain(path.name),
            (Last::Name, 1, Some((from, to))) => Base::Scoped(from, to, path.name),
            (Last::Name, 1, None) => Base::Global(path.name),
            _ => Base::Other,
        };
        Ok(Typed {
            start,
            end: self.pos,
            base,
            certain: false,
        })
    }

    /// Notes the last name of a path that stands for a type.
    fn name_type(&mut self, path: Path) -> Bail<()> {
        if !matches!(path.last, Last::Name | Last::Template) {
            return Err(());
        }
        let qualifier = path
            .scope
            .filter(|_| path.named && path.last == Last::Name)
            .and_then(|(from, to)| self.qualifier(from, to));
        self.emit(RefKind::Type, path.name, qualifier, NO_ARITY);
        Ok(())
    }

    /// `decltype(a)`; true for `decltype(auto)`.
    fn decltype(&mut self) -> Bail<bool> {
        self.pos += 1;
        self.expect("(")?;
        let deduced = self.at_word("auto") && self.sign(self.pos + 1, ")");
        if deduced {
            self.pos += 1;
        } else {
            self.enclosed(Self::expression)?;
        }
        self.expect(")")?;
        Ok(deduced)
    }

    /// `STACK_OF(row)`, `typeof(a)`: a type that a macro or an operator of GNU writes.
    fn macro_type(&mut self) -> Bail<Typed> {
        let start = self.name()?;
        let close = self.matching(self.pos)?;
        self.pos += 1;
        self.enclosed(|skim| {
            let typed = skim.attempt(|skim| {
                skim.type_name()?;
                (skim.pos == close).then_some(()).ok_or(())
            });
            if typed.is_some() {
                return Ok(());
            }
            skim.beyond();
            let value = skim.attempt(|skim| {
                skim.expression()?;
                (skim.pos == close).then_some(()).ok_or(())
            });
            if value.is_none() {
                skim.scrap(close)?;
            }
            Ok(())
        })?;
        self.pos = close + 1;
        Ok(self.certain(start))
    }

    /// Goes to `close` over text that only a macro understands.
    fn scrap(&mut self, close: usize) -> Bail<()> {
        // `BRANCH({}, ;)`: a macro takes any pieces.
        let open = self.matching(close).unwrap_or(close);
        if open > 0 && open < close && is_macro_like(self.txt(open - 1)) {
            self.beyond();
            self.calls_in_scrap(close);
            return Ok(());
        }
        for index in self.pos..close {
            let ends = self.class(index) == Class::Statement
                || self.class(index) == Class::Bad
                || self.class(index) == Class::Sign && matches!(self.txt(index), ";" | "{" | "}");
            if ends {
                self.far = self.far.max(index);
                return Err(());
            }
        }
        self.beyond();
        self.calls_in_scrap(close);
        Ok(())
    }

    /// `assert_code(size_t rest = total(row))`: whatever the macro makes of it, `total` is called.
    fn calls_in_scrap(&mut self, close: usize) {
        for index in self.pos..close {
            let member = matches!(self.txt(index.saturating_sub(1)), "." | "->" | "::");
            // `row load(` declares, `row(a)` and `* load(a)` call.
            let named = index > self.pos && self.is_name(index - 1);
            if self.is_name(index) && self.sign(index + 1, "(") && !member && !named {
                self.emit(RefKind::Call, index, None, NO_ARITY);
            }
        }
        self.pos = close;
    }

    /// `const row *(*)[3]`: a type without a name. True when it cannot be a value.
    fn type_name(&mut self) -> Bail<bool> {
        self.type_descriptor().map(|(_, certain)| certain)
    }

    /// The type of a type name, and whether the whole cannot be read as a value.
    fn type_descriptor(&mut self) -> Bail<(Typed, bool)> {
        let start = self.pos;
        // `static` never stands here, and constructors have no such place.
        if matches!(self.class(start), Class::Storage | Class::Convention) {
            return Err(());
        }
        let specs = self.specifiers()?;
        let typed = specs.typed.ok_or(())?;
        let outer = self.declarator(Mode::Parameter)?;
        if outer.core != Core::Nothing && !matches!(outer.core, Core::Other)
            || outer.pack && !self.angle
        {
            return Err(());
        }
        let marked = outer
            .wraps
            .iter()
            .any(|wrap| matches!(wrap, Wrap::Pointer | Wrap::Reference | Wrap::Block));
        let certain = typed.certain || marked || specs.start != typed.start;
        Ok((typed, certain))
    }
}

/// Names.
impl<'a> Skim<'a> {
    /// A name with everything in front of it. `typed`: `<` opens template arguments for certain.
    fn path(&mut self, typed: bool) -> Bail<Path> {
        let start = self.pos;
        let mut path = Path {
            start,
            end: start,
            levels: 0,
            scope: None,
            named: false,
            last: Last::Name,
            name: start,
        };
        if self.cpp && self.eat("::") {
            path.levels = 1;
        }
        loop {
            let first = self.pos;
            if !self.cpp {
                path.name = self.name()?;
                break;
            }
            if self.at_word("decltype") && path.levels == 0 {
                self.decltype()?;
                if !self.at("::") {
                    return Err(());
                }
                self.pos += 1;
                path.levels = 1;
                path.scope = Some((first, self.pos - 1));
                path.named = false;
                continue;
            }
            if self.eat("~") {
                path.name = self.name()?;
                path.last = Last::Destructor;
                break;
            }
            if self.at_word("operator") {
                path.name = first;
                path.last = self.operator_name()?;
                if self.at("<") && self.behind_angles(self.pos).is_some() {
                    // `operator()<Row>(row)`
                    self.beyond();
                    self.template_arguments(true)?;
                }
                break;
            }
            let dependent = self.eat_word("template");
            if path.levels == 0 || !self.is_part(self.pos) {
                self.name()?;
            } else {
                self.pos += 1;
            }
            path.name = self.pos - 1;
            let arguments = self.at("<") && self.template_arguments(typed || dependent)?;
            path.last = if arguments {
                Last::Template
            } else {
                Last::Name
            };
            let goes_on = self.at("::")
                && (self.is_part(self.pos + 1)
                    || self.sign(self.pos + 1, "~")
                    || matches!(self.txt(self.pos + 1), "operator" | "template"));
            if !goes_on {
                break;
            }
            if arguments {
                self.type_of(path.name);
            }
            path.scope = Some((first, self.pos));
            path.named = !arguments && !dependent;
            path.levels += 1;
            self.pos += 1;
        }
        path.end = self.pos;
        Ok(path)
    }

    /// The operator behind `operator`, or a type up to its parameters.
    fn operator_name(&mut self) -> Bail<Last> {
        self.pos += 1;
        let index = self.pos;
        match self.class(index) {
            Class::Operator => self.pos += 1,
            // `operator""_km`
            Class::Text => {
                self.pos += 1;
                if self.txt(index) == "\"\"" {
                    self.name()?;
                }
            }
            Class::Key if matches!(self.txt(index), "not" | "compl" | "co_await") => self.pos += 1,
            Class::Key if matches!(self.txt(index), "new" | "delete") => {
                self.pos += 1;
                if self.at("[") {
                    self.pos += 1;
                    self.expect("]")?;
                }
            }
            Class::Sign => match self.txt(index) {
                "(" | "[" => {
                    let close = self.matching(index)?;
                    if close != index + 1 {
                        return Err(());
                    }
                    self.pos = close + 1;
                }
                ">" => {
                    self.pos += 1;
                    if self.at(">") && self.glued(self.pos) {
                        self.pos += 1;
                    }
                    if self.at("=") && self.glued(self.pos) {
                        self.pos += 1;
                    } else if self.at("==") && self.glued(self.pos) {
                        return Err(());
                    }
                }
                "+" | "-" | "*" | "/" | "%" | "^" | "&" | "|" | "~" | "!" | "=" | "<" | "+="
                | "-=" | "*=" | "/=" | "%=" | "^=" | "&=" | "|=" | "<<" | "<<=" | "==" | "!="
                | "<=" | "<=>" | "&&" | "||" | "++" | "--" | "," | "->*" | "->" => self.pos += 1,
                "::" => return self.cast_operator(),
                _ => return Err(()),
            },
            _ => return self.cast_operator(),
        }
        Ok(Last::Operator)
    }

    /// `operator const row *`
    fn cast_operator(&mut self) -> Bail<Last> {
        self.specifiers()?.typed.ok_or(())?;
        while self.at("*") || self.at("&") || self.at("&&") {
            self.pos += 1;
            while self.class(self.pos) == Class::Qualifier {
                self.pos += 1;
            }
        }
        Ok(Last::Cast)
    }

    /// Template arguments, when `<` opens some here. Without `typed` it may compare as well.
    fn template_arguments(&mut self, typed: bool) -> Bail<bool> {
        let open = self.pos;
        if self.no_template.contains(&open) || !typed && self.behind_angles(open).is_none() {
            return Ok(false);
        }
        // Where the tokens end that the grammar takes for a template and the language compares.
        let mut compares = None;
        let inside = self.angle;
        let found = self.attempt(|skim| {
            let joined = skim.deeper(Self::template_list)?;
            if typed {
                return Ok(());
            }
            // `a < b >> 2`, `a < b || c > (d)`
            // `connect<&sort<int>>()` and `not_v<!is_v<Row>>` close the list around them.
            let shifts = skim.at(">") && !inside;
            if (shifts || skim.at("=") || skim.at("==")) && skim.glued(skim.pos) {
                compares = Some(skim.pos + 2);
                return Err(());
            }
            if joined && (skim.at("(") || skim.at("[")) {
                compares = Some(skim.behind_brackets(skim.pos));
                return Err(());
            }
            // `a < b > c` compares twice.
            let operand = match skim.class(skim.pos) {
                // `limit<Row> = 2;` sets a variable of a template.
                Class::Sign => matches!(skim.txt(skim.pos), "~" | "!"),
                Class::Operator | Class::Bad => false,
                _ => true,
            };
            (!operand).then_some(()).ok_or(())
        });
        if found.is_some() {
            return Ok(true);
        }
        if let Some(end) = compares {
            self.misread(open.saturating_sub(1), end);
        }
        self.no_template.insert(open);
        Ok(false)
    }

    /// `<a, b<c>, 3>`; true when an argument joins values with `&&` or `||`.
    /// `>`, but not the first half of `>=`.
    fn closes_angle(&self) -> bool {
        self.at(">") && !(self.sign(self.pos + 1, "=") && self.glued(self.pos + 1))
    }

    fn template_list(&mut self) -> Bail<bool> {
        let (angle, constraint) = (self.angle, self.constraint);
        self.pos += 1;
        let mut joined = false;
        while !self.closes_angle() {
            let first = self.pos;
            let typed = self.attempt(|skim| {
                (skim.angle, skim.constraint) = (true, false);
                skim.type_name()?;
                if skim.at("...") {
                    skim.pos += 1;
                }
                (skim.at(",") || skim.closes_angle())
                    .then_some(())
                    .ok_or(())
            });
            if typed.is_none() {
                (self.angle, self.constraint) = (true, false);
                let value = |skim: &mut Self| {
                    let shape = skim.assignment()?;
                    if skim.at("...") {
                        skim.pos += 1;
                    }
                    let ends = skim.at(",") || skim.closes_angle();
                    ends.then_some(shape).ok_or(())
                };
                let shape = match self.attempt(value) {
                    Some(shape) => shape,
                    // `enable_if<I < count<Row>::value, int>`: `I` is a number.
                    None if self.is_name(first) && self.sign(first + 1, "<") => {
                        let fresh = self.no_template.insert(first + 1);
                        match self.attempt(value) {
                            Some(shape) => {
                                self.beyond();
                                shape
                            }
                            None => {
                                if fresh {
                                    self.no_template.remove(&(first + 1));
                                }
                                return Err(());
                            }
                        }
                    }
                    None => return Err(()),
                };
                joined |= shape == Shape::Binary
                    && (first..self.pos).any(|index| {
                        self.sign(index, "&&")
                            || self.sign(index, "||")
                            || self.class(index) == Class::Operator
                    });
            }
            if self.eat(",") == self.closes_angle() {
                return Err(());
            }
        }
        (self.angle, self.constraint) = (angle, constraint);
        self.pos += 1;
        Ok(joined)
    }
}

/// Declarators.
impl<'a> Skim<'a> {
    fn declarator(&mut self, mode: Mode) -> Bail<Declarator> {
        self.deeper(|skim| skim.one_declarator(mode))
    }

    fn one_declarator(&mut self, mode: Mode) -> Bail<Declarator> {
        let mut found = Declarator {
            wraps: SmallVec::new(),
            core: Core::Nothing,
            pack: false,
        };
        let mut of_member = false;
        loop {
            if self.objc
                && self.class(self.pos) == Class::Qualifier
                && self.sign(self.pos - 1, "(")
                && self.sign(self.pos + 1, "^")
            {
                self.beyond();
                self.pos += 1;
                self.eat("^");
                found.wraps.push(Wrap::Block);
                self.pointer_words()?;
                continue;
            }
            // `void (^run)(int)`: blocks of Clang.
            let block = self.at("^") && self.sign(self.pos - 1, "(");
            if block && !self.objc {
                self.beyond();
            }
            if found.pack {
                break;
            }
            if self.eat("*") || block && self.eat("^") {
                let of_object = block && self.objc;
                found.wraps.push(if of_object {
                    Wrap::Block
                } else {
                    Wrap::Pointer
                });
                self.pointer_words()?;
            } else if self.cpp && (self.at("&") || self.at("&&")) {
                self.pos += 1;
                found.wraps.push(Wrap::Reference);
                while self.class(self.pos) == Class::Qualifier {
                    self.beyond();
                    self.pos += 1;
                }
            } else if self.cpp && mode == Mode::Parameter && self.eat("...") {
                found.pack = true;
            } else if self.class(self.pos) == Class::Attribute && mode != Mode::Parameter {
                self.beyond();
                self.attributes()?;
            } else if self.class(self.pos) == Class::Convention {
                self.beyond();
                self.pos += 1;
            } else if let Some(end) = self.member_pointer() {
                self.member_scope(end)?;
                found.wraps.push(Wrap::Pointer);
                self.pointer_words()?;
                of_member = true;
            } else if self.is_stray(self.pos) {
                self.stray_macro()?;
            } else {
                break;
            }
        }
        let start = self.pos;
        let mut inner: SmallVec<[Wrap; 4]> = SmallVec::new();
        match self.class(start) {
            Class::Sign if self.txt(start) == "(" => {
                if mode != Mode::Parameter || self.wraps_declarator(start + 1) {
                    self.pos += 1;
                    while self.class(self.pos) == Class::Convention {
                        self.pos += 1;
                    }
                    if self.class(self.pos) == Class::Attribute {
                        self.beyond();
                        self.attributes()?;
                    }
                    if self.is_name(self.pos)
                        && self.sign(self.pos + 1, "*")
                        && is_macro_like(self.txt(self.pos))
                    {
                        // `(CALLBACK *run)`
                        self.stray_macro()?;
                    }
                    let nested = self.declarator(mode)?;
                    self.expect(")")?;
                    inner.push(Wrap::Parenthesis);
                    inner.extend(nested.wraps);
                    found.core = nested.core;
                    found.pack |= nested.pack;
                }
            }
            Class::Sign if self.txt(start) == "[" => {
                let refers = found.wraps.iter().all(|wrap| *wrap == Wrap::Reference);
                if mode == Mode::Plain && self.cpp && refers && !self.opens_attribute(start) {
                    self.structured()?;
                    found.core = Core::Other;
                } else if mode != Mode::Parameter {
                    return Err(());
                }
            }
            Class::Name | Class::Key | Class::Sign => {
                // `auto run() -> Row override;`
                let ends = mode == Mode::Parameter
                    && self.is_final(start)
                    && self.sign(start - 1, ",") == self.sign(start - 1, "(")
                    && !self.sign(start + 1, ",")
                    && !self.sign(start + 1, ")");
                let named = self.is_name(start) && !ends
                    || self.cpp
                        && mode != Mode::Parameter
                        && (self.at("::") || self.at_word("operator"));
                if named && mode == Mode::Parameter {
                    self.pos += 1;
                    found.core = Core::Name(start);
                } else if named {
                    let path = self.path(true)?;
                    found.core = if path.levels == 0 && path.last == Last::Name {
                        Core::Name(path.name)
                    } else {
                        Core::Path(path)
                    };
                } else if mode != Mode::Parameter && !(mode == Mode::Field && self.at(":")) {
                    return Err(());
                }
            }
            // `typedef unsigned int uint32_t;`
            Class::Primitive | Class::Size | Class::Literal if mode == Mode::Typedef => {
                self.pos += 1;
                found.core = Core::Other;
            }
            _ if mode == Mode::Parameter => {}
            _ => return Err(()),
        }
        if let Core::Name(name) = found.core
            && matches!(mode, Mode::Plain | Mode::Parameter)
        {
            self.play(name, Role::Declared);
        }
        if of_member {
            // The grammar takes the name of a pointer to a member for a type, or nothing at all.
            match found.core {
                Core::Name(name) if matches!(mode, Mode::Plain | Mode::Parameter) => {
                    self.misread(name, name + 1);
                }
                _ => self.beyond(),
            }
            if !matches!(found.core, Core::Nothing) {
                found.core = Core::Other;
            }
        }
        let mut suffixes: SmallVec<[Wrap; 4]> = SmallVec::new();
        loop {
            if self.opens_attribute(self.pos) {
                self.attributes()?;
                suffixes.push(Wrap::Attribute);
            } else if self.at("[") {
                self.array_size()?;
                suffixes.push(Wrap::Array);
                let ends = [";", "=", ","]
                    .iter()
                    .any(|sign| self.sign(self.pos + 1, sign));
                if mode != Mode::Parameter && self.is_name(self.pos) && ends {
                    // `int rows[] hidden = { 1 };`
                    self.stray_macro()?;
                }
            } else if self.at("(") {
                if found.core == Core::Nothing && inner.is_empty() && mode != Mode::Parameter {
                    break;
                }
                if self.cpp && mode == Mode::Plain {
                    // `row a(b, 3)` has arguments instead.
                    match self.attempt(|skim| skim.function(mode)) {
                        Some(function) => suffixes.push(function),
                        None => break,
                    }
                } else {
                    let function = self.function(mode)?;
                    suffixes.push(function);
                }
            } else if suffixes.is_empty()
                && matches!(found.core, Core::Name(_))
                && self.is_name(self.pos)
                && self.sign(self.pos + 1, "(")
                && self.sign(self.pos + 2, "(")
                && is_macro_like(self.txt(self.pos))
            {
                // `int run PROTO((int a));`
                self.beyond();
                self.value_of(self.pos);
                self.pos += 2;
                let function = self.function(mode)?;
                self.expect(")")?;
                suffixes.push(function);
            } else {
                break;
            }
        }
        found.wraps.extend(suffixes.into_iter().rev());
        found.wraps.extend(inner);
        Ok(found)
    }

    /// `* const restrict`
    fn pointer_words(&mut self) -> Bail<()> {
        loop {
            match self.class(self.pos) {
                Class::Qualifier => {
                    if matches!(
                        self.txt(self.pos),
                        "__const"
                            | "__const__"
                            | "__volatile"
                            | "__volatile__"
                            | "_Nullable"
                            | "_Null_unspecified"
                            | "_Complex"
                            | "__complex__"
                    ) && !(self.objc && objc::is_known_qualifier(self.txt(self.pos)))
                    {
                        self.beyond();
                    }
                    self.pos += 1;
                }
                Class::Attribute => {
                    self.beyond();
                    self.attribute()?;
                }
                // `row *nonnull a`, but `row *a UNUSED`
                Class::Name
                    if self.is_name(self.pos + 1)
                        && !self.is_final(self.pos + 1)
                        && (is_macro_like(self.txt(self.pos))
                            || !is_macro_like(self.txt(self.pos + 1))) =>
                {
                    self.stray_macro()?;
                }
                // `row *nullable *nonnull a`, `set<row *nonnull>`
                Class::Name if is_nullability(self.txt(self.pos)) => {
                    let next = self.pos + 1;
                    let more = self.class(next) == Class::Qualifier
                        || ["*", "&", ">", ","]
                            .iter()
                            .any(|sign| self.sign(next, sign));
                    if !more {
                        return Ok(());
                    }
                    self.stray_macro()?;
                }
                // `row *RESTRICT const a`
                Class::Name
                    if is_macro_like(self.txt(self.pos))
                        && self.class(self.pos + 1) == Class::Qualifier =>
                {
                    self.stray_macro()?;
                }
                _ if self.opens_attribute(self.pos) => {
                    self.beyond();
                    self.attribute()?;
                }
                _ => return Ok(()),
            }
        }
    }

    /// Whether the name at `index` is a macro in front of the declared name: `int WINAPI run(..)`.
    fn is_stray(&self, index: usize) -> bool {
        if !self.is_name(index) {
            return false;
        }
        let mut next = index + 1;
        if self.is_name(next) && self.sign(next + 1, "(") && self.on_new_line(next) {
            // `row *rows` and `GUARDED_BY(lock);` on the next line
            let shouts = is_macro_like(self.txt(next))
                && !self.txt(next).bytes().any(|byte| byte.is_ascii_lowercase());
            return is_macro_like(self.txt(index)) || !shouts;
        }
        if self.class(next) == Class::Attribute {
            // `internal __attribute((pure))` and `load(int id)`
            let behind = self.behind_brackets(next + 1);
            if self.is_name(behind) && self.sign(behind + 1, "(") {
                return true;
            }
        }
        // `unsigned char z_const *rows`: no name stands between a built-in type and a star.
        if self.sign(next, "*") && matches!(self.class(index - 1), Class::Primitive | Class::Size) {
            return true;
        }
        if !is_macro_like(self.txt(index)) {
            return false;
        }
        // `bool ROW_CALL operator&&(..)`
        if self.cpp && self.word_is(next, "operator") {
            return true;
        }
        if self.sign(next, "(") {
            next = self.behind_brackets(next);
            // `int _load(int id) UNUSED {` and `int _load(int id) UNUSED;` name a function.
            let marks = self.sign(next + 1, "{")
                || self.sign(next + 1, ";") && is_macro_like(self.txt(next));
            return self.is_name(next) && !self.is_final(next) && !marks;
        }
        if self.sign(next, "*") {
            // `(struct row FAR *) next`, `void copy(void FAR *, int)`
            let abstracted = self.sign(next + 1, ")") || self.sign(next + 1, ",");
            return self.is_name(next + 1) || self.sign(next + 1, "*") || abstracted;
        }
        if !self.is_name(next) || self.is_final(next) {
            return false;
        }
        // `int LIMIT UNUSED;`: of two macros in a row the first one is the name.
        next += 1;
        let ends = [";", "=", ",", ")"]
            .iter()
            .any(|sign| self.sign(next, sign));
        !(ends && is_macro_like(self.txt(index + 1)))
    }

    fn is_final(&self, index: usize) -> bool {
        self.cpp && matches!(self.txt(index), "final" | "override")
    }

    /// Behind the last `::` when `Row::*` stands here.
    fn member_pointer(&self) -> Option<usize> {
        if !self.cpp {
            return None;
        }
        let mut at = self.pos + usize::from(self.at("::"));
        loop {
            if !self.is_name(at) {
                return None;
            }
            at += 1;
            if self.sign(at, "<") {
                at = self.behind_angles(at)?;
            }
            if !self.sign(at, "::") {
                return None;
            }
            at += 1;
            if self.sign(at, "*") {
                return Some(at);
            }
        }
    }

    /// The class of a pointer to a member, up to its star at `end`.
    fn member_scope(&mut self, end: usize) -> Bail<()> {
        self.eat("::");
        while self.pos < end {
            let name = self.name()?;
            if self.at("<") {
                self.template_arguments(true)?;
                self.type_of(name);
            }
            self.expect("::")?;
        }
        self.expect("*")
    }

    /// Whether the parenthesis in front of `index` holds a declarator and no parameters.
    fn wraps_declarator(&self, index: usize) -> bool {
        match self.class(index) {
            Class::Sign => {
                matches!(self.txt(index), "*" | "(" | "&" | "&&" | "^")
                    || self.txt(index) == "[" && !self.opens_attribute(index)
            }
            Class::Convention => true,
            // `void (NS_NOESCAPE ^run)(void)`
            Class::Qualifier => self.objc && self.sign(index + 1, "^"),
            Class::Name => {
                let called = self
                    .matching(index - 1)
                    .is_ok_and(|close| self.sign(close + 1, "("));
                self.sign(index + 1, "*") && is_macro_like(self.txt(index)) && called
                    || self.cpp && {
                        let mut at = index;
                        while self.is_name(at) && self.sign(at + 1, "::") {
                            at += 2;
                        }
                        at > index && self.sign(at, "*")
                    }
            }
            _ => false,
        }
    }

    /// `[a, b]`
    fn structured(&mut self) -> Bail<()> {
        self.expect("[")?;
        loop {
            if self.eat("...") {
                self.beyond();
            }
            self.name()?;
            if self.opens_attribute(self.pos) {
                self.beyond();
                self.attributes()?;
            }
            if !self.eat(",") {
                return self.expect("]");
            }
        }
    }

    /// `[static 3]`, `[*]`, `[]`
    fn array_size(&mut self) -> Bail<()> {
        self.expect("[")?;
        while self.at_word("static") || self.class(self.pos) == Class::Qualifier {
            self.pos += 1;
        }
        while self.is_name(self.pos) && self.is_name(self.pos + 1) {
            // `[RESTRICT SIZE(n)]`
            self.stray_macro()?;
        }
        if self.at("*") && self.sign(self.pos + 1, "]") {
            self.pos += 1;
        } else if !self.at("]") {
            self.enclosed(Self::assignment)?;
        }
        self.expect("]")
    }

    /// Parameters with everything that may stand behind them.
    fn function(&mut self, mode: Mode) -> Bail<Wrap> {
        let (plain, first) = self.parameters()?;
        if self.cpp {
            self.function_tail(mode)?;
        } else {
            self.annotations(plain)?;
        }
        Ok(Wrap::Function { plain, first })
    }

    /// Whether every parameter is a bare word, and the type of the first one if that is a name.
    fn parameters(&mut self) -> Bail<(bool, Option<usize>)> {
        self.expect("(")?;
        self.enclosed(|skim| {
            let (mut plain, mut first) = (true, None);
            let mut count = 0;
            while !skim.at(")") {
                if skim.eat("...") {
                    plain = false;
                } else {
                    let (bare, name) = skim.parameter()?;
                    plain &= bare;
                    if count == 0 {
                        first = name;
                    }
                }
                count += 1;
                if skim.at("...") {
                    // `int a...` of C++
                    skim.beyond();
                    skim.pos += 1;
                }
                if !skim.eat(",") && !skim.at(")") {
                    return Err(());
                }
                if skim.at(")") && skim.sign(skim.pos - 1, ",") {
                    return Err(());
                }
            }
            skim.pos += 1;
            Ok((plain, first))
        })
    }

    fn parameter(&mut self) -> Bail<(bool, Option<usize>)> {
        if self.cpp && self.eat_word("this") {
            self.beyond();
        }
        let start = self.pos;
        let specs = self.specifiers()?;
        let typed = specs.typed.ok_or(())?;
        if specs.convention {
            self.beyond();
        }
        let declared = self.declarator(Mode::Parameter)?;
        self.attributes()?;
        while self.is_name(self.pos) && is_macro_like(self.txt(self.pos)) {
            self.stray_macro()?;
        }
        let optional = self.cpp && !declared.pack && self.eat("=");
        let marked = matches!(
            declared.wraps.first(),
            Some(Wrap::Pointer | Wrap::Function { .. } | Wrap::Array)
        );
        if optional && marked && declared.core == Core::Nothing {
            // `int * = nullptr`
            self.beyond();
        }
        if optional && self.at("{") {
            self.beyond();
            self.list()?;
        } else if optional {
            self.assignment()?;
        }
        if !declared.pack {
            self.bind_declared(start, typed, &declared);
        }
        let bare = !typed.certain
            && typed.start == start
            && declared.core == Core::Nothing
            && !declared.pack
            && !matches!(
                declared.wraps.first(),
                Some(Wrap::Pointer | Wrap::Reference)
            );
        let name = match typed.base {
            Base::Plain(name) if !optional && !declared.pack => Some(name),
            _ => None,
        };
        Ok((bare, name))
    }

    /// `const noexcept override -> row requires C<T>`
    fn function_tail(&mut self, mode: Mode) -> Bail<()> {
        loop {
            match self.class(self.pos) {
                Class::Qualifier => self.pos += 1,
                Class::Attribute => {
                    self.attribute()?;
                }
                Class::Asm => self.assembly()?,
                Class::Key if self.at_word("noexcept") => {
                    self.pos += 1;
                    if self.eat("(") {
                        self.enclosed(Self::expression)?;
                        self.expect(")")?;
                    }
                }
                Class::Key if self.at_word("requires") => self.requires_clause()?,
                Class::Statement if self.at_word("throw") => {
                    self.pos += 1;
                    self.expect("(")?;
                    self.enclosed(|skim| {
                        while !skim.at(")") {
                            skim.type_name()?;
                            if !skim.eat(",") && !skim.at(")") {
                                return Err(());
                            }
                        }
                        skim.expect(")")
                    })?;
                }
                Class::Name if mode != Mode::Parameter => {
                    if self.is_final(self.pos) {
                        self.pos += 1;
                    } else if is_macro_like(self.txt(self.pos)) {
                        self.stray_macro()?;
                    } else {
                        return Ok(());
                    }
                }
                Class::Sign => match self.txt(self.pos) {
                    "&" | "&&" => {
                        let next = self.pos + 1;
                        let ends = match self.class(next) {
                            Class::Sign => {
                                matches!(self.txt(next), ";" | "{" | "=" | "," | ")" | "->" | ">")
                            }
                            Class::Key => matches!(self.txt(next), "noexcept" | "requires"),
                            _ => self.is_final(next),
                        };
                        if !ends {
                            return Ok(());
                        }
                        self.pos += 1;
                    }
                    "->" => {
                        self.pos += 1;
                        self.type_name()?;
                    }
                    _ if self.opens_attribute(self.pos) => {
                        self.attribute()?;
                    }
                    _ => return Ok(()),
                },
                _ => return Ok(()),
            }
        }
    }

    /// What C has behind parameters: `asm("name")`, attributes and macros for them.
    fn annotations(&mut self, plain: bool) -> Bail<()> {
        let mut macros: SmallVec<[usize; 2]> = SmallVec::new();
        let mut called = false;
        let mut annotated = 0usize;
        loop {
            match self.class(self.pos) {
                Class::Asm => self.assembly()?,
                Class::Attribute => {
                    if self.objc && !self.txt(self.pos).starts_with("__attribute") {
                        annotated += 1;
                    }
                    self.attribute()?;
                }
                Class::Name => {
                    let name = self.pos;
                    if self.class(name + 1) == Class::Attribute && !self.local {
                        // `int run(int a) internal __attribute__((pure));`
                        self.stray_macro()?;
                        continue;
                    }
                    let call = self.sign(name + 1, "(");
                    let end = if call {
                        self.behind_brackets(name + 1)
                    } else {
                        name + 1
                    };
                    let sized = self.sign(name - 1, "]") && self.sign(end, "=");
                    let ends = self.sign(end, "{") || self.sign(end, ";") || sized;
                    let goes_on = is_macro_like(self.txt(name))
                        && (self.is_name(end)
                            || self.class(end) == Class::Attribute
                            || self.on_new_line(end));
                    // `int run(a) row a; {` declares its parameters.
                    let declares = plain && !call && self.is_name(end);
                    if !(ends || goes_on) || declares {
                        break;
                    }
                    self.pos += 1;
                    if call {
                        let arity = self.arguments(true)?;
                        self.emit(RefKind::Call, name, None, arity);
                        called = true;
                    } else {
                        macros.push(name);
                    }
                }
                _ if self.opens_attribute(self.pos) => {
                    self.attribute()?;
                }
                _ => break,
            }
        }
        // The grammar takes macros only in front of a body, and says nothing about bare words.
        if annotated > 1 || annotated > 0 && self.at("{") {
            // The grammar of Objective-C takes one, and only in front of a semicolon.
            self.beyond();
        }
        let known = self.at("{") && !self.objc;
        if !known && (called || !macros.is_empty()) {
            self.beyond();
            for name in macros {
                self.value_of(name);
            }
        }
        Ok(())
    }

    /// `requires C<T> && (N > 0)`
    fn requires_clause(&mut self) -> Bail<()> {
        self.pos += 1;
        let constraint = std::mem::replace(&mut self.constraint, true);
        loop {
            // `requires !requires { typename Row::Key; };`
            if self.eat("!") {
                self.beyond();
            }
            match self.class(self.pos) {
                Class::Sign if self.at("(") => {
                    self.pos += 1;
                    let close = self.matching(self.pos - 1)?;
                    let folds = (self.pos..close).any(|index| self.sign(index, "..."));
                    self.enclosed(|skim| {
                        if folds {
                            return skim.parenthesized();
                        }
                        skim.conditional()?;
                        skim.expect(")")
                    })?;
                }
                Class::Key if self.at_word("requires") => {
                    self.requires_expression()?;
                }
                Class::Literal => self.pos += 1,
                _ => {
                    let path = self.path(true)?;
                    self.name_type(path)?;
                }
            }
            let joined = self.eat("&&") || self.eat("||");
            if !joined && !self.eat_word("and") && !self.eat_word("or") {
                break;
            }
        }
        self.constraint = constraint;
        Ok(())
    }
}

/// Facts of declarations.
impl<'a> Skim<'a> {
    /// Text and byte of the last name of a path.
    fn path_name(&self, path: Path) -> (String, usize) {
        let from = if path.last == Last::Destructor {
            path.name - 1
        } else {
            path.name
        };
        (self.slice(from, path.end).to_owned(), self.byte_of(from))
    }

    /// The class that a qualified name states: `Table<K>::Iterator` of `Table<K>::Iterator::next`.
    fn stated_owner(&self, declared: &Declarator) -> Option<String> {
        let Core::Path(path) = declared.core else {
            return None;
        };
        let (_, to) = path.scope?;
        let scopes: Vec<&str> = self
            .slice(path.start, to)
            .split("::")
            .map(str::trim)
            .filter(|scope| !scope.is_empty())
            .collect();
        Some(scopes.join("::"))
    }

    /// Name and byte of the function that a declarator declares. `member`: in a class.
    fn function_name(&self, declared: &Declarator, member: bool) -> Option<(String, usize)> {
        if declared.named() != Named::Function {
            return None;
        }
        match declared.core {
            Core::Name(name) => Some((self.txt(name).to_owned(), self.byte_of(name))),
            Core::Path(path) => match path.last {
                Last::Cast => None,
                Last::Template if member => None,
                _ => Some(self.path_name(path)),
            },
            Core::Nothing | Core::Other => None,
        }
    }

    fn type_text(&self, from: usize, to: usize) -> String {
        engine::declared_type(self.path, self.slice(from, to))
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    /// Binds the name of a declarator to its type.
    fn bind_declared(&mut self, start: usize, typed: Typed, declared: &Declarator) {
        let Some(name) = declared.value() else {
            return;
        };
        let type_name = match typed.base {
            _ if declared.named() == Named::Callable => facts::PATTERN_BINDING.to_owned(),
            Base::Conforms(protocol) if declared.wraps.is_empty() => {
                self.type_text(protocol, protocol + 1)
            }
            Base::Typeof(from, to) => {
                let operand = facts::normalize_space(self.slice(from, to));
                format!("{}{operand}", facts::TYPEOF_PREFIX)
            }
            _ => self.type_text(typed.start, typed.end),
        };
        self.bind(start, name, type_name);
    }

    /// Notes a member that holds a value.
    fn field_declared(&mut self, typed: Typed, declared: &Declarator) {
        let Some(name) = declared.value() else {
            return;
        };
        let (from, to) = match typed.base {
            Base::Conforms(protocol) if declared.wraps.is_empty() => (protocol, protocol + 1),
            _ => (typed.start, typed.end),
        };
        let type_name = if declared.named() == Named::Callable {
            String::new()
        } else {
            engine::field_type(self.path, self.slice(from, to))
        };
        self.fields.push(RawField {
            position: self.byte_of(name),
            name: self.txt(name).to_owned(),
            type_name,
        });
    }

    fn bind(&mut self, start: usize, name: usize, type_name: String) {
        self.bindings.push(RawBinding {
            position: self.byte_of(start),
            line: self.tok(start).line,
            name: self.txt(name).to_owned(),
            type_name,
        });
    }

    /// Adds the definition from the token `start` to in front of the current one.
    fn define_at(
        &mut self,
        start: usize,
        (name, name_byte): (String, usize),
        kind: SymKind,
        owner: Option<String>,
        body: Option<usize>,
        doc: String,
    ) {
        self.defs.push(RawDef {
            start: self.byte_of(start),
            end: self.end_before(self.pos),
            name,
            owner: owner.unwrap_or_default(),
            kind,
            name_byte,
            body: body.map(|body| self.byte_of(body)),
            doc,
            identity: None,
        });
    }

    /// The comments above an item, or above what it is the first part of: a template, or the
    /// declaration `struct row { .. } first;`.
    fn doc_for(&self, start: usize, listed: bool) -> String {
        let mut start = start;
        loop {
            let doc = self.own_doc(start, listed);
            if !doc.is_empty() {
                return doc;
            }
            let mut head = start;
            while head > 0
                && (matches!(self.class(head - 1), Class::Storage | Class::Qualifier)
                    || self.word_is(head - 1, "typedef"))
            {
                head -= 1;
            }
            let around = match self.templates.get(&head) {
                Some(&template) => template,
                None if head < start => head,
                None => return doc,
            };
            start = around;
        }
    }

    /// The comments above the item that ends in front of the current token.
    fn own_doc(&self, start: usize, listed: bool) -> String {
        // The comment of a friend stands above that word.
        let mut head = start;
        while head > 0
            && (self.word_is(head - 1, "friend")
                || head < start && self.class(head - 1) == Class::Storage)
        {
            head -= 1;
        }
        let (mut first, mut listed, mut behind) = (head, listed, self.pos);
        // The only item of an unnamed block on one line has the comments of the block.
        while first > 1 && self.sign(first - 1, "{") {
            let open = first - 1;
            let head = open - 1;
            if listed && self.sign(behind, ",") {
                behind += 1;
            }
            let of_type = self.class(head) == Class::Tag;
            let unnamed = of_type || self.cpp && self.word_is(head, "namespace");
            if !unnamed
                || !self.sign(behind, "}")
                || of_type && !self.sign(behind + 1, ";")
                || self.tok(head).line != self.tok(first).line
                || self.sig[first] != self.sig[open] + 1
                || self.sig[behind] != self.sig[behind - 1] + 1
            {
                break;
            }
            let inline =
                head > 0 && self.word_is(head, "namespace") && self.word_is(head - 1, "inline");
            first = head - usize::from(inline);
            behind += 1 + usize::from(of_type);
            listed = false;
        }
        self.doc_above(self.sig[first] as usize, listed)
    }

    /// The comments directly above the token `full`, on lines without a gap. `listed`: a comma
    /// stands between an item and its neighbor and is no part of either.
    fn doc_above(&self, full: usize, listed: bool) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut expected = self.toks[full].line;
        let bytes = self.text.as_bytes();
        for token in self.toks[..full].iter().rev() {
            let (start, end) = (token.start as usize, token.end as usize);
            let text = self.text.get(start..end).unwrap_or_default();
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                if listed && text == "," {
                    continue;
                }
                break;
            }
            let last = token.line + memchr::memchr_iter(b'\n', text.as_bytes()).count() as u32;
            let line = self.line_starts[token.line.max(1) as usize - 1];
            let trails = !bytes[line.min(start)..start]
                .iter()
                .all(u8::is_ascii_whitespace);
            if last + 1 < expected || trails || text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            lines.push(super::strip_comment(text));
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

    /// States what a declaration declares, once its semicolon is read. `tested`: it stands in the
    /// head of `if` or `while`, where the grammar has no initializers.
    fn declare(
        &mut self,
        start: usize,
        typed: Typed,
        items: &[(Declarator, Init)],
        place: Place,
        tested: bool,
    ) {
        let mut found: Option<(String, usize, SymKind)> = None;
        let mut owner = None;
        let automatic = if self.cpp {
            self.slice(typed.start, typed.end) == "auto"
        } else {
            typed.base == Base::Auto
        };
        for (declared, init) in items {
            let init = if tested { Init::Nothing } else { *init };
            let bare = declared.wraps.is_empty() && matches!(declared.core, Core::Name(_));
            if init == Init::Nothing
                && !tested
                && let Some((name, byte)) = self.function_name(declared, false)
            {
                found = Some((name, byte, SymKind::Fn));
                owner = self.stated_owner(declared).or(owner);
            }
            if let Some(name) = declared.value() {
                if place != Place::Block {
                    found = Some((self.txt(name).to_owned(), self.byte_of(name), SymKind::Var));
                }
                if !automatic {
                    self.bind_declared(start, typed, declared);
                } else if self.cpp && typed.base == Base::Auto {
                    self.bind_automatic(start, declared, init);
                }
            }
            // `Row row;`, `Row row(a, 3);` and `Row row = other;` construct one.
            let constructs = matches!(
                init,
                Init::Nothing | Init::Arguments | Init::Value(Shape::Name(_))
            );
            // `extern Row row;` names an object of another file.
            let elsewhere = (start..typed.start).any(|index| self.word_is(index, "extern"));
            if self.cpp && bare && constructs && !elsewhere {
                match typed.base {
                    Base::Plain(name) => self.emit(RefKind::Call, name, None, NO_ARITY),
                    Base::Scoped(from, to, name) => {
                        let qualifier = self.qualifier(from, to);
                        self.emit(RefKind::Call, name, qualifier, NO_ARITY);
                    }
                    _ => {}
                }
            }
        }
        if let Some((name, byte, kind)) = found {
            let doc = self.doc_for(start, false);
            self.define_at(start, (name, byte), kind, owner, None, doc);
        }
    }

    /// `auto row = Row(1);` and `auto *row = new Row;`
    fn bind_automatic(&mut self, start: usize, declared: &Declarator, init: Init) {
        let Core::Name(name) = declared.core else {
            return;
        };
        let type_name = match (init, declared.wraps.as_slice()) {
            (Init::Value(Shape::Call(callee)), [])
                if self
                    .txt(callee)
                    .starts_with(|first: char| first.is_ascii_uppercase()) =>
            {
                engine::type_name(self.txt(callee))
            }
            (Init::Value(Shape::New(from, to)), [] | [Wrap::Pointer]) => self.type_text(from, to),
            _ => return,
        };
        self.bind(start, name, type_name);
    }
}

/// Declarations.
impl<'a> Skim<'a> {
    /// Whether a function starts its body here. `plain`: its parameters are bare words.
    fn opens_body(&self, declared: &Declarator) -> bool {
        let Some(Wrap::Function { plain, .. }) = declared
            .wraps
            .iter()
            .find(|wrap| matches!(wrap, Wrap::Function { .. }))
        else {
            return false;
        };
        if self.at("{") {
            return true;
        }
        if self.cpp {
            return self.at_word("try") || self.at_defaulted(false);
        }
        *plain && self.starts_old_parameters()
    }

    /// `= default`, `= delete` and, for a member, `= 0`.
    fn at_defaulted(&self, member: bool) -> bool {
        self.at("=")
            && (matches!(self.txt(self.pos + 1), "default" | "delete")
                && matches!(self.class(self.pos + 1), Class::Statement | Class::Key)
                && (self.sign(self.pos + 2, ";") || self.sign(self.pos + 2, "("))
                || member
                    && self.class(self.pos + 1) == Class::Number
                    && self.sign(self.pos + 2, ";"))
    }

    /// `int run(a, b) int a; char *b; {`
    fn starts_old_parameters(&self) -> bool {
        match self.class(self.pos) {
            Class::Primitive | Class::Size | Class::Tag | Class::Qualifier => true,
            Class::Storage => self.at_word("register"),
            Class::Name => self.is_name(self.pos + 1) || self.sign(self.pos + 1, "*"),
            _ => false,
        }
    }

    /// The words in front of a declarator with their type. Only `auto` has `[a, b]` behind it.
    fn declared_type(&mut self) -> Bail<(Specs, Typed)> {
        let specs = self.specifiers()?;
        let mut typed = specs.typed.ok_or(())?;
        if let Base::Plain(name) = typed.base
            && !self.cpp
            && specs.start < typed.start
            && [";", "=", ","].iter().any(|sign| self.at(sign))
        {
            // `static a;` of old C, `auto a = 1;` of C23: the word is the name.
            self.beyond();
            self.emitted.pop();
            self.pos = name;
            typed.end = name;
            typed.base = Base::Auto;
            typed.certain = true;
        }
        if self.at("[") && typed.base != Base::Auto {
            return Err(());
        }
        Ok((specs, typed))
    }

    /// A declaration or a function with its type in front.
    fn declaration(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        let (specs, typed) = self.declared_type()?;
        if self.at(";") {
            // `struct row;`; a name alone is a value.
            if !typed.certain {
                return Err(());
            }
            let plain = matches!(self.class(typed.start), Class::Primitive | Class::Size);
            if start != typed.start || plain {
                self.beyond();
            }
            self.pos += 1;
            return Ok(());
        }
        if self.at("(") && !self.may_wrap(typed)? {
            return Err(());
        }
        let called = self.at("(") && self.reads_as_call(typed);
        let mut items: Vec<(Declarator, Init)> = Vec::new();
        loop {
            if !items.is_empty() && self.at("(") && !typed.certain {
                // `row *a = b, (c);` is an expression to the grammar.
                self.beyond();
            }
            let declared = self.declarator(Mode::Plain)?;
            if items.is_empty() && self.opens_body(&declared) {
                self.note_bare_parameters(&declared);
                return self.function_body(start, &specs, typed, &declared, false);
            }
            // `row *(a);` multiplies for the grammar.
            let grouped = matches!(
                declared.wraps.as_slice(),
                [Wrap::Pointer | Wrap::Reference, Wrap::Parenthesis, ..]
                    | [
                        Wrap::Pointer | Wrap::Reference,
                        Wrap::Function { plain: true, .. },
                        Wrap::Parenthesis,
                        ..
                    ]
            );
            // `Row *(^run)(Key) = ..` declares a block, whatever stands in its brackets.
            let block = declared
                .wraps
                .iter()
                .any(|wrap| matches!(wrap, Wrap::Block));
            if grouped && !typed.certain && !block && place == Place::Block {
                // A product is no place to assign to: `Row &(*pick)(Key) = first;`
                if !(self.at("=") && declared.named() == Named::Callable) {
                    return Err(());
                }
                self.beyond();
            }
            if self.objc && place == Place::Block && !typed.certain && !block {
                // `Row *(load)(void);` multiplies for the grammar.
                let wrapped = declared
                    .wraps
                    .iter()
                    .any(|wrap| matches!(wrap, Wrap::Parenthesis));
                if wrapped {
                    self.beyond();
                }
            }
            let init = self.initializer(&declared)?;
            items.push((declared, init));
            if !self.eat(",") {
                break;
            }
        }
        if !self.eat(";") {
            // `int run(int a) NOT_REACHED`: the macro writes the body.
            let last = self.pos - 1;
            let word = if self.sign(last, ")") {
                // `void run(int a) WHEN_ENABLED({}, ;)`
                self.matching(last)?.saturating_sub(1)
            } else {
                last
            };
            if !(self.is_name(word) && is_macro_like(self.txt(word)) && self.on_new_line(self.pos))
                || self.is_name(word - 1)
            {
                return Err(());
            }
            self.beyond();
        }
        if called {
            // The grammar calls `row (*run)(int)`.
            self.misread(start, self.pos);
        }
        if specs.convention && self.cpp {
            self.beyond();
        }
        self.declare(start, typed, &items, place, false);
        Ok(())
    }

    /// Whether the parenthesis behind a type can wrap a declarator: `row (*run)(int)`. `row(a)`
    /// calls, `int(a)` converts.
    fn may_wrap(&self, typed: Typed) -> Bail<bool> {
        let next = self.pos + 1;
        let close = self.matching(self.pos)?;
        let marked = self.wraps_declarator(next) && !self.sign(next, "(") && !self.sign(next, "[");
        let goes_on = self.sign(close + 1, "(") || self.sign(close + 1, "[");
        if marked && goes_on {
            return Ok(true);
        }
        // `number (lua_tonumber) (lua_State *L);` keeps a macro of that name away. In a function
        // only `static` or `const` in front tells it from a call.
        let guarded = self.is_name(next) && self.sign(next + 1, ")") && self.sign(close + 1, "(");
        let declares = !self.local
            || typed.start.checked_sub(1).is_some_and(|before| {
                matches!(self.class(before), Class::Storage | Class::Qualifier)
            });
        if guarded && declares {
            return Ok(true);
        }
        Ok(typed.certain && (goes_on || !self.cpp || self.txt(typed.start) == "typename"))
    }

    /// Whether the grammar takes the declarator in parentheses for a call.
    fn reads_as_call(&self, typed: Typed) -> bool {
        if self.objc && self.sign(self.pos + 1, "^") {
            return false;
        }
        let primitive = self.cpp && self.class(typed.end - 1) == Class::Primitive;
        (primitive || !typed.certain) && self.wraps_declarator(self.pos + 1)
    }

    /// What stands behind a declarator: `= 1`, `(a, b)`, `{a}`, `asm("name")`.
    fn initializer(&mut self, declared: &Declarator) -> Bail<Init> {
        if self.class(self.pos) == Class::Asm {
            self.assembly()?;
            if self.at("=") {
                self.beyond();
            }
        }
        while self.class(self.pos) == Class::Attribute
            || self.objc && self.class(self.pos) == Class::Qualifier
            || self.is_name(self.pos)
                && is_macro_like(self.txt(self.pos))
                && !declared
                    .wraps
                    .iter()
                    .any(|wrap| matches!(wrap, Wrap::Function { .. }))
        {
            let last = self.class(self.pos) == Class::Attribute
                && self.sign(self.behind_brackets(self.pos + 1), ";");
            if !(self.objc && last) {
                self.beyond();
            }
            if self.class(self.pos) == Class::Qualifier {
                // `Row *row __unused = nil;`
                self.pos += 1;
            } else if !self.attribute()? {
                self.stray_macro()?;
            }
        }
        let init = if self.eat("=") {
            if self.at("{") {
                self.list()?;
                Init::List
            } else {
                let shape = self.assignment()?;
                self.read(shape, Slot::Bare);
                Init::Value(shape)
            }
        } else if self.cpp && self.at("(") {
            let open = self.pos;
            self.arguments(false)?;
            // To the grammar `row a(b, sizeof(b));` declares a function.
            let called =
                |index: usize| self.class(index) == Class::Key && self.sign(index + 1, "(");
            if (open..self.pos).any(called) {
                self.beyond();
            }
            Init::Arguments
        } else if self.cpp && self.at("{") {
            self.list()?;
            Init::List
        } else {
            return Ok(Init::Nothing);
        };
        if self.class(self.pos) == Class::Attribute {
            self.beyond();
            self.attributes()?;
        }
        Ok(init)
    }

    /// The body of a function and what the head states.
    fn function_body(
        &mut self,
        start: usize,
        specs: &Specs,
        typed: Typed,
        declared: &Declarator,
        member: bool,
    ) -> Bail<()> {
        if !self.at("{") && !self.cpp {
            self.old_parameters(declared)?;
        }
        if self.at("=") && !member {
            self.beyond();
        }
        let direct = matches!(declared.wraps.first(), Some(Wrap::Function { .. }));
        let result = match typed.base {
            Base::Plain(name) if direct && self.cpp => Some((self.txt(name).to_owned(), None)),
            Base::Scoped(from, to, name) if direct && self.cpp => Some((
                self.txt(name).to_owned(),
                Some(self.slice(from, to).to_owned()),
            )),
            _ => None,
        };
        let body = self.body(result)?;
        match typed.base {
            Base::Plain(name) => self.result(start, name),
            Base::Struct(name) if !self.cpp => self.result(start, name),
            Base::Scoped(_, _, name) | Base::Global(name) => self.result(start, name),
            _ => {}
        }
        if specs.convention && self.cpp && body.is_none() {
            self.beyond();
        }
        if self.at(";") && matches!(declared.core, Core::Path(path) if path.levels > 1) {
            // `void a::b::run() {};` has a list for a value to the grammar.
            self.beyond();
        }
        self.define_function(start, declared, body);
        Ok(())
    }

    fn result(&mut self, start: usize, name: usize) {
        let row = (self.byte_of(start), self.txt(name).to_owned());
        self.returns.push(row);
    }

    fn define_function(&mut self, start: usize, declared: &Declarator, body: Option<usize>) {
        let Some(name) = self.function_name(declared, false) else {
            return;
        };
        // `TEST_F(Fixture, name) {` calls the methods of its fixture.
        let fixture = match declared.wraps.as_slice() {
            [Wrap::Function { first, .. }]
                if self.cpp
                    && matches!(
                        name.0.as_str(),
                        "TEST_F" | "TEST_P" | "TYPED_TEST" | "TYPED_TEST_P" | "TEST_CASE_METHOD"
                    ) =>
            {
                *first
            }
            _ => None,
        };
        let owner = self
            .stated_owner(declared)
            .or_else(|| fixture.map(|name| self.txt(name).to_owned()));
        let doc = self.doc_for(start, false);
        self.define_at(start, name, SymKind::Fn, owner, body, doc);
    }

    /// Reads `{ .. }`, `try { .. } catch ..` or `= default;` and tells where the body starts.
    fn body(&mut self, result: Option<(String, Option<String>)>) -> Bail<Option<usize>> {
        if self.eat("=") {
            self.pos += 1;
            if self.at("(") {
                // `= delete("reason")`
                self.beyond();
                self.pos = self.matching(self.pos)? + 1;
            }
            self.expect(";")?;
            return Ok(None);
        }
        let current = std::mem::replace(&mut self.current, result);
        let start = self.pos;
        let tried = self.cpp && self.eat_word("try");
        let read = if tried && self.at(":") {
            self.member_values().and_then(|()| self.block())
        } else {
            self.block()
        };
        self.current = current;
        read?;
        if tried {
            self.handlers()?;
        }
        Ok(Some(start))
    }

    /// The declarations of parameters that stand behind a head without types.
    fn old_parameters(&mut self, declared: &Declarator) -> Bail<()> {
        let Core::Name(name) = declared.core else {
            return Err(());
        };
        let (from, to) = (self.byte_of(name), self.end_before(self.pos));
        self.emitted
            .retain(|found| found.kind != RefKind::Type || found.byte < from || found.byte >= to);
        while !self.at("{") {
            self.declaration(Place::Block)?;
        }
        Ok(())
    }

    /// `typedef struct row row, *rows;`
    fn typedef(&mut self) -> Bail<()> {
        let start = self.pos;
        if self.at_word("__extension__") {
            self.pos += 1;
        }
        self.pos += 1;
        let specs = self.specifiers()?;
        let typed = specs.typed.ok_or(())?;
        if self.class(typed.end) == Class::Storage || self.class(typed.end) == Class::Attribute {
            self.beyond();
        }
        let mut found: Option<(String, usize)> = None;
        loop {
            let declared = self.declarator(Mode::Typedef)?;
            if let Core::Name(name) = declared.core {
                self.type_of(name);
            }
            if let Core::Name(name) = declared.core
                && declared.named() != Named::Nothing
            {
                found = Some((self.txt(name).to_owned(), self.byte_of(name)));
            }
            self.attributes()?;
            while self.is_name(self.pos) && is_macro_like(self.txt(self.pos)) {
                self.stray_macro()?;
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        if let Some(name) = found {
            let doc = self.doc_for(start, false);
            self.define_at(start, name, SymKind::Alias, None, None, doc);
        }
        Ok(())
    }

    /// `struct row { .. }`, `enum class kind : int`, `class API Row final : Base`
    fn tag(&mut self) -> Bail<Typed> {
        let start = self.pos;
        let word = self.txt(start);
        let kind = match word {
            "enum" => SymKind::Enum,
            "class" => SymKind::Class,
            _ => SymKind::Struct,
        };
        self.pos += 1;
        if kind == SymKind::Enum && self.cpp && (self.at_word("class") || self.at_word("struct")) {
            self.pos += 1;
        }
        loop {
            match self.class(self.pos) {
                Class::Attribute | Class::Declspec => {
                    if kind == SymKind::Enum {
                        self.beyond();
                    }
                    self.attribute()?;
                }
                Class::Key if matches!(self.txt(self.pos), "alignas" | "_Alignas") => {
                    self.alignment()?;
                    if !self.cpp {
                        self.beyond();
                    }
                }
                Class::Qualifier => {
                    self.beyond();
                    self.pos += 1;
                }
                // `class API Row`, `struct PACKED(4) row`
                Class::Name if self.names_tag_behind(self.pos) => self.stray_macro()?,
                _ if self.opens_attribute(self.pos) => {
                    if !self.cpp || kind == SymKind::Enum {
                        self.beyond();
                    }
                    self.attribute()?;
                }
                _ => break,
            }
        }
        let mut path = None;
        if self.is_name(self.pos) || self.cpp && self.at("::") {
            path = Some(self.path(true)?);
        } else if self.class(self.pos) == Class::Primitive || self.class(self.pos) == Class::Literal
        {
            self.beyond();
            self.pos += 1;
        } else if !self.at("{") && !self.at(":") {
            return Err(());
        }
        if self.is_final(self.pos) && (self.sign(self.pos + 1, "{") || self.sign(self.pos + 1, ":"))
        {
            self.pos += 1;
        }
        let derives = kind != SymKind::Enum && self.cpp && self.at(":") && self.names_bases();
        if kind == SymKind::Enum {
            self.enum_base()?;
        } else if derives {
            self.bases()?;
        }
        let body = self.pos;
        let opened = self.at("{");
        if derives && !opened {
            return Err(());
        }
        if opened {
            if kind == SymKind::Enum {
                self.enumerators()?;
            } else {
                self.members(path.map(|path| path.name))?;
            }
        } else if path.is_none() {
            return Err(());
        }
        if let Some(path) = path {
            self.name_type(path)?;
        }
        while self.class(self.pos) == Class::Attribute {
            self.attribute()?;
        }
        let plain = path.filter(|path| path.last == Last::Name);
        let named =
            plain.filter(|path| path.levels == 0 || path.levels == 1 && path.scope.is_some());
        if let Some(path) = named.filter(|_| opened) {
            let owner = path.scope.map(|(from, to)| self.slice(from, to).to_owned());
            let doc = self.doc_for(start, false);
            let name = self.path_name(path);
            self.define_at(start, name, kind, owner, Some(body), doc);
        }
        let mut typed = self.certain(start);
        if let Some(path) = plain.filter(|path| path.levels == 0 && word == "struct") {
            typed.base = Base::Struct(path.name);
        }
        Ok(typed)
    }

    /// Whether the word at `index` is a macro between `class` and the name of the class.
    fn names_tag_behind(&self, index: usize) -> bool {
        let mut next = index + 1;
        if self.sign(next, "(") {
            next = self.behind_brackets(next);
        }
        if !self.is_name(next) {
            return false;
        }
        let sure = is_macro_like(self.txt(index));
        let mut behind = next + 1;
        if self.cpp && sure && self.sign(behind, "<") {
            behind = self.behind_angles(behind).unwrap_or(behind);
        }
        // `enum kind a : 3;` is a member and has no base.
        let derives = self.cpp
            && self.sign(behind, ":")
            && (matches!(
                self.txt(behind + 1),
                "public" | "private" | "protected" | "virtual"
            ) || sure && self.class(behind + 1) != Class::Number);
        if self.sign(behind, "{") || derives {
            // `class Row final {`; `struct row next{1};` in a function declares a value.
            let value = self.cpp && self.local && !sure && !derives;
            return !self.is_final(next) && !value;
        }
        self.is_final(behind)
            || self.word_is(index - 1, "class")
                && sure
                && !is_macro_like(self.txt(next))
                && self.sign(behind, ";")
    }

    /// `: unsigned char` behind the name of an enum.
    fn enum_base(&mut self) -> Bail<()> {
        if !self.at(":") {
            return Ok(());
        }
        // `enum kind a : 3;` never gets here: the name of the member stands in between.
        self.pos += 1;
        let typed = self.specifiers()?.typed.ok_or(())?;
        if self.objc && self.sign(typed.start - 1, ":") && self.word_is(typed.start - 2, "enum") {
            // `enum : int { .. }`: the grammar takes any word for a name here.
            self.misread(typed.start, typed.end);
        }
        let named = self.objc && matches!(typed.base, Base::Plain(_));
        if !self.cpp && self.class(typed.start) != Class::Primitive && !named {
            self.beyond();
        }
        Ok(())
    }

    /// Whether the colon here starts a list of base classes and no width of bits.
    fn names_bases(&self) -> bool {
        self.class(self.pos + 1) != Class::Number
    }

    /// `: public Base, private virtual ns::Other<T>`
    fn bases(&mut self) -> Bail<()> {
        self.pos += 1;
        loop {
            self.attributes()?;
            while matches!(
                self.txt(self.pos),
                "public" | "private" | "protected" | "virtual"
            ) {
                self.pos += 1;
            }
            if self.at_word("typename") {
                self.beyond();
                self.pos += 1;
            }
            let stray = self.is_name(self.pos) && self.is_name(self.pos + 1);
            if stray {
                self.stray_macro()?;
            }
            let deduced =
                self.at_word("decltype") && !self.sign(self.behind_brackets(self.pos + 1), "::");
            if deduced {
                self.beyond();
                self.decltype()?;
            } else {
                let path = self.path(true)?;
                self.name_type(path)?;
                let direct = path.levels == 1 && path.scope.is_some() && path.last == Last::Name;
                if path.levels == 0 {
                    self.emit(RefKind::Inherit, path.name, None, 0);
                } else if let Some((from, to)) = path.scope.filter(|_| direct) {
                    let qualifier = self.qualifier(from, to);
                    self.emit(RefKind::Inherit, path.name, qualifier, 0);
                }
            }
            if self.at("(") {
                // `BASE(row)` writes a base class.
                self.beyond();
                self.pos = self.matching(self.pos)? + 1;
            }
            self.eat("...");
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    fn enumerators(&mut self) -> Bail<()> {
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let mut open = Conditions::new();
        // An item since the last line of a condition has a comma.
        let mut commas = false;
        loop {
            let turned = self.turns(&mut open);
            commas &= !turned;
            if turned && self.objc {
                // The grammar of Objective-C knows few of these.
                self.beyond();
            }
            if self.pos == close {
                break;
            }
            self.enumerator()?;
            if self.eat(",") {
                commas = true;
                continue;
            }
            // `ROWS(X)` writes several with their commas.
            let called = self.sign(self.pos - 1, ")");
            let turns = self.events.iter().any(|event| event.at == self.pos);
            // `LAST = 4` and `OLD_NAME(4)` on the next line, which brings its comma.
            let brought = self.is_name(self.pos)
                && self.sign(self.pos + 1, "(")
                && is_macro_like(self.txt(self.pos))
                && self.on_new_line(self.pos);
            if brought {
                self.beyond();
            }
            if self.pos != close && !called && !turns && !brought {
                return Err(());
            }
            if commas && !open.is_empty() {
                // The grammar takes a last one without a comma in a branch only when it is alone.
                self.beyond();
            }
        }
        self.pos += 1;
        Ok(())
    }

    fn enumerator(&mut self) -> Bail<()> {
        let start = self.pos;
        if !self.is_name(start) && self.class(start) != Class::Literal {
            return Err(());
        }
        if self.sign(start + 1, "(") {
            return self.stray_macro();
        }
        self.pos += 1;
        if self.opens_attribute(self.pos) || self.class(self.pos) == Class::Attribute {
            self.attributes()?;
            // The grammar of Objective-C takes one, but not in front of a value.
            if !self.objc || self.at("=") || self.sign(self.pos - 1, "]") {
                self.beyond();
            }
        }
        while self.is_name(self.pos) {
            self.stray_macro()?;
        }
        if self.eat("=") {
            self.enclosed(Self::assignment)?;
        }
        let doc = self.doc_for(start, true);
        let name = (self.txt(start).to_owned(), self.byte_of(start));
        self.define_at(start, name, SymKind::Const, None, None, doc);
        Ok(())
    }

    /// The members of a class. `owner` is the token of its name.
    fn members(&mut self, owner: Option<usize>) -> Bail<()> {
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let (around, local) = (self.owner, self.local);
        let (angle, constraint) = (self.angle, self.constraint);
        (self.owner, self.local) = (owner, false);
        (self.angle, self.constraint) = (false, false);
        let mut open = Conditions::new();
        let read = self.deeper(|skim| {
            loop {
                skim.turns(&mut open);
                if skim.pos >= close {
                    return (skim.pos == close).then_some(()).ok_or(());
                }
                skim.member()?;
            }
        });
        (self.owner, self.local) = (around, local);
        (self.angle, self.constraint) = (angle, constraint);
        self.pos += 1;
        read
    }

    fn member(&mut self) -> Bail<()> {
        let start = self.pos;
        if self.eat(";") {
            if !self.cpp {
                self.beyond();
            }
            return Ok(());
        }
        if self.cpp && self.class(start) == Class::Key {
            match self.txt(start) {
                "public" | "private" | "protected" => {
                    self.pos += 1;
                    if self.is_name(self.pos) {
                        // `public slots:`
                        self.beyond();
                        self.pos += 1;
                    }
                    return self.expect(":");
                }
                "using" => return self.using(),
                "typedef" => return self.typedef(),
                "template" => return self.template(true),
                "static_assert" => return self.static_assertion(),
                _ => {}
            }
        }
        if self.cpp && self.befriends() {
            return self.friend();
        }
        if self.class(start) == Class::Object {
            return self.class_fields();
        }
        if self.is_name(start) {
            if self.sign(start + 1, ":") {
                // `signals:`
                self.beyond();
                self.pos += 2;
                return Ok(());
            }
            if self.member_macro()? {
                return Ok(());
            }
        }
        if self.cpp && self.constructs(true) {
            return self.constructor(true);
        }
        if self.cpp && self.is_name(start) && self.sign(start + 1, "(") {
            let behind = self.matching(start + 1)? + 1;
            if self.sign(behind, "{") {
                return self.called_function(true);
            }
        }
        self.field()
    }

    /// Whether `friend` stands here, behind other words perhaps.
    fn befriends(&self) -> bool {
        let mut at = self.pos;
        // `API friend bool operator==(..)`
        while matches!(self.class(at), Class::Storage | Class::Qualifier)
            || self.is_name(at) && is_macro_like(self.txt(at))
        {
            at += 1;
        }
        self.word_is(at, "friend")
    }

    /// `Q_OBJECT` or `DISALLOW_COPY(Row);` in place of a member. True when it was one.
    fn member_macro(&mut self) -> Bail<bool> {
        let start = self.pos;
        let owner = self.owner.map(|owner| self.txt(owner));
        if owner == Some(self.txt(start)) {
            return Ok(false);
        }
        let call = self.sign(start + 1, "(");
        let behind = if call {
            self.matching(start + 1)? + 1
        } else {
            start + 1
        };
        // `CommonHeader;` stands for members.
        let ends = self.sign(behind, ";");
        let alone = self.on_new_line(behind) || self.sign(behind, "}");
        let another = match self.class(behind) {
            Class::Sign => matches!(self.txt(behind), "}" | "~") || self.opens_attribute(behind),
            // `DEPRECATED(3.11.0, to_text())` and `operator text() const`
            Class::Key => {
                call && is_macro_like(self.txt(start))
                    || !matches!(self.txt(behind), "operator" | "alignas")
            }
            Class::Name => {
                self.is_specifier_macro(start)
                    || call
                    || self.follows_macro(start)
                    || self.cpp && self.constructs_at(behind)
            }
            Class::Bad => false,
            _ => self.is_specifier_macro(start) || call,
        };
        if !(ends || alone && another) || is_typeof(self.txt(start)) {
            return Ok(false);
        }
        self.stray_macro()?;
        if ends {
            self.pos += 1;
        }
        Ok(true)
    }

    /// Whether the macro at `start` and the word on the next line are two macros in a row.
    fn follows_macro(&self, start: usize) -> bool {
        let next = start + 1;
        // `PUSH_WARNINGS` and `IGNORE("-Wall")` on the next line
        let behind = if self.sign(next + 1, "(") {
            self.behind_brackets(next + 1)
        } else {
            next + 1
        };
        is_macro_like(self.txt(start))
            && self.is_name(next)
            && is_macro_like(self.txt(next))
            && (self.on_new_line(behind) || self.sign(behind, "}"))
    }

    /// `int a : 3, *b;`, `static const int limit = 5;`, `row *next() const { .. }`
    fn field(&mut self) -> Bail<()> {
        let start = self.pos;
        let specs = self.specifiers()?;
        let typed = specs.typed.ok_or(())?;
        if self.eat(";") {
            // `struct { int a; };`
            return typed.certain.then_some(()).ok_or(());
        }
        // `Row (max)() const;` keeps a macro `max` away.
        let guarded = self.cpp
            && self.is_name(self.pos + 1)
            && self.sign(self.pos + 2, ")")
            && self.sign(self.pos + 3, "(");
        if !typed.certain && self.at("(") && !guarded && !self.wraps_declarator(self.pos + 1) {
            return Err(());
        }
        let mut items: Vec<Declarator> = Vec::new();
        loop {
            let declared = self.declarator(Mode::Field)?;
            let function = self.function_name(&declared, true).is_some();
            // The grammar takes `= 0` for the value of a member.
            let opens = self.at("{") || self.at_word("try") || self.at_defaulted(false);
            if self.cpp && items.is_empty() && function && opens {
                return self.function_body(start, &specs, typed, &declared, true);
            }
            self.field_value(&declared)?;
            items.push(declared);
            if !self.eat(",") {
                break;
            }
        }
        while self.class(self.pos) == Class::Attribute {
            self.attribute()?;
        }
        while self.is_name(self.pos) {
            self.stray_macro()?;
        }
        self.expect(";")?;
        self.declare_fields(start, &specs, typed, &items);
        Ok(())
    }

    /// `: 3`, `= 1` or `{1}` behind a member.
    fn field_value(&mut self, declared: &Declarator) -> Bail<()> {
        while self.is_name(self.pos) && is_macro_like(self.txt(self.pos)) {
            self.stray_macro()?;
        }
        if self.eat(":") {
            if declared.core == Core::Nothing {
                self.beyond();
            }
            self.conditional()?;
            if self.at("=") || self.at("{") {
                self.beyond();
            }
        }
        if self.cpp && self.at("{") {
            self.list()?;
        } else if self.cpp && self.eat("=") {
            if self.at("{") {
                self.list()?;
            } else {
                self.assignment()?;
            }
        }
        Ok(())
    }

    fn declare_fields(&mut self, start: usize, specs: &Specs, typed: Typed, items: &[Declarator]) {
        let mut found: Option<(String, usize, SymKind)> = None;
        for declared in items {
            if let Some((name, byte)) = self.function_name(declared, true).filter(|_| self.cpp) {
                found = Some((name, byte, SymKind::Method));
            }
            self.field_declared(typed, declared);
            if let Some(name) = declared.value().filter(|_| self.cpp && specs.is_static) {
                let kind = if specs.constant {
                    SymKind::Const
                } else {
                    SymKind::Var
                };
                found = Some((self.txt(name).to_owned(), self.byte_of(name), kind));
            }
        }
        if let Some((name, byte, kind)) = found {
            let doc = self.doc_for(start, false);
            self.define_at(start, (name, byte), kind, None, None, doc);
        }
    }
}

/// Declarations of C++ alone.
impl<'a> Skim<'a> {
    /// Whether a constructor, a destructor or a conversion starts here, behind other words perhaps.
    fn constructs(&self, member: bool) -> bool {
        let mut at = self.pos;
        loop {
            match self.class(at) {
                Class::Storage | Class::Qualifier | Class::Convention => at += 1,
                Class::Attribute | Class::Declspec => at = self.behind_brackets(at + 1),
                Class::Key if self.word_is(at, "virtual") => at += 1,
                Class::Key if self.word_is(at, "explicit") => {
                    at += 1;
                    if self.sign(at, "(") {
                        at = self.behind_brackets(at);
                    }
                }
                _ if self.opens_attribute(at) => at = self.behind_brackets(at),
                Class::Name
                    if self.is_name(at + 1) && self.names_constructor(at + 1, member, false) =>
                {
                    return true;
                }
                // `CONSTEVAL INLINE Row(int id)`
                Class::Name
                    if is_macro_like(self.txt(at))
                        && (self.is_name(at + 1)
                            || self.sign(at + 1, "~")
                            || self.word_is(at + 1, "operator")
                            || self.word_is(at + 1, "explicit")
                            || self.word_is(at + 1, "virtual")) =>
                {
                    at += 1;
                }
                _ => return self.names_constructor(at, member, true),
            }
            if at >= self.sig.len() {
                return false;
            }
        }
    }

    fn constructs_at(&self, index: usize) -> bool {
        self.names_constructor(index, true, false)
    }

    /// Whether the name at `index` has no type in front of it: `Row(`, `~Row(`, `Row::Row(`,
    /// `operator bool(`. `first`: no other word stands in front, so `Row::run(a) {` is one as well.
    fn names_constructor(&self, index: usize, member: bool, first: bool) -> bool {
        let mut at = index + usize::from(self.sign(index, "::"));
        let mut scope: Option<&str> = self.owner.filter(|_| member).map(|owner| self.txt(owner));
        loop {
            if self.sign(at, "~") {
                return self.is_name(at + 1) && self.sign(at + 2, "(");
            }
            if self.word_is(at, "operator") {
                return match self.class(at + 1) {
                    Class::Sign => self.sign(at + 1, "::"),
                    Class::Text | Class::Operator => false,
                    Class::Key => matches!(self.txt(at + 1), "auto" | "decltype" | "typename"),
                    _ => true,
                };
            }
            if !self.is_name(at) {
                return false;
            }
            let name = self.txt(at);
            at += 1;
            if self.sign(at, "<") {
                match self.behind_angles(at) {
                    Some(behind) => at = behind,
                    None => return false,
                }
            }
            if self.sign(at, "(") {
                let behind = self.behind_brackets(at);
                if self.wraps_declarator(at + 1) && self.sign(behind, "(") {
                    // `Row (*run)(int);`
                    return false;
                }
                let opens = self.sign(behind, "{") || self.sign(behind, ":");
                return scope == Some(name) || first && !member && scope.is_some() && opens;
            }
            if !self.sign(at, "::") {
                return false;
            }
            scope = Some(name);
            at += 1;
        }
    }

    /// A function without a type in front: constructors, destructors, conversions, guides of
    /// deduction and functions that a macro writes.
    fn constructor(&mut self, member: bool) -> Bail<()> {
        let start = self.pos;
        loop {
            match self.class(self.pos) {
                Class::Storage | Class::Qualifier | Class::Convention => self.pos += 1,
                Class::Attribute | Class::Declspec => {
                    self.attribute()?;
                }
                Class::Key if self.at_word("virtual") => self.pos += 1,
                Class::Key if self.at_word("explicit") => {
                    self.pos += 1;
                    if self.eat("(") {
                        self.enclosed(Self::expression)?;
                        self.expect(")")?;
                    }
                }
                _ if self.opens_attribute(self.pos) => {
                    self.attribute()?;
                }
                Class::Name
                    if self.is_name(self.pos + 1)
                        || is_macro_like(self.txt(self.pos))
                            && (self.class(self.pos + 1) == Class::Key
                                || self.sign(self.pos + 1, "~")) =>
                {
                    self.stray_macro()?;
                }
                _ => break,
            }
        }
        let path = self.path(true)?;
        let function = self.function(Mode::Plain)?;
        let mut declared = Declarator {
            wraps: SmallVec::new(),
            core: if path.levels == 0 && path.last == Last::Name {
                Core::Name(path.name)
            } else {
                Core::Path(path)
            },
            pack: false,
        };
        declared.wraps.push(function);
        if self.eat(";") {
            // `Row::~Row();` outside of the class is an expression.
            if path.last == Last::Cast || path.last == Last::Destructor && path.scope.is_some() {
                return Ok(());
            }
            let Some(name) = self.function_name(&declared, false) else {
                return Ok(());
            };
            let owner = self.stated_owner(&declared);
            let doc = self.doc_for(start, false);
            self.define_at(start, name, SymKind::Fn, owner, None, doc);
            return Ok(());
        }
        if self.at(":") {
            self.member_values()?;
        }
        if !(self.at("{") || self.at_word("try") || self.at_defaulted(member || self.cpp)) {
            return Err(());
        }
        // The grammar has a `try` with initializers in it, which is no body.
        let own_try = self.at_word("try") && path.last != Last::Cast;
        let body = self.body(None)?;
        self.define_function(start, &declared, body.filter(|_| !own_try));
        Ok(())
    }

    /// `: a(1), Base<T>{b}`
    fn member_values(&mut self) -> Bail<()> {
        self.expect(":")?;
        loop {
            while self.is_name(self.pos)
                && is_macro_like(self.txt(self.pos))
                && self.is_name(self.behind_brackets(self.pos + 1))
            {
                // `PUSH_WARNINGS(4355) row_(this)`
                self.stray_macro()?;
            }
            self.path(true)?;
            if self.at("(") {
                self.arguments(false)?;
            } else {
                self.list()?;
            }
            self.eat("...");
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    /// `friend class Row;`, `friend void swap(Row &a);`
    fn friend(&mut self) -> Bail<()> {
        while !self.at_word("friend") {
            if !self.at_word("constexpr") {
                self.beyond();
            }
            self.pos += 1;
        }
        self.pos += 1;
        let named = self.attempt(|skim| {
            let specs = skim.specifiers()?;
            specs.typed.ok_or(())?;
            skim.expect(";")
        });
        if named.is_some() {
            return Ok(());
        }
        if self.constructs(false) {
            return self.constructor(false);
        }
        self.declaration(Place::File)
    }

    /// `using namespace a;`, `using a::b;`, `using Row = b<c>;`
    /// `row *nullable`: a macro behind the pointer names nothing.
    fn type_name_marked(&mut self) -> Bail<()> {
        let plain = self.attempt(|skim| {
            skim.type_name()?;
            skim.at(";").then_some(()).ok_or(())
        });
        if plain.is_some() {
            return Ok(());
        }
        self.beyond();
        self.specifiers()?.typed.ok_or(())?;
        self.declarator(Mode::Parameter).map(|_| ())
    }

    fn using(&mut self) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        // `using size_t = unsigned;` names a word that is a type elsewhere.
        let known = self.class(self.pos) == Class::Primitive;
        if (self.is_name(self.pos) || known)
            && (self.sign(self.pos + 1, "=") || self.opens_attribute(self.pos + 1))
        {
            if known {
                self.beyond();
            }
            let name = self.pos;
            self.pos += 1;
            self.attributes()?;
            self.expect("=")?;
            self.type_of(name);
            self.type_name_marked()?;
            self.expect(";")?;
            let doc = self.doc_for(start, false);
            let name = (self.txt(name).to_owned(), self.byte_of(name));
            self.define_at(start, name, SymKind::Alias, None, None, doc);
            return Ok(());
        }
        if self.at_word("namespace") || self.at_word("enum") {
            self.pos += 1;
        }
        loop {
            if self.eat_word("typename") {
                self.beyond();
            }
            let path = self.path(true)?;
            if path.last == Last::Template || path.last == Last::Cast {
                self.beyond();
            }
            if self.eat("...") {
                self.beyond();
            }
            if !self.eat(",") {
                break;
            }
            self.beyond();
        }
        self.attributes()?;
        self.expect(";")
    }

    fn static_assertion(&mut self) -> Bail<()> {
        self.pos += 1;
        self.expect("(")?;
        self.enclosed(|skim| {
            skim.assignment()?;
            if skim.eat(",") {
                if skim.class(skim.pos) != Class::Text {
                    skim.beyond();
                }
                skim.assignment()?;
            }
            skim.expect(")")
        })?;
        self.expect(";")
    }

    /// `template <typename T> ..`, `template class Row<int>;`
    fn template(&mut self, member: bool) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        if !self.at("<") {
            // The grammar knows this form for functions only and states nothing for it.
            if self.constructs(false) {
                self.beyond();
                let defs = self.defs.len();
                self.constructor(false)?;
                self.defs.truncate(defs);
                return Ok(());
            }
            let specs = self.specifiers()?;
            specs.typed.ok_or(())?;
            if self.eat(";") {
                self.beyond();
                return Ok(());
            }
            self.declarator(Mode::Plain)?;
            return self.expect(";");
        }
        self.template_parameters()?;
        if self.at_word("requires") {
            self.requires_clause()?;
        }
        self.templates.insert(self.pos, start);
        if self.at_word("template") {
            return self.deeper(|skim| skim.template(member));
        }
        if self.at_word("concept") {
            self.pos += 1;
            self.name()?;
            self.expect("=")?;
            self.expression()?;
            return self.expect(";");
        }
        if self.at_word("using") {
            return self.using();
        }
        if self.befriends() {
            return self.friend();
        }
        if self.constructs(member) || self.guides() {
            return self.constructor(member);
        }
        // The grammar has no members here, so a method is a function in a class.
        self.declaration(Place::File)
    }

    /// `Row(T) -> Row<T>;`
    fn guides(&self) -> bool {
        let at = self.pos + usize::from(self.word_is(self.pos, "explicit"));
        self.is_name(at)
            && self.sign(at + 1, "(")
            && self
                .matching(at + 1)
                .is_ok_and(|close| self.sign(close + 1, "->"))
    }

    /// `<typename T, class... U, int N = 3, template <class> class V>`
    fn template_parameters(&mut self) -> Bail<()> {
        self.expect("<")?;
        let (angle, constraint) = (self.angle, self.constraint);
        (self.angle, self.constraint) = (true, false);
        while !self.at(">") {
            self.deeper(Self::template_parameter)?;
            if self.eat(",") == self.closes_angle() {
                return Err(());
            }
        }
        self.pos += 1;
        (self.angle, self.constraint) = (angle, constraint);
        Ok(())
    }

    fn template_parameter(&mut self) -> Bail<()> {
        if self.eat_word("template") {
            self.template_parameters()?;
            if !self.at_word("typename") && !self.at_word("class") {
                return Err(());
            }
        }
        if self.at_word("typename") || self.at_word("class") {
            let mut next = self.pos + 1;
            let pack = self.sign(next, "...");
            next += usize::from(pack);
            let name = Some(next).filter(|&name| self.is_name(name));
            next += usize::from(name.is_some());
            if [",", ">", "="].iter().any(|sign| self.sign(next, sign)) {
                self.pos = next;
                if let Some(name) = name {
                    self.type_of(name);
                }
                if self.eat("=") {
                    if pack {
                        return Err(());
                    }
                    let specs = self.specifiers()?;
                    let typed = specs.typed.ok_or(())?;
                    let declared = self.declarator(Mode::Parameter)?;
                    // The grammar takes a bare type here.
                    if self.pos != typed.end || specs.start != typed.start {
                        self.beyond();
                    }
                    if declared.core != Core::Nothing {
                        return Err(());
                    }
                }
                return Ok(());
            }
        }
        if self.is_name(self.pos) && self.sign(self.pos + 1, "(") {
            // `ENABLE_IF(sizeof(T) > 1)`
            let behind = self.behind_brackets(self.pos + 1);
            if self.sign(behind, ",") || self.sign(behind, ">") {
                let close = behind - 1;
                self.beyond();
                self.pos += 2;
                self.enclosed(|skim| skim.scrap(close))?;
                self.pos = behind;
                return Ok(());
            }
        }
        self.parameter().map(|_| ())
    }

    /// `namespace a::b { .. }`, `namespace a = b;`
    fn namespace(&mut self) -> Bail<()> {
        let start = self.pos;
        self.eat_word("inline");
        self.pos += 1;
        self.attributes()?;
        let mut names: SmallVec<[usize; 4]> = SmallVec::new();
        while self.is_name(self.pos) || self.at("::") || self.at_word("inline") {
            if self.is_name(self.pos) {
                names.push(self.pos);
            }
            self.pos += 1;
        }
        if self.eat("=") {
            let target = self.path(true)?;
            if target.last != Last::Name {
                return Err(());
            }
            return self.expect(";");
        }
        if self.opens_attribute(self.pos) || self.class(self.pos) == Class::Attribute {
            self.beyond();
            self.attributes()?;
        }
        let nested = (start..self.pos).any(|index| self.sign(index, "::"));
        if !nested && names.len() > 1 {
            // `namespace a VISIBLE {`
            self.beyond();
        }
        let body = self.pos;
        self.items(Place::Listed)?;
        if let Some(&name) = names.first().filter(|_| !nested) {
            let doc = self.doc_for(start, false);
            let name = (self.txt(name).to_owned(), self.byte_of(name));
            self.define_at(start, name, SymKind::Mod, None, Some(body), doc);
        }
        Ok(())
    }

    /// `import <row>;`, `export module a.b:part;` in front of all declarations.
    fn module(&mut self) -> Bail<bool> {
        if self.local || !self.defs.is_empty() {
            return Ok(false);
        }
        let start = self.pos;
        let exported = self.at_word("export");
        let at = start + usize::from(exported);
        let word = self.txt(at);
        let names = match word {
            "module" => self.is_name(at + 1) || self.sign(at + 1, ";") || self.sign(at + 1, ":"),
            "import" => {
                self.is_name(at + 1)
                    || self.class(at + 1) == Class::Text
                    || self.sign(at + 1, "<")
                    || self.sign(at + 1, ":")
            }
            _ => false,
        };
        if !names || !self.is_name(at) || self.sign(at + 2, "=") || self.sign(at + 2, "(") {
            return Ok(false);
        }
        self.beyond();
        self.pos = at + 1;
        let unit = self.pos;
        while !self.at(";") {
            let known = matches!(self.class(self.pos), Class::Name | Class::Text)
                || self.class(self.pos) == Class::Sign && !matches!(self.txt(self.pos), "{" | "}");
            if !known {
                return Err(());
            }
            self.pos += 1;
        }
        let path = self.slice(unit, self.pos);
        if word == "import"
            && path.starts_with(['"', '<'])
            && let ImportExpansion::Text(expand) = self.hooks.expand_import
        {
            let imports = expand(path, self.tok(start).line, exported);
            self.written.imports.extend(imports);
        }
        self.pos += 1;
        Ok(true)
    }
}

/// Items and statements.
impl<'a> Skim<'a> {
    /// `{ .. }` with declarations and statements.
    fn items(&mut self, place: Place) -> Bail<()> {
        if !self.at("{") {
            return Err(());
        }
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let mut open = Conditions::new();
        self.enclosed(|skim| {
            loop {
                skim.turns(&mut open);
                if skim.pos >= close {
                    break;
                }
                skim.item(place)?;
            }
            (skim.pos == close).then_some(()).ok_or(())
        })?;
        self.pos += 1;
        Ok(())
    }

    fn block(&mut self) -> Bail<()> {
        let local = std::mem::replace(&mut self.local, true);
        let read = self.items(Place::Block);
        self.local = local;
        read
    }

    /// One declaration or statement.
    fn item(&mut self, place: Place) -> Bail<()> {
        self.deeper(|skim| skim.one_item(place))
    }

    fn one_item(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        let word = self.txt(start);
        if self.objc && self.opens_object() {
            return self.object_item(place);
        }
        #[cfg(feature = "lang-objc")]
        if self.objc && self.loose_item(place)? {
            return Ok(());
        }
        match self.class(start) {
            Class::Statement => return self.statement(),
            Class::Sign if word == ";" => {
                self.pos += 1;
                return Ok(());
            }
            Class::Sign if word == "{" => return self.block(),
            Class::Attribute => {
                // `__attribute__((fallthrough));`
                let alone = self.attempt(|skim| {
                    skim.attributes()?;
                    skim.expect(";")
                });
                if alone.is_some() {
                    self.beyond();
                    return Ok(());
                }
                // `NS_SWIFT_NAME(Key)` above a `typedef`
                let mut behind = start;
                while self.class(behind) == Class::Attribute {
                    behind = self.behind_brackets(behind + 1);
                }
                if self.objc && self.word_is(behind, "typedef") {
                    self.beyond();
                    self.attributes()?;
                    return self.item(place);
                }
            }
            Class::Asm => {
                self.assembly()?;
                if !self.eat(";") {
                    self.beyond();
                }
                return Ok(());
            }
            Class::Storage if word == "extern" => {
                if self.class(start + 1) == Class::Text {
                    self.pos += 2;
                    if self.at("{") {
                        return self.items(Place::Listed);
                    }
                    if self.at(";") {
                        return Err(());
                    }
                    let place = if place == Place::Block || self.objc {
                        place
                    } else {
                        Place::File
                    };
                    return self.item(place);
                }
                if self.word_is(start + 1, "template") && self.cpp {
                    self.beyond();
                    self.pos += 1;
                    return self.template(false);
                }
            }
            Class::Storage | Class::Qualifier if self.stores_macro(start) => {
                // `static DEFINE_MUTEX(lock);`, `const DESCRIPTOR(table, "a");`
                while matches!(self.class(self.pos), Class::Storage | Class::Qualifier) {
                    self.pos += 1;
                }
                let name = self.pos;
                let behind = self.behind_brackets(name + 1);
                if self.sign(behind, "{") {
                    // `static ALLOCATE(load) {`
                    return self.called_function(false);
                }
                self.stray_macro()?;
                if !self.eat(";") {
                    // The macro writes the whole declaration.
                    self.beyond();
                }
                return Ok(());
            }
            Class::Qualifier if word == "__extension__" && self.word_is(start + 1, "typedef") => {
                return self.typedef();
            }
            Class::Qualifier if word == "__extension__" && self.word_is(start + 1, "using") => {
                self.beyond();
                self.pos += 1;
                return self.using();
            }
            Class::Storage if word == "inline" && self.word_is(start + 1, "namespace") => {
                return self.namespace();
            }
            Class::Key => match word {
                "typedef" => return self.typedef(),
                "namespace" => return self.namespace(),
                "using" => return self.using(),
                "template" => return self.template(false),
                "static_assert" => return self.static_assertion(),
                _ => {}
            },
            Class::Sign if self.opens_attribute(start) => {
                let statement = self.attempt(|skim| {
                    skim.attributes()?;
                    match skim.class(skim.pos) {
                        Class::Statement => skim.statement(),
                        Class::Sign if skim.at(";") || skim.at("{") => skim.item(place),
                        _ => Err(()),
                    }
                });
                if statement.is_some() || self.attempt(|skim| skim.declaration(place)).is_some() {
                    return Ok(());
                }
                self.attributes()?;
                return self.item(place);
            }
            Class::Name => {
                if self.sign(start + 1, ":") {
                    return if place == Place::Block {
                        self.label()
                    } else {
                        Err(())
                    };
                }
                if self.cpp && matches!(word, "import" | "module" | "export") {
                    if self.module()? {
                        return Ok(());
                    }
                    if word == "export" {
                        self.beyond();
                        self.pos += 1;
                        return if self.at("{") {
                            self.items(Place::Listed)
                        } else {
                            self.item(place)
                        };
                    }
                }
                if word == "__label__" {
                    self.beyond();
                    self.pos += 1;
                    while self.name().is_ok() && self.eat(",") {}
                    return self.expect(";");
                }
                if let Some(read) = self.macro_item(place) {
                    return read;
                }
            }
            _ => {}
        }
        if self.cpp && place != Place::Block && self.constructs(false) {
            return self.constructor(false);
        }
        if self.is_name(start) && self.sign(start + 1, "{") {
            // `forever { .. }`, unless it is a value like `row{1};`
            let read = self.attempt(|skim| skim.expression_statement(place));
            if read.is_some() {
                return Ok(());
            }
            self.stray_macro()?;
            return self.block();
        }
        self.declaration_or_expression(place)
    }

    fn stores_macro(&self, index: usize) -> bool {
        let mut at = index;
        while matches!(self.class(at), Class::Storage | Class::Qualifier) {
            at += 1;
        }
        self.is_name(at) && is_macro_like(self.txt(at)) && self.sign(at + 1, "(") && {
            let behind = self.behind_brackets(at + 1);
            self.sign(behind, ";") || self.sign(behind, "{") || self.on_new_line(behind)
        }
    }

    fn declaration_or_expression(&mut self, place: Place) -> Bail<()> {
        // `row (*run)(a);` calls inside of a function and declares outside of one.
        let calls_first = place == Place::Block
            && self.is_name(self.pos)
            && self.sign(self.pos + 1, "(")
            && self.sign(self.pos + 2, "*")
            && !self.is_object_type(self.pos);
        if calls_first
            && self
                .attempt(|skim| skim.expression_statement(place))
                .is_some()
        {
            return Ok(());
        }
        if self.attempt(|skim| skim.declaration(place)).is_some() {
            return Ok(());
        }
        self.expression_statement(place)
    }

    fn expression_statement(&mut self, place: Place) -> Bail<()> {
        let start = self.pos;
        let shape = self.assignment()?;
        if self.objc && self.is_object_type(start) {
            // `id = row;`: to the grammar the word is a type here.
            self.beyond();
        }
        if self.at(";")
            && matches!(shape, Shape::Scoped(..) | Shape::Other)
            && (self.cpp || !self.objc)
        {
            // `ns::row;` alone is a type for the grammar.
            self.misread(start, self.pos);
        }
        // Outside of functions the grammar has no statement like `a + b;` or `a, b;`.
        if place != Place::Block && shape == Shape::Binary {
            // `FLAG(int, limit, 0) + Verify();`: the macro ends in a value.
            if !(is_macro_like(self.txt(start)) && self.sign(start + 1, "(")) {
                return Err(());
            }
            self.beyond();
        }
        while place == Place::Block && self.eat(",") {
            self.assignment()?;
        }
        self.expect(";")
    }

    /// Macros that stand where a statement or declaration is expected and end without a semicolon.
    /// `None` when none stands here.
    fn macro_item(&mut self, place: Place) -> Option<Bail<()>> {
        let start = self.pos;
        let call = self.sign(start + 1, "(");
        let behind = if call {
            self.matching(start + 1).ok()? + 1
        } else {
            start + 1
        };
        if behind >= self.sig.len() {
            // The last word of a file: `END_DECLS`
            let known = call || is_macro_like(self.txt(start));
            return known.then(|| self.stray_macro());
        }
        if is_typeof(self.txt(start)) {
            return None;
        }
        let fresh = self.on_new_line(behind);
        if !call {
            let another = match self.class(behind) {
                Class::Sign => self.txt(behind) == "}" || self.opens_attribute(behind),
                Class::Statement => true,
                Class::Key => matches!(
                    self.txt(behind),
                    "typedef" | "namespace" | "using" | "template" | "static_assert"
                ),
                Class::Name | Class::Bad => false,
                _ => self.is_specifier_macro(start),
            };
            // `LIST_START` in front of `ENTRY(a)` or, in a function, of `run(a);`
            let before_call = self.is_name(behind)
                && (self.sign(behind + 1, "(") && (self.local || is_macro_like(self.txt(behind)))
                    || self.follows_macro(start)
                    || self.local
                        && self.class(behind + 1) == Class::Sign
                        && !matches!(self.txt(behind + 1), ";" | "," | ")" | "*"));
            // `INLINE TARGET TEMPLATE(a)` on a line of its own.
            let mut last = start;
            while self.is_name(last) && is_macro_like(self.txt(last)) {
                last += 1;
            }
            let end = self.behind_brackets(last);
            let in_front = last > behind
                && end > last
                && self.on_new_line(end)
                && self.class(end) != Class::Sign;
            // `MUST_TAIL return next();`
            let leads = place == Place::Block
                && is_macro_like(self.txt(start))
                && self.class(behind) == Class::Statement;
            // `EXPORT extern template Row load(int);`
            let exports = is_macro_like(self.txt(start))
                && self.word_is(behind, "extern")
                && self.word_is(behind + 1, "template");
            let lone = in_front
                || leads
                || exports
                || is_macro_like(self.txt(start))
                    && fresh
                    && (another
                        || before_call
                        || self.is_name(behind) && self.is_specifier_macro(start));
            return lone.then(|| self.stray_macro());
        }
        match self.class(behind) {
            Class::Sign => match self.txt(behind) {
                "{" if place == Place::Block => {
                    // `for_each(row, rows) {`
                    let read = self.stray_macro();
                    Some(read.and_then(|()| self.block()))
                }
                "{" => Some(self.called_function(false)),
                ":" if place != Place::Block && self.cpp => Some(self.constructor(false)),
                "}" => Some(self.stray_macro()),
                // `SUPPRESS_POP()` and `[[noreturn]] void stop();`
                "[" if fresh && self.opens_attribute(behind) => Some(self.stray_macro()),
                sign @ ("*" | "&" | "(" | "++" | "--" | "~" | "[")
                    if fresh && place == Place::Block && (self.objc || sign != "[") =>
                {
                    // `CHECK(a)` and `*row = 1;` on the next line; `run(a)` never goes on there.
                    let goes_on = self.txt(behind) == "(" || !is_macro_like(self.txt(start));
                    (!goes_on).then(|| self.stray_macro())
                }
                _ => None,
            },
            // The value of a call goes on behind it.
            Class::Operator | Class::Bad | Class::Text | Class::Number => None,
            Class::Name if self.is_final(behind) => None,
            Class::Name if !fresh => {
                // `ROW_OF(a) b;` declares, `foreach(a) run(b);` calls.
                let changes = matches!(
                    self.txt(behind + 1),
                    "(" | "+=" | "-=" | "*=" | "/=" | "|=" | "&=" | "^=" | "++" | "--" | "->"
                );
                let declares = !changes || place != Place::Block;
                (!declares).then(|| self.stray_macro())
            }
            Class::Qualifier if !fresh => None,
            Class::Convention => None,
            Class::Key if self.word_is(behind, "noexcept") || self.word_is(behind, "requires") => {
                None
            }
            Class::Primitive | Class::Size | Class::Tag | Class::Storage
                if !self.cpp && place != Place::Block && self.takes_old_parameters(behind) =>
            {
                Some(self.untyped_function())
            }
            _ => Some(self.stray_macro()),
        }
    }

    /// Whether declarations and then a body follow: `main(argc, argv) int argc; char **argv; {`.
    fn takes_old_parameters(&self, index: usize) -> bool {
        let mut at = index;
        while at < self.sig.len() {
            if self.class(at) == Class::Sign {
                match self.txt(at) {
                    ";" if self.sign(at + 1, "{") => return true,
                    "{" | "}" | "(" | "=" => return false,
                    _ => {}
                }
            }
            at += 1;
        }
        false
    }

    /// `TEST(Suite, name) {`, `TEST_CASE("adds") {`: a function that a macro names, or in C one
    /// without a type.
    fn called_function(&mut self, member: bool) -> Bail<()> {
        let start = self.pos;
        let read = self.attempt(|skim| {
            if skim.cpp {
                skim.constructor(member)
            } else {
                skim.untyped_function()
            }
        });
        if read.is_some() {
            return Ok(());
        }
        self.beyond();
        self.pos += 1;
        self.arguments(true)?;
        let body = self.pos;
        self.body(None)?;
        let name = (self.txt(start).to_owned(), self.byte_of(start));
        let doc = self.doc_for(start, false);
        self.define_at(start, name, SymKind::Fn, None, Some(body), doc);
        Ok(())
    }

    /// `main(argc, argv) char **argv; { .. }`: C once had functions without a type.
    fn untyped_function(&mut self) -> Bail<()> {
        self.beyond();
        let start = self.name()?;
        let (plain, first) = self.parameters()?;
        let mut declared = Declarator {
            wraps: SmallVec::new(),
            core: Core::Name(start),
            pack: false,
        };
        declared.wraps.push(Wrap::Function { plain, first });
        if !self.at("{") {
            self.old_parameters(&declared)?;
        }
        let body = self.body(None)?;
        self.define_function(start, &declared, body);
        Ok(())
    }

    /// `done:` with what it marks.
    fn label(&mut self) -> Bail<()> {
        if self.is_object_type(self.pos) {
            // `id: run();`
            self.beyond();
        }
        self.pos += 2;
        if self.class(self.pos) == Class::Attribute {
            self.beyond();
            self.attributes()?;
        }
        if self.at("}") {
            // C23 and C++23 allow a label at the end of a block.
            self.beyond();
            return Ok(());
        }
        self.item(Place::Block)
    }

    /// The statement of a head: `if (a) ..`.
    fn inner(&mut self) -> Bail<()> {
        self.item(Place::Block)
    }

    fn handlers(&mut self) -> Bail<()> {
        if !self.at_word("catch") {
            return Err(());
        }
        while self.eat_word("catch") {
            self.parameters()?;
            self.block()?;
        }
        Ok(())
    }

    fn statement(&mut self) -> Bail<()> {
        let start = self.pos;
        self.pos += 1;
        match self.txt(start) {
            "if" => {
                let constant = self.cpp && self.eat_word("constexpr");
                if self.cpp && !constant && (self.at_word("consteval") || self.at("!")) {
                    self.beyond();
                    self.eat("!");
                    if !self.eat_word("consteval") {
                        return Err(());
                    }
                    self.block()?;
                    return if self.eat_word("else") {
                        self.inner()
                    } else {
                        Ok(())
                    };
                } else if self.is_name(self.pos) {
                    // `if UNLIKELY(a)`
                    self.stray_macro()?;
                    if !self.at("(") {
                        return self.branches();
                    }
                }
                self.condition()?;
                self.branches()
            }
            "while" => {
                self.condition()?;
                self.inner()
            }
            "switch" => {
                self.condition()?;
                if !self.at("{") {
                    self.beyond();
                }
                self.inner()
            }
            "do" => {
                self.inner()?;
                if !self.eat_word("while") {
                    return Err(());
                }
                self.expect("(")?;
                self.enclosed(Self::expression)?;
                self.expect(")")?;
                if !self.eat(";") {
                    self.beyond();
                }
                Ok(())
            }
            "for" => self.for_statement(),
            "case" => {
                let shape = self.conditional()?;
                self.read(shape, Slot::Bare);
                if self.eat("...") {
                    self.beyond();
                    self.conditional()?;
                }
                // The statements that follow are read as items of the block.
                self.expect(":")
            }
            "default" => self.expect(":"),
            "return" => self.return_statement(start),
            "break" | "continue" | "__leave" => self.expect(";"),
            "goto" => {
                if self.eat("*") {
                    self.beyond();
                    self.expression()?;
                } else {
                    self.any_word()?;
                }
                self.expect(";")
            }
            "try" => {
                self.block()?;
                self.handlers()
            }
            "__try" => {
                self.block()?;
                if self.eat_word("__except") {
                    self.expect("(")?;
                    self.enclosed(Self::expression)?;
                    self.expect(")")?;
                } else if !self.eat_word("__finally") {
                    return Err(());
                }
                self.block()
            }
            "throw" | "co_return" => {
                if self.at("{") {
                    self.beyond();
                    self.list()?;
                } else if !self.at(";") {
                    self.assignment()?;
                }
                self.expect(";")
            }
            "co_yield" => {
                if self.at("{") {
                    self.beyond();
                    self.list()?;
                } else {
                    self.assignment()?;
                }
                self.expect(";")
            }
            _ => Err(()),
        }
    }

    /// The branches behind the condition of `if`.
    fn branches(&mut self) -> Bail<()> {
        self.inner()?;
        if self.eat_word("else") {
            self.inner()?;
        }
        Ok(())
    }

    fn return_statement(&mut self, start: usize) -> Bail<()> {
        if self.eat(";") {
            return Ok(());
        }
        if self.cpp && self.at("{") {
            self.list()?;
            return self.expect(";");
        }
        let value = self.pos;
        let shape = self.expression()?;
        self.read(shape, Slot::Bare);
        self.expect(";")?;
        // Returning an object by its name copies it.
        let copies = match shape {
            Shape::Name(name) => !matches!(self.txt(name), "nullptr" | "NULL" | "true" | "false"),
            Shape::Field(..)
            | Shape::Member
            | Shape::Index
            | Shape::Pointer
            | Shape::Address(_)
            | Shape::AddressScoped(..) => true,
            _ => false,
        };
        if let Some((name, qualifier)) = self.current.clone().filter(|_| copies) {
            self.emitted.push(RawRef {
                kind: RefKind::Call,
                name: name.into(),
                qualifier: qualifier.map(Into::into),
                byte: self.byte_of(start),
                line: self.tok(value).line,
                arity: NO_ARITY,
                identity: None,
            });
        }
        Ok(())
    }

    /// `(a < b)`, and in C++ `(Row row = next(); row)`
    fn condition(&mut self) -> Bail<()> {
        self.expect("(")?;
        self.enclosed(|skim| {
            // `init;` may stand in front of the condition of C++.
            for first in [true, false] {
                if skim.cpp {
                    match skim.attempt(Self::tested_declaration) {
                        Some(true) => return skim.expect(")"),
                        Some(false) if first => continue,
                        Some(false) => return Err(()),
                        None => {}
                    }
                }
                if first && skim.cpp && skim.at_word("using") {
                    skim.using()?;
                    continue;
                }
                if !(first && skim.cpp && skim.at(";")) {
                    skim.expression()?;
                }
                if !(first && skim.cpp && skim.eat(";")) {
                    break;
                }
            }
            skim.expect(")")
        })
    }

    /// A declaration in the head of a statement: true for the condition itself, false for one with
    /// a semicolon in front of it.
    fn tested_declaration(&mut self) -> Bail<bool> {
        let start = self.pos;
        let (_, typed) = self.declared_type()?;
        if self.at("(") {
            return Err(());
        }
        let mut items: Vec<(Declarator, Init)> = Vec::new();
        loop {
            let declared = self.declarator(Mode::Plain)?;
            let before = self.emitted.len();
            let init = self.initializer(&declared)?;
            // The grammar has no initializer in a condition, so its name is no read.
            if self.at(")") && matches!(init, Init::Value(Shape::Name(_))) {
                self.emitted.truncate(before);
            }
            items.push((declared, init));
            if !self.eat(",") {
                break;
            }
        }
        let tested = self.at(")") && items.len() == 1;
        if tested {
            let started = items
                .iter()
                .any(|(_, init)| matches!(init, Init::Value(_) | Init::List));
            if !started {
                return Err(());
            }
        } else if !self.eat(";") {
            return Err(());
        }
        self.declare(start, typed, &items, Place::Block, tested);
        Ok(tested)
    }

    fn for_statement(&mut self) -> Bail<()> {
        if self.is_name(self.pos) || self.at_word("co_await") {
            // `for co_await (..)`, `for MACRO (..)`
            self.beyond();
            self.pos += 1;
        }
        self.expect("(")?;
        self.enclosed(|skim| {
            if skim.objc && skim.each_head()? {
                return skim.expect(")");
            }
            if skim.cpp && skim.range_head()? {
                return skim.expect(")");
            }
            if !skim.eat(";") {
                let declared = skim
                    .attempt(|skim| skim.declaration(Place::Block))
                    .is_some();
                if !declared {
                    skim.expression()?;
                    if !skim.at(";") && skim.at(")") {
                        // `for (EACH(row, rows)) {`: the macro writes the whole head.
                        skim.beyond();
                        return skim.expect(")");
                    }
                    skim.expect(";")?;
                }
            }
            let declared = skim.cpp
                && skim
                    .attempt(|skim| {
                        let (_, typed) = skim.declared_type()?;
                        (typed.certain || skim.is_name(skim.pos) || skim.at("*"))
                            .then_some(())
                            .ok_or(())?;
                        let declared = skim.declarator(Mode::Plain)?;
                        skim.at("=").then_some(()).ok_or(())?;
                        skim.initializer(&declared)?;
                        skim.at(";").then_some(()).ok_or(())
                    })
                    .is_some();
            if declared {
                // `for (; row *next = load(); )`
                skim.beyond();
            } else if !skim.at(";") {
                skim.expression()?;
            }
            skim.expect(";")?;
            if !skim.at(")") {
                skim.expression()?;
            }
            skim.expect(")")
        })?;
        self.inner()
    }

    /// `for (auto &row : rows)`, with `init;` in front perhaps.
    fn range_head(&mut self) -> Bail<bool> {
        let close = self.matching(self.pos - 1)?;
        if !(self.pos..close).any(|index| self.sign(index, ":")) {
            return Ok(false);
        }
        let start = self.pos - 2;
        let range = |skim: &mut Self| {
            let (_, typed) = skim.declared_type()?;
            let declared = skim.declarator(Mode::Plain)?;
            if skim.slice(typed.start, typed.end) != "auto" {
                skim.bind_declared(start, typed, &declared);
            }
            skim.expect(":")?;
            if skim.at("{") {
                skim.list().map(|_| ())
            } else {
                skim.assignment().map(|_| ())
            }
        };
        if self.attempt(range).is_some() {
            return Ok(true);
        }
        let with_start = self.attempt(|skim| {
            if skim.at_word("using") {
                skim.using()?;
            } else if skim
                .attempt(|skim| skim.declaration(Place::Block))
                .is_none()
            {
                skim.expression_statement(Place::Block)?;
            }
            range(skim)
        });
        Ok(with_start.is_some())
    }
}

/// Expressions.
impl<'a> Skim<'a> {
    /// Notes a value that is a name, as far as the query asks for it in this place.
    fn read(&mut self, shape: Shape, slot: Slot) {
        match shape {
            Shape::Name(name) => self.value_of(name),
            Shape::Address(name) if slot != Slot::Bare => self.value_of(name),
            Shape::Scoped(from, to, name) if slot == Slot::Argument => {
                let qualifier = self.qualifier(from, to);
                self.emit(RefKind::Value, name, qualifier, NO_ARITY);
            }
            Shape::AddressScoped(from, to, name)
                if matches!(slot, Slot::Argument | Slot::Assigned) =>
            {
                let qualifier = self.qualifier(from, to);
                self.emit(RefKind::Value, name, qualifier, NO_ARITY);
            }
            _ => {}
        }
    }

    /// `a, b`
    fn expression(&mut self) -> Bail<Shape> {
        let mut shape = self.assignment()?;
        while self.eat(",") {
            self.assignment()?;
            shape = Shape::Other;
        }
        Ok(shape)
    }

    fn assignment(&mut self) -> Bail<Shape> {
        self.deeper(Self::one_assignment)
    }

    fn one_assignment(&mut self) -> Bail<Shape> {
        if self.cpp && (self.at_word("throw") || self.at_word("co_yield")) {
            // The grammar has both as statements only.
            self.beyond();
            self.pos += 1;
            if !(self.at(")") || self.at(":") || self.at(";") || self.at(",")) {
                self.assignment()?;
            }
            return Ok(Shape::Other);
        }
        let shape = self.conditional()?;
        let length = self.assigns();
        if length == 0 {
            return Ok(shape);
        }
        match shape {
            // `"id"_a = 1` calls an operator of its own.
            Shape::Text
                if self.cpp
                    && self
                        .txt(self.pos - 1)
                        .ends_with(|ch: char| ch.is_ascii_alphanumeric()) =>
            {
                self.beyond();
            }
            Shape::Template(_) if self.cpp => self.beyond(),
            Shape::Binary | Shape::Fixed | Shape::Text | Shape::Template(_) => return Err(()),
            // `++a = b` and `(row &)a = b` are errors to the grammar.
            Shape::Other | Shape::New(..) | Shape::TemplateScoped(..) => self.beyond(),
            _ => {}
        }
        self.pos += length;
        if self.cpp && self.at("{") {
            self.list()?;
        } else {
            let value = self.assignment()?;
            self.read(value, Slot::Assigned);
        }
        Ok(Shape::Assigned)
    }

    /// Tokens of the assignment operator that stands here, or 0.
    fn assigns(&self) -> usize {
        match self.class(self.pos) {
            Class::Sign => match self.txt(self.pos) {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" => 1,
                // `>>=`
                ">" if !self.angle
                    && self.sign(self.pos + 1, ">")
                    && self.glued(self.pos + 1)
                    && self.sign(self.pos + 2, "=")
                    && self.glued(self.pos + 2) =>
                {
                    3
                }
                _ => 0,
            },
            Class::Operator => {
                usize::from(self.txt(self.pos).ends_with("_eq") && !self.at_word("not_eq"))
            }
            _ => 0,
        }
    }

    fn conditional(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let shape = self.binary(1)?;
        if self.doubtful.is_some_and(|at| at > start && at < self.pos) {
            // `(a) - b * c`: with a second operator the grammar may take `(a)` for a cast.
            self.misread(start, self.pos);
            self.doubtful = None;
        }
        if !self.eat("?") {
            return Ok(shape);
        }
        let angle = std::mem::replace(&mut self.angle, false);
        let within = std::mem::replace(&mut self.within, Within::Value);
        if !self.at(":") {
            let value = self.expression()?;
            self.read(value, Slot::Bare);
        }
        self.angle = angle;
        self.within = within;
        self.expect(":")?;
        let value = self.assignment()?;
        self.read(value, Slot::Bare);
        Ok(Shape::Other)
    }

    /// Tokens and level of the binary operator that stands here.
    fn operator(&self) -> Option<(usize, u8)> {
        let level = match self.class(self.pos) {
            Class::Operator => match self.txt(self.pos) {
                "or" => 1,
                "and" => 2,
                "bitor" => 3,
                "xor" => 4,
                "bitand" => 5,
                "not_eq" => 6,
                _ => return None,
            },
            Class::Sign => match self.txt(self.pos) {
                "||" => 1,
                "&&" => 2,
                "|" => 3,
                "^" => 4,
                "&" => 5,
                "==" | "!=" => 6,
                "<" | "<=" => 7,
                "<=>" => 8,
                "<<" => 9,
                "+" | "-" => 10,
                "*" | "/" | "%" => 11,
                ">" if !self.angle || !self.closes_angle() => {
                    let next = self.pos + 1;
                    let joined = self.glued(next);
                    if joined && self.sign(next, ">") {
                        let assigns = self.sign(next + 1, "=") && self.glued(next + 1);
                        return (!assigns).then_some((2, 9));
                    }
                    if joined && self.sign(next, "=") {
                        return Some((2, 7));
                    }
                    return Some((1, 7));
                }
                _ => return None,
            },
            _ => return None,
        };
        Some((1, level))
    }

    fn binary(&mut self, level: u8) -> Bail<Shape> {
        let mut shape = self.unary()?;
        let mut compared = false;
        while let Some((length, own)) = self.operator() {
            let least = length == 2 && own == 7;
            if least && (compared || self.angle) {
                // `make<Row>=(a)`: `>=` is one sign, which the grammar cuts here.
                self.beyond();
            }
            compared |= self.at("<");
            if own < level {
                break;
            }
            let next = self.pos + length;
            // `(args + ...)` folds.
            if self.sign(next, "...") {
                break;
            }
            self.read(shape, Slot::Bare);
            self.pos = next;
            let right = self.deeper(|skim| skim.binary(own + 1))?;
            // `a && b = c` assigns to `b` for the grammar.
            self.read(right, Slot::Bare);
            shape = Shape::Binary;
        }
        Ok(shape)
    }

    fn unary(&mut self) -> Bail<Shape> {
        self.deeper(Self::one_unary)
    }

    fn one_unary(&mut self) -> Bail<Shape> {
        let index = self.pos;
        match self.class(index) {
            Class::Sign => match self.txt(index) {
                "*" | "&" => {
                    self.pos += 1;
                    let shape = self.unary()?;
                    return Ok(match shape {
                        Shape::Name(name) => Shape::Address(name),
                        Shape::Scoped(from, to, name) => Shape::AddressScoped(from, to, name),
                        _ => Shape::Pointer,
                    });
                }
                "^" if self.cpp && self.sign(index + 1, "^") && self.glued(index + 1) => {
                    // `^^Row` of C++26 names the type itself.
                    self.beyond();
                    self.pos += 2;
                    if self.attempt(|skim| skim.type_name().map(|_| ())).is_none() {
                        self.unary()?;
                    }
                    return Ok(Shape::Other);
                }
                "&&" => {
                    // `&&label` of GNU
                    if self.cpp {
                        self.beyond();
                    }
                    self.pos += 1;
                    self.name()?;
                    return Ok(Shape::Pointer);
                }
                sign @ ("!" | "~" | "-" | "+" | "++" | "--") => {
                    self.pos += 1;
                    self.unary()?;
                    return Ok(if sign.len() == 1 {
                        Shape::Fixed
                    } else {
                        Shape::Other
                    });
                }
                "(" => match self.cast() {
                    Some(true) => return Ok(Shape::Other),
                    Some(false) => return self.behind(index, Shape::Other),
                    None => {}
                },
                _ => {}
            },
            Class::Qualifier if self.at_word("__extension__") => {
                self.pos += 1;
                self.unary()?;
                return Ok(Shape::Other);
            }
            Class::Key => match self.txt(index) {
                "not" | "compl" | "co_await" => {
                    self.pos += 1;
                    self.unary()?;
                    return Ok(Shape::Other);
                }
                "sizeof" => return self.size(),
                "delete" => return self.deletion(),
                "new" => return self.creation(),
                _ => {}
            },
            _ => {}
        }
        if self.cpp && self.at("::") {
            if self.word_is(index + 1, "new") {
                self.pos += 1;
                return self.creation();
            }
            if self.word_is(index + 1, "delete") {
                self.pos += 1;
                return self.deletion();
            }
        }
        self.postfix()
    }

    /// `sizeof a`, `sizeof(int *)`, `sizeof...(rest)`
    fn size(&mut self) -> Bail<Shape> {
        self.pos += 1;
        if self.cpp && self.eat("...") {
            self.expect("(")?;
            self.name()?;
            self.expect(")")?;
            return Ok(Shape::Fixed);
        }
        if self.at("(") {
            let typed = self.attempt(|skim| {
                skim.pos += 1;
                let certain = skim.enclosed(Self::type_name)?;
                skim.expect(")")?;
                (certain && !skim.at("{")).then_some(()).ok_or(())
            });
            if typed.is_some() {
                return Ok(Shape::Fixed);
            }
        }
        self.unary()?;
        Ok(Shape::Fixed)
    }

    fn deletion(&mut self) -> Bail<Shape> {
        self.pos += 1;
        if self.at("[") && self.sign(self.pos + 1, "]") {
            self.pos += 2;
        }
        self.unary()?;
        Ok(Shape::Other)
    }

    /// `new (place) Row<int>[3]{a}`
    fn creation(&mut self) -> Bail<Shape> {
        self.pos += 1;
        let mut placed = None;
        if self.at("(") {
            let types = self.attempt(|skim| {
                // `new (row *)(a)`
                skim.pos += 1;
                let certain = skim.enclosed(Self::type_name)?;
                skim.expect(")")?;
                let ends = match skim.class(skim.pos) {
                    Class::Sign => !skim.at("::"),
                    Class::Operator => true,
                    _ => false,
                };
                (certain || ends).then_some(()).ok_or(())
            });
            if types.is_some() {
                self.beyond();
                if self.at("(") {
                    self.arguments(false)?;
                }
                return Ok(Shape::Other);
            }
            placed = Some(self.arguments(false)?);
        }
        let start = self.pos;
        let specs = self.specifiers()?;
        let typed = specs.typed.ok_or(())?;
        if start != typed.start {
            self.beyond();
        }
        while self.at("*") {
            self.beyond();
            self.pos += 1;
            self.pointer_words()?;
        }
        while self.at("[") {
            if self.sign(self.pos + 1, "]") {
                self.beyond();
            }
            self.array_size()?;
        }
        let mut arity = NO_ARITY;
        if self.at("(") {
            arity = self.arguments(false)?;
        } else if self.at("{") && !self.constraint {
            arity = self.list()?;
        } else if placed.is_some() {
            // The engine counts the arguments of the place instead.
            self.misread(typed.start, typed.end);
        }
        match typed.base {
            Base::Plain(name) => self.emit(RefKind::Call, name, None, arity),
            Base::Scoped(from, to, name) => {
                let qualifier = self.qualifier(from, to);
                self.emit(RefKind::Call, name, qualifier, arity);
            }
            _ => {}
        }
        Ok(Shape::New(typed.start, typed.end))
    }

    /// `(row *)a`, or false for `(row){1}`, which is a value that may go on.
    fn cast(&mut self) -> Option<bool> {
        self.attempt(|skim| {
            skim.pos += 1;
            let certain = skim.enclosed(Self::type_name)?;
            skim.expect(")")?;
            let next = skim.pos;
            if skim.at("{") {
                skim.list()?;
                return Ok(false);
            }
            // Behind a lone name in parentheses these signs join two values.
            let goes_on = match skim.class(next) {
                // `[(row) next]`, `[row add:(other) to:last]`
                _ if !certain && skim.at_selector() => false,
                Class::Object => true,
                Class::Name
                | Class::Number
                | Class::Text
                | Class::Character
                | Class::Literal
                | Class::Primitive => true,
                Class::Key => !matches!(skim.txt(next), "requires"),
                Class::Qualifier => skim.word_is(next, "__extension__"),
                Class::Size => skim.cpp,
                Class::Sign => match skim.txt(next) {
                    // `(run)(row)` calls, as far as the text tells, `(WORD)(char)a` casts.
                    "(" => {
                        let behind = skim.matching(next)? + 1;
                        // Objective-C has no `(run)(row)` but in macros, and `(CGFloat)(a + b)`.
                        certain
                            || skim.objc
                            || matches!(
                                skim.class(behind),
                                Class::Name
                                    | Class::Number
                                    | Class::Text
                                    | Class::Character
                                    | Class::Primitive
                                    | Class::Size
                            )
                    }
                    "~" | "!" => true,
                    "::" => skim.cpp,
                    "*" | "&" | "-" | "+" | "++" | "--" | "&&" => certain,
                    "[" => certain && skim.cpp || skim.objc,
                    "@" | "^" => skim.objc,
                    _ => false,
                },
                _ => false,
            };
            if !goes_on {
                if !certain && ["*", "&", "-", "+"].iter().any(|sign| skim.at(sign)) {
                    skim.doubtful = Some(next);
                }
                return Err(());
            }
            skim.unary()?;
            Ok(true)
        })
    }

    fn postfix(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let shape = self.primary()?;
        if let Shape::Name(name) = shape {
            self.play(name, Role::Read);
        }
        self.behind(start, shape)
    }

    /// Everything that may stand behind the value that starts at `start`.
    fn behind(&mut self, start: usize, mut shape: Shape) -> Bail<Shape> {
        loop {
            let index = self.pos;
            if self.class(index) == Class::Text && matches!(shape, Shape::Call(_)) {
                // `STRING(a) "b"`
                self.beyond();
                shape = self.texts()?;
                continue;
            }
            if self.class(index) != Class::Sign {
                return Ok(shape);
            }
            match self.txt(index) {
                "(" => {
                    let named = matches!(shape, Shape::Name(_));
                    if let Shape::Name(name) = shape {
                        self.play(name, Role::Other);
                    }
                    let arity = self.arguments(named)?;
                    if let Some([from, to, name, behind]) = self.deep
                        && behind == index
                        && shape == Shape::Other
                    {
                        let qualifier = self.qualifier(from, to);
                        self.emit(RefKind::Call, name, qualifier, arity);
                    }
                    self.call(shape, arity);
                    self.environment(start, shape, index);
                    shape = match shape {
                        Shape::Name(name) => Shape::Call(name),
                        _ => Shape::Place,
                    };
                }
                "[" => {
                    self.pos += 1;
                    self.enclosed(|skim| {
                        if skim.cpp {
                            while !skim.at("]") {
                                if skim.at("{") {
                                    skim.list()?;
                                } else {
                                    skim.assignment()?;
                                }
                                skim.eat("...");
                                if skim.eat(",") == skim.at("]") {
                                    return Err(());
                                }
                            }
                            Ok(())
                        } else {
                            let shape = skim.expression()?;
                            // The grammar has no `a[b, c]` in C.
                            if shape == Shape::Other && skim.joins(index + 1) {
                                skim.beyond();
                            }
                            Ok(())
                        }
                    })?;
                    self.expect("]")?;
                    shape = Shape::Index;
                }
                "." | "->" => {
                    self.pos += 1;
                    shape = self.member_name(start, index)?;
                }
                ".*" => {
                    self.pos += 1;
                    if self.is_name(self.pos) {
                        self.pos += 1;
                    } else {
                        self.beyond();
                        self.unary()?;
                    }
                    shape = Shape::Member;
                }
                "->*" => {
                    self.beyond();
                    self.pos += 1;
                    self.unary()?;
                    shape = Shape::Other;
                }
                "++" | "--" => {
                    self.pos += 1;
                    shape = Shape::Other;
                }
                _ => return Ok(shape),
            }
        }
    }

    /// Whether a comma stands between here and `from`, outside of brackets.
    fn joins(&self, from: usize) -> bool {
        let mut at = from;
        while at < self.pos {
            if self.sign(at, ",") {
                return true;
            }
            at = match self.matching(at) {
                Ok(close) if close > at => close + 1,
                _ => at + 1,
            };
        }
        false
    }

    /// The member behind the dot at `dot`.
    fn member_name(&mut self, start: usize, dot: usize) -> Bail<Shape> {
        let name = self.pos;
        // `self.class` of Objective-C++
        if !self.cpp || self.objc && self.at_word("class") {
            self.any_word()?;
            return Ok(Shape::Field(start, dot, name));
        }
        if self.is_name(name) {
            self.pos += 1;
            if self.at("<") && self.template_arguments(false)? {
                // `row.value<int>()` calls `value`.
                return Ok(if self.at("(") {
                    Shape::Field(start, dot, name)
                } else {
                    Shape::Member
                });
            }
            if !self.at("::") {
                return Ok(Shape::Field(start, dot, name));
            }
            self.pos = name;
        } else if self.class(name) == Class::Literal {
            self.pos += 1;
            return Ok(Shape::Field(start, dot, name));
        } else if self.at_word("operator") {
            self.beyond();
        }
        let path = self.path(false)?;
        if path.last == Last::Cast {
            // `a.operator bool()`
            self.beyond();
        }
        Ok(Shape::Member)
    }

    fn call(&mut self, shape: Shape, arity: u8) {
        match shape {
            Shape::Name(name) | Shape::Template(name) => {
                self.emit(RefKind::Call, name, None, arity);
            }
            Shape::Scoped(from, to, name) | Shape::TemplateScoped(from, to, name) => {
                let qualifier = self.qualifier(from, to);
                self.emit(RefKind::Call, name, qualifier, arity);
            }
            Shape::Field(from, to, name) => {
                let qualifier = self.qualifier(from, to);
                self.emit(RefKind::Call, name, qualifier, arity);
            }
            _ => {}
        }
    }

    /// `getenv("HOME")`
    fn environment(&mut self, start: usize, shape: Shape, open: usize) {
        let known = match shape {
            Shape::Name(name) => matches!(self.txt(name), "getenv" | "secure_getenv"),
            Shape::Scoped(..) => self.cpp && self.slice(start, open) == "std::getenv",
            _ => false,
        };
        let text = open + 1;
        let alone = self.sign(text + 1, ",") || self.sign(text + 1, ")");
        if known && alone && self.tok(text).kind == Tok::Str && self.txt(text).ends_with('"') {
            self.envs.push(RawEnv {
                byte: self.byte_of(start),
                line: self.tok(start).line,
                name: engine::unquote(self.txt(text)).to_owned(),
            });
        }
    }

    /// `(a, b)` with the number of arguments. `lenient`: the callee may be a macro, whose arguments
    /// can be types or anything else.
    fn arguments(&mut self, lenient: bool) -> Bail<u8> {
        self.expect("(")?;
        self.enclosed(|skim| {
            let mut count = 0usize;
            while !skim.at(")") {
                skim.argument(lenient)?;
                count += 1;
                if skim.eat(",") {
                    if skim.at(")") {
                        // `RUN(a, )`: an empty argument.
                        if !lenient {
                            return Err(());
                        }
                        skim.beyond();
                        count += 1;
                    }
                } else if !skim.at(")") {
                    return Err(());
                }
            }
            skim.pos += 1;
            Ok(u8::try_from(count).unwrap_or(NO_ARITY - 1))
        })
    }

    fn argument(&mut self, lenient: bool) -> Bail<()> {
        if self.at("{") {
            let listed = self.cpp
                && self
                    .attempt(|skim| {
                        skim.list()?;
                        (skim.at(",") || skim.at(")")).then_some(()).ok_or(())
                    })
                    .is_some();
            if listed || self.attempt(Self::block).is_some() {
                return Ok(());
            }
            // `ROW({ 0 })` of C
            self.beyond();
            return self.list().map(|_| ());
        }
        let ends = |skim: &Self| skim.at(",") || skim.at(")");
        if ends(self) {
            self.beyond();
            return if lenient { Ok(()) } else { Err(()) };
        }
        let start = self.pos;
        let value = self.attempt(|skim| {
            let shape = skim.assignment()?;
            // The query does not ask for `rest...`.
            if !(skim.cpp && skim.eat("...")) {
                skim.read(shape, Slot::Argument);
            } else if shape == Shape::Assigned {
                skim.beyond();
            }
            ends(skim).then_some(()).ok_or(())
        });
        if value.is_some() {
            return Ok(());
        }
        // Nothing else starts like a block or a message, and those can be long.
        let object = self.objc && ["^", "[", "@"].iter().any(|sign| self.at(sign));
        if !lenient || object {
            return Err(());
        }
        let typed = self.attempt(|skim| {
            skim.type_name()?;
            ends(skim).then_some(()).ok_or(())
        });
        if typed.is_some() {
            let single = self.pos == start + 1
                && (self.class(start) == Class::Size
                    || self.class(start) == Class::Primitive && !self.cpp);
            if single {
                // The grammar of C takes `int` for a name here.
                self.misread(start, start + 1);
            } else {
                self.beyond();
            }
            return Ok(());
        }
        // `foreach (const Row &row, rows)`
        let declared = self.attempt(|skim| {
            skim.parameter()?;
            ends(skim).then_some(()).ok_or(())
        });
        if declared.is_some() {
            self.beyond();
            return Ok(());
        }
        // `PROTECT(row = next(); if (row) run(row))`
        let statements = self.attempt(|skim| {
            while !skim.at(")") {
                let whole = skim.attempt(|skim| skim.item(Place::Block)).is_some();
                if !whole {
                    skim.expression()?;
                    return skim.at(")").then_some(()).ok_or(());
                }
            }
            Ok(())
        });
        if statements.is_some() {
            self.beyond();
            return Ok(());
        }
        let mut close = start;
        while !(self.sign(close, ",") || self.sign(close, ")")) {
            close = match self.matching(close) {
                Ok(partner) if partner > close => partner + 1,
                _ => close + 1,
            };
            if close >= self.sig.len() {
                return Err(());
            }
        }
        self.scrap(close)
    }

    /// Behind `(`: `a, b)`, `{ run(); a; })` or `args + ...)`.
    fn parenthesized(&mut self) -> Bail<()> {
        if self.at("{") {
            self.block()?;
            return self.expect(")");
        }
        if self.cpp && self.eat("...") {
            self.fold_operator()?;
            self.unary()?;
            return self.expect(")");
        }
        if self.is_object_type(self.pos) && self.sign(self.pos + 1, ")") {
            // `(id).name`: the grammar knows the word as a value in few places.
            self.beyond();
        }
        // `(a = b, c)` is an error to the grammar of C++.
        let first = self.assignment()?;
        let assigned = first == Shape::Assigned;
        let mut listed = false;
        while self.at(",") && !self.sign(self.pos + 1, "...") {
            listed = true;
            if assigned && self.cpp {
                self.beyond();
            }
            self.pos += 1;
            self.assignment()?;
        }
        if self.cpp && !self.at(")") {
            if listed || matches!(first, Shape::Binary | Shape::Assigned) {
                return Err(());
            }
            self.fold_operator()?;
            self.expect("...")?;
            if !self.at(")") {
                self.fold_operator()?;
                self.unary()?;
            }
        }
        self.expect(")")
    }

    fn fold_operator(&mut self) -> Bail<()> {
        let length = match self.operator() {
            Some((length, _)) => length,
            None if self.at(",") || self.at(".*") || self.at("->*") => 1,
            None => self.assigns(),
        };
        if length == 0 {
            return Err(());
        }
        self.pos += length;
        Ok(())
    }

    /// `0 REPEAT(ADD, rows)`, `PREFIX SUFFIX`: macros that go on with a value.
    fn joined_macros(&mut self) -> Bail<()> {
        while self.is_name(self.pos)
            && is_macro_like(self.txt(self.pos))
            && !self.on_new_line(self.pos)
            && !self.at_selector()
        {
            self.stray_macro()?;
        }
        Ok(())
    }

    fn primary(&mut self) -> Bail<Shape> {
        let index = self.pos;
        match self.class(index) {
            Class::Number if self.objc && c_tokens::is_version(self.txt(index).as_bytes()) => {
                Err(())
            }
            Class::Number | Class::Character | Class::Literal => {
                self.pos += 1;
                // `64 KB` with `#define KB *(1 << 10)`
                let unit = self.is_name(self.pos)
                    && self.txt(self.pos).len() > 1
                    && self
                        .txt(self.pos)
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase())
                    && !self.on_new_line(self.pos);
                if unit && self.class(index) == Class::Number && !self.objc {
                    self.stray_macro()?;
                }
                self.joined_macros()?;
                Ok(Shape::Fixed)
            }
            Class::Text => self.texts(),
            Class::Object => self.object_value(),
            Class::Name if self.objc && self.reads_type() => self.type_reader(),
            Class::Name => {
                if self.class(index + 1) == Class::Text {
                    // `PREFIX "text"`
                    return self.texts();
                }
                let prefix = is_macro_like(self.txt(index))
                    && self.is_name(index + 1)
                    && !self.on_new_line(index + 1)
                    && (self.sign(index + 2, ",") || self.sign(index + 2, ")"));
                if prefix {
                    // `put(rows, PREFIX limit)`: the macro ends in an operator or a cast.
                    self.beyond();
                    self.value_of(index);
                    self.pos += 1;
                    return self.primary();
                }
                if is_macro_like(self.txt(index))
                    && self.is_name(index + 1)
                    && is_macro_like(self.txt(index + 1))
                    && !self.on_new_line(index + 1)
                    && !self.is_selector(index + 1)
                {
                    self.value_of(index);
                    self.pos += 1;
                    self.joined_macros()?;
                    return Ok(Shape::Fixed);
                }
                if self.cpp {
                    self.named_value()
                } else {
                    self.pos += 1;
                    if self.at("{") && is_macro_like(self.txt(index)) {
                        // `ROW_INIT { 1 }`: the macro writes a type in parentheses.
                        self.beyond();
                        self.value_of(index);
                        self.list()?;
                        return Ok(Shape::Other);
                    }
                    Ok(Shape::Name(index))
                }
            }
            Class::Sign => match self.txt(index) {
                "(" => {
                    self.pos += 1;
                    self.enclosed(Self::parenthesized)?;
                    Ok(Shape::Place)
                }
                "[" if self.objc && (!self.cpp || self.holds_message(index)) => self.message(),
                "[" if self.cpp => self.lambda(),
                "@" => self.boxed(),
                "^" if self.objc => self.block_value(),
                "^" => {
                    // `^(int a) { .. }`: a block of Clang.
                    self.beyond();
                    self.pos += 1;
                    if self.at("(") {
                        self.parameters()?;
                    }
                    let current = self.current.take();
                    let body = self.enclosed(Self::block);
                    self.current = current;
                    body?;
                    Ok(Shape::Other)
                }
                "::" => self.named_value(),
                _ => Err(()),
            },
            Class::Primitive | Class::Size if self.cpp => {
                // `int(a)`, `unsigned{b}`
                self.pos += 1;
                while matches!(self.class(self.pos), Class::Primitive | Class::Size) {
                    self.beyond();
                    self.pos += 1;
                }
                if self.at("(") {
                    if self.class(index) == Class::Size {
                        // To the grammar `unsigned(a)` calls a function.
                        self.misread(index, index + 1);
                    }
                    self.arguments(false)?;
                } else {
                    self.list()?;
                }
                Ok(Shape::Other)
            }
            Class::Asm => {
                self.assembly()?;
                Ok(Shape::Other)
            }
            Class::Key => self.key_value(),
            _ => Err(()),
        }
    }

    /// `"a" NAME "b"`
    fn texts(&mut self) -> Bail<Shape> {
        let start = self.pos;
        let mut texts = 0usize;
        loop {
            match self.class(self.pos) {
                Class::Text => texts += 1,
                Class::Name if self.at_selector() => {
                    if self.pos > start + 1 {
                        // `[row add:PREFIX @"text" to:last]`: the grammar takes `to` for a text.
                        self.beyond();
                    }
                    break;
                }
                Class::Name if !self.sign(self.pos + 1, "(") => {
                    if self.within != Within::Value {
                        self.beyond();
                    }
                    self.play(self.pos, Role::Read);
                }
                Class::Name => {
                    // `"a" STRING(b)`
                    self.stray_macro()?;
                    continue;
                }
                _ => break,
            }
            self.pos += 1;
        }
        // The grammar of C++ takes `NAME "a"`, but not `"a" NAME`.
        if self.cpp && self.is_name(start + 1) && self.pos > start + 1 {
            self.beyond();
        }
        Ok(if texts == 1 && self.pos == start + 1 {
            Shape::Text
        } else {
            Shape::Fixed
        })
    }

    /// A name of C++ with its scopes and template arguments, or a value of a class: `Row{1}`.
    fn named_value(&mut self) -> Bail<Shape> {
        let path = self.path(false)?;
        if self.at("{") && !self.constraint && matches!(path.last, Last::Name | Last::Template) {
            self.name_type(path)?;
            self.list()?;
            return Ok(Shape::Other);
        }
        let direct = path.scope.filter(|_| path.levels == 1);
        if let Some((_, to)) = path.scope
            && path.levels > 1
            && matches!(path.last, Last::Name | Last::Template)
            && !self.word_is(path.start, "decltype")
        {
            let from = path.start + usize::from(self.sign(path.start, "::"));
            self.deep = Some([from, to, path.name, self.pos]);
            if path.levels > 4 {
                // The query names no more scopes.
                self.misread(path.name, path.name + 1);
            }
        }
        Ok(match (path.last, path.levels, direct) {
            (Last::Name, 0, _) => Shape::Name(path.name),
            (Last::Template, 0, _) => Shape::Template(path.name),
            (Last::Name, _, Some((from, to))) => Shape::Scoped(from, to, path.name),
            (Last::Template, _, Some((from, to))) => Shape::TemplateScoped(from, to, path.name),
            _ => Shape::Other,
        })
    }

    /// Values that start with a keyword.
    fn key_value(&mut self) -> Bail<Shape> {
        let index = self.pos;
        match self.txt(index) {
            "this" => {
                self.pos += 1;
                Ok(Shape::Other)
            }
            "alignof" | "_Alignof" | "__alignof__" | "__alignof" | "_alignof" => {
                self.pos += 1;
                if !self.at("(") {
                    self.beyond();
                    self.unary()?;
                    return Ok(Shape::Other);
                }
                let typed = self.attempt(|skim| {
                    skim.pos += 1;
                    skim.enclosed(Self::type_name)?;
                    skim.expect(")")
                });
                if typed.is_none() {
                    self.beyond();
                    self.unary()?;
                }
                Ok(Shape::Other)
            }
            "offsetof" => {
                self.pos += 1;
                self.expect("(")?;
                self.enclosed(|skim| {
                    skim.type_name()?;
                    skim.expect(",")?;
                    skim.any_word()?;
                    if !skim.at(")") {
                        // `offsetof(row, a.b[2])`
                        skim.beyond();
                        while skim.at(".") || skim.at("[") || skim.at("->") {
                            if skim.at("[") {
                                skim.array_size()?;
                            } else {
                                skim.pos += 1;
                                skim.any_word()?;
                            }
                        }
                    }
                    skim.expect(")")
                })?;
                Ok(Shape::Other)
            }
            "_Generic" => {
                self.pos += 1;
                self.expect("(")?;
                self.enclosed(|skim| {
                    skim.assignment()?;
                    while skim.eat(",") {
                        let start = skim.pos;
                        if skim.eat_word("default") {
                            // The grammar takes the word for a type.
                            skim.misread(start, start + 1);
                        } else {
                            skim.type_name()?;
                        }
                        skim.expect(":")?;
                        skim.assignment()?;
                    }
                    skim.expect(")")
                })?;
                Ok(Shape::Other)
            }
            "noexcept" => {
                self.pos += 1;
                let arity = self.arguments(false)?;
                // To the grammar this is a function of that name.
                self.emit(RefKind::Call, index, None, arity);
                Ok(Shape::Other)
            }
            "requires" => self.requires_expression(),
            "operator" => {
                // `operator+(a, b)`
                self.beyond();
                let path = self.path(false)?;
                if path.last == Last::Cast {
                    return Err(());
                }
                Ok(Shape::Other)
            }
            "typename" => {
                // `typename Row<T>::part(a)`
                self.beyond();
                self.typed()?;
                if self.at("{") {
                    self.list()?;
                } else {
                    self.arguments(false)?;
                }
                Ok(Shape::Other)
            }
            "auto" | "decltype" => {
                let close = self.matching(index + 1);
                if self.at_word("decltype") && close.is_ok_and(|close| self.sign(close + 1, "::")) {
                    return self.named_value();
                }
                self.beyond();
                self.typed()?;
                if self.at("{") {
                    self.list()?;
                } else {
                    self.arguments(false)?;
                }
                Ok(Shape::Other)
            }
            _ => Err(()),
        }
    }

    /// `[a, &b, c = d](int e) mutable -> row { .. }`
    fn lambda(&mut self) -> Bail<Shape> {
        let close = self.matching(self.pos)?;
        self.pos += 1;
        let first = self.pos;
        self.enclosed(|skim| {
            while skim.pos < close {
                let marked = skim.eat("&");
                let default = marked && (skim.at(",") || skim.at("]")) || skim.at("=");
                if default && skim.pos - usize::from(marked) > first {
                    // `[&, a]`: the default comes first.
                    return Err(());
                }
                if skim.eat("=") {
                    if marked {
                        return Err(());
                    }
                } else if skim.eat("*") {
                    if !skim.eat_word("this") {
                        return Err(());
                    }
                } else if skim.eat_word("this") {
                    if marked {
                        return Err(());
                    }
                } else if !(marked && (skim.at(",") || skim.at("]"))) {
                    skim.eat("...");
                    let path = skim.path(true)?;
                    if path.last != Last::Name {
                        return Err(());
                    }
                    if skim.eat("=") {
                        if skim.at("{") {
                            skim.beyond();
                            skim.list()?;
                        } else {
                            skim.assignment()?;
                        }
                    } else if skim.at("{") {
                        skim.beyond();
                        skim.list()?;
                    } else if skim.at("(") {
                        skim.beyond();
                        skim.arguments(false)?;
                    }
                    skim.eat("...");
                }
                if skim.eat(",") == (skim.pos == close) {
                    return Err(());
                }
            }
            Ok(())
        })?;
        self.expect("]")?;
        if self.at("<") {
            self.template_parameters()?;
            if self.at_word("requires") {
                self.requires_clause()?;
            }
        }
        if self.at("(") {
            self.parameters()?;
            if matches!(self.txt(self.pos), "static") {
                self.beyond();
                self.pos += 1;
            }
            self.function_tail(Mode::Parameter)?;
        } else if !self.at("{") {
            // `[] mutable { .. }` came with C++23.
            self.beyond();
            self.function_tail(Mode::Parameter)?;
        }
        let current = self.current.take();
        let body = self.enclosed(Self::block);
        self.current = current;
        body?;
        Ok(Shape::Other)
    }

    /// `requires (T a) { a.size(); { a[0] } -> same<int>; typename T::part; }`
    fn requires_expression(&mut self) -> Bail<Shape> {
        self.pos += 1;
        if self.at("(") {
            self.parameters()?;
        }
        if !self.at("{") {
            return Err(());
        }
        self.pos += 1;
        self.enclosed(|skim| {
            while !skim.at("}") {
                if skim.eat("{") {
                    skim.expression()?;
                    skim.expect("}")?;
                    skim.eat_word("noexcept");
                    if skim.eat("->") {
                        skim.type_name()?;
                    }
                } else if skim.at_word("requires") {
                    // The grammar splits the clause from what it has seen of the statement.
                    skim.requires_clause()?;
                } else if skim.eat_word("typename") {
                    let path = skim.path(true)?;
                    skim.name_type(path)?;
                } else if !skim.at(";") {
                    skim.expression()?;
                }
                skim.expect(";")?;
            }
            Ok(())
        })?;
        self.expect("}")?;
        Ok(Shape::Other)
    }

    /// `{ a, .b = c, [1] = d, { e } }` with the number of its elements.
    fn list(&mut self) -> Bail<u8> {
        let close = self.matching(self.pos)?;
        if !self.at("{") {
            return Err(());
        }
        self.pos += 1;
        self.enclosed(|skim| {
            let mut count = 0usize;
            while skim.pos < close {
                skim.element()?;
                count += 1;
                if skim.eat(",") || skim.pos == close {
                    continue;
                }
                // `ROW(a) ROW(b)` or `ROWS` on a line: macros write their commas.
                let last = skim.pos - 1;
                let of_macro = skim.sign(last, ")")
                    || is_macro_like(skim.txt(last)) && skim.on_new_line(skim.pos);
                if !of_macro || !(skim.is_name(skim.pos) || skim.at("{") || skim.at(".")) {
                    return Err(());
                }
                skim.beyond();
            }
            if skim.pos != close {
                return Err(());
            }
            skim.pos += 1;
            Ok(u8::try_from(count).unwrap_or(NO_ARITY - 1))
        })
    }

    fn element(&mut self) -> Bail<()> {
        if self.class(self.pos) == Class::Attribute {
            self.beyond();
            self.attributes()?;
        }
        let start = self.pos;
        let mut designated = false;
        loop {
            if self.at(".") {
                self.pos += 1;
                self.any_word()?;
            } else if self.at("[") && (!self.cpp && !self.objc || designated || self.designates()) {
                self.pos += 1;
                self.enclosed(|skim| {
                    skim.conditional()?;
                    if skim.eat("...") {
                        skim.conditional()?;
                    }
                    skim.expect("]")
                })?;
            } else {
                break;
            }
            designated = true;
        }
        if designated {
            if !self.eat("=") {
                // `[2] a` of old GNU, `.a{1}` of C++
                self.beyond();
                if self.cpp && !self.at("{") {
                    return Err(());
                }
            }
        } else if self.is_name(start) && self.sign(start + 1, ":") {
            self.pos += 2;
        }
        if self.at("{") {
            self.list()?;
            return Ok(());
        }
        let shape = self.assignment()?;
        if self.cpp && self.eat("...") {
            return Ok(());
        }
        self.read(shape, Slot::Element);
        Ok(())
    }

    /// Whether the bracket here is a designator and no lambda.
    fn designates(&self) -> bool {
        self.matching(self.pos).is_ok_and(|close| {
            let designates = ["=", ".", "["]
                .iter()
                .any(|sign| self.sign(close + 1, sign));
            // `{ [row next].name }`
            let message = self.objc && !self.sign(close + 1, "=") && self.holds_message(self.pos);
            designates && !message
        })
    }

    /// `asm volatile ("add" : "=r"(a) : "r"(b) : "cc" : done)`
    fn assembly(&mut self) -> Bail<()> {
        self.pos += 1;
        while matches!(
            self.txt(self.pos),
            "volatile" | "__volatile__" | "__volatile" | "inline" | "goto"
        ) {
            if self.at_word("__volatile") {
                self.beyond();
            }
            self.pos += 1;
        }
        let close = self.matching(self.pos)?;
        self.expect("(")?;
        let read = self.attempt(|skim| {
            skim.enclosed(|skim| {
                if skim.class(skim.pos) != Class::Text && skim.class(skim.pos) != Class::Name {
                    return Err(());
                }
                skim.texts()?;
                let mut section = 0;
                while skim.pos < close {
                    // `::` is one sign in C++.
                    section += if skim.at("::") { 2 } else { 1 };
                    if !skim.eat("::") {
                        skim.expect(":")?;
                    }
                    if section > 4 {
                        return Err(());
                    }
                    while skim.pos < close && !skim.at(":") && !skim.at("::") {
                        skim.operand(section)?;
                        if !skim.eat(",") {
                            break;
                        }
                    }
                }
                Ok(())
            })
        });
        if read.is_none() {
            self.scrap(close)?;
        }
        self.pos = close + 1;
        Ok(())
    }

    /// `[name] "=r" (a)`, `"cc"` or a label.
    fn operand(&mut self, section: usize) -> Bail<()> {
        if section > 2 {
            return if section == 3 {
                self.texts().map(|_| ())
            } else {
                self.name().map(|_| ())
            };
        }
        if self.eat("[") {
            self.name()?;
            self.expect("]")?;
        }
        if self.class(self.pos) != Class::Text {
            return Err(());
        }
        self.pos += 1;
        while self.class(self.pos) == Class::Text || self.is_name(self.pos) {
            self.beyond();
            self.pos += 1;
        }
        self.expect("(")?;
        self.enclosed(Self::assignment)?;
        self.expect(")")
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
        emitted.append(&mut self.written.refs);
        emitted.sort_by_key(|raw| raw.byte);
        let mut folded: Vec<RawRef> = Vec::with_capacity(emitted.len());
        for raw in emitted {
            match folded.last_mut() {
                Some(known) if known.byte == raw.byte => {
                    if priority(raw.kind) >= priority(known.kind) {
                        let qualifier = raw.qualifier.or(known.qualifier.take());
                        *known = RawRef { qualifier, ..raw };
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
    fn signature(&self, def: &RawDef, prefix: &str) -> String {
        let whole = self.text.get(def.start..def.end).unwrap_or_default();
        let head;
        let raw = match def.body {
            _ if def.kind == SymKind::Method && whole.starts_with(['-', '+']) => {
                head = engine::method_header(whole);
                &head
            }
            Some(body) => self.text.get(def.start..body).unwrap_or_default(),
            None if def.kind.is_callable() => engine::prototype_header(whole),
            None => engine::first_header(whole),
        };
        let header = engine::tidy_brackets(&facts::normalize_space(raw));
        let header = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        let written = format!("{prefix}{header}");
        facts::clip(&engine::compact_parameters(&written, &def.name, 160), 160)
    }

    fn assemble(mut self) -> Parsed {
        let mut defs = std::mem::take(&mut self.defs);
        defs.append(&mut self.written.defs);
        defs.sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let context = FileContext {
            path: self.path,
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut source_identities: Vec<SourceIdentity> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            let parent = stack.last().copied();
            stack.push(index);
            let of_type = parent.filter(|&parent| symbols[parent].kind().is_type());
            // A C function between the methods of an Objective-C class is a function.
            let c_function =
                parent.is_some_and(|parent| symbols[parent].signature.starts_with('@'));
            let mut kind = match def.kind {
                SymKind::Fn if of_type.is_some() && !c_function => SymKind::Method,
                kind => kind,
            };
            let owner = if def.owner.is_empty() {
                of_type
                    .filter(|_| kind == SymKind::Method)
                    .map_or_else(String::new, |parent| symbols[parent].name.to_string())
            } else {
                def.owner.clone()
            };
            if kind == SymKind::Fn
                && !owner.is_empty()
                && def.name == owner.rsplit("::").next().unwrap_or(&owner)
            {
                kind = SymKind::Method;
            }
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
            let prefix = (self.hooks.signature_prefix)(kind, text);
            // The engine puts a type alias on the line of its name.
            let first = if kind == SymKind::Alias {
                def.name_byte
            } else {
                def.start
            };
            let last = (def.start + text.trim_ascii_end().len()).saturating_sub(1);
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.as_str().into(),
                parent: parent.and_then(|parent| u32::try_from(parent).ok()),
                owner: owner.into(),
                line: self.line_at(first),
                end_line: self.line_at(last.max(def.start)),
                signature: self.signature(def, prefix).into(),
                doc: def.doc.as_str().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
            if let (Some(identity), Ok(index)) = (&def.identity, u32::try_from(index)) {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Symbol,
                    index,
                    identity: identity.clone(),
                });
            }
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
        let declared_at: FastSet<usize> = defs.iter().map(|def| def.name_byte).collect();
        let functions: FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut selected: Vec<(Ref, Option<String>)> = self
            .fold()
            .into_iter()
            .filter(|raw| {
                let builtin = raw.qualifier.is_none() && (self.hooks.builtin)(&raw.name);
                !declared_at.contains(&raw.byte)
                    && (!builtin || functions.contains(raw.name.as_str()))
            })
            .map(|raw| {
                let reference = Ref {
                    kind: raw.kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope: scope_of(raw.byte),
                    line: raw.line,
                    byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                };
                (reference, raw.identity)
            })
            .collect();
        selected.sort_by(|(a, _), (b, _)| {
            (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
                b.line,
                &b.name,
                b.kind,
                &b.qualifier,
                b.scope,
                b.byte,
            ))
        });
        let mut refs: Vec<Ref> = Vec::with_capacity(selected.len());
        for (index, (reference, identity)) in selected.into_iter().enumerate() {
            if let (Some(identity), Ok(index)) = (identity, u32::try_from(index)) {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Reference,
                    index,
                    identity,
                });
            }
            refs.push(reference);
        }
        source_identities.sort_unstable_by_key(|entry| (entry.kind, entry.index));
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
                declared: true,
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
            // A static member is a definition of its own, so its field belongs to what is around it.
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
        let mut imports = std::mem::take(&mut self.written.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                symbols,
                imports,
                refs,
                bindings,
                fields,
                envs,
                coverage: Coverage::Complete,
                source_identities: (!source_identities.is_empty())
                    .then(|| source_identities.into_boxed_slice()),
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-c", feature = "lang-cpp"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::domain::filetype::{Ambiguous, resolve_ambiguous};
    use crate::extract::engine::{self, Parsed};
    use std::path::{Path, PathBuf};

    /// The language of a file. Headers are told apart by their text, as in a walk.
    fn file_type(path: &str, source: &[u8]) -> FileType {
        match path.rsplit('.').next() {
            Some("c") => FileType::C,
            Some("h") => resolve_ambiguous(Ambiguous::Header, source, false).unwrap_or(FileType::C),
            _ => FileType::Cpp,
        }
    }

    /// The bytes both paths read.
    fn readable(path: &str, source: &[u8]) -> Vec<u8> {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        if file_type(path, source) == FileType::Cpp {
            return masked;
        }
        crate::extract::c_specifiers::rewrite(&masked, false).map_or(masked, |(bytes, _)| bytes)
    }

    /// The engine side of the oracle, mirroring the dispatch: grammar pack plus the SQL post-parse,
    /// before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(file_type(path, source), path, Some(source))
                .expect("C pack");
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
            crate::extract::lang::lookup_for_source(file_type(path, source), path, Some(source))
                .expect("C pack");
        if file_type(path, source) == FileType::C {
            super::extract(path, source, false, true, &pack.hooks)
        } else {
            super::extract_cpp(path, source, false, true, &pack.hooks)
        }
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let source = readable(path, source);
        let Some(fast) = reader_parsed(path, &source) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, &source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    /// One text per area. The mutation test grows with the square of their length.
    const MATCH_FIXTURES: &[(&str, &str)] = &[
        (
            "declarators.c",
            "typedef struct row row_t, *row_p;\ntypedef void (*done_f)(row_t *), *other;\n/* Doc. */\nstruct row { row_t *kids[4]; int grid[2][3], (*run)(int), last; } first, *head;\nstatic const char *const names[] = { \"a\" }, *title = \"b\";\nextern int shared; int (*pick(int a))(int) { return 0; }\nvoid f(row_t **all, char *text[3], int (*cb)(row_t *)) { row_t *stack[2], one; done_f d; cb(all[0]); }\n",
        ),
        (
            "declarators.cpp",
            "namespace a { struct Row { ~Row() {} Row& up_; Row list_[3]; int (*cb_)(int), n_; static int x, *y; }; }\nvoid a::b::C::f() { } int ::g() { return 1; }\n/// Doc.\ntemplate <class T>\nstruct Box { T* get(); } box;\n/// Load.\ntemplate <> int load<int>(Row r = Row(), int n = 3, const Row& o = kNone) { for (Row& i : r.all) { i.run(); } return n; }\nRow first, *second[2]; const int kMax = static_cast<int>(3); int Row::x = 1; int (*pick(int a))(int) { return 0; }\n",
        ),
        (
            "heads.c",
            "// License.\n#include <a/b.h>\n#include \"c.h\"\n#define LIMIT 3 // why\n#define MAX(a, b) \\\n  ((a) > (b))\n/* A row. */\nstruct row { int id, *next; struct row **all; unsigned low : 3; int (*run)(int); char text[4]; };\ntypedef struct { int x; } point, *points;\ntypedef enum kind { ONE, TWO = 1 << 2, /* last */ THREE } kind_t;\nunion any { int i; float f; };\n/// Makes it.\nstatic inline struct row *make(const char *name, int n, ...) { return 0; }\nrow_t find(row_t *key, void (*done)(int)) { return *key; }\nint (*handler)(int) = run, count, total = 1;\nextern row_t first;\nstatic const row_t table[] = { { \"a\", run }, [1] = { .run = &go, .id = LIMIT } };\nint old(a, b) int a; row_t *b; { return a; }\n",
        ),
        (
            "statements.c",
            "void f(int n) {\n  row_t *r = next(n), s;\n  int i;\n  for (i = 0; i < n; i++) { if (r->ok && r->run(r)) continue; else break; }\n  for (int j = n, *p = q; j; j--) ;\n  while (n--) do { n -= STEP; } while (n > LIMIT);\n  switch (n) { case ONE: go(); break; case 2: default: s = *r; }\n  a * b; a * b * c;\n  goto done;\ndone:\n  return n ? r : s;\n}\n",
        ),
        (
            "values.c",
            "int f(void) {\n  x = (T)a + (U *)b - (c) * d; y = (T){ 1, z }; w = sizeof(T *) + sizeof x + sizeof(y);\n  v = a[i]->b.c(&d, *e, \"s\" NAME \"t\", 'c', -1, 0x1Ful, 1.5e-3f);\n  u = !a && ~b | c ^ d & e == f != g << 2 >> 1 % h;\n  (*cb)(a); (void)b; *p++ = q, r = &s; t += a ? b : c;\n  h = getenv(\"HOME\"); k = ({ int z = a; z; }); offsetof(T, m); n = _Generic(a, int: b);\n  return (a);\n}\n",
        ),
        (
            "conditions.c",
            "#ifndef A_H\n#define A_H\n#if defined(X) && LEVEL > 2 || !HAS(Y, 1)\nint a;\n#elif Z\nint b = 1;\n#else\nstatic int c(void) { return 1; }\n#endif\n#ifdef W\nint d = 2;\nstruct s {\n#ifdef V\n  int e;\n#endif\n  int f; };\n#endif\nenum { G,\n#ifdef U\n  H,\n#endif\n  I };\nvoid j(void) {\n#if K\n  k();\n#endif\n  l();\n}\n#endif\n",
        ),
        (
            "classes.cpp",
            "#include <a>\nnamespace shop::core {\n// A store.\nclass Store final : public Base<Row>, private virtual ns::Other {\n public:\n  Store() = default;\n  explicit Store(int n, Row r = Row()) : Base(n), rows_{r}, n_(n) {}\n  virtual ~Store();\n  Store& operator=(const Store&) = delete;\n  virtual Row* next(int i) const noexcept override = 0;\n  bool operator()(Row a) { return a.ok(); }\n  operator bool() const { return n_; }\n  static constexpr int kMax = 3; static Row* one; mutable int n_ = 0;\n  friend class Peer; friend bool operator==(const Row& a, const Row& b);\n  using Key = ns::Key; enum class Mode : int { kA, kB = 2 };\n  template <typename T, int N = 3> T* get(T&& t) const { return nullptr; }\n private:\n  std::vector<Row> rows_; int a[3], *b;\n};\n}\n",
        ),
        (
            "functions.cpp",
            "namespace { int hidden = 1; }\n/// Adds.\ntemplate <typename T, class... U> T add(T a, U... rest) { return a; }\nRow Store::next(int i) { return row_; }\nStore::Store() : n_(1) { }\nStore::~Store() { }\nRow* Table<K>::Iterator::seek(const Row& k) { return k.p; }\nauto size(int n) -> decltype(n) { return n; }\nRow operator+(Row a, Row b) { return a; }\nns::Row& pick(ns::Row& r) { return r; }\nusing Fn = std::function<void(const Row&, int)>;\ntypedef std::map<int, std::vector<Row>> Rows;\ntemplate <> struct Hash<Row> { int h; };\nextern \"C\" { int run(void); Row last = first; }\nTEST_F(Fixture, Name) { Check(1); }\nstatic_assert(sizeof(int) == 4, \"x\");\n",
        ),
        (
            "locals.cpp",
            "void f(Row&& r, const std::string& s, int* p) {\n  Row a, b(r), c(1, s), d{p}, e = r;\n  auto x = Row(1); auto* y = new Row(p, 2); auto [k, v] = r;\n  const auto& z = ns::make<Row>(a, &b, ns::kMax);\n  for (const auto& i : rows) { use(i); } for (int i = 0, n = 3; i < n; ++i) ;\n  if (Row q = next(); q.ok) { } else if (auto w = a) { }\n  try { throw Error(a); } catch (const Error& e) { log(e); } catch (...) { }\n  delete p; delete[] y; a * b; ns::Row t; std::vector<Row> u;\n  switch (n) { case Mode::kA: return; default: break; }\n}\n",
        ),
        (
            "expressions.cpp",
            "Row g(Row a) {\n  auto f = [a, &b, this, c = d](int e) mutable -> Row { return e; };\n  x = static_cast<Row*>(p)->go<int>(a) + Max<int, 3>::value; y = a < b && c > d;\n  h({a, b}, Row{1, c}, ns::Row{}, [](auto t) { return t; }); z = (T)a * (b)(c);\n  m = std::getenv(\"HOME\"); n = R\"(a\"b)\"; o = \"x\"_s + 1'000 + 2ms; q = sizeof...(args);\n  r = (args + ...); s = a <=> b; t = not a and b; u = p->~Row(); v = int(a) + T(b);\n  w(std::move(a), rest...); co_await k; new (p) Row(a); a.b::c(); ::go(a);\n  return a;\n}\n",
        ),
        (
            "concepts.cpp",
            "template <typename T> concept Sized = requires(T a) { a.size(); { a[0] } -> Same<int>; typename T::part; };\ntemplate <Sized T> requires Small<T> && (sizeof(T) > 2) void f(T t);\nvoid g(Sized auto a, auto b) { if constexpr (Ok<T>) { co_return a; } }\ntemplate <class T> Row(T) -> Row<T>;\ntemplate <template <class> class C, auto V> struct W : C<int> { };\n",
        ),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            for source in [(*source).to_owned(), source.replace('\n', "\r\n")] {
                if !check(path, source.as_bytes())? {
                    return Err(format!("given up: {path}\n{source}"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=.?:#,", check)
    }

    /// Symbols as `owner.name kind`.
    fn symbols(path: &str, source: &str) -> Vec<String> {
        let parsed = reader_parsed(path, source.as_bytes()).expect("a readable file");
        parsed
            .facts
            .symbols
            .iter()
            .map(|symbol| format!("{}.{} {:?}", symbol.owner, symbol.name, symbol.kind()))
            .collect()
    }

    /// References in source order as `name kind`, with `<qualifier>` where one stands in front.
    fn references(path: &str, source: &str) -> Vec<String> {
        let parsed = reader_parsed(path, source.as_bytes()).expect("a readable file");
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
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "x.cc",
                "void f() { x = a < b >> c; }",
                &["a Value", "b Value", "c Value"],
            ),
            (
                "x.cc",
                "void f() { if (a < b || c > (d)) e(); }",
                &["a Value", "b Value", "c Value", "e Call"],
            ),
            (
                "x.cc",
                "void f() { for_each(row, rows) { run(); } }",
                &["for_each Call", "row Value", "rows Value", "run Call"],
            ),
            ("x.c", "row (*run)(col);", &["row Type", "col Type"]),
            (
                "x.c",
                "void f(void) { LIST_EACH(row, rows) { run(); } }",
                &["LIST_EACH Call", "row Value", "rows Value", "run Call"],
            ),
            (
                "x.c",
                "void f(void) { n = va_arg(list, int); }",
                &["va_arg Call", "list Value"],
            ),
        ];
        for (path, source, expected) in cases {
            assert_eq!(references(path, source), *expected, "{source}");
        }
        // A macro in a class declares no method.
        assert_eq!(
            symbols("x.cc", "struct Row { DISALLOW_COPY(Row); int id; };"),
            [".Row Struct"]
        );
    }

    /// A cut condition is read with one branch, others with all of them.
    #[test]
    fn cut_conditions_keep_one_branch() {
        let cases: &[(&str, &[&str])] = &[
            (
                "#ifdef A\nint f(int a) {\n#else\nint g(void) {\n#endif\n  return 1;\n}\nint h(void) { return 2; }\n",
                &[".f Fn", ".h Fn"],
            ),
            (
                "#ifdef A\nint f(int a) {\n#endif\n#ifndef A\nint g(void) {\n#endif\n  return 1;\n}\n",
                &[".f Fn"],
            ),
            (
                "#ifdef A\nint f(void) { return 1; }\n#else\nint g(void) { return 2; }\n#endif\n",
                &[".f Fn", ".g Fn"],
            ),
            (
                "#if 0\nthis isn't code\n#endif\nint f(void) { return 1; }\n",
                &[".f Fn"],
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(symbols("x.c", source), *expected, "{source}");
        }
        let table = "row rows[] = {\n  { a },\n#ifdef A\n  { b },\n#else\n  { c },\n#endif\n};\n";
        assert_eq!(
            references("x.c", table),
            ["row Type", "a Value", "b Value", "c Value"]
        );
        let cut = "void f(void) {\n  run(a,\n#ifdef A\n    b\n#else\n    c, d\n#endif\n  );\n}\n";
        let parsed = reader_parsed("x.c", cut.as_bytes()).expect("a readable file");
        let call = parsed
            .facts
            .refs
            .iter()
            .find(|reference| reference.kind == RefKind::Call);
        assert_eq!(call.map(|call| call.arity), Some(2));
    }

    /// Forms that the grammars reject.
    #[test]
    fn valid_forms_beyond_the_grammar_are_read() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "x.c",
                "main(argc, argv) char **argv; { return argc; }",
                &[".main Fn"],
            ),
            (
                "x.c",
                "_Thread_local int a;\nauto b = 1;",
                &[".a Var", ".b Var"],
            ),
            (
                "x.c",
                "void f(void) { typeof(a->b) c; goto *d; switch (e) { case 1 ... 9: g(); } }",
                &[".f Fn"],
            ),
            (
                "x.cc",
                "export module shop;\nexport int run() { return 1; }",
                &[".run Fn"],
            ),
            (
                "x.cc",
                "struct Row { int : 3; void (Row::*run)(int); int id() { return 1; } };",
                &[".Row Struct", "Row.id Method"],
            ),
            (
                "x.cc",
                "template class Box<int>;\nvoid f(this auto &self, int a = {});",
                &[".f Fn"],
            ),
            (
                "x.cc",
                "TEST_CASE(\"adds\", \"[x]\") { CHECK_THROWS_AS(f(), std::exception); }",
                &[".TEST_CASE Fn"],
            ),
            (
                "x.cc",
                "class Row : public QObject {\n  Q_OBJECT\n public slots:\n  void run();\n};",
                &[".Row Class", "Row.run Method"],
            ),
            (
                "x.c",
                "#  // no directive\nint f(void) { int a = 64 KB; return (4 MB) + a; }",
                &[".f Fn"],
            ),
            (
                "x.c",
                "void f(void FAR *, int);\nint g(char z_const **a) { return *(int FAR *)a; }",
                &[".f Fn", ".g Fn"],
            ),
            (
                "x.c",
                "static int _load(int a) UNUSED { return a; }\nenum row { A = 1\n OLD(A) };",
                &["._load Fn", ".row Enum", ".A Const"],
            ),
            (
                "x.cc",
                "void f() { a.connect<&sort<int>>(); limit<int> = 2; struct row next{1}; }",
                &[".f Fn"],
            ),
            (
                "x.cc",
                "template <typename T> struct Row : enable_if<I < count<T>::value, int> {};",
                &[".Row Struct"],
            ),
            (
                "x.cc",
                "struct Row {\n  PUSH\n  IGNORE(\"-Wall\")\n  int id() { return 1; }\n};",
                &[".Row Struct", "Row.id Method"],
            ),
            (
                "x.cc",
                "bool ROW_CALL operator&&(Row a, Row b);\nint a = f<unsigned __int64>();",
                &[".operator&& Fn", ".a Var"],
            ),
            (
                "x.cc",
                "EXPORT extern template int load<int>(int);\nint g() { return 1; }",
                &[".g Fn"],
            ),
        ];
        for (path, source, expected) in cases {
            assert_eq!(symbols(path, source), *expected, "{source}");
        }
    }

    #[test]
    fn invalid_files_are_given_up() {
        for (path, source) in [
            ("x.c", "int f(void) { a b c; }"),
            ("x.c", "int f(void) { x = ; }"),
            ("x.c", "int f(void) {"),
            ("x.c", "int a = \"open;\n"),
            ("x.c", "#if A\nint a;\n"),
            ("x.c", "#if A &\nint a;\n#endif\n"),
            ("x.c", "#unknown\nint a;\n"),
            ("x.c", "int f(void) { 1 = a; }"),
            ("x.c", "struct a { __declspec };"),
            ("x.cc", "struct a { __attribute__ };"),
            ("x.cc", "namespace a { __declspec }"),
            ("x.cc", "class A { int }"),
            ("x.cc", "template <typename T,> void f();"),
            ("x.cc", "void f() { a.; }"),
        ] {
            assert!(reader_parsed(path, source.as_bytes()).is_none(), "{source}");
        }
    }

    /// The C files of the public Lua sources, where they are at hand.
    fn corpus_files() -> Vec<PathBuf> {
        fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for path in entries.flatten().map(|entry| entry.path()) {
                if path.is_dir() {
                    collect(&path, out);
                } else if matches!(
                    path.extension().and_then(|extension| extension.to_str()),
                    Some("c" | "h")
                ) {
                    out.push(path);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        collect(&root.join("research/corpora/lua"), &mut files);
        if files.is_empty() {
            collect(&root.join("tests/fixtures/languages/c"), &mut files);
        }
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    #[test]
    fn corpus_matches_engine() -> Result<(), String> {
        let files = corpus_files();
        if files.is_empty() {
            return Err("no C corpus files".to_owned());
        }
        for path in &files {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            if std::str::from_utf8(&source).is_err() {
                continue;
            }
            match check(&display, &source) {
                Ok(true) => {}
                Ok(false) => return Err(format!("given up: {display}")),
                Err(diff) => return Err(format!("{display}: {diff}")),
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        for extension in ["c", "h", "cc", "cpp", "cxx", "hpp"] {
            crate::extract::fast::support::probe(extension, check);
        }
    }
}
