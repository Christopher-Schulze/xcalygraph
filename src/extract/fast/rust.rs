//! Rust skim extractor (TASK 227): a token-stream parser that reproduces the
//! tree-sitter engine facts for `.rs` files byte-for-byte, or bails to the
//! engine path. The differential oracle in `fast::tests_rust` proves identity
//! over fixtures, corpora and mutated inputs; dispatch stays off until the
//! throughput gate passes (see `docs/tasks/227-python-skim.patch` pattern).

use crate::domain::facts::{
    Binding, EnvAccess, EnvRead, FieldName, Fields, Import, PATTERN_BINDING, Ref, RefKind,
    SourceIdentity, SourceIdentityKind, SymKind, VariantField, clip, clip_space, normalize_space,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion, Parsed};
use crate::extract::fast::lexer::{Lexer, Tok, Token};
use std::ops::Range;

mod macros;
mod wrapped;

pub use macros::GeneratedFunction;
pub use wrapped::unwrapped_items;

/// Work guard against pathological token streams (mirrors the Python skim).
const MATCH_LIMIT: u32 = 4_000_000;
/// Nested functions, blocks and brackets count twice or three times.
const MAX_DEPTH: usize = 200;
/// Qualifier source-text budget; longer qualifiers use chain links in the
/// engine, so the skim bails on them.
const QUALIFIER_BUDGET: usize = 80;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FKind {
    File,
    DeclList,
    Block,
    FnItem,
    Closure,
    MatchArm,
    IfExpr,
    WhileExpr,
    LetDecl,
    LetCond,
    ForExpr,
}

/// One parser frame: scope records for binding visibility and for the
/// `Vec`-element shadowing scan, completed as parsing proceeds.
struct Frame {
    kind: FKind,
    end: u32,
    /// End of the consequence (if) or body (while) for pattern visibility.
    limit_end: u32,
    /// Start of a for-expression body.
    body_start: u32,
    /// Declaration list of a `mod` item (shadowing scan stops after it).
    is_mod_body: bool,
    uses: Vec<String>,
    declared: Vec<String>,
}

impl Frame {
    fn new(kind: FKind) -> Self {
        Frame {
            kind,
            end: 0,
            limit_end: 0,
            body_start: 0,
            is_mod_body: false,
            uses: Vec::new(),
            declared: Vec::new(),
        }
    }
}

/// Visibility evidence snapshot taken when a binding is created.
enum Vis {
    /// Generic walk from the binding's ancestors (innermost last in the list
    /// is the stack order; the walk iterates in reverse).
    Generic {
        end: u32,
        local: bool,
        ancestors: Vec<usize>,
    },
    /// Tuple-pattern walk (`pattern_visibility` in `bindings.rs`).
    Pattern {
        name_end: u32,
        ancestors: Vec<usize>,
    },
    /// For-expression loop variable: body range.
    ForBody { body_start: u32, end: u32 },
}

struct RawDef {
    name: String,
    kind: SymKind,
    start: u32,
    end: u32,
    name_tok: u32,
    line: u32,
    body_start: Option<u32>,
    owner: Option<String>,
    impl_id: Option<usize>,
    start_tok: usize,
    /// Declaration by a macro whose argument is the name.
    generated: Option<GeneratedFunction>,
    /// `impl` record index for owner resolution already captured in `owner`
    /// for associated types; methods resolve through `impl_id`.
    node_kind: &'static str,
}

#[derive(Clone)]
struct RawRefObs {
    kind: RefKind,
    name: Name,
    qualifier: Option<Name>,
    /// Dedup key: name token index plus 0 for the name token itself, 1 for a
    /// path/generic node starting at that token, 2 and up for the further functions an
    /// `impl` bound covers.
    key: (u32, u32),
    position: u32,
    line: u32,
    arity: u8,
    identity: Option<String>,
}

struct RawRef {
    kind: Option<RefKind>,
    name: Name,
    qualifier: Option<Name>,
    position: u32,
    line: u32,
    arity: u8,
    identity: Option<String>,
}

struct RawImport {
    line: u32,
    tree: Option<String>,
    path: Option<String>,
    alias: Option<String>,
    reexport: bool,
}

struct RawBinding {
    name: String,
    /// Typed-branch evidence resolved after the parse (shadowing needs the
    /// completed scope records).
    typed: Option<TypedBinding>,
    ctor_type: Option<String>,
    range_type: Option<String>,
    variant: bool,
    variant_path: Option<String>,
    variant_index: i64,
    variant_scrutinee: Option<String>,
    call_text: Option<String>,
    call_try: bool,
    position: u32,
    line: u32,
    vis: Vis,
}

struct TypedBinding {
    /// Type token range [first, last).
    range: (usize, usize),
    shape: TypeShape,
    scope_frames: Vec<usize>,
}

/// Structural shape of a parsed type, for the `Vec`/slice element rule.
#[derive(Clone)]
enum TypeShape {
    Ref(Box<TypeShape>),
    Array(Option<(usize, usize)>),
    Generic {
        head: (usize, usize),
        first_arg: Option<(usize, usize)>,
    },
    Other,
}

struct RawField {
    name: String,
    type_name: String,
    position: u32,
}

struct RawVariant {
    variant: String,
    type_name: String,
    position: u32,
    index: u32,
}

struct RawEnv {
    name: String,
    position: u32,
    line: u32,
}

struct ImplRec {
    start: u32,
    end: u32,
    target: String,
    /// `target`, or the list that the block is for.
    block: String,
    trait_name: Option<String>,
    /// Start bytes of direct `function_item` names in the body.
    fn_name_starts: Vec<u32>,
    /// Deferred generic-parameter / where-clause implement observations,
    /// resolved once the body (and its first function) is known.
    pending_bounds: Vec<(BoundInfo, Option<String>)>,
    pending_names: Vec<usize>,
    pending_obs: Range<usize>,
}

struct AttrRec {
    first_tok: usize,
    text: String,
}

/// One parsed path segment (token index).
#[derive(Clone, Copy)]
struct Seg {
    tok: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum CallForm {
    PlainIdent,
    Scoped,
    Field,
    GenericPlain,
    GenericScoped,
    GenericField,
    Other,
}

enum Atom {
    Path {
        segs: Vec<Seg>,
        turbo: bool,
        turbo_last: bool,
    },
    FieldAccess {
        recv_start: usize,
        recv_end: usize,
        recv_start_byte: u32,
        recv_end_byte: u32,
        name_tok: usize,
        name_pos: u32,
        name_text: String,
        turbo: bool,
    },
    Called {
        form: CallForm,
        field_info: Option<FieldInfo>,
        call_text: Option<String>,
    },
    BlockLike,
    StructLit {
        segs: Vec<Seg>,
    },
    Qualified {
        name_tok: usize,
        qualifier: String,
        turbo: bool,
    },
    Try(Box<Atom>),
    Await,
    Paren,
    Macro,
    Other,
}

/// One branch of the `if` or `match` that starts at the token `host`: the tokens of its pattern or
/// condition and of its value.
struct Branch {
    host: usize,
    pattern: (usize, usize),
    value: (usize, usize),
}

struct FieldInfo {
    recv_first: usize,
    recv_last: usize,
    name_text: String,
    turbo: bool,
}

#[derive(Clone)]
struct BoundInfo {
    /// 0 = plain identifier, 1 = scoped/generic node at `start_tok`.
    tag: u8,
    start_tok: usize,
    generic_args: Option<usize>,
    sugar: bool,
    question: bool,
    text_range: (usize, usize),
}

struct TypeParam {
    name_tok: usize,
    name: String,
    bounds: Vec<BoundInfo>,
}

#[derive(Clone, PartialEq)]
enum ItemCtx {
    Top,
    Impl(usize),
    Trait(String),
    Extern,
}

struct Parser<'a> {
    src: &'a [u8],
    toks: Vec<Token>,
    pos: usize,
    line_starts: Vec<u32>,
    hooks: &'a Hooks,
    defs: Vec<RawDef>,
    refs: Vec<RawRefObs>,
    imports: Vec<RawImport>,
    bindings: Vec<RawBinding>,
    fields: Vec<RawField>,
    variants: Vec<RawVariant>,
    envs: Vec<RawEnv>,
    impls: Vec<ImplRec>,
    impl_stack: Vec<usize>,
    /// Argument group and `impl` of the macros invoked in item position.
    item_macros: Vec<(usize, Option<usize>)>,
    returns: Vec<(u32, String)>,
    frames: Vec<Frame>,
    stack: Vec<usize>,
    /// Inline `mod` ancestors for `#[path]` refs: (name text, path value).
    inline_mods: Vec<(String, Option<String>)>,
    ticks: u32,
    depth: usize,
    suppress_or_pattern: bool,
    /// The next expression is a statement, see `parse_statement_expr`.
    statement: bool,
    /// The parsed statement ended with its block.
    block_ends: bool,
    /// Steps from the current pattern up to its root; `None` blocks typing the names below.
    pattern_steps: Vec<Option<String>>,
    /// Names bound by the patterns of the open statements.
    leaves: Vec<PatternLeaf>,
    /// Branches read so far inside the value of the innermost `let`.
    branches: Vec<Branch>,
    /// Receiver start, opening parenthesis and argument slot of a method callback.
    closure_host: Option<(usize, usize, usize)>,
    /// The last `&value` that an operator can apply to.
    borrowed: Option<Borrowed>,
}

/// First token of a `&value`, and the tokens of the value.
#[derive(Clone, Copy)]
struct Borrowed {
    first: usize,
    start: usize,
    end: usize,
}

/// One name bound inside a pattern.
struct PatternLeaf {
    tok: usize,
    /// Steps from the pattern root, outermost first; `None` when the type cannot follow them.
    steps: Option<String>,
    /// Existing variant binding of the name.
    binding: Option<usize>,
}

impl<'a> Parser<'a> {
    fn new(source: &'a [u8], hooks: &'a Hooks) -> Option<Self> {
        let mut toks = Vec::new();
        let mut bad = false;
        for tok in Lexer::new_rs(source) {
            bad |= tok.bad;
            toks.push(tok);
        }
        if bad {
            return None;
        }
        let mut line_starts = vec![0u32];
        for (index, byte) in source.iter().enumerate() {
            if *byte == b'\n' {
                line_starts.push(u32::try_from(index + 1).ok()?);
            }
        }
        Some(Parser {
            src: source,
            toks,
            pos: 0,
            line_starts,
            hooks,
            defs: Vec::new(),
            refs: Vec::new(),
            imports: Vec::new(),
            bindings: Vec::new(),
            fields: Vec::new(),
            variants: Vec::new(),
            envs: Vec::new(),
            impls: Vec::new(),
            returns: Vec::new(),
            frames: Vec::new(),
            stack: Vec::new(),
            inline_mods: Vec::new(),
            ticks: 0,
            depth: 0,
            suppress_or_pattern: false,
            statement: false,
            block_ends: false,
            pattern_steps: Vec::new(),
            leaves: Vec::new(),
            branches: Vec::new(),
            closure_host: None,
            borrowed: None,
            impl_stack: Vec::new(),
            item_macros: Vec::new(),
        })
    }

    fn tick(&mut self) -> Option<()> {
        self.ticks += 1;
        (self.ticks < MATCH_LIMIT).then_some(())
    }

    fn text_of(&self, start: u32, end: u32) -> &str {
        std::str::from_utf8(&self.src[start as usize..end as usize]).unwrap_or_default()
    }

    fn tok_text(&self, index: usize) -> &str {
        let tok = &self.toks[index];
        self.text_of(tok.start, tok.end)
    }

    fn tok_range_text(&self, first: usize, last_excl: usize) -> String {
        if first >= last_excl || last_excl > self.toks.len() {
            return String::new();
        }
        let start = self.toks[first].start;
        let end = self.toks[last_excl - 1].end;
        self.text_of(start, end).to_owned()
    }

    fn byte_of(&self, index: usize) -> u32 {
        self.toks[index].start
    }

    fn end_of(&self, index: usize) -> u32 {
        self.toks[index].end
    }

    fn line_of_byte(&self, byte: u32) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    fn is_comment(&self, index: usize) -> bool {
        matches!(self.toks[index].kind, Tok::LineComment | Tok::BlockComment)
    }

    fn next_code(&self, from: usize) -> Option<usize> {
        let mut index = from;
        while index < self.toks.len() {
            if !self.is_comment(index) {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    fn peek(&self) -> Option<usize> {
        self.next_code(self.pos)
    }

    fn peek2(&self) -> Option<usize> {
        self.peek().and_then(|index| self.next_code(index + 1))
    }

    fn bump(&mut self) -> Option<usize> {
        let index = self.peek()?;
        self.pos = index + 1;
        Some(index)
    }

    fn is_punct(&self, index: usize, byte: u8) -> bool {
        self.toks[index].kind == Tok::Punct && self.src[self.toks[index].start as usize] == byte
    }

    fn peek_is_punct(&self, byte: u8) -> bool {
        self.peek().is_some_and(|index| self.is_punct(index, byte))
    }

    fn is_word(&self, index: usize, word: &str) -> bool {
        self.toks[index].kind == Tok::Word && self.tok_text(index) == word
    }

    fn peek_word(&self, word: &str) -> bool {
        self.peek().is_some_and(|index| self.is_word(index, word))
    }

    fn adjacent(&self, first: usize, second: usize) -> bool {
        self.toks[first].end == self.toks[second].start
    }

    /// `::` from the token `first` on; `H: ::core::hash::Hasher` starts with a single colon.
    fn double_colon(&self, first: usize) -> bool {
        self.is_punct(first, b':')
            && self
                .next_code(first + 1)
                .is_some_and(|second| self.is_punct(second, b':') && self.adjacent(first, second))
    }

    fn single_colon(&self, at: usize) -> bool {
        self.is_punct(at, b':') && !self.double_colon(at)
    }

    fn peek_single_colon(&self) -> bool {
        self.peek().is_some_and(|at| self.single_colon(at))
    }

    fn expect_punct(&mut self, byte: u8) -> Option<usize> {
        let index = self.peek()?;
        self.is_punct(index, byte).then(|| self.bump()).flatten()
    }

    fn expect_word(&mut self, word: &str) -> Option<usize> {
        self.peek()
            .filter(|&index| self.is_word(index, word))
            .and_then(|_| self.bump())
    }
}

const HARD_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "auto", "default", "union", "gen",
    "try",
];

const PRIMITIVE_TYPES: &[&str] = &[
    "bool", "char", "str", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64",
    "u128", "usize", "f32", "f64",
];

fn is_hard_keyword(text: &str) -> bool {
    HARD_KEYWORDS.contains(&text)
}

/// Reserved/contextual keywords tree-sitter still tokenizes as `identifier`
/// in binding position (`let default = ..`, `let union = ..`).
fn is_reserved_ident(text: &str) -> bool {
    matches!(
        text,
        "abstract"
            | "auto"
            | "become"
            | "box"
            | "default"
            | "do"
            | "final"
            | "gen"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "union"
            | "unsized"
            | "virtual"
            | "yield"
    )
}

fn is_binding_ident(text: &str) -> bool {
    !is_hard_keyword(text) || is_reserved_ident(text)
}

fn is_tuple_index(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn is_chain_step(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'#' | b'$' | b':')
                || byte >= 0x80
        })
}

fn root_ref_suppressed(text: &str) -> bool {
    matches!(text, "crate" | "self" | "super")
}

pub fn is_primitive(text: &str) -> bool {
    PRIMITIVE_TYPES.contains(&text)
}

impl<'a> Parser<'a> {
    fn push_frame(&mut self, kind: FKind, _start: u32) -> usize {
        let index = self.frames.len();
        self.frames.push(Frame::new(kind));
        self.stack.push(index);
        index
    }

    fn pop_frame(&mut self, index: usize, end: u32) {
        self.frames[index].end = end;
        if let Some(position) = self.stack.iter().rposition(|&frame| frame == index) {
            self.stack.truncate(position);
        }
    }

    fn ancestors(&self) -> Vec<usize> {
        self.stack.clone()
    }

    fn record_use(&mut self, text: &str) {
        if let Some(&top) = self.stack.last() {
            self.frames[top].uses.push(text.to_owned());
        }
    }

    fn record_declared(&mut self, name: &str) {
        if let Some(&top) = self.stack.last() {
            self.frames[top].declared.push(name.to_owned());
        }
    }

    /// Attribute groups (`#[...]` and inner `#![...]`) at the cursor.
    fn collect_attrs(&mut self) -> Option<Vec<AttrRec>> {
        let mut attrs = Vec::new();
        while let Some(hash) = self.peek() {
            if !self.is_punct(hash, b'#') {
                break;
            }
            let second = self.next_code(hash + 1);
            let bracket = match second {
                Some(index) if self.is_punct(index, b'[') => index,
                Some(index) if self.is_punct(index, b'!') => {
                    let third = self.next_code(index + 1)?;
                    if !self.is_punct(third, b'[') {
                        break;
                    }
                    third
                }
                _ => break,
            };
            let start_tok = hash;
            let mut depth = 0usize;
            let mut index = bracket;
            let mut closed = None;
            while index < self.toks.len() {
                let token = &self.toks[index];
                if token.kind == Tok::Punct {
                    let byte = self.src[token.start as usize];
                    if byte == b'[' {
                        depth += 1;
                    } else if byte == b']' {
                        depth -= 1;
                        if depth == 0 {
                            closed = Some(index);
                            break;
                        }
                    }
                }
                index += 1;
            }
            let close = closed?;
            // Validate the attribute shape: a `::` path, then optionally one
            // group or one `=` value. Anything else is not an attribute.
            {
                let mut state = 0u32;
                let mut segs: Vec<Seg> = Vec::new();
                let mut at = self.next_code(bracket + 1);
                while let Some(tok_at) = at {
                    if tok_at >= close {
                        break;
                    }
                    if self.toks[tok_at].kind == Tok::Word {
                        if matches!(state, 0 | 6) {
                            segs.push(Seg { tok: tok_at });
                        }
                        state = match state {
                            0 | 6 => 1,
                            _ => return None,
                        };
                    } else if self.is_punct(tok_at, b':') {
                        state = match state {
                            0 | 1 => 2,
                            2 => 6,
                            _ => return None,
                        };
                    } else if self.is_punct(tok_at, b'(')
                        || self.is_punct(tok_at, b'[')
                        || self.is_punct(tok_at, b'{')
                    {
                        if state != 1 {
                            return None;
                        }
                        let group_close = self.group_close(tok_at, close)?;
                        state = 4;
                        at = self.next_code(group_close + 1);
                        continue;
                    } else if self.is_punct(tok_at, b'=') {
                        if state != 1 {
                            return None;
                        }
                        // `#![doc = include_str!("../README.md")]`
                        self.pos = tok_at + 1;
                        self.parse_expr(0, false)?;
                        if self.peek() != Some(close) {
                            return None;
                        }
                        state = 4;
                        break;
                    } else {
                        return None;
                    }
                    at = self.next_code(tok_at + 1);
                }
                if state != 1 && state != 4 {
                    return None;
                }
                // `#[suite::case]` uses the attribute macro.
                if segs.len() >= 2 {
                    self.emit_path_types(&segs)?;
                    self.emit_value_scoped(&segs)?;
                }
            }
            // The attribute token tree (its first group) carries the same
            // call patterns as macro bodies: `#[cfg(not(unix))]` refs `not`.
            let mut at = bracket + 1;
            while at < close && self.pos <= bracket {
                if !self.is_comment(at)
                    && (self.is_punct(at, b'(')
                        || self.is_punct(at, b'[')
                        || self.is_punct(at, b'{'))
                {
                    let group_close = self.group_close(at, close + 1)?;
                    self.macro_facts(at + 1, group_close)?;
                    break;
                }
                at += 1;
            }
            let text = self.tok_range_text(start_tok, close + 1);
            attrs.push(AttrRec {
                first_tok: start_tok,
                text,
            });
            self.pos = close + 1;
        }
        Some(attrs)
    }

    /// Backward attribute group whose `]` token is at raw index `close`:
    /// returns the raw index of its `#`.
    fn attr_group_start(&self, close: usize) -> Option<usize> {
        if !self.is_punct(close, b']') {
            return None;
        }
        let mut depth = 0usize;
        let mut index = close as i64;
        while index >= 0 {
            let at = index as usize;
            if self.toks[at].kind == Tok::Punct {
                let byte = self.src[self.toks[at].start as usize];
                if byte == b']' {
                    depth += 1;
                } else if byte == b'[' {
                    depth -= 1;
                    if depth == 0 {
                        let prev = self.prev_code(at);
                        return match prev {
                            Some(hash) if self.is_punct(hash, b'#') => Some(hash),
                            Some(bang) if self.is_punct(bang, b'!') => {
                                let hash = self.prev_code(bang)?;
                                self.is_punct(hash, b'#').then_some(hash)
                            }
                            _ => None,
                        };
                    }
                }
            }
            index -= 1;
        }
        None
    }

    fn prev_code(&self, index: usize) -> Option<usize> {
        let mut at = index;
        while at > 0 {
            at -= 1;
            if !self.is_comment(at) {
                return Some(at);
            }
        }
        None
    }

    fn prev_any(&self, index: usize) -> Option<usize> {
        (index > 0).then(|| index - 1)
    }

    fn row0(&self, tok: usize) -> i64 {
        i64::from(self.toks[tok].line) - 1
    }

    fn end_row0(&self, tok: usize) -> i64 {
        let end = self.toks[tok].end;
        let byte = end.saturating_sub(1);
        i64::from(self.line_of_byte(byte)) - 1
    }

    /// Leading comment block of the file, mirroring the engine `file_doc`.
    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for (index, token) in self.toks.iter().enumerate() {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let text = self.tok_text(index);
            if text.starts_with("#!") {
                continue;
            }
            lines.push(strip_comment(
                text.trim_start_matches("//!").trim_start_matches("/*!"),
            ));
        }
        crate::domain::facts::clip_space(&lines.join(" "), 400)
    }

    /// Doc comment lines directly above the token at `start_tok`, mirroring
    /// the engine `doc_comment` sibling walk over comments and attributes.
    fn doc_comment(&self, start_tok: usize) -> String {
        // Row-adjacency walk mirroring the engine `doc_comment`. Engine
        // end rows are exclusive; tree-sitter spans for `///` doc comments
        // include the trailing newline, so an outer-doc line comment
        // tolerates one blank line, while plain line comments, block
        // comments and attribute groups tolerate none. Skim end rows are
        // inclusive (probed against the tree shape, TASK 227).
        let mut expected_row = self.row0(start_tok);
        let mut lines: Vec<String> = Vec::new();
        let mut current = self.prev_any(start_tok);
        while let Some(at) = current {
            let token = &self.toks[at];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                let text = self.tok_text(at);
                let slack = if token.kind == Tok::LineComment
                    && text.starts_with("///")
                    && !text.starts_with("////")
                {
                    2
                } else {
                    1
                };
                if self.end_row0(at) + slack < expected_row {
                    break;
                }
                if text.starts_with("//!") || text.starts_with("/*!") {
                    break;
                }
                let start = token.start as usize;
                let (end, next) = (self.end_row0(at) as u32, expected_row as u32);
                if !crate::extract::engine::trails_code(self.src, start, end, next) {
                    lines.push(strip_comment(text));
                }
                expected_row = self.row0(at);
                current = self.prev_any(at);
            } else if self.is_punct(at, b']')
                && let Some(hash) = self.attr_group_start(at)
            {
                if self.end_row0(at) + 1 < expected_row {
                    break;
                }
                expected_row = self.row0(hash);
                current = self.prev_any(hash);
            } else {
                break;
            }
        }
        lines.reverse();
        let joined = lines.join(" ");
        crate::domain::facts::first_sentence(&joined)
    }

    /// Attribute texts directly before the item, mirroring `decorations`.
    fn decorations(&self, start_tok: usize) -> String {
        let mut current = self.prev_any(start_tok);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        while let Some(at) = current {
            let token = &self.toks[at];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                current = self.prev_any(at);
            } else if self.is_punct(at, b']')
                && let Some(hash) = self.attr_group_start(at)
            {
                ranges.push((hash, at + 1));
                current = self.prev_any(hash);
            } else {
                break;
            }
        }
        ranges.reverse();
        ranges
            .iter()
            .map(|&(first, last)| self.tok_range_text(first, last))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Platform cfg flags from preceding attributes, mirroring
    /// `platform_cfg_flags` in `lang/rust.rs`.
    fn platform_cfg_flags(&self, start_tok: usize) -> u8 {
        let mut flags = 0u8;
        let mut current = self.prev_any(start_tok);
        while let Some(at) = current {
            let token = &self.toks[at];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                current = self.prev_any(at);
            } else if self.is_punct(at, b']')
                && let Some(hash) = self.attr_group_start(at)
            {
                flags |= platform_family_flag(&self.tok_range_text(hash, at + 1));
                current = self.prev_any(hash);
            } else {
                break;
            }
        }
        flags
    }

    fn emit_ref(&mut self, obs: RawRefObs) {
        self.refs.push(obs);
    }

    fn emit_type(&mut self, name_tok: usize, qualifier: Option<String>) {
        if matches!(self.tok_text(name_tok), "_" | "true" | "false") {
            return;
        }
        self.emit_ref(RawRefObs {
            kind: RefKind::Type,
            name: self.tok_text(name_tok).into(),
            qualifier: qualifier.map(Into::into),
            key: (name_tok as u32, 0),
            position: self.byte_of(name_tok),
            line: self.toks[name_tok].line,
            arity: crate::domain::facts::NO_ARITY,
            identity: None,
        });
    }

    /// Source slice of a token range, bailing when it exceeds the qualifier
    /// budget (the engine records chain links there instead).
    fn qualifier_slice(&self, first: usize, last_excl: usize) -> Option<String> {
        let raw = self.tok_range_text(first, last_excl);
        Some(clip_space(&raw, QUALIFIER_BUDGET))
    }

    /// Token index of a leading `::` path root directly before `tok`.
    fn rooted_start(&self, tok: usize) -> Option<usize> {
        let c2 = self.prev_code(tok)?;
        if !self.is_punct(c2, b':') {
            return None;
        }
        let c1 = self.prev_code(c2)?;
        self.is_punct(c1, b':').then_some(c1)
    }

    /// Qualifier for a path whose segments are `segs`: text before the last
    /// segment, with the `self::` rule for scoped-identifier parents.
    fn path_qualifier(&self, segs: &[Seg], scoped_ident_parent: bool) -> Option<Option<String>> {
        let (_last, init) = segs.split_last()?;
        if init.is_empty() {
            return Some(None);
        }
        let mut end = init[init.len() - 1].tok + 1;
        while let Some(c1) = self.next_code(end) {
            if !self.is_punct(c1, b':') {
                break;
            }
            let Some(c2) = self.next_code(c1 + 1) else {
                break;
            };
            if !self.is_punct(c2, b':') {
                break;
            }
            let Some(lt) = self.next_code(c2 + 1) else {
                break;
            };
            if !self.is_punct(lt, b'<') {
                break;
            }
            let mut depth = 0usize;
            let mut at = lt;
            let mut closed = None;
            while at < self.toks.len() {
                if self.is_punct(at, b'<') {
                    depth += 1;
                } else if self.is_punct(at, b'>') {
                    depth -= 1;
                    if depth == 0 {
                        closed = Some(at + 1);
                        break;
                    }
                }
                at += 1;
            }
            let Some(next) = closed else { break };
            end = next;
        }
        // Scoped (call/value/macro) qualifiers keep a leading `::` path
        // root (the engine records `::std::panic` for
        // `::std::panic::catch_unwind`); type qualifiers strip it.
        let start = if scoped_ident_parent {
            self.rooted_start(init[0].tok).unwrap_or(init[0].tok)
        } else {
            init[0].tok
        };
        let raw = self.tok_range_text(start, end);
        if scoped_ident_parent && raw == "self" {
            return Some(Some("self::".to_owned()));
        }
        Some(Some(clip_space(&raw, QUALIFIER_BUDGET)))
    }

    /// Matching `(` for the `)` at `close`, scanning backwards over code tokens.
    fn match_paren_back(&self, close: usize, start: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut at = close;
        loop {
            let tok = self.prev_code(at)?;
            if tok < start {
                return None;
            }
            if self.is_punct(tok, b')') {
                depth += 1;
            } else if self.is_punct(tok, b'(') {
                if depth == 0 {
                    return Some(tok);
                }
                depth -= 1;
            }
            at = tok;
        }
    }

    /// Strip one trailing turbofish `::<...>` ending at `end` (exclusive):
    /// returns the index of the first `:` when present, else `end`.
    fn strip_turbofish(&self, end: usize) -> usize {
        let Some(gt) = self.prev_code(end) else {
            return end;
        };
        if !self.is_punct(gt, b'>') {
            return end;
        }
        let mut depth = 0usize;
        let mut at = gt;
        let lt = loop {
            let Some(tok) = self.prev_code(at) else {
                return end;
            };
            if self.is_punct(tok, b'>') {
                depth += 1;
            } else if self.is_punct(tok, b'<') {
                if depth == 0 {
                    break tok;
                }
                depth -= 1;
            }
            at = tok;
        };
        let Some(c2) = self.prev_code(lt) else {
            return end;
        };
        if !self.is_punct(c2, b':') {
            return end;
        }
        let Some(c1) = self.prev_code(c2) else {
            return end;
        };
        if !self.is_punct(c1, b':') {
            return end;
        }
        c1
    }

    fn is_member_tok(&self, at: usize) -> bool {
        self.toks[at].kind == Tok::Word
            || (self.toks[at].kind == Tok::Number && is_tuple_index(self.tok_text(at)))
    }

    /// Engine `rust_chain_link` over the receiver token range `[start, end)`.
    fn rust_chain_link(&self, start: usize, end: usize) -> Option<String> {
        let mut fields: Vec<(String, usize)> = Vec::new();
        let mut tries = 0usize;
        let mut pos = end;
        let close = loop {
            let last = self.prev_code(pos)?;
            if last < start {
                return None;
            }
            if self.is_punct(last, b'?') {
                tries += 1;
                pos = last;
                continue;
            }
            if self.toks[last].kind == Tok::Word
                && self.tok_text(last) == "await"
                && self.prev_code(last).is_some_and(|d| self.is_punct(d, b'.'))
            {
                pos = self.prev_code(last)?;
                continue;
            }
            if self.is_punct(last, b')') {
                break last;
            }
            if self.is_member_tok(last)
                && self
                    .prev_code(last)
                    .is_some_and(|dot| dot >= start && self.is_punct(dot, b'.'))
            {
                let name = self.tok_text(last);
                if !is_chain_step(name) {
                    return None;
                }
                fields.push((name.to_owned(), tries));
                tries = 0;
                pos = self.prev_code(last)?;
                continue;
            }
            return None;
        };
        let lparen = self.match_paren_back(close, start)?;
        let fend = self.strip_turbofish(lparen);
        let name_tok = self.prev_code(fend)?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let dot = self.prev_code(name_tok)?;
        if !self.is_punct(dot, b'.') {
            return None;
        }
        let inner_end = self
            .prev_code(dot)
            .map_or_else(|| self.byte_of(start), |tok| self.end_of(tok));
        let inner = self.text_of(self.byte_of(start), inner_end);
        inner.chars().nth(QUALIFIER_BUDGET)?;
        let byte = self.byte_of(name_tok);
        let mut link = format!(
            "{}@{byte}:{tries}",
            crate::domain::facts::CHAIN_QUALIFIER_PREFIX
        );
        if let Some(callback) = self.callback(name_tok, lparen, close) {
            link.push('(');
            link.push_str(&callback);
            link.push(')');
        }
        for (name, ft) in fields.into_iter().rev() {
            link.push(',');
            link.push_str(&name);
            for _ in 0..ft {
                link.push('?');
            }
        }
        Some(link)
    }

    fn add_leaf(&mut self, tok: usize, binding: Option<usize>) {
        let mut steps = String::new();
        let mut known = true;
        for step in &self.pattern_steps {
            match step {
                Some(step) => {
                    steps.push(',');
                    steps.push_str(step);
                }
                None => known = false,
            }
        }
        self.leaves.push(PatternLeaf {
            tok,
            steps: known.then_some(steps),
            binding,
        });
    }

    /// Engine `tuple_part`: the tokens of `a` that `x` takes from `(x, y) = (a, b)`, and the steps
    /// that are left.
    fn tuple_part<'s>(
        &self,
        (start, end): (usize, usize),
        steps: &'s str,
    ) -> Option<(usize, usize, &'s str)> {
        let part = steps
            .strip_prefix(',')?
            .strip_prefix(crate::domain::facts::STEP_TUPLE_PART)?;
        let digits = part.find(',').unwrap_or(part.len());
        let (position, rest) = part.split_at(digits);
        let position = position.parse::<usize>().ok()?;
        if !self.is_punct(start, b'(') || !self.is_punct(end - 1, b')') {
            return None;
        }
        let mut commas = Vec::new();
        let (mut depth, mut angles, mut at) = (0usize, 0usize, start + 1);
        while at < end - 1 {
            if self.toks[at].kind == Tok::Punct {
                match self.src[self.toks[at].start as usize] {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
                    b'<' if angles > 0
                        || self
                            .prev_code(at)
                            .is_some_and(|last| self.is_punct(last, b':')) =>
                    {
                        angles += 1;
                    }
                    b'>' => angles = angles.saturating_sub(1),
                    b',' if depth == 0 && angles == 0 => commas.push(at),
                    _ => {}
                }
            }
            at += 1;
        }
        // `(a)` is no tuple.
        commas.first()?;
        commas.push(end - 1);
        let from = match position.checked_sub(1) {
            Some(before) => commas.get(before)? + 1,
            None => start + 1,
        };
        let (from, to) = (self.next_code(from)?, *commas.get(position)?);
        if from >= to {
            return None;
        }
        self.tuple_part((from, to), rest)
            .or(Some((from, self.prev_code(to)? + 1, rest)))
    }

    /// A destructured local shadows outer items even when its type cannot be recovered. `value`
    /// holds the tokens of the value it comes from.
    fn bind_leaves(&mut self, from: usize, chain: Option<&str>, value: Option<(usize, usize)>) {
        if self.leaves.len() == from {
            return;
        }
        let ancestors = self.ancestors();
        for leaf in self.leaves.split_off(from) {
            let part = value
                .zip(leaf.steps.as_deref())
                .and_then(|(value, steps)| self.tuple_part(value, steps));
            let typed = match part {
                Some((start, end, steps)) => self
                    .value_chain(start, end)
                    .map(|chain| format!("{chain}{steps}")),
                None => chain
                    .zip(leaf.steps.as_deref())
                    .map(|(chain, steps)| format!("{chain}{steps}")),
            };
            if let Some(binding) = leaf.binding {
                if let Some(typed) =
                    typed.filter(|typed| typed.ends_with(crate::domain::facts::STEP_INNER))
                {
                    self.bindings[binding].variant = false;
                    self.bindings[binding].range_type = Some(typed);
                }
                continue;
            }
            let range_type = Some(typed.unwrap_or_else(|| PATTERN_BINDING.to_owned()));
            self.bindings.push(RawBinding {
                name: self.tok_text(leaf.tok).to_owned(),
                typed: None,
                ctor_type: None,
                range_type,
                variant: false,
                variant_path: None,
                variant_index: 0,
                variant_scrutinee: None,
                call_text: None,
                call_try: false,
                position: self.byte_of(leaf.tok),
                line: self.toks[leaf.tok].line,
                vis: Vis::Pattern {
                    name_end: self.end_of(leaf.tok),
                    ancestors: ancestors.clone(),
                },
            });
        }
    }

    /// Tagged member chain of the value `[start, end)`, behind any `&` and `&mut`.
    fn value_chain(&self, start: usize, end: usize) -> Option<String> {
        // `None::<Store>` names a generic item, not a variable.
        if self
            .next_code(end)
            .is_some_and(|next| self.is_punct(next, b':'))
            || self
                .prev_code(end)
                .is_some_and(|last| self.is_punct(last, b'>'))
        {
            return None;
        }
        self.borrowed_chain(start, end)
    }

    /// Engine `branch_chain` of one branch; `bindings` is where the names of the value start.
    fn branch_chain(&self, branch: &Branch, bindings: usize) -> Option<String> {
        let start = self.next_code(branch.value.0)?;
        let head = self.tok_text(start);
        if !is_binding_ident(head) && !matches!(head, "crate" | "self" | "super" | "Self") {
            return None;
        }
        let chain = self.value_chain(start, branch.value.1)?;
        let (name, rest) = crate::extract::lang::rust::branch_head(&chain)?;
        let (first, last) = branch.pattern;
        if !(first..last).any(|tok| self.is_word(tok, name)) {
            return Some(chain);
        }
        let (from, to) = (self.byte_of(first), self.byte_of(last));
        let bound = self.bindings[bindings..]
            .iter()
            .rev()
            .find(|binding| binding.name == name && (from..to).contains(&binding.position));
        crate::extract::lang::rust::continued(bound?.range_type.as_deref()?, rest)
    }

    fn borrowed_chain(&self, mut start: usize, end: usize) -> Option<String> {
        while self.is_punct(start, b'&') {
            start = self.next_code(start + 1)?;
            if self.is_word(start, "mut") {
                start = self.next_code(start + 1)?;
            }
        }
        let single = self.next_code(start + 1).is_none_or(|next| next >= end);
        if single
            && (self.toks[start].kind != Tok::Word
                || !is_binding_ident(self.tok_text(start)) && !self.is_word(start, "self"))
        {
            return None;
        }
        self.tagged_chain_of(start, end, 1, crate::domain::facts::VALUE_CHAIN_STEPS)
    }

    /// Engine `rust_callback` of the member call `name(..)`.
    fn callback(&self, name: usize, open: usize, close: usize) -> Option<String> {
        let arguments = self.text_of(self.end_of(open), self.byte_of(close));
        if self.strip_turbofish(open) != open
            && let Some(last) = self.prev_code(open)
            && let Some(named) = crate::domain::rust_text::named_result(
                self.tok_text(name),
                self.text_of(self.end_of(name), self.end_of(last)),
                arguments,
            )
        {
            return Some(named);
        }
        if !crate::domain::rust_text::takes_callback(self.tok_text(name)) {
            return None;
        }
        crate::domain::rust_text::callback_shape(arguments)
    }

    /// Engine `tagged_chain` over the receiver token range `[start, end)`.
    fn tagged_chain(&self, start: usize, end: usize) -> Option<String> {
        self.tagged_chain_of(start, end, 2, usize::MAX)
    }

    /// Opening bracket of the index ending at `close` and whether the index is a range.
    fn index_back(&self, close: usize, start: usize) -> Option<(usize, bool)> {
        let mut depth = 0usize;
        let mut range = false;
        let mut at = close;
        loop {
            let tok = self.prev_code(at).filter(|&tok| tok >= start)?;
            if self.is_punct(tok, b']') || self.is_punct(tok, b')') || self.is_punct(tok, b'}') {
                depth += 1;
            } else if self.is_punct(tok, b'[')
                || self.is_punct(tok, b'(')
                || self.is_punct(tok, b'{')
            {
                if depth == 0 {
                    return self.is_punct(tok, b'[').then_some((tok, range));
                }
                depth -= 1;
            } else if depth == 0
                && self.is_punct(tok, b'.')
                && self.is_punct(at, b'.')
                && self.adjacent(tok, at)
            {
                range = true;
            }
            at = tok;
        }
    }

    fn tagged_chain_of(
        &self,
        mut start: usize,
        end: usize,
        shortest: usize,
        longest: usize,
    ) -> Option<String> {
        let mut steps: Vec<(String, bool, usize)> = Vec::new();
        let mut callbacks: smallvec::SmallVec<[(usize, String); 1]> = smallvec::SmallVec::new();
        let mut tries = 0usize;
        let mut pos = end;
        'steps: loop {
            let last = self.prev_code(pos)?;
            if last < start || steps.len() >= longest {
                return None;
            }
            if self.is_punct(last, b'?') {
                tries += 1;
                pos = last;
                continue;
            }
            if self.toks[last].kind == Tok::Word
                && self.tok_text(last) == "await"
                && self.prev_code(last).is_some_and(|d| self.is_punct(d, b'.'))
            {
                pos = self.prev_code(last)?;
                continue;
            }
            if self.is_punct(last, b']')
                && let Some((open, range)) = self.index_back(last, start)
                && open > start
            {
                if !range {
                    steps.push((crate::domain::facts::STEP_INDEX.to_owned(), false, tries));
                    tries = 0;
                }
                pos = open;
                continue;
            }
            if self.is_punct(last, b')') {
                let lparen = self.match_paren_back(last, start)?;
                if lparen == start {
                    // `(*x).name()`: the steps go on behind the place.
                    start = self.next_code(start + 1)?;
                    while self.is_punct(start, b'*') || self.is_punct(start, b'&') {
                        start = self.next_code(start + 1)?;
                        if self.is_word(start, "raw")
                            && let Some(kind) = self.next_code(start + 1)
                            && (self.is_word(kind, "const") || self.is_word(kind, "mut"))
                        {
                            start = self.next_code(kind + 1)?;
                        }
                        if self.is_word(start, "mut") {
                            start = self.next_code(start + 1)?;
                        }
                    }
                    pos = last;
                    continue;
                }
                let fend = self.strip_turbofish(lparen);
                let name_tok = self.prev_code(fend)?;
                let member = self.is_member_tok(name_tok)
                    && self
                        .prev_code(name_tok)
                        .is_some_and(|dot| dot >= start && self.is_punct(dot, b'.'));
                if member {
                    if let Some(callback) = self.callback(name_tok, lparen, last) {
                        callbacks.push((steps.len(), callback));
                    }
                    steps.push((self.tok_text(name_tok).to_owned(), true, tries));
                    tries = 0;
                    pos = self.prev_code(name_tok)?;
                    continue 'steps;
                }
                steps.push((self.tok_range_text(start, name_tok + 1), true, tries));
                break 'steps;
            }
            if self.is_member_tok(last)
                && self
                    .prev_code(last)
                    .is_some_and(|dot| dot >= start && self.is_punct(dot, b'.'))
            {
                steps.push((self.tok_text(last).to_owned(), false, tries));
                tries = 0;
                pos = self.prev_code(last)?;
                continue;
            }
            steps.push((self.tok_range_text(start, last + 1), false, tries));
            break 'steps;
        }
        if steps.len() < shortest || steps.iter().any(|(name, _, _)| !is_chain_step(name)) {
            return None;
        }
        let mut tagged = String::from(crate::domain::facts::CHAIN_QUALIFIER_PREFIX);
        for (index, (name, call, ft)) in steps.iter().enumerate().rev() {
            if index + 1 < steps.len() {
                tagged.push(',');
            }
            tagged.push_str(name);
            if *call {
                tagged.push('(');
                if let Some((_, callback)) = callbacks.iter().find(|(at, _)| *at == index) {
                    tagged.push_str(callback);
                }
                tagged.push(')');
            }
            for _ in 0..*ft {
                tagged.push('?');
            }
        }
        Some(tagged)
    }

    fn emit_env(&mut self, name: String, position: u32, line: u32) {
        if !name.is_empty() {
            self.envs.push(RawEnv {
                name,
                position,
                line,
            });
        }
    }
}

fn strip_comment(text: &str) -> String {
    text.lines()
        .map(|line| {
            line.trim()
                .trim_start_matches("///")
                .trim_start_matches("//")
                .trim_start_matches("/**")
                .trim_start_matches("/*")
                .trim_end_matches("*/")
                .trim_start_matches('*')
                .trim_start_matches('#')
                .trim_start_matches("--")
                .trim()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

const UNIX_TARGET_OS: [&str; 10] = [
    "linux",
    "macos",
    "ios",
    "android",
    "freebsd",
    "netbsd",
    "openbsd",
    "dragonfly",
    "solaris",
    "illumos",
];

fn platform_family_flag(attribute: &str) -> u8 {
    use crate::domain::facts::{FLAG_RUST_CFG_NOT_UNIX, FLAG_RUST_CFG_UNIX};
    let compact: String = attribute.chars().filter(|ch| !ch.is_whitespace()).collect();
    let Some(predicate) = compact
        .strip_prefix("#[cfg(")
        .and_then(|rest| rest.strip_suffix(")]"))
    else {
        return 0;
    };
    let value = |key: &str| {
        predicate
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix("=\""))
            .and_then(|rest| rest.strip_suffix('"'))
    };
    match predicate {
        "unix" => FLAG_RUST_CFG_UNIX,
        "not(unix)" | "windows" => FLAG_RUST_CFG_NOT_UNIX,
        _ => match (value("target_os"), value("target_family")) {
            (Some(os), _) if UNIX_TARGET_OS.contains(&os) => FLAG_RUST_CFG_UNIX,
            (Some("windows"), _) | (_, Some("windows" | "wasm")) => FLAG_RUST_CFG_NOT_UNIX,
            (_, Some("unix")) => FLAG_RUST_CFG_UNIX,
            _ => 0,
        },
    }
}

/// Decodes a Rust string or raw-string literal; mirrors the engine helper.
fn rust_string_literal(text: &str) -> Option<String> {
    if let Some(raw) = text.strip_prefix('r') {
        let hashes = raw.bytes().take_while(|byte| *byte == b'#').count();
        if raw.as_bytes().get(hashes) != Some(&b'"') {
            return None;
        }
        let prefix_len = 1usize.checked_add(hashes)?.checked_add(1)?;
        let suffix_len = hashes.checked_add(1)?;
        let content_end = text.len().checked_sub(suffix_len)?;
        let closing = text.get(content_end..)?;
        if closing != format!("\"{}", "#".repeat(hashes)) {
            return None;
        }
        return Some(text.get(prefix_len..content_end)?.to_owned());
    }
    let content = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut chars = content.chars().peekable();
    let mut decoded = String::with_capacity(content.len());
    while let Some(character) = chars.next() {
        if character != '\\' {
            decoded.push(character);
            continue;
        }
        match chars.next()? {
            '\'' => decoded.push('\''),
            '"' => decoded.push('"'),
            '\\' => decoded.push('\\'),
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' => decoded.push('\t'),
            '0' => decoded.push('\0'),
            'x' => {
                let high = chars.next()?.to_digit(16)?;
                let low = chars.next()?.to_digit(16)?;
                let value = high.checked_mul(16)?.checked_add(low)?;
                if value > 0x7f {
                    return None;
                }
                decoded.push(char::from_u32(value)?);
            }
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut digits = String::new();
                loop {
                    match chars.next()? {
                        '}' if !digits.is_empty() => break,
                        '_' => {}
                        digit if digit.is_ascii_hexdigit() => digits.push(digit),
                        _ => return None,
                    }
                }
                let value = u32::from_str_radix(&digits, 16).ok()?;
                decoded.push(char::from_u32(value)?);
            }
            '\n' => while chars.next_if(|ch| ch.is_whitespace()).is_some() {},
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                while chars.next_if(|ch| ch.is_whitespace()).is_some() {}
            }
            _ => return None,
        }
    }
    Some(decoded)
}

struct PathTypeInfo {
    segs: Vec<Seg>,
    generic_args: Option<usize>,
    first_arg: Option<(usize, usize)>,
    first: usize,
    last: usize,
}

enum WhereSink<'x> {
    Collect(&'x mut Vec<(BoundInfo, Option<String>)>),
    Discard,
}

impl<'a> Parser<'a> {
    fn emit_type_path(&mut self, info: &PathTypeInfo) -> Option<()> {
        // The leaf carries the qualified type reference; the head of a long path (three
        // segments or more) or a type head (`Enum::Variant { .. }`) is a use of its own.
        let last_index = info.segs.len() - 1;
        for (index, seg) in info.segs.iter().enumerate() {
            if index != 0 && index != last_index {
                continue;
            }
            let text = self.tok_text(seg.tok);
            if index == 0
                && last_index > 0
                && (self.rooted_start(seg.tok).is_some()
                    || last_index == 1 && !crate::extract::lang::rust::names_type(text))
            {
                continue;
            }
            let bare = last_index == 0 || index != last_index;
            if bare && is_primitive(text) || root_ref_suppressed(text) {
                continue;
            }
            if index == last_index && info.segs.len() >= 2 {
                let qualifier = self.path_qualifier(&info.segs, false)?;
                self.emit_type(seg.tok, qualifier);
            } else {
                self.emit_type(seg.tok, None);
            }
        }
        self.emit_path_owner(&info.segs)
    }

    fn bound_position(&self, bound: &BoundInfo) -> u32 {
        self.byte_of(bound.start_tok)
    }

    fn emit_implement_bound(
        &mut self,
        bound: &BoundInfo,
        qualifier: Option<String>,
        position: u32,
    ) {
        if bound.sugar || bound.question {
            return;
        }
        let raw = self.tok_range_text(bound.text_range.0, bound.text_range.1);
        let arity = 0u8;
        self.emit_ref(RawRefObs {
            kind: RefKind::Implement,
            name: crate::extract::engine::type_name(&raw).into(),
            qualifier: qualifier.map(Into::into),
            key: (bound.start_tok as u32, u32::from(bound.tag)),
            position,
            line: self.toks[bound.start_tok].line,
            arity,
            identity: None,
        });
    }

    fn emit_inherit_bound(&mut self, bound: &BoundInfo) {
        if bound.generic_args.is_some() || bound.sugar || bound.question {
            return;
        }
        self.emit_ref(RawRefObs {
            kind: RefKind::Inherit,
            name: self
                .tok_range_text(bound.text_range.0, bound.text_range.1)
                .into(),
            qualifier: None,
            key: (bound.start_tok as u32, u32::from(bound.tag)),
            position: self.byte_of(bound.start_tok),
            line: self.toks[bound.start_tok].line,
            arity: 0,
            identity: None,
        });
    }

    /// Generic arguments after `<`: assumptions are scanned like types,
    /// associated bindings keep their name unreferenced.
    fn parse_generic_args(&mut self) -> Option<(usize, Option<(usize, usize)>)> {
        self.expect_punct(b'<')?;
        let mut count = 0usize;
        let mut first_arg = None;
        loop {
            self.tick()?;
            if self.peek_is_punct(b'>') {
                self.bump()?;
                break;
            }
            let arg_start = self.peek()?;
            if self.is_punct(arg_start, b'\'') {
                self.bump()?;
                let name = self.bump()?;
                if self.toks[name].kind != Tok::Word {
                    return None;
                }
            } else if self.toks[arg_start].kind == Tok::Word
                && self.peek2().is_some_and(|next| {
                    self.is_punct(next, b'=')
                        && !self
                            .next_code(next + 1)
                            .is_some_and(|after| self.is_punct(after, b'='))
                })
            {
                // Associated binding `Name = Type`: the name is not a reference.
                self.bump()?;
                self.bump()?;
                self.parse_type()?;
            } else if self.toks[arg_start].kind == Tok::Word
                && self.peek2().is_some_and(|next| self.single_colon(next))
            {
                // Associated bounds `Name: Bound + Bound`.
                self.bump()?;
                self.bump()?;
                self.parse_bounds()?;
            } else if matches!(
                self.toks[arg_start].kind,
                Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune
            ) || self.is_punct(arg_start, b'-')
            {
                if self.is_punct(arg_start, b'-') {
                    self.bump()?;
                }
                self.bump()?;
            } else if self.is_punct(arg_start, b'{') {
                self.parse_block_expr()?;
            } else {
                let known = self.refs.len();
                self.parse_type()?;
                if self.peek_is_punct(b'=') {
                    // `ArrayType<T> = Self`: the bound name is no reference here either.
                    if let Some(at) = self.refs[known..]
                        .iter()
                        .position(|found| found.key == (arg_start as u32, 0))
                    {
                        self.refs.remove(known + at);
                    }
                    self.bump()?;
                    self.parse_type()?;
                }
            }
            if first_arg.is_none() {
                let end = self.peek().unwrap_or(arg_start);
                first_arg = Some((arg_start, end));
            }
            count += 1;
            if self.peek_is_punct(b',') {
                self.bump()?;
                continue;
            }
            if self.peek_is_punct(b'>') {
                self.bump()?;
                break;
            }
            return None;
        }
        Some((count, first_arg))
    }

    /// A type-position path: segments with optional generic arguments.
    /// Emits nothing; callers decide which observations the path carries.
    fn parse_type_path(&mut self) -> Option<PathTypeInfo> {
        let first = self.peek()?;
        if self.is_punct(first, b':') {
            let second = self.next_code(first + 1)?;
            if !self.is_punct(second, b':') {
                return None;
            }
            self.bump()?;
            self.bump()?;
        }
        let mut segs: Vec<Seg> = Vec::new();
        let mut generic_args = None;
        let mut first_arg = None;
        loop {
            self.tick()?;
            let seg = self.bump()?;
            if self.toks[seg].kind != Tok::Word {
                return None;
            }
            segs.push(Seg { tok: seg });
            // Generic arguments on this segment, unlike `x as u32 <= y`.
            if self.peek_is_punct(b'<')
                && self.peek().zip(self.peek2()).is_some_and(|(open, next)| {
                    !self.is_punct(next, b'=') || !self.adjacent(open, next)
                })
            {
                let (count, arg) = self.parse_generic_args()?;
                generic_args = Some(count);
                if first_arg.is_none() {
                    first_arg = arg;
                }
            }
            if self.peek_is_punct(b':') {
                let colon = self.peek()?;
                let next = self.next_code(colon + 1)?;
                if !self.double_colon(colon) {
                    break;
                }
                if self
                    .next_code(next + 1)
                    .is_some_and(|after| self.is_punct(after, b'<'))
                {
                    // Turbofish: arguments belong to this segment.
                    self.bump()?;
                    self.bump()?;
                    let (count, arg) = self.parse_generic_args()?;
                    generic_args = Some(count);
                    if first_arg.is_none() {
                        first_arg = arg;
                    }
                    if !self.peek_is_punct(b':') {
                        break;
                    }
                    // `>::` continues the path after turbofish in exotic
                    // qualified forms; consume and continue.
                    let colon = self.peek()?;
                    if !self.double_colon(colon) {
                        break;
                    }
                    self.bump()?;
                    self.bump()?;
                    continue;
                }
                self.bump()?;
                self.bump()?;
                continue;
            }
            break;
        }
        let end_tok = self.pos.min(self.toks.len());
        Some(PathTypeInfo {
            segs,
            generic_args,
            first_arg,
            first,
            last: end_tok,
        })
    }

    /// A `+`-separated bound list; bound paths emit their type observations.
    fn parse_bounds(&mut self) -> Option<Vec<BoundInfo>> {
        let mut bounds = Vec::new();
        loop {
            self.tick()?;
            match self.peek() {
                // `trait Text: where ..` and a trailing `+`
                Some(index)
                    if self.is_word(index, "where")
                        || self.toks[index].kind == Tok::Punct
                            && matches!(
                                self.src[self.toks[index].start as usize],
                                b'{' | b'=' | b';' | b',' | b'>'
                            ) =>
                {
                    break;
                }
                Some(index) if self.is_punct(index, b'\'') => {
                    self.bump()?;
                    let name = self.bump()?;
                    if self.toks[name].kind != Tok::Word {
                        return None;
                    }
                }
                Some(index) if self.is_punct(index, b'?') => {
                    self.bump()?;
                    let info = self.parse_type_path()?;
                    self.emit_type_path(&info)?;
                    let mut bound = self.bound_info(&info);
                    bound.question = true;
                    bounds.push(bound);
                }
                Some(_) if self.peek_word("use") => {
                    // Precise-capturing `use<'a, T>`: lifetimes and names of type parameters.
                    self.bump()?;
                    self.expect_punct(b'<')?;
                    while !self.peek_is_punct(b'>') {
                        let first = self.bump()?;
                        let lifetime = self.is_punct(first, b'\'');
                        let name = if lifetime { self.bump()? } else { first };
                        if self.toks[name].kind != Tok::Word
                            || (lifetime && !self.adjacent(first, name))
                        {
                            return None;
                        }
                        if !lifetime {
                            self.emit_type(name, None);
                        }
                        if !self.peek_is_punct(b',') {
                            break;
                        }
                        self.bump()?;
                    }
                    self.expect_punct(b'>')?;
                }
                Some(_) => {
                    let ranked = self.skip_for_lifetimes()?;
                    let info = self.parse_type_path()?;
                    self.emit_type_path(&info)?;
                    let mut sugar = false;
                    if self.peek_is_punct(b'(') {
                        sugar = true;
                        // Parenthesized fn-trait sugar `Fn(A) -> B`.
                        self.parse_parameters(true)?;
                        if self.peek_is_punct(b'-') {
                            self.bump()?;
                            self.expect_punct(b'>')?;
                            self.parse_type()?;
                        }
                    }
                    let mut bound = self.bound_info(&info);
                    bound.sugar = sugar;
                    if !ranked {
                        bounds.push(bound);
                    }
                }
                None => return None,
            }
            if self.peek_is_punct(b'+') {
                self.bump()?;
                continue;
            }
            break;
        }
        Some(bounds)
    }

    fn bound_info(&self, info: &PathTypeInfo) -> BoundInfo {
        let tag = if info.segs.len() > 1 || info.generic_args.is_some() {
            1
        } else {
            0
        };
        BoundInfo {
            tag,
            start_tok: info.first,
            generic_args: info.generic_args,
            sugar: false,
            question: false,
            text_range: (info.first, info.last),
        }
    }

    /// One type in type position; returns its token range and shape.
    fn parse_type(&mut self) -> Option<(usize, usize, TypeShape)> {
        self.deeper(|skim| skim.parse_type_inside())
    }

    fn parse_type_inside(&mut self) -> Option<(usize, usize, TypeShape)> {
        self.tick()?;
        let first = self.peek()?;
        if self.is_punct(first, b'&') {
            self.bump()?;
            if self.peek_is_punct(b'\'') {
                self.bump()?;
                self.bump()?;
            }
            if self.peek_word("mut") {
                self.bump()?;
            }
            let (_, last, shape) = self.parse_type()?;
            return Some((first, last, TypeShape::Ref(Box::new(shape))));
        }
        if self.is_punct(first, b'*') {
            self.bump()?;
            if self.peek_word("const") || self.peek_word("mut") {
                self.bump()?;
            }
            let (_, last, _) = self.parse_type()?;
            return Some((first, last, TypeShape::Other));
        }
        if self.is_punct(first, b'[') {
            self.bump()?;
            let (elem_first, elem_last, _) = self.parse_type()?;
            if self.peek_is_punct(b';') {
                self.bump()?;
                self.parse_expr(0, false)?;
            }
            let close = self.expect_punct(b']')?;
            return Some((
                first,
                close + 1,
                TypeShape::Array(Some((elem_first, elem_last))),
            ));
        }
        if self.is_punct(first, b'(') {
            self.bump()?;
            if self.peek_is_punct(b')') {
                let close = self.bump()?;
                return Some((first, close + 1, TypeShape::Other));
            }
            self.parse_type()?;
            while self.peek_is_punct(b',') {
                self.bump()?;
                if self.peek_is_punct(b')') {
                    break;
                }
                self.parse_type()?;
            }
            let close = self.expect_punct(b')')?;
            return Some((first, close + 1, TypeShape::Other));
        }
        if self.is_punct(first, b'!') {
            let tok = self.bump()?;
            return Some((first, tok + 1, TypeShape::Other));
        }
        if self.is_word(first, "_") {
            let tok = self.bump()?;
            self.emit_type(tok, None);
            return Some((first, tok + 1, TypeShape::Other));
        }
        if self.peek_word("dyn") || self.peek_word("impl") {
            self.bump()?;
            self.parse_bounds()?;
            let last = self.peek().unwrap_or(self.pos).min(self.toks.len());
            let end = self
                .prev_code_start(last)
                .map_or(first + 1, |prev| prev + 1);
            return Some((first, end, TypeShape::Other));
        }
        if self.is_punct(first, b'<') {
            // Qualified path `<Type as Trait>::Assoc` or `<[u8; 4]>::try_from`.
            self.bump()?;
            self.parse_type()?;
            if self.peek_word("as") {
                self.bump()?;
                let trait_first = self.peek()?;
                if self.toks[trait_first].kind == Tok::Word || self.is_punct(trait_first, b':') {
                    let info = self.parse_type_path()?;
                    self.emit_type_path(&info)?;
                } else {
                    self.parse_type()?;
                }
            }
            let gt = self.expect_punct(b'>')?;
            let mut segs: Vec<Seg> = Vec::new();
            while self.peek_is_punct(b':') {
                let colon = self.peek()?;
                if !self.double_colon(colon) {
                    break;
                }
                self.bump()?;
                self.bump()?;
                let seg = self.bump()?;
                if self.toks[seg].kind != Tok::Word {
                    return None;
                }
                segs.push(Seg { tok: seg });
                if self.turbofish_after(seg) {
                    self.bump()?;
                    self.bump()?;
                }
                if self.peek_is_punct(b'<') {
                    self.parse_generic_args()?;
                }
            }
            if let [.., owner, _] = segs.as_slice() {
                self.emit_qualified_owner(first, owner.tok)?;
            }
            if let Some(last_seg) = segs.last() {
                let qualifier_end = if segs.len() == 1 {
                    gt + 1
                } else {
                    segs[segs.len() - 2].tok + 1
                };
                let qualifier = self.qualifier_slice(first, qualifier_end)?;
                self.emit_type(last_seg.tok, Some(qualifier));
            }
            let end = self.peek().unwrap_or(self.pos).min(self.toks.len());
            return Some((first, end, TypeShape::Other));
        }
        if self.skip_for_lifetimes()? {
            let (_, last, _) = self.parse_type()?;
            return Some((first, last, TypeShape::Other));
        }
        // Function pointer types: `[unsafe] [extern "ABI"] fn(...) -> T`.
        let save = self.pos;
        let is_fn_ptr = {
            let mut probe = self.pos;
            let mut is_fn = false;
            for _ in 0..4 {
                match self.next_code(probe) {
                    Some(index)
                        if self.is_word(index, "unsafe") || self.is_word(index, "async") =>
                    {
                        probe = index + 1;
                    }
                    Some(index) if self.is_word(index, "extern") => {
                        probe = index + 1;
                        if let Some(abi) = self.next_code(probe)
                            && matches!(self.toks[abi].kind, Tok::Str | Tok::RawStr)
                        {
                            probe = abi + 1;
                        }
                    }
                    Some(index) if self.is_word(index, "fn") => {
                        is_fn = true;
                        break;
                    }
                    _ => break,
                }
            }
            is_fn
        };
        if is_fn_ptr {
            self.pos = save;
            while !self.peek_word("fn") {
                self.bump()?;
            }
            self.bump()?;
            self.parse_parameters(true)?;
            if self.peek_is_punct(b'-') {
                self.bump()?;
                self.expect_punct(b'>')?;
                self.parse_type()?;
            }
            let end = self.peek().unwrap_or(self.pos).min(self.toks.len());
            return Some((first, end, TypeShape::Other));
        }
        let info = self.parse_type_path()?;
        if info.generic_args.is_none() && self.macro_group_ahead() {
            // `Token![+]`
            self.bump()?;
            let (open, close, delim) = self.consume_group()?;
            self.emit_macro_call(&info.segs, open, close, delim)?;
            return Some((first, close + 1, TypeShape::Other));
        }
        self.emit_type_path(&info)?;
        let shape = match info.generic_args {
            Some(_) => TypeShape::Generic {
                head: (info.segs[0].tok, info.segs[info.segs.len() - 1].tok + 1),
                first_arg: info.first_arg,
            },
            None => TypeShape::Other,
        };
        Some((info.first, info.last, shape))
    }

    /// `for<'a>` before a type or bound.
    fn skip_for_lifetimes(&mut self) -> Option<bool> {
        let ahead =
            self.peek_word("for") && self.peek2().is_some_and(|next| self.is_punct(next, b'<'));
        if ahead {
            self.bump()?;
            self.parse_generic_params()?;
        }
        Some(ahead)
    }

    /// `!` and the arguments of a macro.
    fn macro_group_ahead(&self) -> bool {
        self.peek_is_punct(b'!')
            && self.peek2().is_some_and(|at| {
                matches!(self.src[self.toks[at].start as usize], b'(' | b'[' | b'{')
            })
    }

    fn prev_code_start(&self, index: usize) -> Option<usize> {
        self.prev_code(index)
    }

    /// `<...>` type parameters after a name; bound paths emit type
    /// observations, the returned records feed implement observations.
    fn parse_generic_params(&mut self) -> Option<Vec<TypeParam>> {
        let mut params = Vec::new();
        if !self.peek_is_punct(b'<') {
            return Some(params);
        }
        self.bump()?;
        loop {
            self.tick()?;
            if self.peek_is_punct(b'>') {
                self.bump()?;
                break;
            }
            self.collect_attrs()?;
            if self.peek_is_punct(b'\'') {
                self.bump()?;
                let name = self.bump()?;
                if self.toks[name].kind != Tok::Word {
                    return None;
                }
                if self.peek_is_punct(b':') {
                    self.bump()?;
                    // Lifetime bounds: lifetimes joined by `+`.
                    loop {
                        if self.peek_is_punct(b'\'') {
                            self.bump()?;
                            self.bump()?;
                        } else {
                            break;
                        }
                        if self.peek_is_punct(b'+') {
                            self.bump()?;
                            continue;
                        }
                        break;
                    }
                }
            } else if self.peek_word("const")
                && self.peek2().is_some_and(|next| {
                    self.toks[next].kind == Tok::Word && !self.is_word(next, "fn")
                })
            {
                self.bump()?;
                self.bump()?;
                self.expect_punct(b':')?;
                self.parse_type()?;
                if self.peek_is_punct(b'=') {
                    self.bump()?;
                    self.parse_primary(false)?;
                }
            } else {
                let name_tok = self.bump()?;
                if self.toks[name_tok].kind != Tok::Word {
                    return None;
                }
                self.emit_type(name_tok, None);
                let mut bounds = Vec::new();
                if self.peek_single_colon() {
                    self.bump()?;
                    bounds = self.parse_bounds()?;
                }
                if self.peek_is_punct(b'=') {
                    self.bump()?;
                    self.parse_type()?;
                }
                params.push(TypeParam {
                    name_tok,
                    name: self.tok_text(name_tok).to_owned(),
                    bounds,
                });
            }
            if self.peek_is_punct(b',') {
                self.bump()?;
                continue;
            }
            if self.peek_is_punct(b'>') {
                self.bump()?;
                break;
            }
            return None;
        }
        Some(params)
    }

    /// Where clause with implement observations routed by `sink`.
    fn parse_where(&mut self, sink: WhereSink<'_>) -> Option<()> {
        if !self.peek_word("where") {
            return Some(());
        }
        self.bump()?;
        let mut sink = sink;
        loop {
            self.tick()?;
            match self.peek() {
                Some(index)
                    if self.is_punct(index, b'{')
                        || self.is_punct(index, b';')
                        || self.is_punct(index, b'=')
                        || self.is_punct(index, b'}') =>
                {
                    break;
                }
                None => break,
                _ => {}
            }
            if self.peek_is_punct(b'\'') {
                self.bump()?;
                self.bump()?;
                if self.peek_is_punct(b':') {
                    self.bump()?;
                    loop {
                        if self.peek_is_punct(b'\'') {
                            self.bump()?;
                            self.bump()?;
                        } else {
                            break;
                        }
                        if self.peek_is_punct(b'+') {
                            self.bump()?;
                            continue;
                        }
                        break;
                    }
                }
            } else {
                self.skip_for_lifetimes()?;
                if self.peek_is_punct(b'!') {
                    return None;
                }
                // Plain `T: bounds` predicate?
                let plain_left = self.peek().and_then(|first| {
                    let second = self.next_code(first + 1)?;
                    (self.toks[first].kind == Tok::Word && self.single_colon(second))
                        .then_some((first, self.tok_text(first).to_owned()))
                });
                if let Some((left_tok, left_name)) = plain_left {
                    self.bump()?;
                    self.bump()?;
                    let named = !is_primitive(&left_name);
                    if named {
                        self.emit_type(left_tok, None);
                    }
                    let bounds = self.parse_bounds()?;
                    for bound in &bounds {
                        match &mut sink {
                            WhereSink::Collect(pending) if named => {
                                pending.push((bound.clone(), Some(left_name.clone())));
                            }
                            WhereSink::Collect(_) | WhereSink::Discard => {}
                        }
                    }
                } else {
                    self.parse_type()?;
                    if self.peek_single_colon() {
                        self.bump()?;
                        self.parse_bounds()?;
                    } else if self.peek_is_punct(b'=') {
                        self.bump()?;
                        self.parse_type()?;
                    }
                }
            }
            if self.peek_is_punct(b',') {
                self.bump()?;
                continue;
            }
            break;
        }
        Some(())
    }

    /// The `where` clause of a type or trait, whose bounds hold for its fields and methods.
    fn parse_bounding_where(&mut self) -> Option<()> {
        let mut bounds = Vec::new();
        self.parse_where(WhereSink::Collect(&mut bounds))?;
        for (bound, qualifier) in bounds {
            let position = self.bound_position(&bound);
            self.emit_implement_bound(&bound, qualifier, position);
        }
        Some(())
    }

    /// Item parameters shadow bare types. Function parameters also type receivers.
    fn emit_param_implements(&mut self, params: &[TypeParam], include_bounds: bool) {
        for param in params {
            let position = self.byte_of(param.name_tok);
            self.emit_ref(RawRefObs {
                kind: RefKind::Implement,
                name: param.name.as_str().into(),
                qualifier: None,
                key: (param.name_tok as u32, 0),
                position,
                line: self.toks[param.name_tok].line,
                arity: 0,
                identity: None,
            });
            if !include_bounds {
                continue;
            }
            for bound in &param.bounds {
                let bpos = self.bound_position(bound);
                self.emit_implement_bound(bound, Some(param.name.clone()), bpos);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum OpKind {
    Binary,
    Assign,
    Range,
    Cast,
}

fn is_macro_ident(text: &str) -> bool {
    !is_primitive(text) && !is_hard_keyword(text)
}

impl<'a> Parser<'a> {
    /// Consume one balanced bracket group at the cursor.
    fn consume_group(&mut self) -> Option<(usize, usize, u8)> {
        let open = self.bump()?;
        let open_byte = self.src[self.toks[open].start as usize];
        let mut stack: Vec<u8> = vec![open_byte];
        let mut index = self.pos;
        while index < self.toks.len() {
            let token = &self.toks[index];
            if token.kind == Tok::Punct {
                let byte = self.src[token.start as usize];
                match byte {
                    b'(' | b'[' | b'{' => stack.push(byte),
                    b')' => {
                        if stack.pop() != Some(b'(') {
                            return None;
                        }
                        if stack.is_empty() {
                            self.pos = index + 1;
                            return Some((open, index, open_byte));
                        }
                    }
                    b']' => {
                        if stack.pop() != Some(b'[') {
                            return None;
                        }
                        if stack.is_empty() {
                            self.pos = index + 1;
                            return Some((open, index, open_byte));
                        }
                    }
                    b'}' => {
                        if stack.pop() != Some(b'{') {
                            return None;
                        }
                        if stack.is_empty() {
                            self.pos = index + 1;
                            return Some((open, index, open_byte));
                        }
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        None
    }

    fn group_close(&self, open: usize, limit: usize) -> Option<usize> {
        let open_byte = self.src[self.toks[open].start as usize];
        let mut stack: Vec<u8> = vec![open_byte];
        let mut index = open + 1;
        while index < limit && index < self.toks.len() {
            let token = &self.toks[index];
            if token.kind == Tok::Punct {
                let byte = self.src[token.start as usize];
                match byte {
                    b'(' | b'[' | b'{' => stack.push(byte),
                    b')' => {
                        if stack.pop() != Some(b'(') {
                            return None;
                        }
                        if stack.is_empty() {
                            return Some(index);
                        }
                    }
                    b']' => {
                        if stack.pop() != Some(b'[') {
                            return None;
                        }
                        if stack.is_empty() {
                            return Some(index);
                        }
                    }
                    b'}' => {
                        if stack.pop() != Some(b'{') {
                            return None;
                        }
                        if stack.is_empty() {
                            return Some(index);
                        }
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        None
    }

    /// Receiver of `.name(..)` inside macro arguments (the pack's `macro_receiver`).
    fn macro_receiver(&self, name: usize, first: usize) -> Option<String> {
        let previous = |at: usize| self.prev_code(at).filter(|&found| found >= first);
        let member = |at: usize| {
            self.toks[at].kind == Tok::Word
                && (is_macro_ident(self.tok_text(at))
                    || is_reserved_ident(self.tok_text(at))
                    || matches!(self.tok_text(at), "self" | "Self" | "super" | "crate"))
        };
        let dot = |at: usize| self.is_member_dot(at);
        let mut steps = crate::extract::lang::rust::MacroSteps::default();
        let mut at = previous(name).filter(|&at| dot(at))?;
        let end = previous(at)?;
        let mut arguments = false;
        loop {
            let mut token = previous(at)?;
            while self.is_punct(token, b'?') {
                steps.tries += 1;
                token = previous(token)?;
            }
            while self.is_punct(token, b']') {
                let (open, range) = self.index_back(token, first)?;
                steps.index(range)?;
                token = previous(open)?;
            }
            let call = self.is_punct(token, b')');
            if call {
                let open = self.match_paren_back(token, first)?;
                arguments |= self.next_code(open + 1) != Some(token);
                token = previous(open)?;
            }
            if !member(token) {
                return None;
            }
            let mut text = self.tok_text(token).to_owned();
            let mut head = token;
            let mut before = previous(token);
            while let Some(second) = before.filter(|&at| self.is_punct(at, b':'))
                && let Some(colon) = previous(second)
                    .filter(|&at| self.is_punct(at, b':') && self.adjacent(at, second))
            {
                let parent = previous(colon).filter(|&at| member(at))?;
                text = format!("{}::{text}", self.tok_text(parent));
                head = parent;
                before = previous(parent);
            }
            steps.member(text, call)?;
            match before {
                Some(before) if dot(before) => at = before,
                Some(before) if self.is_punct(before, b'$') => return None,
                // What is handed over tells the value: `Pin::new(&mut self.io)`.
                _ if arguments => {
                    return self.written_receiver(head, end).or_else(|| steps.finish());
                }
                _ => return steps.finish(),
            }
        }
    }

    /// The text of a short receiver, as outside of a macro.
    fn written_receiver(&self, first: usize, last: usize) -> Option<String> {
        let text = self.text_of(self.byte_of(first), self.end_of(last));
        let plain = |at: usize| !self.is_comment(at) && !self.is_punct(at, b'$');
        (text.len() <= QUALIFIER_BUDGET && (first..=last).all(plain))
            .then(|| clip_space(text, QUALIFIER_BUDGET))
    }

    /// Binds `name` of a closure parameter `|.., name: Type, ..|` inside macro arguments (the
    /// pack's `macro_parameter_type`).
    fn bind_macro_parameter(&mut self, name: usize, first: usize, last_excl: usize) {
        if !is_macro_ident(self.tok_text(name)) {
            return;
        }
        let Some(colon) = self
            .next_code(name + 1)
            .filter(|&at| at < last_excl && self.is_punct(at, b':'))
        else {
            return;
        };
        let Some((from, to)) = self.macro_parameter_type(name, colon, first, last_excl) else {
            return;
        };
        let text = self.tok_range_text(from, to);
        self.macro_type_names(from, to);
        let Some(declared) = crate::extract::engine::declared_type("x.rs", &text) else {
            return;
        };
        let end = self
            .next_code(last_excl)
            .map_or_else(|| self.end_of(last_excl - 1), |close| self.end_of(close));
        self.bindings.push(RawBinding {
            name: self.tok_text(name).to_owned(),
            typed: None,
            ctor_type: Some(declared),
            range_type: None,
            variant: false,
            variant_path: None,
            variant_index: 0,
            variant_scrutinee: None,
            call_text: None,
            call_try: false,
            position: self.byte_of(name),
            line: self.toks[name].line,
            vis: Vis::ForBody {
                body_start: self.end_of(name),
                end,
            },
        });
    }

    fn macro_parameter_type(
        &self,
        name: usize,
        colon: usize,
        first: usize,
        last_excl: usize,
    ) -> Option<(usize, usize)> {
        let budget = crate::extract::lang::rust::MACRO_PARAMETER_TOKENS;
        let previous = |at: usize| self.prev_code(at).filter(|&found| found >= first);
        let doubled = |at: usize, byte: u8| {
            previous(at)
                .is_some_and(|before| self.is_punct(before, byte) && self.adjacent(before, at))
                || self
                    .next_code(at + 1)
                    .is_some_and(|after| self.is_punct(after, byte) && self.adjacent(at, after))
        };
        let arrow = |at: usize| {
            self.is_punct(at, b'>')
                && previous(at)
                    .is_some_and(|before| self.is_punct(before, b'=') && self.adjacent(before, at))
        };
        let mut before = previous(name)?;
        if self.is_word(before, "mut") {
            before = previous(before)?;
        }
        if !self.is_punct(before, b'|') && !self.is_punct(before, b',') {
            return None;
        }
        let mut steps = 0;
        while !self.is_punct(before, b'|') {
            steps += 1;
            if steps > budget || self.is_punct(before, b';') || arrow(before) {
                return None;
            }
            before = previous(match self.toks[before].kind {
                Tok::Punct
                    if matches!(
                        self.src[self.toks[before].start as usize],
                        b')' | b']' | b'}'
                    ) =>
                {
                    self.group_open_back(before, first)?
                }
                _ => before,
            })?;
        }
        if doubled(before, b'|') {
            return None;
        }
        let opens = previous(before).is_none_or(|token| {
            self.is_punct(token, b',')
                || self.is_punct(token, b';')
                || self.is_punct(token, b'=')
                || arrow(token)
                || self.is_word(token, "move")
        });
        if !opens {
            return None;
        }
        let start = self.next_code(colon + 1).filter(|&at| at < last_excl)?;
        // `name::path` and `name: :path` differ in adjacency only.
        if self.is_punct(start, b':') && self.adjacent(colon, start) {
            return None;
        }
        let mut depth = 0i32;
        let mut token = start;
        let mut end = start;
        for _ in 0..budget {
            if self.is_punct(token, b'<') {
                depth += 1;
            } else if self.is_punct(token, b'>') {
                let thin = previous(token)
                    .is_some_and(|at| self.is_punct(at, b'-') && self.adjacent(at, token));
                depth -= i32::from(!thin);
            } else if depth == 0 && (self.is_punct(token, b'|') || self.is_punct(token, b',')) {
                return (!doubled(token, b'|') && end > start).then_some((start, end));
            } else if self.is_punct(token, b';')
                || self.is_punct(token, b'=')
                || self.is_punct(token, b'|') && doubled(token, b'|')
            {
                return None;
            }
            let last = match self.src[self.toks[token].start as usize] {
                b'(' | b'[' | b'{' if self.toks[token].kind == Tok::Punct => {
                    self.group_close(token, last_excl)?
                }
                _ => token,
            };
            end = last + 1;
            token = self.next_code(last + 1).filter(|&at| at < last_excl)?;
        }
        None
    }

    /// Opening bracket of the group ending at `close`.
    fn group_open_back(&self, close: usize, first: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut at = close;
        while at >= first {
            if self.toks[at].kind == Tok::Punct {
                match self.src[self.toks[at].start as usize] {
                    b')' | b']' | b'}' => depth += 1,
                    b'(' | b'[' | b'{' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(at);
                        }
                    }
                    _ => {}
                }
            }
            at = at.checked_sub(1)?;
        }
        None
    }

    /// Whether every `$name:` of a matcher names a fragment of the language.
    fn known_fragments(&self, first: usize, last_excl: usize) -> bool {
        (first..last_excl).all(|name| {
            if self.toks[name].kind != Tok::Word
                || self
                    .prev_code(name)
                    .is_none_or(|before| !self.is_punct(before, b'$'))
            {
                return true;
            }
            let Some(colon) = self.next_code(name + 1).filter(|&next| {
                self.is_punct(next, b':') && self.path_separator_at(next).is_none()
            }) else {
                return true;
            };
            self.next_code(colon + 1)
                .filter(|&fragment| fragment < last_excl)
                .is_some_and(|fragment| {
                    matches!(
                        self.tok_text(fragment),
                        "block"
                            | "expr"
                            | "expr_2021"
                            | "ident"
                            | "item"
                            | "lifetime"
                            | "literal"
                            | "meta"
                            | "pat"
                            | "pat_param"
                            | "path"
                            | "stmt"
                            | "tt"
                            | "ty"
                            | "vis"
                    )
                })
        })
    }

    /// Facts of the rules of one `macro_rules!`: only the expansions, no matcher names anything.
    fn macro_rule_facts(&mut self, first: usize, last_excl: usize) -> Option<()> {
        let mut at = self.next_code(first).filter(|&at| at < last_excl);
        while let Some(matcher) = at {
            let close = self.group_close(matcher, last_excl)?;
            if !self.known_fragments(matcher + 1, close) {
                return None;
            }
            let equals = self.next_code(close + 1)?;
            let arrow = self.next_code(equals + 1)?;
            if !self.is_punct(equals, b'=') || !self.is_punct(arrow, b'>') {
                return None;
            }
            let body = self.next_code(arrow + 1).filter(|&at| at < last_excl)?;
            let close = self.group_close(body, last_excl)?;
            self.macro_facts(body + 1, close)?;
            at = self.next_code(close + 1).filter(|&at| at < last_excl);
            if let Some(semicolon) = at {
                if !self.is_punct(semicolon, b';') {
                    return None;
                }
                at = self.next_code(semicolon + 1).filter(|&at| at < last_excl);
            }
        }
        Some(())
    }

    /// Facts in the unparsed tokens of a macro group, for this parser and the engine alike:
    /// - `f(..)`, `a::B::f(..)`, `f::<T>(..)`, `x.f(..)` and `m!(..)` are calls;
    /// - `a::B::c` references its leaf; the head and a type before the leaf are type uses;
    /// - `Type { .. }` uses the type; `|x: Type|` binds a closure parameter.
    ///
    /// A path or receiver that a `$` variable takes part in names nothing.
    fn macro_facts(&mut self, first: usize, last_excl: usize) -> Option<()> {
        let mut tok = first;
        while tok < last_excl {
            self.tick()?;
            if self.is_punct(tok, b'(') || self.is_punct(tok, b'[') || self.is_punct(tok, b'{') {
                let close = self.group_close(tok, last_excl)?;
                self.macro_facts(tok + 1, close)?;
                tok = close + 1;
                continue;
            }
            if self.toks[tok].kind == Tok::Word {
                self.macro_word(tok, first, last_excl)?;
            } else if self.is_punct(tok, b'<')
                && let Some(close) = self.angle_close(tok)
                && (self.path_separator_ends(tok)
                    || self
                        .next_code(close + 1)
                        .is_some_and(|next| self.path_separator_at(next).is_some()))
            {
                // `::<T>` and `<T as Trait>::` hold types, a comparison does not.
                self.macro_type_names(tok + 1, close);
            }
            tok += 1;
        }
        Some(())
    }

    /// Plain type names in a written type; paths report themselves.
    fn macro_type_names(&mut self, from: usize, to: usize) {
        for at in from..to {
            if self.toks[at].kind == Tok::Word
                && crate::extract::lang::rust::names_type(self.tok_text(at))
                && !is_hard_keyword(self.tok_text(at))
                && self.path_separator_before(at).is_none()
                && self
                    .next_code(at + 1)
                    .is_none_or(|next| self.path_separator_at(next).is_none())
                && self.prev_code(at).is_none_or(|before| {
                    !self.is_punct(before, b'$') && !self.is_punct(before, b'\'')
                })
            {
                self.emit_type(at, None);
            }
        }
    }

    fn macro_word(&mut self, tok: usize, first: usize, last_excl: usize) -> Option<()> {
        let text = self.tok_text(tok);
        let ident = is_macro_ident(text) || is_reserved_ident(text);
        let previous = self.prev_code(tok);
        let marked = previous.is_some_and(|before| {
            (self.is_punct(before, b'$') || self.is_punct(before, b'\''))
                && self.adjacent(before, tok)
        });
        if marked || !ident && !is_primitive(text) {
            return Some(());
        }
        if ident {
            self.bind_macro_parameter(tok, first, last_excl);
        }
        let text = self.tok_text(tok);
        let names_type = ident && crate::extract::lang::rust::names_type(text);
        let in_path = self.path_separator_before(tok).is_some();
        let turbofish = self.turbofish_close(tok);
        let next = self.next_code(turbofish.unwrap_or(tok) + 1)?;
        if let Some(leaf) = self.path_separator_at(next) {
            // Head or middle of a path.
            if !in_path && ident {
                self.emit_type(tok, None);
            } else if names_type
                && self
                    .next_code(self.turbofish_close(leaf).unwrap_or(leaf) + 1)
                    .is_none_or(|after| self.path_separator_at(after).is_none())
                && let Some(qualifier) = self.macro_path(tok)
            {
                self.emit_type(tok, Some(qualifier));
            }
            return Some(());
        }
        if !ident && !in_path {
            return Some(());
        }
        let invoked = self.is_punct(next, b'!')
            && turbofish.is_none()
            && self.next_code(next + 1).is_some_and(|open| {
                self.is_punct(open, b'(') || self.is_punct(open, b'[') || self.is_punct(open, b'{')
            });
        let called = self.is_punct(next, b'(');
        let declared = previous.is_some_and(|before| {
            self.is_word(before, "fn")
                || crate::extract::lang::rust::MACRO_DECLARATIONS.contains(&self.tok_text(before))
        });
        let literal = names_type && self.is_punct(next, b'{');
        // `vec![Any]`: a constant, unit struct or variant, as in code outside a macro.
        let constant = names_type
            && previous
                .is_none_or(|before| !matches!(self.tok_text(before), "const" | "static" | "type"));
        if declared || !(in_path || called || invoked || literal || constant) {
            return Some(());
        }
        let member = previous.is_some_and(|before| self.is_member_dot(before));
        let qualifier = if member {
            if !called {
                return Some(());
            }
            self.macro_receiver(tok, first)
        } else if in_path {
            self.macro_path(tok)
        } else {
            None
        };
        if (member || in_path) && qualifier.is_none() {
            return Some(());
        }
        if literal {
            self.emit_type(tok, qualifier);
            return Some(());
        }
        let kind = if called || invoked {
            RefKind::Call
        } else {
            RefKind::Value
        };
        self.emit_ref(RawRefObs {
            kind,
            name: self.tok_text(tok).into(),
            // Exported macros live at the crate root, whatever module declares them.
            qualifier: qualifier
                .filter(|path| !(invoked && path == "crate"))
                .map(Into::into),
            key: (tok as u32, 0),
            position: self.byte_of(tok),
            line: self.toks[tok].line,
            arity: crate::domain::facts::NO_ARITY,
            identity: (kind == RefKind::Call)
                .then(|| if invoked { "rust:macro" } else { "rust:item" }.to_owned()),
        });
        Some(())
    }

    /// First token behind the `::` that starts at `colon`.
    fn path_separator_at(&self, colon: usize) -> Option<usize> {
        let second = self.next_code(colon + 1)?;
        (self.is_punct(colon, b':') && self.is_punct(second, b':') && self.adjacent(colon, second))
            .then(|| self.next_code(second + 1))
            .flatten()
    }

    /// Last token before the `::` that ends in front of `tok`.
    fn path_separator_before(&self, tok: usize) -> Option<usize> {
        self.path_separator_ends(tok)
            .then(|| self.prev_code(self.prev_code(self.prev_code(tok)?)?))
            .flatten()
    }

    /// Whether `::` ends in front of `tok`.
    fn path_separator_ends(&self, tok: usize) -> bool {
        self.prev_code(tok).is_some_and(|second| {
            self.is_punct(second, b':')
                && self
                    .prev_code(second)
                    .is_some_and(|colon| self.is_punct(colon, b':') && self.adjacent(colon, second))
        })
    }

    /// `>` of the `::<..>` behind `tok`.
    fn turbofish_close(&self, tok: usize) -> Option<usize> {
        let open = self.path_separator_at(self.next_code(tok + 1)?)?;
        self.is_punct(open, b'<')
            .then(|| self.angle_close(open))
            .flatten()
    }

    /// `>` that closes the `<` at `open`.
    fn angle_close(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut at = open;
        loop {
            if self.is_punct(at, b'<') {
                depth += 1;
            } else if self.is_punct(at, b'>') && !self.is_arrow_head(at) {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            } else if self.is_punct(at, b'(') || self.is_punct(at, b'[') || self.is_punct(at, b'{')
            {
                at = self.group_close(at, self.toks.len())?;
            } else if self.is_punct(at, b')')
                || self.is_punct(at, b']')
                || self.is_punct(at, b'}')
                || self.is_punct(at, b';')
            {
                return None;
            }
            at = self.next_code(at + 1)?;
        }
    }

    /// `<` that opens the angle brackets closed at `close`.
    fn angle_open(&self, close: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut at = close;
        loop {
            if self.is_punct(at, b'>') && !self.is_arrow_head(at) {
                depth += 1;
            } else if self.is_punct(at, b'<') {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            } else if self.is_punct(at, b')') || self.is_punct(at, b']') || self.is_punct(at, b'}')
            {
                at = self.group_open_back(at, 0)?;
            } else if self.is_punct(at, b'(')
                || self.is_punct(at, b'[')
                || self.is_punct(at, b'{')
                || self.is_punct(at, b';')
            {
                return None;
            }
            at = self.prev_code(at)?;
        }
    }

    /// `>` of `->` or `=>`.
    fn is_arrow_head(&self, at: usize) -> bool {
        self.is_punct(at, b'>')
            && self.prev_code(at).is_some_and(|before| {
                (self.is_punct(before, b'-') || self.is_punct(before, b'='))
                    && self.adjacent(before, at)
            })
    }

    /// `.` of a member access, unlike the dots of `..x`.
    fn is_member_dot(&self, at: usize) -> bool {
        self.is_punct(at, b'.')
            && self
                .prev_code(at)
                .is_none_or(|before| !(self.is_punct(before, b'.') && self.adjacent(before, at)))
    }

    /// Path in front of the segment `tok` in macro tokens: `a::B` of `a::B::f`, `B` of
    /// `B::<T>::f` and `<A as B>::f`, `A` of `<A>::f`; `$crate` is the declaring crate.
    fn macro_path(&self, tok: usize) -> Option<String> {
        let mut segments: Vec<&str> = Vec::new();
        let mut before = self.path_separator_before(tok);
        while let Some(mut segment) = before {
            if self.is_arrow_head(segment) {
                break;
            }
            if self.is_punct(segment, b'>') {
                let open = self.angle_open(segment)?;
                let generic = self
                    .path_separator_before(open)
                    .or_else(|| self.prev_code(open))
                    .filter(|&at| self.toks[at].kind == Tok::Word)
                    .filter(|&at| !is_hard_keyword(self.tok_text(at)));
                segment = match generic {
                    Some(generic) => generic,
                    None => {
                        // `<A as B>` or `<A>`: the last path names the owner.
                        let last = self.prev_code(segment)?;
                        if self.is_punct(last, b'>') {
                            self.prev_code(self.angle_open(last)?)?
                        } else {
                            last
                        }
                    }
                };
            }
            // A path starts with a word, `::std` included.
            if self.toks[segment].kind != Tok::Word {
                break;
            }
            let text = self.tok_text(segment);
            let variable = self.prev_code(segment).is_some_and(|before| {
                (self.is_punct(before, b'$') || self.is_punct(before, b'\''))
                    && self.adjacent(before, segment)
            });
            let root = matches!(text, "self" | "Self" | "super" | "crate");
            if variable && text != "crate"
                || !root && is_hard_keyword(text) && !is_reserved_ident(text)
            {
                // `return ::std::f()` ends the path, `$module::f()` leaves it unknown.
                if variable {
                    return None;
                }
                break;
            }
            segments.push(text);
            before = self.path_separator_before(segment);
        }
        segments.reverse();
        let path = match segments.as_slice() {
            [] => return None,
            ["self"] => "self::".to_owned(),
            segments => segments.join("::"),
        };
        (path.len() <= QUALIFIER_BUDGET).then_some(path)
    }

    /// Facts for one macro invocation whose path and group are known.
    fn emit_macro_call(
        &mut self,
        segs: &[Seg],
        open: usize,
        close: usize,
        delim: u8,
    ) -> Option<()> {
        let last = *segs.last()?;
        let qualifier = if segs.len() >= 2 {
            self.emit_path_types(segs)?;
            self.path_qualifier(segs, true)?
        } else {
            None
        };
        self.emit_ref(RawRefObs {
            kind: RefKind::Call,
            name: self.tok_text(last.tok).into(),
            qualifier: qualifier.map(Into::into),
            key: (last.tok as u32, 0),
            position: self.byte_of(last.tok),
            line: self.toks[last.tok].line,
            arity: crate::domain::facts::NO_ARITY,
            identity: Some("rust:macro".to_owned()),
        });
        if delim == b'(' && segs.len() == 1 {
            let name = self.tok_text(last.tok);
            if name == "env" || name == "option_env" {
                let first = self.next_code(open + 1);
                if let Some(at) = first
                    && at < close
                    && self.toks[at].kind == Tok::Str
                {
                    let env_name = crate::extract::engine::unquote(self.tok_text(at)).to_owned();
                    self.emit_env(env_name, self.byte_of(last.tok), self.toks[last.tok].line);
                }
            }
        }
        self.macro_facts(open + 1, close)
    }

    fn emit_call_obs(
        &mut self,
        name_tok: usize,
        name_pos: u32,
        name: String,
        qualifier: Option<String>,
        arity: usize,
    ) {
        // `self.0(..)` and `self(..)` call a value, no name.
        if is_tuple_index(&name) || name == "self" {
            return;
        }
        self.emit_ref(RawRefObs {
            kind: RefKind::Call,
            name: name.into(),
            qualifier: qualifier.map(Into::into),
            key: (name_tok as u32, 0),
            position: name_pos,
            line: self.toks[name_tok].line,
            arity: u8::try_from(arity).unwrap_or(crate::domain::facts::NO_ARITY - 1),
            identity: Some("rust:item".to_owned()),
        });
    }

    /// `Options { level, ..Default::default() }` calls `Options::default`.
    fn name_updated_struct(
        &mut self,
        known: usize,
        (base, end): (usize, usize),
        segs: &[Seg],
        path_end: usize,
    ) -> Option<()> {
        let written = self.tok_range_text(base, end);
        if normalize_space(&written) != "Default::default()"
            || self.rooted_start(segs[0].tok).is_some()
        {
            return Some(());
        }
        let owner = self.qualifier_slice(segs[0].tok, path_end)?;
        if let Some(call) = self.refs[known..]
            .iter_mut()
            .find(|call| call.kind == RefKind::Call)
        {
            call.qualifier = Some(owner.into());
        }
        Some(())
    }

    /// Direct single-identifier elements of the parenthesized group at `open` (a `(` token):
    /// `(limit, x.y())` records `limit` only, nested groups are not entered.
    fn emit_break_group_idents(&mut self, open: usize) {
        let mut depth = 0i32;
        let mut index = open;
        let mut element_start = open + 1;
        while index < self.toks.len() {
            if self.is_punct(index, b'(')
                || self.is_punct(index, b'[')
                || self.is_punct(index, b'{')
            {
                depth += 1;
            } else if self.is_punct(index, b')')
                || self.is_punct(index, b']')
                || self.is_punct(index, b'}')
            {
                depth -= 1;
                if depth == 0 {
                    self.emit_break_group_element(element_start, index);
                    break;
                }
            } else if depth == 1 && self.is_punct(index, b',') {
                self.emit_break_group_element(element_start, index);
                element_start = index + 1;
            }
            index += 1;
        }
    }

    /// Emits the element spanning `start..end` when it is exactly one identifier token,
    /// mirroring `(arguments (identifier) @reference.value)`: keywords and primitives are
    /// not identifiers in the grammar.
    fn emit_break_group_element(&mut self, start: usize, end: usize) {
        if end != start + 1 {
            return;
        }
        if self.toks[start].kind != Tok::Word {
            return;
        }
        let text = self.tok_text(start);
        if matches!(text, "self" | "Self" | "super" | "crate")
            || is_hard_keyword(text)
            || is_primitive(text)
        {
            return;
        }
        self.emit_value_plain(start);
    }

    /// Value observation for an element of a tuple or array.
    fn emit_element(&mut self, atom: &Atom) {
        if let Atom::Path {
            segs, turbo: false, ..
        } = atom
            && segs.len() == 1
            && self.rooted_start(segs[0].tok).is_none()
        {
            self.emit_value_plain(segs[0].tok);
        }
    }

    /// Value observation for a constant, unit struct or variant, wherever an expression or
    /// pattern names it.
    fn emit_constant(&mut self, tok: usize) {
        if crate::extract::lang::rust::names_type(self.tok_text(tok))
            && self.rooted_start(tok).is_none()
        {
            self.emit_value_plain(tok);
        }
    }

    /// Value observation for a direct identifier argument.
    fn emit_value_plain(&mut self, tok: usize) {
        if self.rooted_start(tok).is_some() {
            return;
        }
        let text = self.tok_text(tok);
        if text == "_" || text == "true" || text == "false" || text == "self" {
            return;
        }
        self.emit_ref(RawRefObs {
            kind: RefKind::Value,
            name: text.into(),
            qualifier: None,
            key: (tok as u32, 0),
            position: self.byte_of(tok),
            line: self.toks[tok].line,
            arity: crate::domain::facts::NO_ARITY,
            identity: None,
        });
    }

    /// Type uses of a scoped path in expression, pattern or macro position: its head names a type
    /// or module, and the segment before the leaf of a longer path (`crate::m::Type::method`,
    /// `m::Enum::Variant`) its type; `m::Type::<T>::new` already carries it as a value.
    fn emit_path_types(&mut self, segs: &[Seg]) -> Option<()> {
        let head = segs.first()?.tok;
        if !root_ref_suppressed(self.tok_text(head)) && self.rooted_start(head).is_none() {
            self.emit_type(head, None);
        }
        self.emit_path_owner(segs)
    }

    /// `Shape` of `crate::model::Shape::Circle`.
    fn emit_path_owner(&mut self, segs: &[Seg]) -> Option<()> {
        if let [_, .., owner, _] = segs
            && crate::extract::lang::rust::names_type(self.tok_text(owner.tok))
            && !self.turbofish_after(owner.tok)
        {
            let qualifier = self
                .path_qualifier(&segs[..segs.len() - 1], false)?
                .map(|path| {
                    if path == "self" {
                        "self::".to_owned()
                    } else {
                        path
                    }
                });
            self.emit_type(owner.tok, qualifier);
        }
        Some(())
    }

    /// The type `owner` in `<Self as Core>::Owner::name`, whose path starts at `first`.
    fn emit_qualified_owner(&mut self, first: usize, owner: usize) -> Option<()> {
        if self.toks[owner].kind == Tok::Word
            && crate::extract::lang::rust::names_type(self.tok_text(owner))
            && !self.turbofish_after(owner)
        {
            let end = self.rooted_start(owner)?;
            let qualifier = self.qualifier_slice(first, end)?;
            self.emit_type(owner, Some(qualifier));
        }
        Some(())
    }

    /// `::<` behind a path segment.
    fn turbofish_after(&self, tok: usize) -> bool {
        let mut at = tok;
        b"::<".iter().all(|&byte| {
            self.next_code(at + 1).is_some_and(|next| {
                at = next;
                self.is_punct(next, byte)
            })
        })
    }

    fn emit_value_scoped(&mut self, segs: &[Seg]) -> Option<()> {
        let last = *segs.last()?;
        let qualifier = self.path_qualifier(segs, true)?;
        self.emit_ref(RawRefObs {
            kind: RefKind::Value,
            name: self.tok_text(last.tok).into(),
            qualifier: qualifier.map(Into::into),
            key: (last.tok as u32, 0),
            position: self.byte_of(last.tok),
            line: self.toks[last.tok].line,
            arity: crate::domain::facts::NO_ARITY,
            identity: None,
        });
        Some(())
    }

    /// Peek a binary operator at the cursor: (precedence, kind, token count).
    fn peek_binop(&self) -> Option<(u8, OpKind, usize)> {
        let first = self.peek()?;
        if self.toks[first].kind == Tok::Word {
            return (self.tok_text(first) == "as").then_some((12, OpKind::Cast, 1));
        }
        if self.toks[first].kind != Tok::Punct {
            return None;
        }
        let byte = self.src[self.toks[first].start as usize];
        let second = self.next_code(first + 1);
        let adj_second = second
            .filter(|&next| self.is_punct(next, byte) || self.is_punct(next, b'='))
            .filter(|&next| self.adjacent(first, next));
        let next_byte = adj_second.map(|next| self.src[self.toks[next].start as usize]);
        let second_byte = second
            .filter(|&next| self.adjacent(first, next))
            .map(|next| self.src[self.toks[next].start as usize]);
        let third = adj_second.and_then(|next| self.next_code(next + 1));
        let third_is_eq = third
            .filter(|&next| self.is_punct(next, b'='))
            .filter(|&next| adj_second.is_some_and(|mid| self.adjacent(mid, next)));
        match byte {
            b'=' => match next_byte {
                Some(b'=') => Some((5, OpKind::Binary, 2)),
                _ if second_byte == Some(b'>') => None,
                _ => Some((1, OpKind::Assign, 1)),
            },
            b'!' => (next_byte == Some(b'=')).then_some((5, OpKind::Binary, 2)),
            b'<' => match next_byte {
                Some(b'<') => {
                    if third_is_eq.is_some() {
                        Some((1, OpKind::Assign, 3))
                    } else {
                        Some((9, OpKind::Binary, 2))
                    }
                }
                Some(b'=') => Some((5, OpKind::Binary, 2)),
                _ => Some((5, OpKind::Binary, 1)),
            },
            b'>' => match next_byte {
                Some(b'>') => {
                    if third_is_eq.is_some() {
                        Some((1, OpKind::Assign, 3))
                    } else {
                        Some((9, OpKind::Binary, 2))
                    }
                }
                Some(b'=') => Some((5, OpKind::Binary, 2)),
                _ => Some((5, OpKind::Binary, 1)),
            },
            b'&' => match next_byte {
                Some(b'&') => Some((4, OpKind::Binary, 2)),
                Some(b'=') => Some((1, OpKind::Assign, 2)),
                _ => Some((8, OpKind::Binary, 1)),
            },
            b'|' => match next_byte {
                Some(b'|') => Some((3, OpKind::Binary, 2)),
                Some(b'=') => Some((1, OpKind::Assign, 2)),
                Some(b'>') => None,
                _ => Some((6, OpKind::Binary, 1)),
            },
            b'^' => {
                if next_byte == Some(b'=') {
                    Some((1, OpKind::Assign, 2))
                } else {
                    Some((7, OpKind::Binary, 1))
                }
            }
            b'+' => {
                if next_byte == Some(b'=') {
                    Some((1, OpKind::Assign, 2))
                } else {
                    Some((10, OpKind::Binary, 1))
                }
            }
            b'-' => {
                if next_byte == Some(b'=') {
                    Some((1, OpKind::Assign, 2))
                } else {
                    Some((10, OpKind::Binary, 1))
                }
            }
            b'*' => {
                if next_byte == Some(b'=') {
                    Some((1, OpKind::Assign, 2))
                } else {
                    Some((11, OpKind::Binary, 1))
                }
            }
            b'/' => {
                if next_byte == Some(b'=') {
                    Some((1, OpKind::Assign, 2))
                } else {
                    Some((11, OpKind::Binary, 1))
                }
            }
            b'%' => {
                if next_byte == Some(b'=') {
                    Some((1, OpKind::Assign, 2))
                } else {
                    Some((11, OpKind::Binary, 1))
                }
            }
            b'.' => {
                if next_byte == Some(b'.') {
                    if third_is_eq.is_some() {
                        Some((2, OpKind::Range, 3))
                    } else {
                        Some((2, OpKind::Range, 2))
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn can_start_expr_at(&self, index: Option<usize>) -> bool {
        let Some(at) = index else {
            return false;
        };
        if self.toks[at].kind == Tok::Punct {
            let byte = self.src[self.toks[at].start as usize];
            return !matches!(byte, b',' | b')' | b']' | b'}' | b';');
        }
        if self.toks[at].kind == Tok::Word {
            return !matches!(
                self.tok_text(at),
                "else"
                    | "where"
                    | "in"
                    | "as"
                    | "let"
                    | "fn"
                    | "struct"
                    | "enum"
                    | "trait"
                    | "impl"
                    | "type"
                    | "const"
                    | "static"
                    | "mod"
                    | "use"
                    | "pub"
                    | "extern"
            );
        }
        true
    }

    fn parse_expr(&mut self, min_prec: u8, no_struct: bool) -> Option<(Atom, usize, usize)> {
        self.deeper(|skim| skim.parse_expr_inside(min_prec, no_struct))
    }

    fn parse_expr_inside(&mut self, min_prec: u8, no_struct: bool) -> Option<(Atom, usize, usize)> {
        let (mut atom, start, mut end) = self.parse_prefix(no_struct)?;
        if std::mem::take(&mut self.block_ends) {
            return Some((atom, start, end));
        }
        loop {
            self.tick()?;
            let Some((prec, kind, count)) = self.peek_binop() else {
                break;
            };
            if prec < min_prec {
                break;
            }
            if kind == OpKind::Cast {
                self.bump()?;
                let (_, tend, _) = self.parse_type()?;
                atom = Atom::Other;
                end = tend;
                continue;
            }
            let operator = self.peek()?;
            let operand = self.operand(&atom, start, end);
            for _ in 0..count {
                self.bump()?;
            }
            let next_prec = if kind == OpKind::Assign || kind == OpKind::Range {
                prec
            } else {
                prec + 1
            };
            if kind == OpKind::Range
                && (!self.can_start_expr_at(self.peek()) || no_struct && self.peek_is_punct(b'{'))
            {
                atom = Atom::Other;
                end = self.prev_code(self.pos)? + 1;
                continue;
            }
            let (_, rstart, rend) = self.parse_expr(next_prec, no_struct)?;
            let number = self.toks[rstart].kind == Tok::Number && rend == rstart + 1;
            if !number && let Some(operand) = operand {
                self.emit_operator(operator, count, operand);
            }
            atom = Atom::Other;
            end = rend;
        }
        Some((atom, start, end))
    }

    /// An expression that a block ends: a statement or the value of a match arm.
    fn parse_statement_expr(&mut self) -> Option<(Atom, usize, usize)> {
        self.statement = true;
        self.parse_expr(0, false)
    }

    /// Tokens of the operand `[start, end)` whose type can define an operator.
    fn operand(&self, atom: &Atom, start: usize, end: usize) -> Option<(usize, usize)> {
        match atom {
            Atom::Path {
                segs, turbo: false, ..
            } if segs.len() == 1 => Some((start, end)),
            Atom::FieldAccess { .. } | Atom::Called { .. } | Atom::Try(_) => Some((start, end)),
            Atom::Other => self
                .borrowed
                .filter(|value| value.first == start && value.end == end)
                .map(|value| (value.start, value.end)),
            _ => None,
        }
    }

    /// Engine `operator_call`: the operator of `count` tokens applied to the tokens of `operand`.
    fn emit_operator(&mut self, operator: usize, count: usize, (start, end): (usize, usize)) {
        let text = self.text_of(self.byte_of(operator), self.end_of(operator + count - 1));
        if let Some(method) = crate::domain::rust_text::operator_method(text) {
            self.emit_operator_call(operator, method, (start, end));
        }
    }

    fn emit_operator_call(&mut self, operator: usize, method: &str, (start, end): (usize, usize)) {
        let operand = self.text_of(self.byte_of(start), self.end_of(end - 1));
        if operand.len() > QUALIFIER_BUDGET {
            return;
        }
        let qualifier = clip_space(operand, QUALIFIER_BUDGET);
        self.emit_call_obs(
            operator,
            self.byte_of(operator),
            method.to_owned(),
            Some(qualifier),
            usize::from(crate::domain::facts::RUST_OPERATOR),
        );
    }

    fn parse_prefix(&mut self, no_struct: bool) -> Option<(Atom, usize, usize)> {
        self.deeper(|skim| skim.parse_prefix_inside(no_struct))
    }

    fn parse_prefix_inside(&mut self, no_struct: bool) -> Option<(Atom, usize, usize)> {
        self.tick()?;
        let statement = std::mem::take(&mut self.statement);
        let first = self.peek()?;
        if self.toks[first].kind == Tok::Punct {
            let byte = self.src[self.toks[first].start as usize];
            match byte {
                b'-' | b'!' | b'*' => {
                    self.bump()?;
                    let (value, start, end) = self.parse_prefix(no_struct)?;
                    let operand = match value {
                        Atom::Other => None,
                        _ => self.operand(&value, start, end),
                    };
                    let sign = self.text_of(self.byte_of(first), self.end_of(first));
                    if let Some(operand) = operand
                        && let Some(method) = crate::domain::rust_text::prefix_method(sign)
                    {
                        self.emit_operator_call(first, method, operand);
                    }
                    // `*total += part`
                    self.borrowed = operand
                        .filter(|_| byte == b'*' && !matches!(value, Atom::Try(_)))
                        .map(|(start, end)| Borrowed { first, start, end });
                    return Some((Atom::Other, first, end));
                }
                b'&' => {
                    self.bump()?;
                    if self.peek_word("mut") {
                        self.bump()?;
                    } else if self.peek_word("raw")
                        && self
                            .peek2()
                            .is_some_and(|n| self.is_word(n, "const") || self.is_word(n, "mut"))
                    {
                        self.bump()?;
                        self.bump()?;
                    }
                    let (value, start, end) = self.parse_prefix(no_struct)?;
                    self.borrowed = match value {
                        Atom::Other | Atom::Try(_) => None,
                        _ => self.operand(&value, start, end),
                    }
                    .map(|(start, end)| Borrowed { first, start, end });
                    if let Atom::Path {
                        segs, turbo: false, ..
                    } = value
                        && segs.len() == 1
                    {
                        self.emit_value_plain(segs[0].tok);
                    }
                    return Some((Atom::Other, first, end));
                }
                b'.' => {
                    // Leading range `..expr` / `..=expr` / bare `..`.
                    let second = self.next_code(first + 1)?;
                    if self.is_punct(second, b'.') && self.adjacent(first, second) {
                        self.bump()?;
                        self.bump()?;
                        if self.peek_is_punct(b'=') {
                            self.bump()?;
                        }
                        if self.can_start_expr_at(self.peek())
                            && !(no_struct && self.peek_is_punct(b'{'))
                        {
                            let (_, _, end) = self.parse_expr(2, no_struct)?;
                            return Some((Atom::Other, first, end));
                        }
                        let end = self.prev_code(self.pos)? + 1;
                        return Some((Atom::Other, first, end));
                    }
                }
                b'\'' => {
                    // Loop label `'a:`.
                    let word = self.next_code(first + 1);
                    let colon = word.and_then(|w| self.next_code(w + 1));
                    if let (Some(word), Some(colon)) = (word, colon)
                        && self.toks[word].kind == Tok::Word
                        && self.single_colon(colon)
                    {
                        self.bump()?;
                        self.bump()?;
                        self.bump()?;
                        self.statement = statement;
                        let (atom, _, end) = self.parse_prefix(no_struct)?;
                        return Some((atom, first, end));
                    }
                }
                _ => {}
            }
        }
        let (atom, start, end) = self.parse_primary(no_struct)?;
        let (atom, start, end) = self.parse_postfix(atom, start, end, statement)?;
        self.block_ends = statement && self.ends_statement(&atom, end);
        Some((atom, start, end))
    }

    /// A block or a macro with braces, behind which a statement needs no `;`.
    fn ends_statement(&self, atom: &Atom, end: usize) -> bool {
        matches!(atom, Atom::BlockLike | Atom::Macro) && self.is_punct(end - 1, b'}')
    }
}

impl<'a> Parser<'a> {
    fn parse_primary(&mut self, no_struct: bool) -> Option<(Atom, usize, usize)> {
        self.tick()?;
        let first = self.peek()?;
        match self.toks[first].kind {
            Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune => {
                self.bump()?;
                Some((Atom::Other, first, first + 1))
            }
            Tok::Word => {
                let text = self.tok_text(first).to_owned();
                match text.as_str() {
                    "true" | "false" => {
                        self.bump()?;
                        Some((Atom::Other, first, first + 1))
                    }
                    "if" => self.parse_if(),
                    "match" => self.parse_match(),
                    "while" => self.parse_while(),
                    "for" => self.parse_for(),
                    "loop" => {
                        self.bump()?;
                        let (_, close) = self.parse_block_expr()?;
                        Some((Atom::BlockLike, first, close + 1))
                    }
                    "return" => {
                        self.bump()?;
                        let mut end = first + 1;
                        if self.can_start_expr_at(self.peek()) {
                            let (atom, _, rend) = self.parse_expr(0, false)?;
                            end = rend;
                            if let Atom::Path { segs, turbo, .. } = &atom
                                && !turbo
                                && segs.len() == 1
                            {
                                self.emit_value_plain(segs[0].tok);
                            }
                        }
                        Some((Atom::Other, first, end))
                    }
                    "break" | "continue" => {
                        self.bump()?;
                        let mut end = first + 1;
                        if self.peek_is_punct(b'\'') {
                            self.bump()?;
                            self.bump()?;
                        }
                        if text == "break" && self.can_start_expr_at(self.peek()) {
                            let value_start = self.peek();
                            let (_, _, rend) = self.parse_expr(0, false)?;
                            end = rend;
                            // The grammar reads the value of `break (a, b)` as call-like
                            // arguments, so the engine records every direct single-identifier
                            // element of the outermost parenthesized group; mirror that here
                            // without touching the parse itself.
                            if let Some(open) = value_start
                                && self.is_punct(open, b'(')
                            {
                                self.emit_break_group_idents(open);
                            }
                        }
                        Some((Atom::Other, first, end))
                    }
                    "unsafe" if self.peek2().is_some_and(|n| self.is_punct(n, b'{')) => {
                        self.bump()?;
                        let (_, close) = self.parse_block_expr()?;
                        Some((Atom::BlockLike, first, close + 1))
                    }
                    "const" if self.peek2().is_some_and(|n| self.is_punct(n, b'{')) => {
                        self.bump()?;
                        let (_, close) = self.parse_block_expr()?;
                        Some((Atom::BlockLike, first, close + 1))
                    }
                    "async" if self.peek2().is_some_and(|n| self.is_punct(n, b'{')) => {
                        self.bump()?;
                        let (_, close) = self.parse_block_expr()?;
                        Some((Atom::BlockLike, first, close + 1))
                    }
                    "async"
                        if self.peek2().is_some_and(|next| {
                            self.is_word(next, "move")
                                && self
                                    .next_code(next + 1)
                                    .is_some_and(|open| self.is_punct(open, b'{'))
                        }) =>
                    {
                        self.bump()?;
                        self.bump()?;
                        let (_, close) = self.parse_block_expr()?;
                        Some((Atom::BlockLike, first, close + 1))
                    }
                    "move" | "async" if self.closure_ahead(first) => {
                        let atom_end = self.parse_closure()?;
                        Some((Atom::Other, first, atom_end))
                    }
                    "gen" if !no_struct && self.peek2().is_some_and(|n| self.is_punct(n, b'{')) => {
                        None
                    }
                    _ => {
                        if is_hard_keyword(&text)
                            && !matches!(
                                text.as_str(),
                                "self"
                                    | "Self"
                                    | "super"
                                    | "crate"
                                    | "default"
                                    | "union"
                                    | "auto"
                                    | "gen"
                            )
                            && !(text == "try"
                                && self.peek2().is_some_and(|n| self.is_punct(n, b'!')))
                        {
                            return None;
                        }
                        self.parse_expr_path(no_struct)
                    }
                }
            }
            Tok::Punct => {
                let byte = self.src[self.toks[first].start as usize];
                match byte {
                    b'(' => {
                        self.bump()?;
                        if self.peek_is_punct(b')') {
                            let close = self.bump()?;
                            return Some((Atom::Paren, first, close + 1));
                        }
                        let (atom, _, _) = self.parse_expr(0, false)?;
                        if self.peek_is_punct(b',') {
                            self.emit_element(&atom);
                        }
                        while self.peek_is_punct(b',') {
                            self.bump()?;
                            if self.peek_is_punct(b')') {
                                break;
                            }
                            let (atom, _, _) = self.parse_expr(0, false)?;
                            self.emit_element(&atom);
                        }
                        let close = self.expect_punct(b')')?;
                        Some((Atom::Paren, first, close + 1))
                    }
                    b'[' => {
                        self.bump()?;
                        if !self.peek_is_punct(b']') {
                            loop {
                                self.collect_attrs()?;
                                let (atom, _, _) = self.parse_expr(0, false)?;
                                self.emit_element(&atom);
                                if self.peek_is_punct(b';') {
                                    self.bump()?;
                                    let (atom, _, _) = self.parse_expr(0, false)?;
                                    self.emit_element(&atom);
                                    break;
                                }
                                if self.peek_is_punct(b',') {
                                    self.bump()?;
                                    if self.peek_is_punct(b']') {
                                        break;
                                    }
                                    continue;
                                }
                                break;
                            }
                        }
                        let close = self.expect_punct(b']')?;
                        Some((Atom::Other, first, close + 1))
                    }
                    b'{' => {
                        let (_, close) = self.parse_block_expr()?;
                        Some((Atom::BlockLike, first, close + 1))
                    }
                    b'|' => {
                        let end = self.parse_closure()?;
                        Some((Atom::Other, first, end))
                    }
                    b'<' => {
                        let (_, last, _) = self.parse_type()?;
                        // Qualified-path call `<T as Trait>::name(args)`:
                        // the type parse emitted a Type ref for `name`;
                        // convert it to a call observation.
                        let name_end = self.strip_turbofish(last);
                        if let Some(name_tok) = self.prev_code(name_end)
                            && self.toks[name_tok].kind == Tok::Word
                            && let Some(c1) = self.prev_code(name_tok)
                            && self.is_punct(c1, b':')
                            && let Some(c2) = self.prev_code(c1)
                            && self.is_punct(c2, b':')
                            && let Some(qualifier) = self.qualifier_slice(first, c2)
                        {
                            let called = self.peek_is_punct(b'(');
                            if let Some(at) = self.refs.iter().rposition(|obs| {
                                obs.key == (name_tok as u32, 0) && obs.kind == RefKind::Type
                            }) {
                                if !called {
                                    self.refs[at].kind = RefKind::Value;
                                    return Some((Atom::Other, first, last));
                                }
                                self.refs.remove(at);
                            }
                            if called {
                                return Some((
                                    Atom::Qualified {
                                        name_tok,
                                        qualifier,
                                        turbo: name_end != last,
                                    },
                                    first,
                                    last,
                                ));
                            }
                        }
                        Some((Atom::Other, first, last))
                    }
                    b':' => self.parse_expr_path(no_struct),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether the cursor at `word_at` starts a closure (`|...|`, `move |...|`,
    /// `async move |...|`).
    fn closure_ahead(&self, word_at: usize) -> bool {
        let mut probe = word_at;
        for _ in 0..2 {
            let Some(next) = self.next_code(probe + 1) else {
                return false;
            };
            if self.is_punct(next, b'|') {
                return true;
            }
            if self.toks[next].kind == Tok::Word && matches!(self.tok_text(next), "move" | "async")
            {
                probe = next;
                continue;
            }
            return false;
        }
        false
    }

    fn parse_closure(&mut self) -> Option<usize> {
        let host = self.closure_host.take();
        // Optional `async` / `move` keywords precede the parameter bar.
        while matches!(self.peek(), Some(at) if self.toks[at].kind == Tok::Word)
            && (self.peek_word("async") || self.peek_word("move"))
        {
            self.bump()?;
        }
        let first = self.peek()?;
        if !self.is_punct(first, b'|') {
            return None;
        }
        let frame = self.push_frame(FKind::Closure, self.byte_of(first));
        self.bump()?;
        if self.peek_is_punct(b'|') {
            self.bump()?;
        } else {
            // `recv.method(|x| ..)`: the receiver chain with the call types the parameters.
            let host = host.and_then(|(receiver, open, argument)| {
                self.borrowed_chain(receiver, self.strip_turbofish(open))
                    .map(|mut chain| {
                        chain.push_str("()");
                        (chain, argument)
                    })
            });
            let mut parameter = 0usize;
            loop {
                self.tick()?;
                let leaves = self.leaves.len();
                let ancestors = self.ancestors();
                let saved_suppress = self.suppress_or_pattern;
                self.suppress_or_pattern = true;
                let start = self.peek()?;
                let pattern = self.parse_pattern(None)?;
                self.suppress_or_pattern = saved_suppress;
                let mut typed: Option<TypedBinding> = None;
                if self.peek_single_colon() {
                    self.bump()?;
                    let (first, last, shape) = self.parse_type()?;
                    typed = Some(TypedBinding {
                        range: (first, last),
                        shape,
                        scope_frames: ancestors.clone(),
                    });
                }
                if typed.is_none() {
                    let chain = host.as_ref().map(|(chain, argument)| {
                        crate::extract::lang::rust::closure_binding(chain, *argument, parameter)
                    });
                    self.bind_leaves(leaves, chain.as_deref(), None);
                }
                self.leaves.truncate(leaves);
                parameter += 1;
                if let Some(ident) = pattern.plain_ident {
                    let param_end = match &typed {
                        Some(tb) if tb.range.1 > tb.range.0 => self.end_of(tb.range.1 - 1),
                        _ => self.end_of(ident),
                    };
                    let is_typed = typed.is_some();
                    if is_typed {
                        self.bindings.push(RawBinding {
                            name: self.tok_text(ident).to_owned(),
                            typed,
                            ctor_type: None,
                            range_type: None,
                            variant: false,
                            variant_path: None,
                            variant_index: 0,
                            variant_scrutinee: None,
                            call_text: None,
                            call_try: false,
                            position: self.byte_of(start),
                            line: self.toks[start].line,
                            vis: Vis::Generic {
                                end: param_end,
                                local: true,
                                ancestors,
                            },
                        });
                    }
                }
                if self.peek_is_punct(b',') {
                    self.bump()?;
                    continue;
                }
                break;
            }
            self.expect_punct(b'|')?;
        }
        if self.peek_is_punct(b'-') && self.peek2().is_some_and(|next| self.is_punct(next, b'>')) {
            self.bump()?;
            self.bump()?;
            self.parse_type()?;
        }
        let (_, _, end) = self.parse_expr(0, false)?;
        let end_byte = if end > 0 {
            self.end_of(end - 1)
        } else {
            self.byte_of(first)
        };
        self.pop_frame(frame, end_byte);
        Some(end)
    }

    /// A value-position path with optional turbofish, macro invocation, or
    /// struct literal tail.
    fn parse_expr_path(&mut self, no_struct: bool) -> Option<(Atom, usize, usize)> {
        let first = self.peek()?;
        if self.is_punct(first, b':') {
            let second = self.next_code(first + 1)?;
            if !self.is_punct(second, b':') {
                return None;
            }
            self.bump()?;
            self.bump()?;
        }
        let mut segs: Vec<Seg> = Vec::new();
        let mut turbo = false;
        let mut turbo_last: bool;
        loop {
            self.tick()?;
            let seg = self.bump()?;
            if self.toks[seg].kind != Tok::Word {
                return None;
            }
            let text = self.tok_text(seg);
            if is_hard_keyword(text)
                && !matches!(
                    text,
                    "self"
                        | "Self"
                        | "super"
                        | "crate"
                        | "default"
                        | "union"
                        | "auto"
                        | "gen"
                        | "try"
                )
            {
                return None;
            }
            segs.push(Seg { tok: seg });
            turbo_last = false;
            // Turbofish on this segment.
            if self.peek_is_punct(b':') {
                let colon = self.peek()?;
                let second = self.next_code(colon + 1)?;
                let third = self.next_code(second + 1);
                if self.is_punct(second, b':') && third.is_some_and(|at| self.is_punct(at, b'<')) {
                    self.bump()?;
                    self.bump()?;
                    self.parse_generic_args()?;
                    turbo = true;
                    turbo_last = true;
                    if !self.peek_is_punct(b':') {
                        break;
                    }
                    let colon = self.peek()?;
                    if !self.double_colon(colon) {
                        break;
                    }
                    // A turbofish ends the scoped segment in the grammar, so the chain
                    // before the continuing `::` is a value reference of its own
                    // (`packedpair::Finder::<u8>::new` records `Finder` with `packedpair`).
                    if segs.len() >= 2 {
                        self.emit_value_scoped(&segs);
                    }
                    self.bump()?;
                    self.bump()?;
                    continue;
                }
                if !self.double_colon(colon) {
                    break;
                }
                self.bump()?;
                self.bump()?;
                continue;
            }
            break;
        }
        let path_end = segs.last().map_or(first, |seg| seg.tok + 1);
        // Macro invocation.
        if self.macro_group_ahead() {
            self.bump()?;
            let (open, close, delim) = self.consume_group()?;
            self.emit_macro_call(&segs, open, close, delim)?;
            return Some((Atom::Macro, first, close + 1));
        }
        // Struct literal.
        if !no_struct && turbo == turbo_last && self.peek_is_punct(b'{') {
            // The name is a type: last segment carries the type reference.
            let info = PathTypeInfo {
                segs: segs.clone(),
                generic_args: None,
                first_arg: None,
                first: segs[0].tok,
                last: path_end,
            };
            if turbo && segs.len() >= 2 {
                self.emit_path_types(&segs)?;
                let qualifier = self.path_qualifier(&segs, true)?;
                self.emit_type(segs[segs.len() - 1].tok, qualifier);
            } else {
                self.emit_type_path(&info)?;
            }
            self.bump()?;
            loop {
                self.tick()?;
                self.collect_attrs()?;
                if self.peek_is_punct(b'}') {
                    break;
                }
                if self.peek_is_punct(b'.') {
                    let dot = self.peek()?;
                    let second = self.next_code(dot + 1)?;
                    if !self.is_punct(second, b'.') {
                        return None;
                    }
                    self.bump()?;
                    self.bump()?;
                    let known = self.refs.len();
                    let (_, base, end) = self.parse_expr(0, false)?;
                    self.name_updated_struct(known, (base, end), &segs, path_end)?;
                } else if self
                    .peek()
                    .is_some_and(|at| matches!(self.toks[at].kind, Tok::Word | Tok::Number))
                    && self.peek2().is_some_and(|at| self.single_colon(at))
                {
                    self.bump()?;
                    self.bump()?;
                    let (atom, _, _) = self.parse_expr(0, false)?;
                    if let Atom::Path {
                        segs: value_segs,
                        turbo: vturbo,
                        ..
                    } = &atom
                        && !vturbo
                        && value_segs.len() == 1
                    {
                        self.emit_value_plain(value_segs[0].tok);
                    }
                } else if self
                    .peek()
                    .is_some_and(|at| self.toks[at].kind == Tok::Word)
                {
                    let field = self.bump()?;
                    self.emit_value_plain(field);
                } else {
                    return None;
                }
                if self.peek_is_punct(b',') {
                    self.bump()?;
                    continue;
                }
                if self.peek_is_punct(b'}') {
                    break;
                }
                return None;
            }
            let close = self.expect_punct(b'}')?;
            return Some((Atom::StructLit { segs }, first, close + 1));
        }
        // A scoped path in expression position uses the type or module of its head and
        // references the leaf as a value with the remaining segments as qualifier; a call
        // parenthesis turns the leaf into a call instead, and struct literals report through
        // the type channel above. A rooted or associated path (`crate::m::Type::method`,
        // `super::m::Enum::Variant`) carries its type on the segment before the leaf.
        if segs.len() >= 2 {
            self.emit_path_types(&segs)?;
            if !self.peek_is_punct(b'(') {
                self.emit_value_scoped(&segs)?;
            }
        } else if !self.peek_is_punct(b'(') {
            if !turbo {
                self.emit_constant(segs[0].tok);
            } else {
                // `Some(decode::<D>)`: only a function or constructor takes type arguments.
                self.emit_value_plain(segs[0].tok);
            }
        }
        // `None::<Repr>` ends behind its type arguments.
        let end = if turbo_last {
            self.prev_code(self.pos)? + 1
        } else {
            path_end
        };
        Some((
            Atom::Path {
                segs,
                turbo,
                turbo_last,
            },
            first,
            end,
        ))
    }

    fn parse_postfix(
        &mut self,
        mut atom: Atom,
        start: usize,
        mut end: usize,
        statement: bool,
    ) -> Option<(Atom, usize, usize)> {
        loop {
            self.tick()?;
            let at = self.peek()?;
            if self.is_punct(at, b'(') {
                if statement && self.ends_statement(&atom, end) {
                    break;
                }
                self.bump()?;
                let mut args: Vec<(Atom, usize)> = Vec::new();
                if !self.peek_is_punct(b')') {
                    loop {
                        self.collect_attrs()?;
                        let arg_first = self.peek()?;
                        self.closure_host = match &atom {
                            Atom::FieldAccess { recv_start, .. }
                                if self.is_punct(arg_first, b'|')
                                    || self.is_word(arg_first, "move")
                                        && self
                                            .next_code(arg_first + 1)
                                            .is_some_and(|next| self.is_punct(next, b'|')) =>
                            {
                                Some((*recv_start, at, args.len()))
                            }
                            _ => None,
                        };
                        let (arg_atom, _, _) = self.parse_expr(0, false)?;
                        args.push((arg_atom, arg_first));
                        if self.peek_is_punct(b',') {
                            self.bump()?;
                            if self.peek_is_punct(b')') {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
                let close = self.expect_punct(b')')?;
                // Direct-identifier arguments carry value references.
                for (arg_atom, _) in &args {
                    match arg_atom {
                        Atom::Path { segs, turbo, .. } if !turbo => {
                            if segs.len() == 1 {
                                self.emit_value_plain(segs[0].tok);
                            } else if segs.len() >= 2 {
                                self.emit_value_scoped(segs)?;
                            }
                        }
                        _ => {}
                    }
                }
                let mut form = CallForm::Other;
                let mut field_info: Option<FieldInfo> = None;
                match &atom {
                    Atom::Path { segs, turbo, .. } => {
                        let last = *segs.last()?;
                        let qualifier = if segs.len() >= 2 {
                            Some(self.path_qualifier(segs, true)?)
                        } else {
                            None
                        };
                        let qualifier = qualifier.flatten();
                        form = match (segs.len(), *turbo) {
                            (1, false) => CallForm::PlainIdent,
                            (1, true) => CallForm::GenericPlain,
                            (_, false) => CallForm::Scoped,
                            (_, true) => CallForm::GenericScoped,
                        };
                        let name_pos = self.byte_of(last.tok);
                        self.emit_call_obs(
                            last.tok,
                            name_pos,
                            self.tok_text(last.tok).to_owned(),
                            qualifier.clone(),
                            args.len(),
                        );
                        // `std::env::var("NAME")` environment read.
                        if matches!(form, CallForm::Scoped | CallForm::GenericScoped)
                            && matches!(self.tok_text(last.tok), "var" | "var_os")
                        {
                            let raw =
                                self.tok_range_text(segs[0].tok, segs[segs.len() - 2].tok + 1);
                            if (raw == "env" || raw.ends_with("::env"))
                                && let Some((_, arg_first)) = args.first()
                                && self.toks[*arg_first].kind == Tok::Str
                            {
                                let env_name =
                                    crate::extract::engine::unquote(self.tok_text(*arg_first))
                                        .to_owned();
                                self.emit_env(
                                    env_name,
                                    self.byte_of(segs[0].tok),
                                    self.toks[segs[0].tok].line,
                                );
                            }
                        }
                    }
                    Atom::FieldAccess {
                        recv_start,
                        recv_end,
                        recv_start_byte,
                        recv_end_byte,
                        name_tok,
                        name_pos,
                        name_text,
                        turbo,
                    } => {
                        form = if *turbo {
                            CallForm::GenericField
                        } else {
                            CallForm::Field
                        };
                        let raw = self.text_of(*recv_start_byte, *recv_end_byte).to_owned();
                        let linked = (*recv_end_byte - *recv_start_byte > QUALIFIER_BUDGET as u32)
                            .then(|| self.rust_chain_link(*recv_start, *recv_end))
                            .flatten();
                        let qualifier = linked.unwrap_or_else(|| {
                            if raw.len() > QUALIFIER_BUDGET
                                && raw.chars().nth(QUALIFIER_BUDGET).is_some()
                                && let Some(tagged) = self.tagged_chain(*recv_start, *recv_end)
                            {
                                tagged
                            } else {
                                clip_space(&raw, QUALIFIER_BUDGET)
                            }
                        });
                        field_info = Some(FieldInfo {
                            recv_first: *recv_start,
                            recv_last: *recv_end,
                            name_text: name_text.clone(),
                            turbo: *turbo,
                        });
                        self.emit_call_obs(
                            *name_tok,
                            *name_pos,
                            name_text.clone(),
                            Some(qualifier),
                            args.len(),
                        );
                    }
                    Atom::Qualified {
                        name_tok,
                        qualifier,
                        turbo,
                    } => {
                        form = if *turbo {
                            CallForm::GenericScoped
                        } else {
                            CallForm::Scoped
                        };
                        self.emit_call_obs(
                            *name_tok,
                            self.byte_of(*name_tok),
                            self.tok_text(*name_tok).to_owned(),
                            Some(qualifier.clone()),
                            args.len(),
                        );
                    }
                    _ => {}
                }
                let call_text = match &atom {
                    Atom::Path {
                        segs, turbo_last, ..
                    } if !*turbo_last
                        && (segs.len() > 1 || !self.is_word(segs[0].tok, "self"))
                        && matches!(
                            form,
                            CallForm::PlainIdent | CallForm::Scoped | CallForm::GenericScoped
                        ) =>
                    {
                        let mut text_end = segs[segs.len() - 1].tok + 1;
                        while let Some(c1) = self.next_code(text_end) {
                            if !self.is_punct(c1, b':') {
                                break;
                            }
                            let Some(c2) = self.next_code(c1 + 1) else {
                                break;
                            };
                            if !self.is_punct(c2, b':') {
                                break;
                            }
                            let Some(lt) = self.next_code(c2 + 1) else {
                                break;
                            };
                            if !self.is_punct(lt, b'<') {
                                break;
                            }
                            let mut depth = 0usize;
                            let mut at = lt;
                            let mut closed = None;
                            while at < self.toks.len() {
                                if self.is_punct(at, b'<') {
                                    depth += 1;
                                } else if self.is_punct(at, b'>') {
                                    depth -= 1;
                                    if depth == 0 {
                                        closed = Some(at + 1);
                                        break;
                                    }
                                }
                                at += 1;
                            }
                            let Some(next) = closed else { break };
                            text_end = next;
                        }
                        let text_start = self.rooted_start(segs[0].tok).unwrap_or(segs[0].tok);
                        Some(normalize_space(&self.tok_range_text(text_start, text_end)))
                    }
                    Atom::Qualified {
                        name_tok,
                        turbo: false,
                        ..
                    } => Some(normalize_space(&self.tok_range_text(start, name_tok + 1))),
                    _ => None,
                };
                atom = Atom::Called {
                    form,
                    field_info,
                    call_text,
                };
                end = close + 1;
                continue;
            }
            if self.is_punct(at, b'[') && !(statement && self.ends_statement(&atom, end)) {
                // An index is never empty: `x[]` is no Rust.
                self.bump()?;
                let operand = self.operand(&atom, start, end);
                self.parse_expr(0, false)?;
                let close = self.expect_punct(b']')?;
                if let Some(operand) = operand {
                    self.emit_operator(at, 1, operand);
                }
                atom = Atom::Other;
                end = close + 1;
                continue;
            }
            if self.is_punct(at, b'.') {
                let after = self.next_code(at + 1);
                // Range `..` belongs to the binary loop.
                if after.is_some_and(|next| self.is_punct(next, b'.')) {
                    break;
                }
                let Some(field_tok) = after else { break };
                if self.toks[field_tok].kind == Tok::Word && self.is_word(field_tok, "await") {
                    self.bump()?;
                    self.bump()?;
                    atom = Atom::Await;
                    end = field_tok + 1;
                    continue;
                }
                if matches!(atom, Atom::BlockLike) {
                    atom = Atom::Other;
                }
                if self.toks[field_tok].kind == Tok::Word {
                    self.bump()?;
                    self.bump()?;
                    let mut turbo = false;
                    if self.peek_is_punct(b':') {
                        let colon = self.peek()?;
                        let second = self.next_code(colon + 1);
                        let third = second.and_then(|s| self.next_code(s + 1));
                        if second.is_some_and(|s| self.is_punct(s, b':'))
                            && third.is_some_and(|t| self.is_punct(t, b'<'))
                        {
                            self.bump()?;
                            self.bump()?;
                            self.parse_generic_args()?;
                            turbo = true;
                        }
                    }
                    let name_text = self.tok_text(field_tok).to_owned();
                    atom = Atom::FieldAccess {
                        recv_start: start,
                        recv_end: end,
                        recv_start_byte: self.byte_of(start),
                        recv_end_byte: if end > start {
                            self.end_of(end - 1)
                        } else {
                            self.byte_of(start)
                        },
                        name_tok: field_tok,
                        name_pos: self.byte_of(field_tok),
                        name_text,
                        turbo,
                    };
                    end = field_tok + 1;
                    continue;
                }
                if self.toks[field_tok].kind == Tok::Number {
                    self.bump()?;
                    self.bump()?;
                    let text = self.tok_text(field_tok).to_owned();
                    let (lhs, rest) = match text.split_once('.') {
                        Some((lhs, rest)) => (lhs, rest),
                        None => (text.as_str(), ""),
                    };
                    if lhs.is_empty() || !lhs.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    let tok_start = self.toks[field_tok].start;
                    let (name_text, name_pos) = if rest.is_empty() {
                        (lhs.to_owned(), tok_start)
                    } else {
                        if !rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                            return None;
                        }
                        (
                            rest.to_owned(),
                            tok_start + u32::try_from(lhs.len() + 1).unwrap_or(0),
                        )
                    };
                    let mut turbo = false;
                    if self.peek_is_punct(b':') {
                        let colon = self.peek()?;
                        let second = self.next_code(colon + 1);
                        let third = second.and_then(|s| self.next_code(s + 1));
                        if second.is_some_and(|s| self.is_punct(s, b':'))
                            && third.is_some_and(|t| self.is_punct(t, b'<'))
                        {
                            self.bump()?;
                            self.bump()?;
                            self.parse_generic_args()?;
                            turbo = true;
                        }
                    }
                    atom = Atom::FieldAccess {
                        recv_start: start,
                        recv_end: end,
                        recv_start_byte: self.byte_of(start),
                        recv_end_byte: tok_start + u32::try_from(lhs.len()).unwrap_or(0),
                        name_tok: field_tok,
                        name_pos,
                        name_text,
                        turbo,
                    };
                    end = field_tok + 1;
                    continue;
                }
                break;
            }
            if self.is_punct(at, b'?') {
                self.bump()?;
                atom = Atom::Try(Box::new(atom));
                end = at + 1;
                continue;
            }
            break;
        }
        Some((atom, start, end))
    }
}

struct PatternInfo {
    plain_ident: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum PatElem {
    Ident(usize),
    Rest,
    Other,
}

impl<'a> Parser<'a> {
    /// What follows the `..` of a range or rest pattern.
    fn pattern_range_end(&mut self) -> Option<PatternInfo> {
        if let Some(sign) = self.peek()
            && self.is_punct(sign, b'=')
            && self.adjacent(sign - 1, sign)
            && self
                .next_code(sign + 1)
                .is_some_and(|next| !self.is_punct(next, b'>'))
        {
            self.bump()?;
        }
        let at = self.peek()?;
        let open = self.is_word(at, "if")
            || self.toks[at].kind == Tok::Punct
                && !matches!(self.src[self.toks[at].start as usize], b'-' | b'<' | b':');
        if !open {
            // The end of a range is a constant, never a binding.
            let leaves = self.leaves.len();
            self.parse_single_pattern(None)?;
            self.leaves.truncate(leaves);
        }
        Some(PatternInfo { plain_ident: None })
    }

    fn pattern_range_suffix(&mut self, plain: Option<PatternInfo>) -> Option<PatternInfo> {
        if self.peek_is_punct(b'.') {
            let first = self.peek()?;
            let second = self.next_code(first + 1);
            if second.is_some_and(|n| self.is_punct(n, b'.') && self.adjacent(first, n)) {
                self.bump()?;
                self.bump()?;
                if self.peek().is_some_and(|third| {
                    self.is_punct(third, b'.') && self.adjacent(third - 1, third)
                }) {
                    // `b'0'...b'9'` of the 2015 edition
                    self.bump()?;
                }
                return self.pattern_range_end();
            }
        }
        Some(plain.unwrap_or(PatternInfo { plain_ident: None }))
    }

    fn parse_pattern(&mut self, scrutinee: Option<String>) -> Option<PatternInfo> {
        let bindings_before = self.bindings.len();
        let leaves_before = self.leaves.len();
        let first = self.parse_single_pattern(scrutinee)?;
        if !self.suppress_or_pattern
            && self.peek_is_punct(b'|')
            && self.peek2().is_none_or(|next| !self.is_punct(next, b'='))
        {
            for binding in &mut self.bindings[bindings_before..] {
                binding.variant_scrutinee = None;
            }
            // Bare alternatives may be unit variants. Only nested patterns bind leaves here.
            if first.plain_ident.is_some() {
                self.leaves.truncate(leaves_before);
            }
            while self.peek_is_punct(b'|') {
                self.bump()?;
                let before = self.leaves.len();
                if self.parse_single_pattern(None)?.plain_ident.is_some() {
                    self.leaves.truncate(before);
                }
            }
            for leaf in &mut self.leaves[leaves_before..] {
                leaf.steps = None;
            }
            return Some(PatternInfo { plain_ident: None });
        }
        Some(first)
    }

    /// A pattern inside brackets, where `|` separates alternatives even in a closure parameter.
    fn parse_nested_pattern(&mut self) -> Option<PatternInfo> {
        self.deeper(|skim| skim.parse_nested_pattern_inside())
    }

    fn parse_nested_pattern_inside(&mut self) -> Option<PatternInfo> {
        let suppressed = std::mem::take(&mut self.suppress_or_pattern);
        let pattern = self.parse_pattern(None);
        self.suppress_or_pattern = suppressed;
        pattern
    }

    fn try_ident_element(&mut self) -> Option<usize> {
        let save = self.pos;
        let bound = self.peek_word("ref") || self.peek_word("mut");
        if self.peek_word("ref") {
            self.bump()?;
        }
        if self.peek_word("mut") {
            self.bump()?;
        }
        let found = self.peek().and_then(|at| {
            let text = self.tok_text(at);
            let followed = self
                .next_code(at + 1)
                .is_some_and(|next| self.is_punct(next, b',') || self.is_punct(next, b')'));
            (self.toks[at].kind == Tok::Word && is_binding_ident(text) && text != "_" && followed)
                .then_some(at)
        });
        match found {
            Some(at) => {
                self.bump()?;
                if !bound {
                    self.emit_constant(at);
                }
                Some(at)
            }
            None => {
                self.pos = save;
                None
            }
        }
    }

    fn parse_single_pattern(&mut self, scrutinee: Option<String>) -> Option<PatternInfo> {
        self.tick()?;
        let mut wrapped = false;
        let mut bound = false;
        if self.peek_word("ref") {
            self.bump()?;
            wrapped = true;
            bound = true;
        }
        if self.peek_word("mut") {
            self.bump()?;
            bound = true;
        }
        // `name @ pattern` binding form.
        if self
            .peek()
            .is_some_and(|at| self.toks[at].kind == Tok::Word)
            && self.peek2().is_some_and(|next| self.is_punct(next, b'@'))
        {
            self.bump()?;
            self.bump()?;
            self.pattern_steps.push(None);
            let leaves = self.leaves.len();
            if self.parse_single_pattern(None)?.plain_ident.is_some() {
                self.leaves.truncate(leaves);
            }
            self.pattern_steps.pop();
            return Some(PatternInfo { plain_ident: None });
        }
        let at = self.peek()?;
        if self.is_punct(at, b'.') {
            let second = self.next_code(at + 1)?;
            if self.is_punct(second, b'.') {
                self.bump()?;
                self.bump()?;
                if self.peek().is_some_and(|third| {
                    self.is_punct(third, b'.') && self.adjacent(third - 1, third)
                }) {
                    // `b'0'...b'9'` of the 2015 edition
                    self.bump()?;
                }
                return self.pattern_range_end();
            }
            return None;
        }
        if self.is_punct(at, b'&') {
            while self.peek_is_punct(b'&') {
                self.bump()?;
            }
            if self.peek_word("mut") {
                self.bump()?;
            }
            self.parse_single_pattern(None)?;
            return Some(PatternInfo { plain_ident: None });
        }
        if self.is_punct(at, b'-') {
            self.bump()?;
            let num = self.bump()?;
            if self.toks[num].kind != Tok::Number {
                return None;
            }
            return self.pattern_range_suffix(None);
        }
        match self.toks[at].kind {
            Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune => {
                self.bump()?;
                self.pattern_range_suffix(None)
            }
            Tok::Word => {
                let text = self.tok_text(at).to_owned();
                if text == "_" || text == "true" || text == "false" {
                    self.bump()?;
                    return self.pattern_range_suffix(None);
                }
                self.parse_path_pattern(scrutinee, wrapped, bound)
            }
            Tok::Punct => {
                let byte = self.src[self.toks[at].start as usize];
                match byte {
                    b':' => self.parse_path_pattern(scrutinee, wrapped, bound),
                    b'(' => {
                        self.bump()?;
                        if !self.peek_is_punct(b')') {
                            let mut part = Some(0usize);
                            loop {
                                if self.peek_is_punct(b'.') {
                                    part = None;
                                }
                                self.pattern_steps.push(part.map(|part| {
                                    format!("{}{part}", crate::domain::facts::STEP_TUPLE_PART)
                                }));
                                self.parse_nested_pattern()?;
                                self.pattern_steps.pop();
                                part = part.map(|part| part + 1);
                                if self.peek_is_punct(b',') {
                                    self.bump()?;
                                    if self.peek_is_punct(b')') {
                                        break;
                                    }
                                    continue;
                                }
                                break;
                            }
                        }
                        self.expect_punct(b')')?;
                        Some(PatternInfo { plain_ident: None })
                    }
                    b'[' => {
                        self.bump()?;
                        if !self.peek_is_punct(b']') {
                            loop {
                                self.pattern_steps
                                    .push(Some(crate::domain::facts::STEP_ITEM.to_owned()));
                                self.parse_nested_pattern()?;
                                self.pattern_steps.pop();
                                if self.peek_is_punct(b',') {
                                    self.bump()?;
                                    if self.peek_is_punct(b']') {
                                        break;
                                    }
                                    continue;
                                }
                                break;
                            }
                        }
                        self.expect_punct(b']')?;
                        Some(PatternInfo { plain_ident: None })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn parse_path_pattern(
        &mut self,
        scrutinee: Option<String>,
        wrapped: bool,
        bound: bool,
    ) -> Option<PatternInfo> {
        let first = self.peek()?;
        if self.is_punct(first, b':') {
            let second = self.next_code(first + 1)?;
            if !self.is_punct(second, b':') {
                return None;
            }
            self.bump()?;
            self.bump()?;
        }
        let mut segs: Vec<Seg> = Vec::new();
        loop {
            let seg = self.bump()?;
            if self.toks[seg].kind != Tok::Word {
                return None;
            }
            segs.push(Seg { tok: seg });
            if self.peek_is_punct(b':') {
                let colon = self.peek()?;
                if !self.double_colon(colon) {
                    break;
                }
                self.bump()?;
                self.bump()?;
                continue;
            }
            break;
        }
        // Macro pattern.
        if self.macro_group_ahead() {
            self.bump()?;
            let (open, close, delim) = self.consume_group()?;
            self.emit_macro_call(&segs, open, close, delim)?;
            return Some(PatternInfo { plain_ident: None });
        }
        if self.peek_is_punct(b'(') {
            // Tuple struct pattern.
            self.bump()?;
            let wraps = segs.len() == 1
                && self.rooted_start(segs[0].tok).is_none()
                && matches!(self.tok_text(segs[0].tok), "Some" | "Ok");
            let mut elems: Vec<PatElem> = Vec::new();
            if !self.peek_is_punct(b')') {
                loop {
                    self.tick()?;
                    let rest = self.peek_is_punct(b'.')
                        && self
                            .peek2()
                            .and_then(|second| self.next_code(second + 1))
                            .is_some_and(|after| {
                                self.is_punct(after, b',') || self.is_punct(after, b')')
                            });
                    if rest {
                        self.bump()?;
                        self.expect_punct(b'.')?;
                        elems.push(PatElem::Rest);
                    } else if let Some(ident) = self.try_ident_element() {
                        elems.push(PatElem::Ident(ident));
                    } else {
                        self.pattern_steps.push(
                            (wraps && elems.is_empty())
                                .then(|| crate::domain::facts::STEP_INNER.to_owned()),
                        );
                        self.parse_nested_pattern()?;
                        self.pattern_steps.pop();
                        elems.push(PatElem::Other);
                    }
                    if self.peek_is_punct(b',') {
                        self.bump()?;
                        if self.peek_is_punct(b')') {
                            break;
                        }
                        continue;
                    }
                    break;
                }
            }
            self.expect_punct(b')')?;
            if segs.len() >= 2 {
                self.emit_path_types(&segs)?;
                self.emit_value_scoped(&segs)?;
            } else {
                self.emit_constant(segs[0].tok);
            }
            let path_end = segs.last().map_or(first, |seg| seg.tok + 1);
            let path_text = normalize_space(&self.tok_range_text(first, path_end));
            let variant_path = (!path_text.is_empty()).then_some(path_text);
            // Variant binding indices (literal `variant_pattern_binding`).
            let mut position: i64 = 0;
            let mut after_rest = false;
            let mut found: Vec<Option<(i64, bool)>> = vec![None; elems.len()];
            for (slot, elem) in elems.iter().enumerate() {
                match elem {
                    PatElem::Rest => {
                        after_rest = true;
                        position = 0;
                    }
                    PatElem::Ident(_) => {
                        found[slot] = Some((position, after_rest));
                        position += 1;
                    }
                    PatElem::Other => {
                        position += 1;
                    }
                }
            }
            let final_position = position;
            let ancestors = self.ancestors();
            for (slot, elem) in elems.iter().enumerate() {
                if let PatElem::Ident(ident) = elem
                    && let Some((at_position, was_after_rest)) = found[slot]
                {
                    let index = if was_after_rest {
                        at_position - final_position
                    } else {
                        at_position
                    };
                    self.bindings.push(RawBinding {
                        name: self.tok_text(*ident).to_owned(),
                        typed: None,
                        ctor_type: None,
                        range_type: None,
                        variant: true,
                        variant_path: variant_path.clone(),
                        variant_index: index,
                        variant_scrutinee: scrutinee.clone(),
                        call_text: None,
                        call_try: false,
                        position: self.byte_of(*ident),
                        line: self.toks[*ident].line,
                        vis: Vis::Pattern {
                            name_end: self.end_of(*ident),
                            ancestors: ancestors.clone(),
                        },
                    });
                    if wraps && slot == 0 {
                        self.pattern_steps
                            .push(Some(crate::domain::facts::STEP_INNER.to_owned()));
                        self.add_leaf(*ident, Some(self.bindings.len() - 1));
                        self.pattern_steps.pop();
                    }
                }
            }
            return Some(PatternInfo { plain_ident: None });
        }
        if self.peek_is_punct(b'{') {
            // Struct pattern: the name is a type.
            let info = PathTypeInfo {
                segs: segs.clone(),
                generic_args: None,
                first_arg: None,
                first,
                last: segs.last().map_or(first, |seg| seg.tok + 1),
            };
            self.emit_type_path(&info)?;
            self.bump()?;
            loop {
                self.tick()?;
                self.collect_attrs()?;
                if self.peek_is_punct(b'}') {
                    break;
                }
                if self.peek_is_punct(b'.') {
                    self.bump()?;
                    self.expect_punct(b'.')?;
                } else if self
                    .peek()
                    .is_some_and(|at| matches!(self.toks[at].kind, Tok::Word | Tok::Number))
                    && self.peek2().is_some_and(|at| self.single_colon(at))
                {
                    self.bump()?;
                    self.bump()?;
                    self.pattern_steps.push(None);
                    self.parse_nested_pattern()?;
                    self.pattern_steps.pop();
                } else if self
                    .peek()
                    .is_some_and(|at| self.toks[at].kind == Tok::Word)
                {
                    for modifier in ["ref", "mut"] {
                        if self.peek_word(modifier) {
                            self.bump()?;
                        }
                    }
                    let field = self.bump()?;
                    if self.toks[field].kind != Tok::Word {
                        return None;
                    }
                    self.pattern_steps.push(None);
                    self.add_leaf(field, None);
                    self.pattern_steps.pop();
                } else {
                    return None;
                }
                if self.peek_is_punct(b',') {
                    self.bump()?;
                    continue;
                }
                if self.peek_is_punct(b'}') {
                    break;
                }
                return None;
            }
            self.expect_punct(b'}')?;
            return Some(PatternInfo { plain_ident: None });
        }
        if segs.len() >= 2 {
            self.emit_path_types(&segs)?;
            self.emit_value_scoped(&segs)?;
        } else if !bound {
            self.emit_constant(segs[0].tok);
        }
        if segs.len() == 1
            && !self.peek_is_punct(b'.')
            && is_binding_ident(self.tok_text(segs[0].tok))
            && self.tok_text(segs[0].tok) != "_"
        {
            self.add_leaf(segs[0].tok, None);
        }
        let plain = if segs.len() == 1 && !wrapped {
            let tok = segs[0].tok;
            let text = self.tok_text(tok);
            (self.toks[tok].kind == Tok::Word && is_binding_ident(text) && text != "_").then_some(
                PatternInfo {
                    plain_ident: Some(tok),
                },
            )
        } else {
            None
        };
        self.pattern_range_suffix(plain)
    }

    /// Condition of if/while: `let` bindings and plain expressions joined by
    /// `&&`/`||`; each let frame ends at its value end (engine let_condition).
    fn parse_condition_chain(&mut self) -> Option<()> {
        loop {
            self.tick()?;
            if self.peek_word("let") {
                let let_tok = self.bump()?;
                let cond_frame = self.push_frame(FKind::LetCond, self.byte_of(let_tok));
                let leaves = self.leaves.len();
                let plain = self.parse_pattern(None)?.plain_ident.is_some();
                self.expect_punct(b'=')?;
                let (_, start, end) = self.parse_expr(5, true)?;
                if plain {
                    self.leaves.truncate(leaves);
                } else if self.leaves.len() > leaves {
                    let chain = self.value_chain(start, end);
                    self.bind_leaves(leaves, chain.as_deref(), Some((start, end)));
                }
                let end_byte = if end > 0 { self.end_of(end - 1) } else { 0 };
                self.pop_frame(cond_frame, end_byte);
            } else {
                self.parse_expr(5, true)?;
            }
            let at = self.peek()?;
            let op = self.src[self.toks[at].start as usize];
            if (op == b'&' || op == b'|')
                && self
                    .next_code(at + 1)
                    .is_some_and(|n| self.is_punct(n, op) && self.adjacent(at, n))
            {
                self.bump()?;
                self.bump()?;
                continue;
            }
            break;
        }
        Some(())
    }

    fn parse_if(&mut self) -> Option<(Atom, usize, usize)> {
        let first = self.peek()?;
        self.parse_if_of(first)
    }

    /// An `if` or, behind `else`, a further branch of the `if` that starts at `host`.
    fn parse_if_of(&mut self, host: usize) -> Option<(Atom, usize, usize)> {
        self.deeper(|skim| skim.parse_if_inside(host))
    }

    fn parse_if_inside(&mut self, host: usize) -> Option<(Atom, usize, usize)> {
        let first = self.bump()?;
        let frame = self.push_frame(FKind::IfExpr, self.byte_of(first));
        self.parse_condition_chain()?;
        let (open, close) = self.parse_block_expr()?;
        self.branches.push(Branch {
            host,
            pattern: (first, open),
            value: (open + 1, close),
        });
        self.frames[frame].limit_end = self.end_of(close);
        let mut end = close + 1;
        if self.peek_word("else") {
            self.bump()?;
            if self.peek_word("if") {
                let (_, _, e) = self.parse_if_of(host)?;
                end = e;
            } else {
                let (open, c) = self.parse_block_expr()?;
                self.branches.push(Branch {
                    host,
                    pattern: (open, open),
                    value: (open + 1, c),
                });
                end = c + 1;
            }
        }
        let end_byte = if end > 0 { self.end_of(end - 1) } else { 0 };
        self.pop_frame(frame, end_byte);
        Some((Atom::BlockLike, first, end))
    }

    fn parse_while(&mut self) -> Option<(Atom, usize, usize)> {
        let first = self.bump()?;
        let frame = self.push_frame(FKind::WhileExpr, self.byte_of(first));
        self.parse_condition_chain()?;
        let (_, close) = self.parse_block_expr()?;
        self.frames[frame].limit_end = self.end_of(close);
        let end_byte = self.end_of(close);
        self.pop_frame(frame, end_byte);
        Some((Atom::BlockLike, first, close + 1))
    }

    fn parse_match(&mut self) -> Option<(Atom, usize, usize)> {
        let first = self.bump()?;
        let (atom, scrut_first, scrut_last) = self.parse_expr(0, true)?;
        let _ = atom;
        let scrutinee_text = normalize_space(&self.tok_range_text(scrut_first, scrut_last));
        let scrutinee_chain = self.value_chain(scrut_first, scrut_last);
        self.expect_punct(b'{')?;
        loop {
            self.tick()?;
            if self.peek_is_punct(b'}') {
                break;
            }
            self.collect_attrs()?;
            if self.peek_is_punct(b'}') {
                break;
            }
            let arm_start = self.peek()?;
            let frame = self.push_frame(FKind::MatchArm, self.byte_of(arm_start));
            if self.peek_is_punct(b'|') {
                self.bump()?;
            }
            let leaves = self.leaves.len();
            // `None => ..` and `FIRST => ..` name a value instead of binding one.
            let named = self
                .parse_pattern(Some(scrutinee_text.clone()))?
                .plain_ident
                .is_some_and(|only| {
                    self.tok_text(only)
                        .starts_with(|ch: char| ch.is_ascii_uppercase())
                });
            if named {
                self.leaves.truncate(leaves);
            }
            self.bind_leaves(
                leaves,
                scrutinee_chain.as_deref(),
                Some((scrut_first, scrut_last)),
            );
            let pattern_end = self.peek()?;
            if self.peek_word("if") {
                self.bump()?;
                self.parse_condition_chain()?;
            }
            self.expect_punct(b'=')?;
            self.expect_punct(b'>')?;
            let (body, body_first, body_end) = self.parse_statement_expr()?;
            let block = matches!(body, Atom::BlockLike) && self.is_punct(body_first, b'{');
            self.branches.push(Branch {
                host: first,
                pattern: (arm_start, pattern_end),
                value: if block {
                    (body_first + 1, body_end - 1)
                } else {
                    (body_first, body_end)
                },
            });
            if let Atom::Path {
                segs, turbo: false, ..
            } = &body
                && let [only] = segs.as_slice()
                && body_first + 1 == body_end
            {
                self.emit_value_plain(only.tok);
            }
            let mut end_byte = if body_end > 0 {
                self.end_of(body_end - 1)
            } else {
                0
            };
            if self.peek_is_punct(b',') {
                let comma = self.bump()?;
                end_byte = self.end_of(comma);
            } else if !matches!(body, Atom::BlockLike) && !self.peek_is_punct(b'}') {
                // Only a block ends an arm without a comma.
                return None;
            }
            self.pop_frame(frame, end_byte);
        }
        let close = self.expect_punct(b'}')?;
        Some((Atom::BlockLike, first, close + 1))
    }

    fn code_tokens_in(&self, first: usize, last_excl: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = self.next_code(first);
        while let Some(index) = at {
            if index >= last_excl {
                break;
            }
            out.push(index);
            at = self.next_code(index + 1);
        }
        out
    }

    fn parse_for(&mut self) -> Option<(Atom, usize, usize)> {
        let first = self.bump()?;
        let start = self.label_start(first);
        let frame = self.push_frame(FKind::ForExpr, self.byte_of(first));
        let leaves = self.leaves.len();
        let mutable = self.peek_word("mut");
        let pattern = self.parse_pattern(None)?;
        self.expect_word("in")?;
        let (atom, value_first, value_last) = self.parse_expr(0, true)?;
        let item_chain = self
            .value_chain(value_first, value_last)
            .map(|chain| format!("{chain},{}", crate::domain::facts::STEP_ITEM));
        if pattern.plain_ident.is_some() {
            self.leaves.truncate(leaves);
        }
        self.bind_leaves(leaves, item_chain.as_deref(), None);
        let (open, close) = self.parse_block_expr()?;
        self.frames[frame].body_start = self.byte_of(open);
        let end_byte = self.end_of(close);
        if let Some(ident) = pattern.plain_ident {
            let code = self.code_tokens_in(value_first, value_last);
            let range_type = if mutable {
                None
            } else if let Atom::Path { segs, turbo, .. } = &atom
                && !turbo
                && segs.len() == 1
                && code.len() == 1
                && !self.is_word(segs[0].tok, "self")
            {
                Some(format!("range:{}", self.tok_text(segs[0].tok)))
            } else if code.len() == 2
                && self.is_punct(code[0], b'&')
                && self.toks[code[1]].kind == Tok::Word
                && is_binding_ident(self.tok_text(code[1]))
            {
                Some(format!("range:{}", self.tok_text(code[1])))
            } else if code.len() == 3
                && self.is_punct(code[0], b'&')
                && self.is_word(code[1], "mut")
                && self.toks[code[2]].kind == Tok::Word
                && is_binding_ident(self.tok_text(code[2]))
            {
                Some(format!("range:{}", self.tok_text(code[2])))
            } else if let Atom::Called {
                form, field_info, ..
            } = &atom
                && *form == CallForm::Field
                && let Some(info) = field_info
                && !info.turbo
                && info.name_text == "iter"
            {
                let recv = self.code_tokens_in(info.recv_first, info.recv_last);
                (recv.len() == 1
                    && self.toks[recv[0]].kind == Tok::Word
                    && is_binding_ident(self.tok_text(recv[0])))
                .then(|| format!("range:{}", self.tok_text(recv[0])))
            } else {
                None
            }
            .or(item_chain);
            if range_type.is_some() {
                self.bindings.push(RawBinding {
                    name: self.tok_text(ident).to_owned(),
                    typed: None,
                    ctor_type: None,
                    range_type,
                    variant: false,
                    variant_path: None,
                    variant_index: 0,
                    variant_scrutinee: None,
                    call_text: None,
                    call_try: false,
                    position: self.byte_of(start),
                    line: self.toks[start].line,
                    vis: Vis::ForBody {
                        body_start: self.byte_of(open),
                        end: end_byte,
                    },
                });
            }
        }
        self.pop_frame(frame, end_byte);
        Some((Atom::BlockLike, first, close + 1))
    }

    /// The `'outer:` in front of a loop, or the loop.
    fn label_start(&self, at: usize) -> usize {
        self.prev_code(at)
            .filter(|&colon| self.is_punct(colon, b':'))
            .and_then(|colon| self.prev_code(colon))
            .and_then(|name| self.prev_code(name))
            .filter(|&quote| self.is_punct(quote, b'\''))
            .unwrap_or(at)
    }

    fn parse_block_expr(&mut self) -> Option<(usize, usize)> {
        let open = self.expect_punct(b'{')?;
        let frame = self.push_frame(FKind::Block, self.byte_of(open));
        loop {
            self.tick()?;
            if self.peek_is_punct(b'}') {
                break;
            }
            self.peek()?;
            self.parse_statement()?;
        }
        let close = self.expect_punct(b'}')?;
        self.pop_frame(frame, self.end_of(close));
        Some((open, close))
    }

    fn looks_like_item(&self) -> bool {
        let Some(at) = self.peek() else {
            return false;
        };
        if self.toks[at].kind != Tok::Word {
            return false;
        }
        let text = self.tok_text(at);
        let next = self.next_code(at + 1);
        let word_of = |index: Option<usize>| {
            index.and_then(|at| {
                (self.toks[at].kind == Tok::Word).then(|| self.tok_text(at).to_owned())
            })
        };
        let next_word = word_of(next);
        matches!(
            text,
            "pub" | "fn" | "struct" | "enum" | "trait" | "impl" | "type" | "mod" | "use" | "static"
        ) || (text == "const" && {
            let second = next.and_then(|n| self.next_code(n + 1));
            let colon_single = second.is_some_and(|c| self.single_colon(c));
            next.is_some_and(|n| !self.is_punct(n, b'{'))
                && (matches!(
                    next_word.as_deref(),
                    Some("fn" | "unsafe" | "async" | "extern" | "default")
                ) || next.is_some_and(|n| self.toks[n].kind == Tok::Word) && colon_single)
        }) || (text == "unsafe"
            && matches!(
                next_word.as_deref(),
                Some("fn" | "trait" | "impl" | "extern" | "auto")
            ))
            || (text == "async" && matches!(next_word.as_deref(), Some("fn" | "unsafe" | "extern")))
            || (text == "extern"
                && (next_word.as_deref() == Some("crate")
                    || next.is_some_and(|n| self.is_punct(n, b'{'))
                    || matches!(next_word.as_deref(), Some("fn" | "unsafe" | "impl"))
                    || next.is_some_and(|n| {
                        matches!(self.toks[n].kind, Tok::Str | Tok::RawStr)
                            && self.next_code(n + 1).is_some_and(|after| {
                                self.is_punct(after, b'{')
                                    || (self.toks[after].kind == Tok::Word
                                        && matches!(self.tok_text(after), "fn" | "unsafe" | "impl"))
                            })
                    })))
            || text == "default"
                && matches!(
                    next_word.as_deref(),
                    Some("fn" | "type" | "const" | "unsafe" | "impl")
                )
            || text == "auto" && next_word.as_deref() == Some("trait")
            || text == "union" && next_word.as_deref().is_some_and(|name| name != "as")
            || text == "macro_rules" && next.is_some_and(|n| self.is_punct(n, b'!'))
    }

    /// Gives up a source that nests deeper than the stack of a worker allows.
    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth == MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let result = read(self);
        self.depth -= 1;
        result
    }

    fn parse_statement(&mut self) -> Option<()> {
        self.deeper(|skim| skim.parse_statement_inside())
    }

    fn parse_statement_inside(&mut self) -> Option<()> {
        let attrs = self.collect_attrs()?;
        self.tick()?;
        let at = self.peek()?;
        if self.is_punct(at, b'}') {
            return attrs.is_empty().then_some(());
        }
        if self.is_punct(at, b';') {
            self.bump()?;
            return Some(());
        }
        if self.is_word(at, "let") {
            return self.parse_let();
        }
        if self.looks_like_item() {
            return self.parse_item(ItemCtx::Top, attrs);
        }
        let (atom, _, end) = self.parse_statement_expr()?;
        if self.peek_is_punct(b';') {
            self.bump()?;
            return Some(());
        }
        if self.ends_statement(&atom, end) {
            return Some(());
        }
        if self.peek_is_punct(b'}') {
            return Some(());
        }
        None
    }

    fn parse_let(&mut self) -> Option<()> {
        let let_tok = self.bump()?;
        let outer_ancestors = self.ancestors();
        let frame = self.push_frame(FKind::LetDecl, self.byte_of(let_tok));
        let leaves = self.leaves.len();
        let pattern = self.parse_pattern(None)?;
        let mut typed: Option<TypedBinding> = None;
        if self.peek_single_colon() {
            self.bump()?;
            let (first, last, shape) = self.parse_type()?;
            typed = Some(TypedBinding {
                range: (first, last),
                shape,
                scope_frames: self.ancestors(),
            });
        }
        let mut value_atom: Option<Atom> = None;
        let mut value_chain = None;
        let mut branch_chain = None;
        let mut end_tok = let_tok;
        if self.peek_is_punct(b'=') {
            self.bump()?;
            let (bindings, branches) = (self.bindings.len(), self.branches.len());
            let (atom, value_start, value_end) = self.parse_expr(0, false)?;
            let unsafe_block =
                self.is_word(value_start, "unsafe") && matches!(atom, Atom::BlockLike);
            if typed.is_none() && (pattern.plain_ident.is_some() || self.leaves.len() > leaves) {
                value_chain = self.value_chain(value_start, value_end);
                if matches!(atom, Atom::BlockLike) {
                    branch_chain = self.branches[branches..]
                        .iter()
                        .filter(|branch| branch.host == value_start)
                        .find_map(|branch| self.branch_chain(branch, bindings));
                }
            }
            self.branches.truncate(branches);
            if unsafe_block && pattern.plain_ident.is_some() && typed.is_none() {
                let open = self.next_code(value_start + 1)?;
                let first = self.next_code(open + 1)?;
                value_chain = (first < value_end - 1)
                    .then(|| self.value_chain(first, value_end - 1))
                    .flatten()
                    .filter(|chain| chain.contains('('));
            } else if pattern.plain_ident.is_none() {
                self.bind_leaves(
                    leaves,
                    value_chain.as_deref().or(branch_chain.as_deref()),
                    typed.is_none().then_some((value_start, value_end)),
                );
            } else {
                // A call alone is recorded as a call result, a path names an item.
                value_chain = value_chain.filter(|chain| {
                    let first = &chain[crate::domain::facts::CHAIN_QUALIFIER_PREFIX.len()..];
                    first.contains(',') || !first.contains(['(', ':'])
                });
            }
            if value_chain.is_none()
                && typed.is_none()
                // `if .. { .. } as u16` has the type behind it.
                && !matches!(
                    atom,
                    Atom::Other
                        | Atom::Called {
                            form: CallForm::Other,
                            ..
                        }
                )
                && matches!(self.tok_text(value_start), "if" | "match")
            {
                // Every branch of a control-flow value has its type. Without a readable one the
                // value is no evidence of anything external either.
                value_chain = Some(branch_chain.unwrap_or_else(|| PATTERN_BINDING.to_owned()));
            }
            if let Atom::Path { segs, turbo, .. } = &atom
                && !turbo
                && segs.len() == 1
            {
                self.emit_value_plain(segs[0].tok);
            }
            value_atom = Some(atom);
            end_tok = if value_end > 0 {
                value_end - 1
            } else {
                let_tok
            };
            if self.peek_word("else") {
                self.bump()?;
                let (_, close) = self.parse_block_expr()?;
                end_tok = close;
            }
        }
        if value_atom.is_none() && pattern.plain_ident.is_none() {
            // `let [high, low]: [u32; 2];`
            self.bind_leaves(leaves, None, None);
        }
        self.leaves.truncate(leaves);
        let semi = self.expect_punct(b';')?;
        let end_byte = self.end_of(semi);
        self.pop_frame(frame, end_byte);
        if let Some(ident) = pattern.plain_ident {
            let (ctor_type, call_text, call_try) = match &value_atom {
                Some(Atom::StructLit { segs }) => {
                    let first = self.rooted_start(segs[0].tok).unwrap_or(segs[0].tok);
                    let last = segs[segs.len() - 1].tok + 1;
                    let text = self.tok_range_text(first, last);
                    (Some(crate::extract::engine::type_name(&text)), None, false)
                }
                Some(Atom::Called {
                    form:
                        CallForm::PlainIdent
                        | CallForm::Scoped
                        | CallForm::GenericPlain
                        | CallForm::GenericScoped,
                    call_text,
                    ..
                }) => (None, call_text.clone(), false),
                Some(Atom::Try(inner)) => match &**inner {
                    Atom::Called {
                        form:
                            CallForm::PlainIdent
                            | CallForm::Scoped
                            | CallForm::GenericPlain
                            | CallForm::GenericScoped,
                        call_text,
                        ..
                    } => (None, call_text.clone(), true),
                    _ => (None, None, false),
                },
                _ => (None, None, false),
            };
            let _ = end_tok;
            self.bindings.push(RawBinding {
                name: self.tok_text(ident).to_owned(),
                typed,
                ctor_type,
                range_type: value_chain,
                variant: false,
                variant_path: None,
                variant_index: 0,
                variant_scrutinee: None,
                call_text,
                call_try,
                position: self.byte_of(let_tok),
                line: self.toks[let_tok].line,
                vis: Vis::Generic {
                    end: end_byte,
                    local: true,
                    ancestors: outer_ancestors,
                },
            });
        }
        Some(())
    }
}

impl<'a> Parser<'a> {
    fn parse_decl_list(&mut self, ctx: ItemCtx, until_brace: bool) -> Option<usize> {
        let mut last = 0usize;
        loop {
            self.tick()?;
            match self.peek() {
                None => return if until_brace { None } else { Some(last) },
                Some(at) if until_brace && self.is_punct(at, b'}') => return Some(at),
                _ => {}
            }
            let attrs = self.collect_attrs()?;
            match self.peek() {
                None => return if until_brace { None } else { Some(last) },
                Some(at) if until_brace && self.is_punct(at, b'}') => return Some(at),
                _ => {}
            }
            self.parse_item(ctx.clone(), attrs)?;
            last = self.pos.saturating_sub(1);
        }
    }

    fn valid_visibility_group(&self, open: usize, close: usize) -> bool {
        let mut toks: Vec<usize> = Vec::new();
        let mut at = self.next_code(open + 1);
        while let Some(tok) = at {
            if tok >= close {
                break;
            }
            toks.push(tok);
            at = self.next_code(tok + 1);
        }
        if toks.len() == 1 {
            return self.toks[toks[0]].kind == Tok::Word
                && matches!(self.tok_text(toks[0]), "crate" | "super" | "self");
        }
        if toks.len() < 2 || self.toks[toks[0]].kind != Tok::Word || self.tok_text(toks[0]) != "in"
        {
            return false;
        }
        let mut prev_word = false;
        for &tok in &toks[1..] {
            if self.toks[tok].kind == Tok::Word {
                if prev_word {
                    return false;
                }
                prev_word = true;
            } else if self.is_punct(tok, b':') {
                prev_word = false;
            } else {
                return false;
            }
        }
        prev_word
    }

    fn parse_item(&mut self, ctx: ItemCtx, attrs: Vec<AttrRec>) -> Option<()> {
        self.deeper(|skim| skim.parse_item_inside(ctx, attrs))
    }

    fn parse_item_inside(&mut self, ctx: ItemCtx, attrs: Vec<AttrRec>) -> Option<()> {
        self.tick()?;
        let start_tok = self.peek()?;
        if self.is_punct(start_tok, b';') {
            self.bump()?;
            return Some(());
        }
        let mut reexport = false;
        if self.is_word(start_tok, "pub") {
            reexport = true;
            self.bump()?;
            if self.peek_is_punct(b'(') {
                let (open, close, _) = self.consume_group()?;
                if !self.valid_visibility_group(open, close) {
                    return None;
                }
            }
        }
        // Modifiers before the item keyword.
        loop {
            match self.peek() {
                Some(at) if self.is_word(at, "unsafe") => {
                    self.bump()?;
                }
                Some(at) if self.is_word(at, "async") => {
                    self.bump()?;
                }
                Some(at) if self.is_word(at, "default") => {
                    self.bump()?;
                }
                Some(at) if self.is_word(at, "auto") => {
                    self.bump()?;
                }
                Some(at) if self.is_word(at, "const") => {
                    let next_word = self
                        .peek2()
                        .filter(|&n| self.toks[n].kind == Tok::Word)
                        .map(|n| self.tok_text(n).to_owned());
                    if matches!(
                        next_word.as_deref(),
                        Some("fn" | "unsafe" | "async" | "extern" | "default")
                    ) {
                        self.bump()?;
                    } else {
                        break;
                    }
                }
                Some(at) if self.is_word(at, "extern") => {
                    let next = self.peek2()?;
                    if self.is_word(next, "crate") || self.is_punct(next, b'{') {
                        break;
                    }
                    if matches!(self.toks[next].kind, Tok::Str | Tok::RawStr)
                        && self
                            .next_code(next + 1)
                            .is_some_and(|after| self.is_punct(after, b'{'))
                    {
                        break;
                    }
                    if matches!(self.toks[next].kind, Tok::Str | Tok::RawStr)
                        && !self.peek_word_start_after(next, &["fn", "unsafe"])
                    {
                        break;
                    }
                    self.bump()?;
                    if matches!(self.toks[next].kind, Tok::Str | Tok::RawStr) {
                        self.bump()?;
                    }
                }
                _ => break,
            }
        }
        let kw = self.peek()?;
        if self.toks[kw].kind != Tok::Word && !self.double_colon(kw) {
            return None;
        }
        let kw_text = self.tok_text(kw).to_owned();
        match kw_text.as_str() {
            "fn" => self.parse_fn_item(ctx, start_tok),
            "struct" | "union" => self.parse_struct_item(start_tok),
            "enum" => self.parse_enum_item(start_tok),
            "trait" => self.parse_trait_item(start_tok),
            "impl" => self.parse_impl_item(start_tok),
            "type" => self.parse_type_item(ctx, start_tok),
            "const" => self.parse_const_item(ctx, start_tok),
            "static" => self.parse_static_item(ctx, start_tok),
            "mod" => self.parse_mod_item(attrs, start_tok),
            "use" => self.parse_use_item(reexport, start_tok),
            "extern" => {
                let next = self.peek2()?;
                if self.is_word(next, "crate") {
                    self.parse_extern_crate(reexport, start_tok)
                } else {
                    self.parse_extern_block()
                }
            }
            "macro_rules" => self.parse_macro_rules(start_tok),
            _ => {
                if is_hard_keyword(&kw_text)
                    && !matches!(kw_text.as_str(), "crate" | "self" | "super")
                {
                    return None;
                }
                // Item-position macro invocation (other paths are errors).
                let group = (kw..self.toks.len())
                    .find(|&at| self.is_punct(at, b'!'))
                    .and_then(|bang| self.next_code(bang + 1));
                let (atom, _, end) = self.parse_expr_path(false)?;
                if !matches!(atom, Atom::Macro) {
                    return None;
                }
                let _ = end;
                let impl_id = self.impl_stack.last().copied();
                self.item_macros.extend(group.map(|open| (open, impl_id)));
                if self.peek_is_punct(b';') {
                    self.bump()?;
                }
                Some(())
            }
        }
    }

    fn peek_word_start_after(&self, from: usize, words: &[&str]) -> bool {
        self.next_code(from + 1)
            .is_some_and(|at| self.toks[at].kind == Tok::Word && words.contains(&self.tok_text(at)))
    }

    #[allow(clippy::too_many_arguments)]
    fn push_def(
        &mut self,
        name: String,
        kind: SymKind,
        start_tok: usize,
        end: u32,
        name_tok: usize,
        body_start: Option<u32>,
        owner: Option<String>,
        impl_id: Option<usize>,
        node_kind: &'static str,
    ) {
        let impl_id = impl_id.or_else(|| self.impl_stack.last().copied());
        self.defs.push(RawDef {
            name,
            kind,
            start: self.byte_of(start_tok),
            end,
            name_tok: name_tok as u32,
            line: if kind == SymKind::Alias {
                self.toks[name_tok].line
            } else {
                self.toks[start_tok].line
            },
            body_start,
            owner,
            impl_id,
            start_tok,
            generated: None,
            node_kind,
        });
    }

    /// Functions that the macros invoked among the items declare.
    fn push_generated_functions(&mut self) {
        let invocations = std::mem::take(&mut self.item_macros);
        let opens: Vec<usize> = invocations.iter().map(|&(open, _)| open).collect();
        for function in self.generated_functions(&opens) {
            let name_tok = self
                .toks
                .partition_point(|token| token.start < function.start);
            let impl_id = invocations
                .iter()
                .rev()
                .find(|&&(open, _)| open < name_tok)
                .and_then(|&(_, impl_id)| impl_id);
            self.push_def(
                self.tok_text(name_tok).to_owned(),
                SymKind::Fn,
                name_tok,
                function.end,
                name_tok,
                None,
                None,
                impl_id,
                "identifier",
            );
            self.returns
                .extend(function.result.clone().map(|text| (function.start, text)));
            if let Some(def) = self.defs.last_mut() {
                def.generated = Some(function);
            }
        }
    }

    /// Whether the parameter segment at the cursor carries a top-level
    /// single `:` type ascription before its `,`/`)` end.
    fn segment_has_type_colon(&self) -> bool {
        let (mut angle, mut paren, mut bracket, mut brace) = (0i32, 0i32, 0i32, 0i32);
        let mut at = self.peek();
        while let Some(tok) = at {
            if angle == 0 && paren == 0 && bracket == 0 && brace == 0 {
                if self.is_punct(tok, b',') || self.is_punct(tok, b')') {
                    return false;
                }
                if self.double_colon(tok) {
                    at = self
                        .next_code(tok + 1)
                        .and_then(|second| self.next_code(second + 1));
                    continue;
                }
                if self.is_punct(tok, b':') {
                    return true;
                }
            }
            if self.toks[tok].kind == Tok::Punct {
                match self.src[self.toks[tok].start as usize] {
                    b'<' => angle += 1,
                    b'>' => angle = (angle - 1).max(0),
                    b'(' => paren += 1,
                    b')' => paren -= 1,
                    b'[' => bracket += 1,
                    b']' => bracket -= 1,
                    b'{' => brace += 1,
                    b'}' => brace -= 1,
                    _ => {}
                }
            }
            at = self.next_code(tok + 1);
        }
        false
    }

    fn parse_fn_item(&mut self, ctx: ItemCtx, start_tok: usize) -> Option<()> {
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word || !is_binding_ident(self.tok_text(name_tok)) {
            return None;
        }
        let impl_id = match &ctx {
            ItemCtx::Impl(id) => Some(*id),
            _ => None,
        };
        let frame = self.push_frame(FKind::FnItem, self.byte_of(start_tok));
        let params = self.parse_generic_params()?;
        self.parse_parameters(matches!(ctx, ItemCtx::Trait(_) | ItemCtx::Extern))?;
        if self.peek_is_punct(b'-') {
            self.bump()?;
            self.expect_punct(b'>')?;
            let (tf, tl, _) = self.parse_type()?;
            let text = self.tok_range_text(tf, tl);
            self.returns
                .push((self.byte_of(start_tok), normalize_space(&text)));
        }
        let mut where_bounds: Vec<(BoundInfo, Option<String>)> = Vec::new();
        self.parse_where(WhereSink::Collect(&mut where_bounds))?;
        let (body_start, end, is_item) = if self.peek_is_punct(b'{') {
            if matches!(ctx, ItemCtx::Extern) {
                return None;
            }
            let (open, close) = self.parse_block_expr()?;
            (Some(self.byte_of(open)), self.end_of(close), true)
        } else if self.peek_is_punct(b';') {
            if matches!(ctx, ItemCtx::Impl(_)) {
                return None;
            }
            let semi = self.bump()?;
            (None, self.end_of(semi), false)
        } else {
            return None;
        };
        if !is_item {
            self.frames[frame].kind = FKind::DeclList;
        }
        let end_byte = end;
        self.pop_frame(frame, end_byte);
        // Generic implement observations only fire for function items.
        if is_item {
            match &ctx {
                ItemCtx::Impl(id) => {
                    let id = *id;
                    self.emit_param_implements(&params, true);
                    for (bound, qualifier) in &where_bounds {
                        let position = self.bound_position(bound);
                        self.emit_implement_bound(bound, qualifier.clone(), position);
                    }
                    let name_byte = self.byte_of(name_tok);
                    self.impls[id].fn_name_starts.push(name_byte);
                }
                _ => {
                    self.emit_param_implements(&params, true);
                    for (bound, qualifier) in &where_bounds {
                        let position = self.bound_position(bound);
                        self.emit_implement_bound(bound, qualifier.clone(), position);
                    }
                }
            }
        }
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Fn,
            start_tok,
            end,
            name_tok,
            body_start,
            None,
            impl_id,
            if is_item {
                "function_item"
            } else {
                "function_signature_item"
            },
        );
        Some(())
    }

    /// The parenthesized parameters of a function, a function pointer or `Fn(..)`; `anonymous`
    /// ones may be a type alone.
    fn parse_parameters(&mut self, anonymous: bool) -> Option<()> {
        self.expect_punct(b'(')?;
        if !self.peek_is_punct(b')') {
            loop {
                self.tick()?;
                let seg_first = self.peek()?;
                if self.is_punct(seg_first, b'.')
                    && self
                        .next_code(seg_first + 1)
                        .is_some_and(|n| self.is_punct(n, b'.'))
                    && self
                        .next_code(seg_first + 1)
                        .and_then(|n| self.next_code(n + 1))
                        .is_some_and(|n| self.is_punct(n, b'.'))
                {
                    self.bump()?;
                    self.bump()?;
                    self.bump()?;
                    break;
                }
                self.collect_attrs()?;
                let seg_first = self.peek()?;
                // Self parameter?
                if !self.try_parse_self_param() {
                    if anonymous && !self.segment_has_type_colon() {
                        self.parse_type()?;
                    } else {
                        let leaves = self.leaves.len();
                        let pattern = self.parse_pattern(None)?;
                        self.leaves.truncate(leaves);
                        if !self.peek_single_colon() {
                            return None;
                        }
                        self.bump()?;
                        let (tf, tl, shape) = self.parse_type()?;
                        if let Some(ident) = pattern.plain_ident {
                            self.bindings.push(RawBinding {
                                name: self.tok_text(ident).to_owned(),
                                typed: Some(TypedBinding {
                                    range: (tf, tl),
                                    shape,
                                    scope_frames: self.ancestors(),
                                }),
                                ctor_type: None,
                                range_type: None,
                                variant: false,
                                variant_path: None,
                                variant_index: 0,
                                variant_scrutinee: None,
                                call_text: None,
                                call_try: false,
                                position: self.byte_of(seg_first),
                                line: self.toks[seg_first].line,
                                vis: Vis::Generic {
                                    end: self.end_of(tl.saturating_sub(1)),
                                    local: false,
                                    ancestors: self.ancestors(),
                                },
                            });
                        }
                    }
                }
                if self.peek_is_punct(b',') {
                    self.bump()?;
                    if self.peek_is_punct(b')') {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        self.expect_punct(b')')?;
        Some(())
    }

    /// `self`, `&self`, `&'a mut self`, `mut self`, optionally `: Type`.
    /// Returns true when a self parameter was consumed.
    fn try_parse_self_param(&mut self) -> bool {
        let save = self.pos;
        if self.peek_is_punct(b'&') {
            self.bump();
            if self.peek_is_punct(b'\'') {
                self.bump();
                self.bump();
            }
            if self.peek_word("mut") {
                self.bump();
            }
        } else if self.peek_word("mut") {
            self.bump();
        }
        if self.peek_word("self") {
            let after = self.peek2();
            let ok = after.is_none_or(|at| {
                self.is_punct(at, b',') || self.is_punct(at, b')') || self.is_punct(at, b':')
            });
            if ok {
                self.bump();
                if self.peek_single_colon() {
                    self.bump();
                    if self.parse_type().is_none() {
                        self.pos = save;
                        return false;
                    }
                }
                return true;
            }
        }
        self.pos = save;
        false
    }

    fn parse_named_fields(&mut self) -> Option<(usize, usize)> {
        let open = self.expect_punct(b'{')?;
        loop {
            self.tick()?;
            let seg_first = self.peek()?;
            self.collect_attrs()?;
            if self.peek_is_punct(b'}') {
                break;
            }
            let _ = seg_first;
            if self.peek_word("pub") {
                self.bump()?;
                if self.peek_is_punct(b'(') {
                    self.consume_group()?;
                }
            }
            if self.peek_is_punct(b'}') {
                break;
            }
            let field_start = seg_first;
            let name_tok = self.bump()?;
            if self.toks[name_tok].kind != Tok::Word {
                return None;
            }
            self.expect_punct(b':')?;
            let (tf, tl, _) = self.parse_type()?;
            let text = self.tok_range_text(tf, tl);
            let type_name =
                crate::extract::engine::declared_type("x.rs", &text).unwrap_or_default();
            self.fields.push(RawField {
                name: self.tok_text(name_tok).to_owned(),
                type_name,
                position: self.byte_of(field_start),
            });
            if self.peek_is_punct(b',') {
                self.bump()?;
                continue;
            }
            if self.peek_is_punct(b'}') {
                break;
            }
            return None;
        }
        let close = self.expect_punct(b'}')?;
        Some((open, close))
    }

    fn parse_struct_item(&mut self, start_tok: usize) -> Option<()> {
        let kw_tok = self.bump()?;
        let is_union = self.is_word(kw_tok, "union");
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let declared_name = self.tok_text(name_tok).to_owned();
        self.record_declared(&declared_name);
        let params = self.parse_generic_params()?;
        self.emit_param_implements(&params, true);
        self.parse_bounding_where()?;
        let (body_start, end) = if self.peek_is_punct(b';') {
            let semi = self.bump()?;
            (None, self.end_of(semi))
        } else if self.peek_is_punct(b'(') {
            let open = self.bump()?;
            if !self.peek_is_punct(b')') {
                let mut index = 0usize;
                loop {
                    self.collect_attrs()?;
                    if self.peek_word("pub") {
                        self.bump()?;
                        if self.peek_is_punct(b'(') {
                            self.consume_group()?;
                        }
                    }
                    let (from, to, _) = self.parse_type()?;
                    let text = self.tok_range_text(from, to);
                    self.fields.push(RawField {
                        name: index.to_string(),
                        type_name: crate::extract::engine::declared_type("x.rs", &text)
                            .unwrap_or_default(),
                        position: self.byte_of(from),
                    });
                    index += 1;
                    if self.peek_is_punct(b',') {
                        self.bump()?;
                        if self.peek_is_punct(b')') {
                            break;
                        }
                        continue;
                    }
                    break;
                }
            }
            self.expect_punct(b')')?;
            self.parse_bounding_where()?;
            let semi = self.expect_punct(b';')?;
            (Some(self.byte_of(open)), self.end_of(semi))
        } else if self.peek_is_punct(b'{') {
            let (open, close) = self.parse_named_fields()?;
            (Some(self.byte_of(open)), self.end_of(close))
        } else {
            return None;
        };
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Struct,
            start_tok,
            end,
            name_tok,
            body_start,
            None,
            None,
            if is_union {
                "union_item"
            } else {
                "struct_item"
            },
        );
        Some(())
    }

    fn parse_enum_item(&mut self, start_tok: usize) -> Option<()> {
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let declared_name = self.tok_text(name_tok).to_owned();
        self.record_declared(&declared_name);
        let params = self.parse_generic_params()?;
        self.emit_param_implements(&params, true);
        self.parse_bounding_where()?;
        let open = self.expect_punct(b'{')?;
        let body_start = self.byte_of(open);
        loop {
            self.tick()?;
            self.collect_attrs()?;
            if self.peek_is_punct(b'}') {
                break;
            }
            let variant_tok = self.bump()?;
            if self.toks[variant_tok].kind != Tok::Word {
                return None;
            }
            let variant_name = self.tok_text(variant_tok).to_owned();
            if self.peek_is_punct(b'(') {
                self.bump()?;
                let mut index = 0u32;
                if !self.peek_is_punct(b')') {
                    loop {
                        self.collect_attrs()?;
                        let (tf, tl, _) = self.parse_type()?;
                        let text = self.tok_range_text(tf, tl);
                        self.variants.push(RawVariant {
                            variant: variant_name.clone(),
                            type_name: crate::extract::engine::declared_type("x.rs", &text)
                                .unwrap_or_default(),
                            position: self.byte_of(tf),
                            index,
                        });
                        index += 1;
                        if self.peek_is_punct(b',') {
                            self.bump()?;
                            if self.peek_is_punct(b')') {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
                self.expect_punct(b')')?;
            } else if self.peek_is_punct(b'{') {
                self.parse_named_fields()?;
            }
            if self.peek_is_punct(b'=') {
                self.bump()?;
                self.parse_expr(0, false)?;
            }
            let variant_end = self
                .peek()
                .and_then(|next| self.prev_code(next))
                .map_or_else(|| self.end_of(variant_tok), |last| self.end_of(last));
            self.push_def(
                variant_name,
                SymKind::Const,
                variant_tok,
                variant_end,
                variant_tok,
                None,
                None,
                None,
                "enum_variant",
            );
            if self.peek_is_punct(b',') {
                self.bump()?;
                continue;
            }
            if self.peek_is_punct(b'}') {
                break;
            }
            return None;
        }
        let close = self.expect_punct(b'}')?;
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Enum,
            start_tok,
            self.end_of(close),
            name_tok,
            Some(body_start),
            None,
            None,
            "enum_item",
        );
        Some(())
    }

    fn parse_trait_item(&mut self, start_tok: usize) -> Option<()> {
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let trait_name = self.tok_text(name_tok).to_owned();
        self.record_declared(&trait_name);
        let params = self.parse_generic_params()?;
        self.emit_param_implements(&params, true);
        if self.peek_single_colon() {
            self.bump()?;
            let bounds = self.parse_bounds()?;
            for bound in &bounds {
                self.emit_inherit_bound(bound);
            }
        }
        self.parse_bounding_where()?;
        let open = self.expect_punct(b'{')?;
        let body_start = self.byte_of(open);
        let frame = self.push_frame(FKind::DeclList, body_start);
        let close = self.parse_decl_list(ItemCtx::Trait(trait_name.clone()), true)?;
        self.expect_punct(b'}')?;
        self.pop_frame(frame, self.end_of(close));
        self.push_def(
            trait_name,
            SymKind::Trait,
            start_tok,
            self.end_of(close),
            name_tok,
            Some(body_start),
            None,
            None,
            "trait_item",
        );
        Some(())
    }

    fn parse_type_item(&mut self, ctx: ItemCtx, start_tok: usize) -> Option<()> {
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let declared_name = self.tok_text(name_tok).to_owned();
        self.record_declared(&declared_name);
        let params = self.parse_generic_params()?;
        self.emit_param_implements(&params, false);
        let mut has_bounds = false;
        if self.peek_single_colon() {
            has_bounds = true;
            self.bump()?;
            self.parse_bounds()?;
        }
        self.parse_where(WhereSink::Discard)?;
        let mut has_default = false;
        if self.peek_is_punct(b'=') {
            has_default = true;
            self.bump()?;
            self.parse_type()?;
            self.parse_where(WhereSink::Discard)?;
        }
        let semi = self.expect_punct(b';')?;
        if has_bounds && has_default {
            return None;
        }
        if !has_default && !matches!(ctx, ItemCtx::Trait(_)) {
            return Some(());
        }
        let owner = match &ctx {
            ItemCtx::Impl(id) => {
                let record = &self.impls[*id];
                if record.target.trim().is_empty() {
                    Some(
                        record
                            .trait_name
                            .clone()
                            .unwrap_or_else(|| "impl".to_owned()),
                    )
                } else {
                    Some(record.target.clone())
                }
            }
            ItemCtx::Trait(name) => Some(name.clone()),
            _ => None,
        };
        let impl_id = match &ctx {
            ItemCtx::Impl(id) => Some(*id),
            _ => None,
        };
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Alias,
            start_tok,
            self.end_of(semi),
            name_tok,
            None,
            owner,
            impl_id,
            if has_default {
                "type_item"
            } else {
                "associated_type"
            },
        );
        Some(())
    }

    fn parse_const_item(&mut self, ctx: ItemCtx, start_tok: usize) -> Option<()> {
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        self.expect_punct(b':')?;
        self.parse_type()?;
        if self.peek_is_punct(b'=') {
            self.bump()?;
            self.parse_expr(0, false)?;
        }
        let semi = self.expect_punct(b';')?;
        let impl_id = match &ctx {
            ItemCtx::Impl(id) => Some(*id),
            _ => None,
        };
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Const,
            start_tok,
            self.end_of(semi),
            name_tok,
            None,
            None,
            impl_id,
            "const_item",
        );
        Some(())
    }

    fn parse_static_item(&mut self, ctx: ItemCtx, start_tok: usize) -> Option<()> {
        self.bump()?;
        if self.peek_word("mut") {
            self.bump()?;
        }
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        self.expect_punct(b':')?;
        self.parse_type()?;
        if self.peek_is_punct(b'=') {
            self.bump()?;
            self.parse_expr(0, false)?;
        }
        let semi = self.expect_punct(b';')?;
        let impl_id = match &ctx {
            ItemCtx::Impl(id) => Some(*id),
            _ => None,
        };
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Var,
            start_tok,
            self.end_of(semi),
            name_tok,
            None,
            None,
            impl_id,
            "static_item",
        );
        Some(())
    }

    fn parse_use_item(&mut self, reexport: bool, start_tok: usize) -> Option<()> {
        self.bump()?;
        let first = self.peek()?;
        let (mut parens, mut brackets, mut braces) = (0i32, 0i32, 0i32);
        loop {
            self.tick()?;
            let at = self.peek()?;
            if parens == 0 && brackets == 0 && braces == 0 && self.is_punct(at, b';') {
                break;
            }
            if self.toks[at].kind == Tok::Punct {
                match self.src[self.toks[at].start as usize] {
                    b'(' => parens += 1,
                    b')' => parens -= 1,
                    b'[' => brackets += 1,
                    b']' => brackets -= 1,
                    b'{' => braces += 1,
                    b'}' => braces -= 1,
                    _ => {}
                }
            }
            self.bump()?;
        }
        let semi = self.peek()?;
        // Validate the use-tree shape: the token soup between `use` and `;`
        // must be a path tree (segments, `::`, groups, commas, globs, aliases).
        {
            let mut state = 0u32;
            let mut at = first;
            while at < semi {
                if self.is_comment(at) {
                    at += 1;
                    continue;
                }
                if self.toks[at].kind == Tok::Word {
                    state = match state {
                        0 | 5 | 6 | 4 | 7 => 1,
                        1 if self.tok_text(at) == "as" => 7,
                        _ => return None,
                    };
                } else if self.is_punct(at, b':') {
                    state = match state {
                        0 | 1 | 5 | 6 => 3,
                        3 => 4,
                        _ => return None,
                    };
                } else if self.is_punct(at, b'{') {
                    if !matches!(state, 0 | 4 | 5 | 6) {
                        return None;
                    }
                    state = 5;
                } else if self.is_punct(at, b'}') {
                    state = match state {
                        1 | 5 | 6 | 8 => 8,
                        _ => return None,
                    };
                } else if self.is_punct(at, b',') {
                    state = match state {
                        1 | 8 => 6,
                        _ => return None,
                    };
                } else if self.is_punct(at, b'*') {
                    if !matches!(state, 0 | 4 | 5 | 6) {
                        return None;
                    }
                    state = 1;
                } else {
                    return None;
                }
                at += 1;
            }
            if state != 1 && state != 8 {
                return None;
            }
        }
        let tree = self.tok_range_text(first, semi);
        self.record_use(&tree);
        self.bump()?;
        self.imports.push(RawImport {
            line: self.toks[start_tok].line,
            tree: Some(tree),
            path: None,
            alias: None,
            reexport,
        });
        Some(())
    }

    fn parse_extern_crate(&mut self, reexport: bool, start_tok: usize) -> Option<()> {
        self.bump()?;
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let mut alias = None;
        if self.peek_word("as") {
            self.bump()?;
            let alias_tok = self.bump()?;
            if self.toks[alias_tok].kind != Tok::Word {
                return None;
            }
            alias = Some(self.tok_text(alias_tok).to_owned());
        }
        let declared_name = alias
            .clone()
            .unwrap_or_else(|| self.tok_text(name_tok).to_owned());
        self.record_declared(&declared_name);
        self.expect_punct(b';')?;
        self.imports.push(RawImport {
            line: self.toks[start_tok].line,
            tree: None,
            path: Some(self.tok_text(name_tok).to_owned()),
            alias,
            reexport,
        });
        Some(())
    }

    fn parse_extern_block(&mut self) -> Option<()> {
        self.bump()?;
        if matches!(self.peek(), Some(at) if matches!(self.toks[at].kind, Tok::Str | Tok::RawStr)) {
            self.bump()?;
        }
        let open = self.expect_punct(b'{')?;
        let frame = self.push_frame(FKind::DeclList, self.byte_of(open));
        let close = self.parse_decl_list(ItemCtx::Extern, true)?;
        self.expect_punct(b'}')?;
        self.pop_frame(frame, self.end_of(close));
        Some(())
    }

    fn parse_macro_rules(&mut self, start_tok: usize) -> Option<()> {
        self.bump()?;
        self.expect_punct(b'!')?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let (open, mut close, delim) = self.consume_group()?;
        self.macro_rule_facts(open + 1, close)?;
        if delim != b'{' {
            close = self.expect_punct(b';')?;
        }
        self.push_def(
            self.tok_text(name_tok).to_owned(),
            SymKind::Macro,
            start_tok,
            self.end_of(close),
            name_tok,
            None,
            None,
            None,
            "macro_definition",
        );
        Some(())
    }

    fn parse_impl_item(&mut self, start_tok: usize) -> Option<()> {
        self.bump()?;
        let params = self.parse_generic_params()?;
        // `impl !Send for Handle`, unlike `impl ! {}`
        if self.peek_is_punct(b'!')
            && self
                .peek2()
                .is_some_and(|next| !self.is_punct(next, b'{') && !self.is_word(next, "for"))
        {
            self.bump()?;
        }
        let (first_first, first_last, _) = self.parse_type()?;
        let (trait_range, type_range) = if self.peek_word("for") {
            self.bump()?;
            let (f, l, _) = self.parse_type()?;
            (Some((first_first, first_last)), (f, l))
        } else {
            (None, (first_first, first_last))
        };
        let mut where_bounds: Vec<(BoundInfo, Option<String>)> = Vec::new();
        self.parse_where(WhereSink::Collect(&mut where_bounds))?;
        let open = self.expect_punct(b'{')?;
        let written = self.tok_range_text(type_range.0, type_range.1);
        let target = crate::extract::engine::impl_owner(&written);
        let block = crate::extract::engine::impl_target(&written);
        let trait_name =
            trait_range.map(|(f, l)| crate::extract::engine::type_name(&self.tok_range_text(f, l)));
        let impl_id = self.impls.len();
        let mut pending_bounds: Vec<(BoundInfo, Option<String>)> = Vec::new();
        for param in &params {
            for bound in &param.bounds {
                pending_bounds.push((bound.clone(), Some(param.name.clone())));
            }
        }
        pending_bounds.extend(where_bounds);
        let pending_names: Vec<usize> = params.iter().map(|param| param.name_tok).collect();
        self.impls.push(ImplRec {
            start: self.byte_of(start_tok),
            end: 0,
            target,
            block,
            trait_name,
            fn_name_starts: Vec::new(),
            pending_bounds,
            pending_names,
            pending_obs: 0..0,
        });
        // Emit deferred observations now (positions resolved at body end).
        let last = self.impls.len() - 1;
        let first_pending = self.refs.len();
        for &name_tok in &self.impls[last].pending_names.clone() {
            self.emit_ref(RawRefObs {
                kind: RefKind::Implement,
                name: self.tok_text(name_tok).into(),
                qualifier: None,
                key: (name_tok as u32, 0),
                position: 0,
                line: self.toks[name_tok].line,
                arity: 0,
                identity: None,
            });
        }
        for (bound, qualifier) in self.impls[last].pending_bounds.clone() {
            self.emit_implement_bound(&bound, qualifier, 0);
        }
        // `?Sized` emits nothing.
        self.impls[last].pending_obs = first_pending..self.refs.len();
        let frame = self.push_frame(FKind::DeclList, self.byte_of(open));
        self.impl_stack.push(impl_id);
        let decl_result = self.parse_decl_list(ItemCtx::Impl(impl_id), true);
        self.impl_stack.pop();
        let close = decl_result?;
        self.expect_punct(b'}')?;
        self.pop_frame(frame, self.end_of(close));
        self.impls[impl_id].end = self.end_of(close);
        // Resolve deferred generic-scope positions.
        let starts = self.impls[impl_id].fn_name_starts.clone();
        if starts.is_empty() {
            self.refs.drain(self.impls[impl_id].pending_obs.clone());
        } else if let Some((&scope, others)) = starts.split_last() {
            // Every function of the block sees its bounds.
            for obs_index in self.impls[impl_id].pending_obs.clone() {
                let Some(obs) = self.refs.get_mut(obs_index) else {
                    continue;
                };
                obs.position = scope;
                let shared = obs.clone();
                for (ordinal, &position) in (2..).zip(others) {
                    let mut other = shared.clone();
                    other.position = position;
                    other.key.1 = ordinal;
                    self.refs.push(other);
                }
            }
        }
        Some(())
    }

    fn parse_mod_item(&mut self, attrs: Vec<AttrRec>, start_tok: usize) -> Option<()> {
        self.bump()?;
        let name_tok = self.bump()?;
        if self.toks[name_tok].kind != Tok::Word {
            return None;
        }
        let name_text = self.tok_text(name_tok).to_owned();
        self.record_declared(&name_text);
        // #[path = "..."] attributes directly before this mod.
        let mut path_values: Vec<(usize, Option<String>)> = Vec::new();
        for attr in &attrs {
            if let Some(value) = path_attribute_value(&attr.text) {
                path_values.push((attr.first_tok, rust_string_literal(&value)));
            }
        }
        let single_path = if path_values.len() == 1 {
            path_values[0].1.clone()
        } else {
            None
        };
        let has_body = self.peek_is_punct(b'{');
        if !has_body {
            let semi = self.expect_punct(b';')?;
            if path_values.len() == 1
                && let Some(decoded) = &path_values[0].1
            {
                // Module path context from inline ancestors.
                let mut module_path = String::new();
                for (ancestor, _) in &self.inline_mods {
                    append_module_path(&mut module_path, ancestor);
                }
                append_module_path(&mut module_path, &name_text);
                let mut inline_path = String::new();
                for (ancestor, ancestor_path) in &self.inline_mods {
                    let component = match ancestor_path {
                        Some(value) => value.clone(),
                        None => ancestor.strip_prefix("r#").unwrap_or(ancestor).to_owned(),
                    };
                    append_path_expression(&mut inline_path, &component);
                }
                let qualifier = crate::domain::facts::rust_module_path_ref_qualifier(
                    &module_path,
                    &inline_path,
                );
                self.emit_ref(RawRefObs {
                    kind: RefKind::Path,
                    name: decoded.as_str().into(),
                    qualifier: Some(qualifier.into()),
                    key: (path_values[0].0 as u32, 0),
                    position: self.byte_of(start_tok),
                    line: self.toks[path_values[0].0].line,
                    arity: crate::domain::facts::NO_ARITY,
                    identity: None,
                });
            }
            self.push_def(
                name_text,
                SymKind::Mod,
                start_tok,
                self.end_of(semi),
                name_tok,
                None,
                None,
                None,
                "mod_item",
            );
            return Some(());
        }
        let open = self.expect_punct(b'{')?;
        let body_start = self.byte_of(open);
        self.inline_mods.push((name_text.clone(), single_path));
        let frame = self.push_frame(FKind::DeclList, body_start);
        self.frames[frame].is_mod_body = true;
        let close = self.parse_decl_list(ItemCtx::Top, true)?;
        self.expect_punct(b'}')?;
        self.pop_frame(frame, self.end_of(close));
        self.inline_mods.pop();
        self.push_def(
            name_text,
            SymKind::Mod,
            start_tok,
            self.end_of(close),
            name_tok,
            Some(body_start),
            None,
            None,
            "mod_item",
        );
        Some(())
    }
}

fn append_module_path(path: &mut String, name: &str) {
    if !path.is_empty() {
        path.push_str("::");
    }
    path.push_str(name);
}

fn append_path_expression(path: &mut String, component: &str) {
    if component.starts_with('/') {
        *path = component.to_owned();
        return;
    }
    if component.is_empty() {
        return;
    }
    if !path.is_empty() && !path.ends_with('/') {
        path.push('/');
    }
    path.push_str(component);
}

/// The string token text of `#[path = "..."]`, when the attribute is exactly
/// the `path` attribute with a value.
fn path_attribute_value(attr_text: &str) -> Option<String> {
    let inner = attr_text.strip_prefix("#[")?.strip_suffix(']')?;
    let inner = inner.trim();
    let rest = inner.strip_prefix("path")?;
    let rest = rest.trim_start();
    let value = rest.strip_prefix('=')?.trim();
    // The whole remainder must be one quoted literal (value field of the
    // engine pattern); callers decode it.
    if value.starts_with('"') || value.starts_with("r\"") || value.starts_with("r#") {
        Some(value.to_owned())
    } else {
        None
    }
}

/// Skim entry point mirroring the other fast extractors: `Some` only for
/// files the parser understands completely; `capture_identities` always
/// bails (the engine signature identities need the tree).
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
    if !matches!(hooks.expand_import, ImportExpansion::Text(_)) {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    if source.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return None;
    }
    let mut parser = Parser::new(source, hooks)?;
    if source.starts_with(b"#!") && !text[2..].trim_start().starts_with('[') {
        let line = parser.line_starts.get(1).copied().unwrap_or(u32::MAX);
        parser.pos = parser.toks.partition_point(|token| token.start < line);
    }
    let file_frame = parser.push_frame(FKind::File, 0);
    parser.parse_decl_list(ItemCtx::Top, false)?;
    let len = u32::try_from(source.len()).unwrap_or(u32::MAX);
    parser.frames[file_frame].end = len;
    parser.pop_frame(file_frame, len);
    let literals: Vec<(usize, &str)> = if capture_sql {
        parser
            .toks
            .iter()
            .filter(|token| matches!(token.kind, Tok::Str | Tok::RawStr))
            .filter_map(|token| {
                let raw = text.get(token.start as usize..token.end as usize)?;
                let open = raw.find('"')?;
                let close = raw.rfind('"')?;
                if close <= open {
                    return None;
                }
                let inner_start = token.start as usize + open + 1;
                let inner_end = token.start as usize + close;
                text.get(inner_start..inner_end)
                    .map(|inner| (inner_start, inner))
            })
            .collect()
    } else {
        Vec::new()
    };
    parser.push_generated_functions();
    let mut parsed = parser.assemble(path)?;
    let tokens = std::mem::take(&mut parser.toks);
    crate::extract::rust_values::add(text, tokens.into_iter(), &mut parsed);
    if capture_sql {
        crate::extract::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

/// References and closure parameters in macro tokens, for sources only the grammar reads.
#[derive(Default)]
pub struct MacroFacts {
    pub references: Vec<MacroReference>,
    pub parameters: Vec<MacroParameter>,
}

pub struct MacroReference {
    pub kind: RefKind,
    pub name: String,
    pub qualifier: Option<String>,
    /// Namespace: `rust:macro` or `rust:item`.
    pub identity: Option<String>,
    pub byte: u32,
    pub line: u32,
}

/// A closure parameter with a written type.
pub struct MacroParameter {
    pub name: String,
    pub declared: String,
    pub byte: u32,
    pub line: u32,
    pub visibility: Range<u32>,
}

/// Functions declared by the macro invocations whose argument groups open at the given bytes.
pub fn generated_functions(
    source: &[u8],
    hooks: &Hooks,
    groups: &[usize],
) -> Vec<GeneratedFunction> {
    let Some(parser) = Parser::new(source, hooks) else {
        return Vec::new();
    };
    let opens: Vec<usize> = groups
        .iter()
        .map(|&start| {
            parser
                .toks
                .partition_point(|token| (token.start as usize) < start)
        })
        .filter(|&open| open < parser.toks.len())
        .collect();
    parser.generated_functions(&opens)
}

/// Facts of the token groups that open at the given bytes. A group stops at a shape the reader
/// does not know.
pub fn macro_facts(source: &[u8], hooks: &Hooks, groups: &[usize]) -> MacroFacts {
    let Some(mut parser) = Parser::new(source, hooks) else {
        return MacroFacts::default();
    };
    for &start in groups {
        let open = parser
            .toks
            .partition_point(|token| (token.start as usize) < start);
        if open < parser.toks.len()
            && let Some(close) = parser.group_close(open, parser.toks.len())
        {
            let _stopped = parser.macro_facts(open + 1, close);
        }
    }
    let references = parser.refs.into_iter().map(|found| MacroReference {
        kind: found.kind,
        name: found.name.to_string(),
        qualifier: found.qualifier.map(|it| it.to_string()),
        identity: found.identity,
        byte: found.position,
        line: found.line,
    });
    let parameters = parser.bindings.into_iter().filter_map(|found| {
        let Vis::ForBody { body_start, end } = found.vis else {
            return None;
        };
        Some(MacroParameter {
            name: found.name,
            declared: found.ctor_type?,
            byte: found.position,
            line: found.line,
            visibility: body_start..end,
        })
    });
    MacroFacts {
        references: references.collect(),
        parameters: parameters.collect(),
    }
}

fn reference_priority(kind: Option<RefKind>) -> u8 {
    match kind {
        None => 0,
        Some(RefKind::Value) => 0,
        Some(RefKind::Type) => 1,
        Some(RefKind::Call) => 2,
        Some(RefKind::Implement | RefKind::Inherit) => 3,
        Some(_) => 4,
    }
}

struct AssembledRef {
    reference: Ref,
    identity: Option<String>,
    position: u32,
}

impl<'a> Parser<'a> {
    fn scope_of(
        &self,
        position: u32,
        ranges: &[(u32, u32)],
        symbols: &[crate::domain::facts::Symbol],
    ) -> Option<u32> {
        let after = ranges.partition_point(|&(start, _)| start <= position);
        let mut candidate = after.checked_sub(1)?;
        loop {
            if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                return u32::try_from(candidate).ok();
            }
            candidate = symbols[candidate].parent? as usize;
        }
    }

    fn shadowed(&self, scope_frames: &[usize], name: &str) -> bool {
        for &frame_index in scope_frames.iter().rev() {
            let frame = &self.frames[frame_index];
            if !matches!(frame.kind, FKind::File | FKind::DeclList | FKind::Block) {
                continue;
            }
            for used in &frame.uses {
                let standard_root = match used.as_str() {
                    "std::vec::Vec" => Some("std"),
                    "alloc::vec::Vec" => Some("alloc"),
                    _ => None,
                };
                if standard_root == Some(name) {
                    continue;
                }
                if name == "Vec"
                    && standard_root.is_some()
                    && !self.shadowed(scope_frames, standard_root.unwrap_or_default())
                {
                    continue;
                }
                if used.contains('*')
                    || used
                        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                        .any(|word| word == name)
                {
                    return true;
                }
            }
            if frame
                .declared
                .iter()
                .any(|declared| declared.trim_start_matches("r#") == name)
            {
                return true;
            }
            if frame.kind == FKind::DeclList && frame.is_mod_body {
                break;
            }
        }
        false
    }

    fn element_of(&self, typed: &TypedBinding) -> Option<(usize, usize)> {
        fn element_of_shape(
            parser: &Parser<'_>,
            typed: &TypedBinding,
            shape: &TypeShape,
        ) -> Option<(usize, usize)> {
            match shape {
                TypeShape::Ref(inner) => element_of_shape(parser, typed, inner),
                TypeShape::Array(elem) => *elem,
                TypeShape::Generic { head, first_arg } => {
                    let head_text = parser.tok_range_text(head.0, head.1);
                    let ok = match head_text.as_str() {
                        "std::vec::Vec" => !parser.shadowed(&typed.scope_frames, "std"),
                        "alloc::vec::Vec" => !parser.shadowed(&typed.scope_frames, "alloc"),
                        "Vec" => !parser.shadowed(&typed.scope_frames, "Vec"),
                        _ => false,
                    };
                    ok.then_some(*first_arg).flatten()
                }
                TypeShape::Other => None,
            }
        }
        element_of_shape(self, typed, &typed.shape)
    }

    fn typed_type_name(&self, typed: &TypedBinding) -> String {
        match self.element_of(typed) {
            Some((first, last)) => {
                let text = self.tok_range_text(first, last);
                match crate::extract::engine::declared_type("x.rs", &text) {
                    Some(element) if !element.starts_with("elements:") => {
                        format!("elements:{element}")
                    }
                    _ => PATTERN_BINDING.to_owned(),
                }
            }
            None => {
                let text = self.tok_range_text(typed.range.0, typed.range.1);
                crate::extract::engine::declared_type("x.rs", &text)
                    .unwrap_or_else(|| PATTERN_BINDING.to_owned())
            }
        }
    }

    fn generic_visibility(&self, end: u32, local: bool, ancestors: &[usize]) -> Option<Range<u32>> {
        for &frame_index in ancestors.iter().rev() {
            let frame = &self.frames[frame_index];
            let is_function = matches!(frame.kind, FKind::FnItem | FKind::Closure);
            let is_block = local && frame.kind == FKind::Block;
            if is_function || is_block {
                return (end < frame.end).then_some(end..frame.end);
            }
        }
        None
    }

    fn pattern_visibility(&self, name_end: u32, ancestors: &[usize]) -> Option<Range<u32>> {
        let range = |start: u32, limit: u32| (start < limit).then_some(start..limit);
        let mut scrutinee_end: Option<u32> = None;
        for &frame_index in ancestors.iter().rev() {
            let frame = &self.frames[frame_index];
            let limit = match frame.kind {
                FKind::MatchArm => return range(name_end, frame.end),
                FKind::ForExpr if scrutinee_end.is_none() => {
                    return range(frame.body_start, frame.end);
                }
                FKind::Closure if scrutinee_end.is_none() => return range(name_end, frame.end),
                FKind::LetCond | FKind::LetDecl => {
                    scrutinee_end.get_or_insert(frame.end);
                    None
                }
                FKind::IfExpr | FKind::WhileExpr => Some(frame.limit_end),
                FKind::Block if scrutinee_end.is_some() => Some(frame.end),
                _ => None,
            };
            if let (Some(limit_end), Some(start)) = (limit, scrutinee_end) {
                return range(start, limit_end);
            }
        }
        None
    }

    fn assemble(&mut self, path: &str) -> Option<Parsed> {
        use crate::domain::facts::Symbol;
        // Fold reference observations by name-node key with priority.
        let mut folded: HashMap<(u32, u32), RawRef> = HashMap::default();
        for obs in std::mem::take(&mut self.refs) {
            let entry = folded.entry(obs.key).or_insert_with(|| RawRef {
                kind: None,
                name: Default::default(),
                qualifier: None,
                position: 0,
                line: 0,
                arity: 0,
                identity: None,
            });
            if reference_priority(Some(obs.kind)) < reference_priority(entry.kind) {
                continue;
            }
            entry.kind = Some(obs.kind);
            entry.arity = obs.arity;
            entry.name = obs.name;
            entry.identity = obs.identity;
            entry.position = obs.position;
            entry.line = obs.line;
            if obs.qualifier.is_some() {
                entry.qualifier = obs.qualifier;
            }
        }
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by_key(|def| (def.start as usize, usize::MAX - def.end as usize));
        let ranges: Vec<(u32, u32)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let def_name_toks: HashSet<u32> = defs.iter().map(|def| def.name_tok).collect();
        let context = FileContext {
            path,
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
            let parent_is_fn =
                parent.is_some_and(|p| matches!(symbols[p].kind(), SymKind::Fn | SymKind::Method));
            let parent_is_type = parent.is_some_and(|p| symbols[p].kind().is_type());
            let enclosing_impl = def.impl_id.and_then(|id| {
                let record = &self.impls[id];
                // An item inside a method belongs to that method, not to the type.
                (record.start <= def.start
                    && def.start < record.end
                    && parent.is_none_or(|p| ranges[p].0 < record.start))
                .then_some(id)
            });
            let mut kind = def.kind;
            if kind == SymKind::Fn && (enclosing_impl.is_some() || parent_is_type) && !parent_is_fn
            {
                kind = SymKind::Method;
            }
            let owner = if let Some(owner) = &def.owner {
                Name::from(owner.clone())
            } else if let Some(id) = enclosing_impl {
                Name::from(self.impls[id].target.clone())
            } else if kind == SymKind::Method && parent_is_type {
                match parent {
                    Some(p) => symbols[p].name,
                    None => Name::default(),
                }
            } else {
                Name::default()
            };
            let decorations = match &def.generated {
                Some(function) => function.attributes.clone(),
                None => self.decorations(def.start_tok),
            };
            let parent_flag = parent.map(|p| (symbols[p].kind(), symbols[p].exported));
            let in_trait_impl =
                enclosing_impl.is_some_and(|id| self.impls[id].trait_name.is_some());
            let definition = Definition {
                node_kind: def.node_kind,
                kind,
                name: &def.name,
                text: match &def.generated {
                    Some(function) => &function.signature,
                    None => self.text_of(def.start, def.end),
                },
                decorations: &decorations,
                test_declaration: false,
                inherited: parent.map_or(0, |p| symbols[p].flags & crate::domain::facts::FLAG_TEST),
                parent: parent_flag,
                in_trait_impl,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let inherited = definition.inherited;
            let flags = (self.hooks.flags)(&definition, &context)
                | inherited
                | if def.generated.is_some() {
                    0
                } else {
                    self.platform_cfg_flags(def.start_tok)
                };
            let signature = {
                let prefix = (self.hooks.signature_prefix)(kind, definition.text);
                let upto = match def.body_start {
                    Some(body) => body,
                    None => {
                        let written = self.text_of(def.start, def.end);
                        let cut = crate::extract::engine::rust_header(written).len();
                        def.start + u32::try_from(cut).unwrap_or(0)
                    }
                };
                let raw = match &def.generated {
                    Some(function) => function.signature.clone(),
                    None => normalize_space(self.text_of(def.start, upto)),
                };
                let tidied = crate::extract::engine::tidy_rust_brackets(&raw);
                let mut signature = tidied
                    .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                    .trim_end_matches(" =")
                    .to_owned();
                signature = format!("{prefix}{signature}");
                clip(
                    &crate::extract::engine::compact_parameters(&signature, &def.name, 160),
                    160,
                )
            };
            let doc = match def.generated {
                Some(_) => String::new(),
                None => self.doc_comment(def.start_tok),
            };
            let end_byte = if def.end > def.start {
                def.end - 1
            } else {
                def.end
            };
            symbols.push(Symbol {
                kind: Some(kind),
                name: Name::from(def.name.clone()),
                parent: parent.map(|p| p as u32),
                owner,
                line: def.line,
                end_line: self.line_of_byte(end_byte),
                signature: Name::from(signature.as_str()),
                doc: doc.into_boxed_str(),
                terms: "".into(),
                exported,
                flags,
            });
            source_identities.push(SourceIdentity {
                kind: SourceIdentityKind::Symbol,
                index: u32::try_from(index).unwrap_or(u32::MAX),
                identity: if def.node_kind == "macro_definition" {
                    "rust:macro".to_owned()
                } else {
                    "rust:item".to_owned()
                },
            });
            stack.push(index);
        }
        let local_functions: HashSet<(Name, bool)> = symbols
            .iter()
            .filter(|symbol| matches!(symbol.kind(), SymKind::Fn | SymKind::Macro))
            .map(|symbol| (symbol.name, symbol.kind() == SymKind::Macro))
            .collect();
        // `use crate::Result` and `type Result<T> = ..` rebind a prelude type for the file.
        let rebound_types: HashSet<&str> = {
            let trees = self.imports.iter().filter_map(|raw| raw.tree.as_deref());
            let declared = symbols
                .iter()
                .filter(|symbol| symbol.kind().is_type() && symbol.owner.is_empty())
                .map(|symbol| symbol.name.as_str());
            trees
                .flat_map(crate::extract::lang::rust::rebound_builtins)
                .chain(declared)
                .collect()
        };
        let mut assembled: Vec<AssembledRef> = Vec::new();
        for ((tok, tag), raw) in folded {
            if tag == 0 && def_name_toks.contains(&tok) {
                continue;
            }
            let Some(kind) = raw.kind else {
                continue;
            };
            // `char('+')`: a type of the language is never called.
            let is_builtin = raw.qualifier.is_none()
                && (self.hooks.builtin)(&raw.name)
                && !(kind == RefKind::Call && is_primitive(&raw.name));
            let is_macro_identity = raw.identity.as_deref() == Some("rust:macro");
            let is_local = local_functions.contains(&(raw.name, is_macro_identity));
            let rebound = matches!(kind, RefKind::Type | RefKind::Value)
                && rebound_types.contains(raw.name.as_str());
            if is_builtin && !is_local && !rebound {
                continue;
            }
            let scope = self.scope_of(raw.position, &ranges, &symbols);
            assembled.push(AssembledRef {
                reference: Ref {
                    kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope,
                    line: raw.line,
                    byte: raw.position,
                    arity: raw.arity,
                },
                identity: raw.identity,
                position: raw.position,
            });
        }
        for record in &self.impls {
            if let Some(trait_name) = &record.trait_name {
                assembled.push(AssembledRef {
                    reference: Ref {
                        kind: RefKind::Implement,
                        name: Name::from(trait_name.clone()),
                        qualifier: Some(Name::from(record.block.clone())),
                        scope: None,
                        line: self.line_of_byte(record.start),
                        byte: record.start,
                        arity: crate::domain::facts::NO_ARITY,
                    },
                    identity: None,
                    position: record.start,
                });
            }
        }
        assembled.sort_by(|a, b| {
            (a.reference.line, &a.reference.name)
                .cmp(&(b.reference.line, &b.reference.name))
                .then_with(|| a.reference.kind.cmp(&b.reference.kind))
                .then_with(|| a.reference.qualifier.cmp(&b.reference.qualifier))
                .then_with(|| a.reference.scope.cmp(&b.reference.scope))
                .then_with(|| a.position.cmp(&b.position))
        });
        // A later value can outlive a shadowing match arm or block.
        let mut refs = Vec::with_capacity(assembled.len());
        for item in assembled {
            let index = u32::try_from(refs.len()).unwrap_or(u32::MAX);
            if let Some(identity) = item.identity {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Reference,
                    index,
                    identity,
                });
            }
            refs.push(item.reference);
        }
        source_identities.sort_by_key(|entry| (entry.kind, entry.index));
        // Imports.
        let mut imports: Vec<Import> = Vec::new();
        let expand = match &self.hooks.expand_import {
            ImportExpansion::Text(expand) => *expand,
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            ImportExpansion::Tree(_) => return None,
        };
        for raw in std::mem::take(&mut self.imports) {
            match (raw.tree, raw.path) {
                (Some(tree), _) => imports.extend(expand(&tree, raw.line, raw.reexport)),
                (None, Some(spec)) => imports.push(Import {
                    spec: Name::from(spec),
                    alias: raw.alias.map(Name::from),
                    names: Vec::new(),
                    line: raw.line,
                    reexport: raw.reexport,
                    type_only: false,
                }),
                (None, None) => {}
            }
        }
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
        // `pub use ...::self` style empty-spec reexports export members.
        let mut exported_members: Vec<usize> = Vec::new();
        for import in &imports {
            if !import.spec.as_str().is_empty() || !import.reexport {
                continue;
            }
            for name in &import.names {
                for (index, symbol) in symbols.iter().enumerate() {
                    if symbol.parent.is_none() && &symbol.name == name {
                        exported_members.push(index);
                    }
                }
            }
        }
        for index in exported_members {
            symbols[index].exported = true;
            let members: Vec<usize> = symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.parent == Some(u32::try_from(index).unwrap_or(u32::MAX))
                        && !symbol.name.as_str().starts_with('#')
                        && !symbol.signature.starts_with("private")
                        && !symbol.signature.starts_with("protected")
                })
                .map(|(member, _)| member)
                .collect();
            for member in members {
                symbols[member].exported = true;
            }
        }
        // Bindings.
        let mut bindings: Vec<Binding> = Vec::new();
        for raw in std::mem::take(&mut self.bindings) {
            let (type_name, declared, call, try_result) = if let Some(ctor) = &raw.ctor_type {
                (ctor.clone(), true, false, false)
            } else if let Some(typed) = &raw.typed {
                (self.typed_type_name(typed), true, false, false)
            } else if let Some(call_text) = &raw.call_text {
                (call_text.clone(), false, true, raw.call_try)
            } else if raw.variant {
                let coded = match &raw.variant_path {
                    Some(variant_path) => {
                        let mut text =
                            format!("{PATTERN_BINDING}{variant_path}#{}", raw.variant_index);
                        if let Some(scrutinee) = &raw.variant_scrutinee
                            && !scrutinee.is_empty()
                            && scrutinee.len() <= 120
                        {
                            text.push('~');
                            text.push_str(scrutinee);
                        }
                        text
                    }
                    None => PATTERN_BINDING.to_owned(),
                };
                (coded, false, false, false)
            } else if let Some(range) = &raw.range_type {
                (range.clone(), false, false, false)
            } else {
                (String::new(), false, false, false)
            };
            let visibility = match &raw.vis {
                Vis::Generic {
                    end,
                    local,
                    ancestors,
                } => self.generic_visibility(*end, *local, ancestors),
                Vis::Pattern {
                    name_end,
                    ancestors,
                } => self.pattern_visibility(*name_end, ancestors),
                Vis::ForBody { body_start, end } => {
                    (*body_start < *end).then_some(*body_start..*end)
                }
            };
            let type_name = if call {
                if try_result {
                    format!("{type_name}()?")
                } else {
                    format!("{type_name}()")
                }
            } else {
                type_name
            };
            bindings.push(Binding {
                scope: self.scope_of(raw.position, &ranges, &symbols),
                name: Name::from(raw.name),
                type_name: Name::from(type_name),
                line: raw.line,
                visibility,
                value_byte: raw.position,
                declared,
            });
        }
        for (position, return_type) in std::mem::take(&mut self.returns) {
            if let Some(scope) = self.scope_of(position, &ranges, &symbols) {
                bindings.push(Binding {
                    scope: Some(scope),
                    name: Name::default(),
                    type_name: Name::from(return_type),
                    line: symbols[scope as usize].line,
                    visibility: None,
                    value_byte: crate::domain::facts::NO_BYTE,
                    declared: true,
                });
            }
        }
        bindings.sort_by(|a, b| {
            (
                a.line,
                &a.name,
                &a.type_name,
                a.scope,
                a.visibility.as_ref().map(|range| (range.start, range.end)),
                a.value_byte,
                a.declared,
            )
                .cmp(&(
                    b.line,
                    &b.name,
                    &b.type_name,
                    b.scope,
                    b.visibility.as_ref().map(|range| (range.start, range.end)),
                    b.value_byte,
                    b.declared,
                ))
        });
        bindings.dedup();
        // Fields grouped by owning type.
        let mut raw_fields = std::mem::take(&mut self.fields);
        raw_fields.sort_by_key(|field| field.position);
        let mut fields_vec: Vec<Fields> = Vec::new();
        for field in raw_fields {
            let mut owner = self.scope_of(field.position, &ranges, &symbols);
            while let Some(scope) = owner {
                if symbols[scope as usize].kind().is_type() {
                    break;
                }
                owner = symbols[scope as usize].parent;
            }
            let Some(owner) = owner else {
                continue;
            };
            let entry_index = match fields_vec.iter().position(|entry| entry.owner == owner) {
                Some(index) => index,
                None => {
                    fields_vec.push(Fields {
                        owner,
                        names: Vec::new(),
                        types: Vec::new(),
                    });
                    fields_vec.len() - 1
                }
            };
            let entry = &mut fields_vec[entry_index];
            entry.names.push(FieldName::Text(field.name));
            entry.types.push(field.type_name);
        }
        // Variant fields.
        let mut variant_fields: Vec<VariantField> = Vec::new();
        for variant in std::mem::take(&mut self.variants) {
            let mut owner = self.scope_of(variant.position, &ranges, &symbols);
            while owner.is_some_and(|scope| symbols[scope as usize].kind() != SymKind::Enum) {
                owner = match owner {
                    Some(scope) => symbols[scope as usize].parent,
                    None => None,
                };
            }
            let Some(owner) = owner else {
                continue;
            };
            if symbols[owner as usize].kind() != SymKind::Enum {
                continue;
            }
            variant_fields.push(VariantField {
                owner,
                variant: Name::from(variant.variant),
                type_name: variant.type_name,
                index: variant.index,
            });
        }
        variant_fields.sort_by_key(|field| (field.owner, field.variant, field.index));
        // Environment reads deduped by call site.
        let mut env_by_position: HashMap<u32, RawEnv> = HashMap::default();
        for env in std::mem::take(&mut self.envs) {
            env_by_position.entry(env.position).or_insert(env);
        }
        let mut envs: Vec<EnvRead> = Vec::new();
        for env in env_by_position.into_values() {
            envs.push(EnvRead {
                scope: self.scope_of(env.position, &ranges, &symbols),
                name: env.name,
                line: env.line,
                access: EnvAccess::Read,
            });
        }
        envs.sort_by_key(|env| (env.line, env.name.clone(), env.scope, env.access));
        let facts = crate::domain::facts::Facts {
            doc: self.file_doc(),
            symbols,
            imports,
            refs,
            bindings,
            envs,
            fields: fields_vec,
            variant_fields,
            source_identities: (!source_identities.is_empty())
                .then(|| source_identities.into_boxed_slice()),
            ..crate::domain::facts::Facts::default()
        };
        let spans: Vec<(usize, usize)> = ranges
            .iter()
            .map(|&(start, end)| (start as usize, end as usize))
            .collect();
        Some(Parsed {
            facts,
            spans,
            identities: Vec::new(),
            incomplete: false,
        })
    }
}
