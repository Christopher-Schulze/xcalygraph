//! Fast Python skim extractor (TASK 227): a token-level recursive-descent parser that
//! reproduces the tree-sitter Python pipeline (query captures in
//! `src/extract/queries/python.scm`, the `python_post_parse` identitites in
//! `src/extract/lang/python.rs`, and the engine assemble in `src/extract/engine.rs`)
//! without building a syntax tree. `extract` returns `Some` only on a complete,
//! identical parse; anything not understood with certainty bails to the engine.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, FieldName, Fields, Import, Ref, RefKind, SourceIdentity,
    SourceIdentityKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// Work budget in skim ticks (roughly one per produced fact or bracket), a
/// runaway guard only: ticks overcount engine query matches several-fold
/// (a 60k-token file needs 28k ticks), so this is not the engine's 4096
/// cursor limit. Past it the skim bails to the engine.
const MATCH_LIMIT: u32 = 4_000_000;

fn bail<T>() -> Option<T> {
    None
}

/// Skim entry mirroring `go::extract`: `Some` only on a complete identical parse.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    if capture_identities {
        return bail();
    }
    // A byte-order mark or form feed is grammar-level whitespace the token stream
    // cannot place; the engine owns those files.
    if source.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return bail();
    }
    let mut parser = Parser::new(source, hooks, path)?;
    parser.parse_module()?;
    parser.stmt_ends.sort_unstable();
    let mut parsed = parser.assemble(hooks, capture_sql);
    parser.post_parse(&mut parsed);
    Some(parsed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EK {
    Ident,
    Attr,
    Call,
    Subscript,
    Slice,
    Binary,
    Unary,
    Await,
    Conditional,
    Lambda,
    List,
    Tuple,
    Set,
    Dict,
    Starred,
    Paren,
    StrLit,
    Leaf,
    Comprehension,
    Yield,
    Named,
}

#[derive(Clone, Copy)]
struct Expr {
    kind: EK,
    start: u32,
    end: u32,
    /// Main token index (identifier, attribute name, operator).
    tok: u32,
    x: u32,
    y: u32,
    z: u32,
}

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgKind {
    Pos,
    Kw,
    Star,
    KwStar,
}

#[derive(Clone, Copy)]
struct CallArg {
    kind: ArgKind,
    expr: u32,
    /// A bare generator expression as the sole argument (engine arity counts
    /// it as two named children on attribute calls).
    bare_genexp: bool,
}

#[derive(Clone)]
struct RawDef {
    name: String,
    kind: SymKind,
    /// Range start (the decorator line for decorated definitions).
    start: u32,
    /// Definition node start (the `def`/`class` keyword or assignment start).
    line_byte: u32,
    end: u32,
    end_line: u32,
    /// Header byte end for the signature (body start), or `None` for first-line headers.
    body_start: Option<u32>,
    decorations: String,
    docstring: Option<String>,
    /// Body raises only `NotImplementedError` (abstract stub flag candidate).
    stub: bool,
    /// Enclosing suite block frame id, for doc-comment reachability.
    block_frame: Option<usize>,
}

#[derive(Clone)]
struct RawRef {
    name: String,
    kind: RefKind,
    qualifier: Option<String>,
    byte: u32,
    line: u32,
    arity: u8,
    /// Direct element of a list display (the `@python_list_value` pattern).
    in_list: bool,
    /// Inside a parameter default value (the engine's default-value scope rule).
    in_default: bool,
}

#[derive(Clone)]
struct RawBinding {
    name: String,
    type_name: String,
    declared: bool,
    call: bool,
    position: u32,
    line: u32,
    /// Enclosing owner frame range at the write, for rebound-binding proving.
    place_owner: (u32, u32),
    place_conditional: bool,
    place_loop: bool,
}

#[derive(Clone)]
struct RawField {
    name: String,
    type_name: String,
    conditional_callee: Option<String>,
    position: u32,
}

#[derive(Clone)]
struct RawEnv {
    name: String,
    line: u32,
    position: u32,
}

/// Statement shape summary for the try-statement identity helpers.
#[derive(Clone, PartialEq, Eq)]
enum StmtSig {
    Import(Vec<Import>),
    /// Single assignment statement with identifier left and right (callable fallback).
    AssignIdent(String, String),
    /// Names of a `None`-assignment chain, or `None` when it is not one.
    NoneAssign(Option<Vec<String>>),
    Return,
    /// Raise statement; the flag marks a bare `NotImplementedError` raise.
    Raise(bool),
    /// Expression statement that is a single string literal (docstring form).
    Docstring,
    Other,
}

#[derive(Clone)]
struct TrySig {
    end: u32,
    frame: usize,
    parent_module: bool,
    body: Vec<StmtSig>,
    handlers: Vec<(bool, Vec<StmtSig>)>,
    has_else: bool,
    has_finally: bool,
}

/// Written names plus written attribute pairs of one match pattern.
type PatternNames = (Vec<String>, Vec<(String, String)>);

/// Statements, kinds, end and docstring candidate of one parsed block.
type StmtBlock = (Vec<StmtSig>, Vec<&'static str>, u32, Option<String>);

/// Write maps shared by the post-parse identity passes.
struct CmMaps<'a> {
    writes: &'a std::collections::HashMap<Option<u32>, FastSet<String>>,
    context_names: &'a std::collections::HashMap<Option<u32>, FastSet<String>>,
    attribute_writes: &'a [(Option<u32>, String, String)],
    external_writes: &'a FastSet<String>,
}

/// Ancestor frame snapshot for the post-parse import helpers (nearest frame last).
#[derive(Clone)]
struct FrameSnap {
    kind: &'static str,
    end: u32,
    id: usize,
    typing_tc: bool,
}

/// One parser frame mirroring a named tree-sitter node on the ancestor chain.
#[derive(Clone)]
struct Frame {
    kind: &'static str,
    start: u32,
    end: u32,
    /// Index into `Parser::frames` of the enclosing frame.
    parent: Option<usize>,
    /// `if typing.TYPE_CHECKING:` condition marker.
    typing_tc: bool,
    /// Statements parsed directly in this block/module frame.
    stmt_count: u32,
}

/// A write node for the post-parse port: written names of one target subtree.
struct PpWrite {
    /// Byte position (target start).
    position: u32,
    names: Vec<String>,
    /// `(object, member)` pairs from `collect_written_attributes`.
    attributes: Vec<(String, String)>,
    /// Identifier target name and whether the right side is a `None` chain,
    /// resolved against the enclosing try once its signature is complete.
    optional_left: Option<String>,
    optional_none_chain: bool,
    try_frame: Option<usize>,
    typing_type_checking: bool,
}

struct PpImport {
    start: u32,
    end: u32,
    line: u32,
    /// Statement is a direct child of the module.
    direct: bool,
    /// A `from` import (vs a plain `import`).
    from_import: bool,
    /// Ancestor chain, root first, nearest last.
    ancestors: Vec<FrameSnap>,
    expanded: Vec<Import>,
}

struct PpLambda {
    /// `lambda_parameters` node start.
    position: u32,
    names: Vec<String>,
    body: Option<(u32, u32)>,
}

struct PpComp {
    position: u32,
    names: Vec<String>,
    range: Option<(u32, u32)>,
    frame: usize,
}

/// A `@python_list_local` capture: token range plus lambda-parameter origin flag.
struct ListCapture {
    start: u32,
    end: u32,
    lambda_param: bool,
}

struct Parser<'a> {
    src: &'a [u8],
    text: &'a str,
    hooks: &'a Hooks,
    path: &'a str,
    toks: Vec<Token>,
    /// First code-token index at or after each position is resolved by scanning.
    pos: usize,
    /// Visual indent column per 1-based line (index 0 unused).
    line_indent: Vec<u32>,
    line_starts: Vec<u32>,
    exprs: Vec<Expr>,
    args: Vec<CallArg>,
    /// Child expression ids for displays and slices.
    elems: Vec<u32>,
    /// `(key, value)` expression ids for dict displays.
    pairs: Vec<(u32, u32)>,
    /// Comprehension clauses in parse order.
    comps: Vec<CompClause>,
    /// `(start, end)` of nested function/class/lambda scopes (yield scans).
    scope_spans: Vec<(u32, u32)>,
    /// End byte of every completed statement (doc-comment sibling boundaries).
    stmt_ends: Vec<u32>,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    bindings: Vec<RawBinding>,
    fields: Vec<RawField>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    /// `(def start, def end, return type text)`.
    returns: Vec<(u32, u32, String)>,
    entry: bool,
    matches: u32,
    frames: Vec<Frame>,
    frame_stack: Vec<usize>,
    /// Decorator ranges `(start, end, start_line, end_line)` for doc comments.
    decorators: Vec<(u32, u32, u32, u32)>,
    /// Line comment tokens with their end lines, for doc comments.
    comments: Vec<(u32, u32, u32, u32)>,
    /// Token indices joined to the previous logical line by a backslash.
    continued_before: Vec<usize>,
    pp_writes: Vec<PpWrite>,
    pp_imports: Vec<PpImport>,
    pp_lambdas: Vec<PpLambda>,
    pp_comps: Vec<PpComp>,
    pp_externals: Vec<String>,
    pp_tries: Vec<TrySig>,
    /// Direct-module function definitions by start byte (undecorated only).
    pp_root_defs: Vec<u32>,
    context_managers: Vec<CmRecord>,
    list_captures: Vec<ListCapture>,
    /// `(capture start, capture end, lambda-parameters start)` per capture.
    lambda_captures: Vec<(u32, u32, u32)>,
    list_globals: Vec<(u32, String)>,
    /// `(body start, body end, name)` for lambda parameters.
    lambdas: Vec<(u32, u32, String)>,
    /// String literal contents for embedded SQL: `(content offset, text)`.
    sql_literals: Vec<(usize, String)>,
    /// Structural identities by definition start byte (plain classes, methods).
    structural: Vec<(u32, String)>,
    /// First statement of the module when it is a string literal (file doc).
    module_docstring: Option<String>,
    saw_code: bool,
    in_default: u32,
    /// Bracket nesting of the expression parser (newlines stop expressions at 0).
    nest: u32,
    /// Line of the last consumed code token.
    last_line: u32,
    /// Start byte of the `match` keyword being speculatively parsed.
    match_start: u32,
    /// `(statement start, value expression)` for every return statement.
    return_stmts: Vec<(u32, Option<u32>)>,
    /// Raw return annotation of the most recently parsed function.
    last_return_annotation: Option<String>,
}

#[derive(Clone, Copy)]
struct CompClause {
    target: u32,
    iter: u32,
    /// Condition expression ids in `elems[conds..conds + cond_count]`.
    conds: u32,
    cond_count: u32,
}

struct CmRecord {
    wrapper_start: u32,
    decorator_name: Option<String>,
    asynchronous: bool,
    return_annotation: Option<String>,
    has_yield: bool,
}

const HARD_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

fn is_hard_keyword(word: &str) -> bool {
    HARD_KEYWORDS.contains(&word)
}

impl<'a> Parser<'a> {
    fn new(src: &'a [u8], hooks: &'a Hooks, path: &'a str) -> Option<Self> {
        let text = std::str::from_utf8(src).ok()?;
        let mut line_starts = vec![0u32];
        let mut line_indent = vec![0u32];
        let mut indent = 0u32;
        let mut at_line_start = true;
        let mut mixed = false;
        let mut has_tab = false;
        let mut has_space = false;
        for (index, &byte) in src.iter().enumerate() {
            if at_line_start {
                match byte {
                    b' ' => {
                        has_space = true;
                        indent += 1;
                    }
                    b'\t' => {
                        has_tab = true;
                        indent += 8 - (indent % 8);
                    }
                    _ => {
                        if has_tab && has_space {
                            mixed = true;
                        }
                        line_indent.push(indent);
                        has_tab = false;
                        has_space = false;
                        indent = 0;
                        at_line_start = false;
                    }
                }
            }
            if byte == b'\n' {
                line_starts.push((index + 1) as u32);
                at_line_start = true;
                indent = 0;
                has_tab = false;
                has_space = false;
            }
        }
        if at_line_start {
            line_indent.push(indent);
        }
        if mixed {
            return bail();
        }
        let mut toks: Vec<Token> = Vec::new();
        let mut comments = Vec::new();
        let mut continued_before: Vec<usize> = Vec::new();
        let mut pending_continuation = false;
        for token in Lexer::new_py(src) {
            if token.bad {
                return bail();
            }
            match token.kind {
                Tok::LineComment => {
                    let end_line = line_starts.partition_point(|&start| start <= token.end);
                    comments.push((token.start, token.end, token.line, end_line as u32));
                }
                Tok::Punct if src[token.start as usize] == 0x0C => return bail(),
                // Line continuation: a backslash immediately before the newline.
                Tok::Punct
                    if src[token.start as usize] == b'\\'
                        && matches!(src.get(token.end as usize), Some(b'\n')) =>
                {
                    pending_continuation = true;
                    continue;
                }
                Tok::Punct
                    if src[token.start as usize] == b'\\'
                        && src.get(token.end as usize) == Some(&b'\r')
                        && src.get(token.end as usize + 1) == Some(&b'\n') =>
                {
                    pending_continuation = true;
                    continue;
                }
                _ => {}
            }
            if pending_continuation && token.kind != Tok::LineComment {
                continued_before.push(toks.len());
                pending_continuation = false;
            }
            toks.push(token);
        }
        let last_line = line_starts.len() as u32;
        if line_indent.len() <= last_line as usize {
            line_indent.resize(last_line as usize + 1, 0);
        }
        Some(Parser {
            src,
            text,
            hooks,
            path,
            toks,
            pos: 0,
            line_indent,
            line_starts,
            exprs: Vec::new(),
            args: Vec::new(),
            elems: Vec::new(),
            pairs: Vec::new(),
            comps: Vec::new(),
            scope_spans: Vec::new(),
            stmt_ends: Vec::new(),
            defs: Vec::new(),
            refs: Vec::new(),
            bindings: Vec::new(),
            fields: Vec::new(),
            envs: Vec::new(),
            imports: Vec::new(),
            returns: Vec::new(),
            entry: false,
            matches: 0,
            frames: Vec::new(),
            frame_stack: Vec::new(),
            decorators: Vec::new(),
            comments,
            continued_before,
            pp_writes: Vec::new(),
            pp_imports: Vec::new(),
            pp_lambdas: Vec::new(),
            pp_comps: Vec::new(),
            pp_externals: Vec::new(),
            pp_tries: Vec::new(),
            pp_root_defs: Vec::new(),
            context_managers: Vec::new(),
            list_captures: Vec::new(),
            lambda_captures: Vec::new(),
            list_globals: Vec::new(),
            lambdas: Vec::new(),
            sql_literals: Vec::new(),
            structural: Vec::new(),
            module_docstring: None,
            saw_code: false,
            in_default: 0,
            nest: 0,
            last_line: 1,
            match_start: 0,
            return_stmts: Vec::new(),
            last_return_annotation: None,
        })
    }

    fn tick(&mut self) -> Option<()> {
        self.matches += 1;
        if self.matches > MATCH_LIMIT {
            return bail();
        }
        Some(())
    }

    fn tok_text(&self, index: usize) -> &'a str {
        let token = &self.toks[index];
        &self.text[token.start as usize..token.end as usize]
    }

    fn tok_range(&self, index: usize) -> (u32, u32) {
        let token = &self.toks[index];
        (token.start, token.end)
    }

    /// Next code token index at or after `from` (comments skipped).
    fn next_code(&self, from: usize) -> Option<usize> {
        let mut index = from;
        while index < self.toks.len() {
            if self.toks[index].kind != Tok::LineComment {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    fn peek(&self) -> Option<usize> {
        self.next_code(self.pos)
    }

    fn peek_word(&self, word: &str) -> bool {
        self.peek()
            .is_some_and(|index| self.toks[index].kind == Tok::Word && self.tok_text(index) == word)
    }

    fn bump(&mut self) -> Option<usize> {
        let index = self.peek()?;
        self.pos = index + 1;
        self.saw_code = true;
        let token = self.toks[index];
        self.last_line = if token.end > token.start {
            self.line_of_byte(token.end - 1)
        } else {
            token.line
        };
        Some(index)
    }

    fn line_of_byte(&self, byte: u32) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    fn indent_of(&self, token_index: usize) -> u32 {
        let line = self.toks[token_index].line as usize;
        self.line_indent.get(line).copied().unwrap_or(0)
    }

    fn push_frame(&mut self, kind: &'static str, start: u32) -> usize {
        let parent = self.frame_stack.last().copied();
        let id = self.frames.len();
        self.frames.push(Frame {
            kind,
            start,
            end: start,
            parent,
            typing_tc: false,
            stmt_count: 0,
        });
        self.frame_stack.push(id);
        id
    }

    fn pop_frame(&mut self, id: usize, end: u32) {
        if self.frame_stack.last() == Some(&id) {
            self.frame_stack.pop();
        }
        self.frames[id].end = end;
    }

    fn ancestors(&self) -> Vec<FrameSnap> {
        self.frame_stack
            .iter()
            .map(|&id| {
                let frame = &self.frames[id];
                FrameSnap {
                    kind: frame.kind,
                    end: frame.end,
                    id,
                    typing_tc: frame.typing_tc,
                }
            })
            .collect()
    }

    /// `(owner range, conditional, in loop)` for a write at the current parse point.
    fn binding_place(&self) -> ((u32, u32), bool, bool) {
        let mut conditional = false;
        let mut in_loop = false;
        let mut owner = (0u32, u32::try_from(self.src.len()).unwrap_or(u32::MAX));
        for &id in self.frame_stack.iter().rev() {
            let frame = &self.frames[id];
            match frame.kind {
                "function_definition" | "class_definition" | "lambda" | "module" => {
                    owner = (frame.start, frame.end);
                    break;
                }
                "for_statement" | "while_statement" => {
                    conditional = true;
                    in_loop = true;
                }
                "if_statement" | "elif_clause" | "else_clause" | "try_statement"
                | "except_clause" | "finally_clause" | "with_statement" | "match_statement"
                | "case_clause" => {
                    conditional = true;
                }
                _ => {}
            }
        }
        (owner, conditional, in_loop)
    }
}

fn index_byte(token: &Token) -> usize {
    token.start as usize
}

impl<'a> Parser<'a> {
    fn mk(&mut self, parts: (EK, u32, u32, u32, u32, u32, u32)) -> u32 {
        let (kind, start, end, tok, x, y, z) = parts;
        let id = self.exprs.len() as u32;
        self.exprs.push(Expr {
            kind,
            start,
            end,
            tok,
            x,
            y,
            z,
        });
        id
    }

    fn expr_range(&self, id: u32) -> (u32, u32) {
        let expr = &self.exprs[id as usize];
        (expr.start, expr.end)
    }

    fn text_of(&self, start: u32, end: u32) -> &'a str {
        &self.text[start as usize..end as usize]
    }

    fn is_word_tok(&self, index: usize, word: &str) -> bool {
        self.toks[index].kind == Tok::Word && self.tok_text(index) == word
    }

    fn is_punct_tok(&self, index: usize, byte: u8) -> bool {
        self.toks[index].kind == Tok::Punct && self.src[index_byte(&self.toks[index])] == byte
    }

    /// Second code token after `index` (for `==`, `:=`, `**` lookahead):
    /// a multi-character operator must be adjacent (`! =` is not `!=`).
    fn peek2_is_punct(&self, index: usize, byte: u8) -> bool {
        let Some(second) = self.next_code(index + 1) else {
            return false;
        };
        self.is_punct_tok(second, byte) && self.toks[second].start == self.toks[index].end
    }

    fn at_eol(&self) -> bool {
        match self.peek() {
            Some(index) => {
                self.nest == 0
                    && self.toks[index].line > self.last_line
                    && self.continued_before.binary_search(&index).is_err()
            }
            None => true,
        }
    }

    /// Comprehension start: `for` or `async for` clause follows the element.
    fn at_comp_start(&self) -> bool {
        self.peek_word("for") || self.peek_word("async")
    }

    fn expect_punct(&mut self, byte: u8) -> Option<usize> {
        let index = self.peek()?;
        if self.is_punct_tok(index, byte) {
            self.bump()
        } else {
            bail()
        }
    }

    fn expect_word(&mut self, word: &str) -> Option<usize> {
        let index = self.peek()?;
        if self.is_word_tok(index, word) {
            self.bump()
        } else {
            bail()
        }
    }

    // ---- expression parser ----

    fn parse_conditional(&mut self) -> Option<u32> {
        if self.peek_word("yield") {
            let start_tok = self.bump()?;
            let (start, _) = self.tok_range(start_tok);
            self.tick()?;
            if self.peek_word("from") {
                self.bump()?;
                let operand = self.parse_conditional()?;
                let end = self.exprs[operand as usize].end;
                return Some(self.mk((
                    EK::Yield,
                    start,
                    end,
                    start_tok as u32,
                    operand,
                    NONE,
                    NONE,
                )));
            }
            // A bare `yield` has no operand; a following expression on the same
            // logical line is the yielded value.
            if self.at_eol()
                || self.peek().is_some_and(|index| {
                    self.is_punct_tok(index, b',')
                        || self.is_punct_tok(index, b')')
                        || self.is_punct_tok(index, b']')
                        || self.is_punct_tok(index, b'}')
                        || self.is_punct_tok(index, b':')
                        || self.is_punct_tok(index, b';')
                        || self.is_punct_tok(index, b'=')
                })
            {
                return Some(self.mk((
                    EK::Yield,
                    start,
                    self.toks[start_tok].end,
                    start_tok as u32,
                    NONE,
                    NONE,
                    NONE,
                )));
            }
            let operand = self.parse_conditional()?;
            let end = self.exprs[operand as usize].end;
            return Some(self.mk((EK::Yield, start, end, start_tok as u32, operand, NONE, NONE)));
        }
        let first = self.parse_or()?;
        // Walrus: the target must be a bare identifier.
        if !self.at_eol()
            && let Some(index) = self.peek()
            && self.is_punct_tok(index, b':')
            && self.peek2_is_punct(index, b'=')
            && self.exprs[first as usize].kind == EK::Ident
        {
            self.bump()?;
            self.bump()?;
            let value = self.parse_conditional()?;
            let end = self.exprs[value as usize].end;
            let target_tok = self.exprs[first as usize].tok;
            let start = self.exprs[first as usize].start;
            return Some(self.mk((EK::Named, start, end, target_tok, value, NONE, NONE)));
        }
        if !self.at_eol() && self.peek_word("if") {
            self.bump()?;
            let condition = self.parse_or()?;
            self.expect_word("else")?;
            let alternative = self.parse_conditional()?;
            let start = self.exprs[first as usize].start;
            let end = self.exprs[alternative as usize].end;
            return Some(self.mk((
                EK::Conditional,
                start,
                end,
                NONE,
                first,
                condition,
                alternative,
            )));
        }
        Some(first)
    }

    fn parse_or(&mut self) -> Option<u32> {
        let mut left = self.parse_and()?;
        while !self.at_eol() && self.peek_word("or") {
            let op = self.bump()?;
            let right = self.parse_and()?;
            let (start, _) = self.expr_range(left);
            let end = self.exprs[right as usize].end;
            left = self.mk((EK::Binary, start, end, op as u32, left, right, NONE));
        }
        Some(left)
    }

    fn parse_and(&mut self) -> Option<u32> {
        let mut left = self.parse_not()?;
        while !self.at_eol() && self.peek_word("and") {
            let op = self.bump()?;
            let right = self.parse_not()?;
            let (start, _) = self.expr_range(left);
            let end = self.exprs[right as usize].end;
            left = self.mk((EK::Binary, start, end, op as u32, left, right, NONE));
        }
        Some(left)
    }

    fn parse_not(&mut self) -> Option<u32> {
        if !self.at_eol() && self.peek_word("not") {
            let op = self.bump()?;
            let operand = self.parse_not()?;
            let (start, _) = self.tok_range(op);
            let end = self.exprs[operand as usize].end;
            return Some(self.mk((EK::Unary, start, end, op as u32, operand, NONE, NONE)));
        }
        self.parse_compare()
    }

    /// Comparison operators after the current token: `==`, `!=`, `<`, `<=`,
    /// `>`, `>=`, `in`, `not in`, `is`, `is not`.
    fn compare_op(&self) -> Option<(usize, usize)> {
        let index = self.peek()?;
        if self.toks[index].kind == Tok::Word {
            let word = self.tok_text(index);
            if word == "in" || word == "is" {
                let mut last = index;
                if let Some(second) = self.next_code(index + 1)
                    && self.is_word_tok(second, "not")
                {
                    last = second;
                }
                return Some((index, last));
            }
            if word == "not"
                && self
                    .next_code(index + 1)
                    .is_some_and(|second| self.is_word_tok(second, "in"))
            {
                return Some((index, self.next_code(index + 1)?));
            }
            return None;
        }
        if self.toks[index].kind != Tok::Punct {
            return None;
        }
        let byte = self.src[index_byte(&self.toks[index])];
        match byte {
            b'<' | b'>' => {
                if self.peek2_is_punct(index, byte) {
                    return None;
                }
                let mut last = index;
                if self.peek2_is_punct(index, b'=') {
                    last = self.next_code(index + 1)?;
                }
                Some((index, last))
            }
            b'=' | b'!' => {
                if self.peek2_is_punct(index, b'=') {
                    Some((index, self.next_code(index + 1)?))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn parse_compare(&mut self) -> Option<u32> {
        let mut left = self.parse_bitor()?;
        while !self.at_eol() {
            let Some((_, last)) = self.compare_op() else {
                break;
            };
            let op = self.peek()?;
            self.pos = last + 1;
            self.last_line = self.toks[last].line;
            self.saw_code = true;
            let right = self.parse_bitor()?;
            let (start, _) = self.expr_range(left);
            let end = self.exprs[right as usize].end;
            left = self.mk((EK::Binary, start, end, op as u32, left, right, NONE));
        }
        Some(left)
    }

    fn parse_bitor(&mut self) -> Option<u32> {
        self.parse_binary_level(Self::parse_bitxor, b"|")
    }

    fn parse_bitxor(&mut self) -> Option<u32> {
        self.parse_binary_level(Self::parse_bitand, b"^")
    }

    fn parse_bitand(&mut self) -> Option<u32> {
        self.parse_binary_level(Self::parse_shift, b"&")
    }

    fn parse_shift(&mut self) -> Option<u32> {
        self.parse_binary_level(Self::parse_arith, b"<>")
    }

    fn parse_arith(&mut self) -> Option<u32> {
        self.parse_binary_level(Self::parse_term, b"+-")
    }

    fn parse_term(&mut self) -> Option<u32> {
        self.parse_binary_level(Self::parse_factor, b"*@/%")
    }

    /// One left-associative level. `<<`/`>>` and `//` arrive as two puncts;
    /// `**` is the power operator of the level above and never consumed here.
    fn parse_binary_level(
        &mut self,
        next: fn(&mut Self) -> Option<u32>,
        ops: &[u8],
    ) -> Option<u32> {
        let mut left = next(self)?;
        loop {
            if self.at_eol() {
                return Some(left);
            }
            let Some(index) = self.peek() else {
                return Some(left);
            };
            if self.toks[index].kind != Tok::Punct {
                return Some(left);
            }
            let byte = self.src[index_byte(&self.toks[index])];
            if !ops.contains(&byte) {
                return Some(left);
            }
            if self.augop_len().is_some() {
                return Some(left);
            }
            // `*` here is multiplication only when not `**`; `<<`/`>>` pair up.
            if byte == b'*' && self.peek2_is_punct(index, b'*') {
                return Some(left);
            }
            if byte == b'/' && self.peek2_is_punct(index, b'/') {
                if !ops.contains(&b'/') {
                    return Some(left);
                }
                self.bump()?;
                self.bump()?;
            } else if (byte == b'<' || byte == b'>')
                && self.peek2_is_punct(index, byte)
                && ops.contains(&byte)
            {
                self.bump()?;
                self.bump()?;
            } else {
                if byte == b'<' || byte == b'>' {
                    if !ops.contains(&byte) {
                        return Some(left);
                    }
                    // A single `<` at shift level would have been a comparison;
                    // inside expressions after an operand it is a shift only
                    // when doubled, handled above. Single is left alone.
                    return Some(left);
                }
                self.bump()?;
            }
            let right = next(self)?;
            let (start, _) = self.expr_range(left);
            let end = self.exprs[right as usize].end;
            left = self.mk((EK::Binary, start, end, index as u32, left, right, NONE));
        }
    }

    fn parse_factor(&mut self) -> Option<u32> {
        if !self.at_eol()
            && let Some(index) = self.peek()
            && self.toks[index].kind == Tok::Punct
            && matches!(self.src[index_byte(&self.toks[index])], b'+' | b'-' | b'~')
        {
            let op = self.bump()?;
            let operand = self.parse_factor()?;
            let (start, _) = self.tok_range(op);
            let end = self.exprs[operand as usize].end;
            return Some(self.mk((EK::Unary, start, end, op as u32, operand, NONE, NONE)));
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Option<u32> {
        let mut left = self.parse_await_postfix()?;
        if !self.at_eol()
            && let Some(index) = self.peek()
            && self.is_punct_tok(index, b'*')
            && self.peek2_is_punct(index, b'*')
        {
            self.bump()?;
            self.bump()?;
            let right = self.parse_factor()?;
            let (start, _) = self.expr_range(left);
            let end = self.exprs[right as usize].end;
            left = self.mk((EK::Binary, start, end, index as u32, left, right, NONE));
        }
        Some(left)
    }

    fn parse_await_postfix(&mut self) -> Option<u32> {
        if !self.at_eol() && self.peek_word("await") {
            let op = self.bump()?;
            let operand = self.parse_postfix()?;
            let (start, _) = self.tok_range(op);
            let end = self.exprs[operand as usize].end;
            return Some(self.mk((EK::Await, start, end, op as u32, operand, NONE, NONE)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Option<u32> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.at_eol() {
                return Some(expr);
            }
            let Some(index) = self.peek() else {
                return Some(expr);
            };
            if self.toks[index].kind != Tok::Punct {
                return Some(expr);
            }
            match self.src[index_byte(&self.toks[index])] {
                b'.' => {
                    // Attribute name: an identifier word (soft keywords allowed).
                    let Some(name_index) = self.next_code(index + 1) else {
                        return bail();
                    };
                    if self.toks[name_index].kind != Tok::Word
                        || is_hard_keyword(self.tok_text(name_index))
                    {
                        return bail();
                    }
                    self.bump()?;
                    self.pos = name_index + 1;
                    self.last_line = self.toks[name_index].line;
                    self.saw_code = true;
                    let (start, _) = self.expr_range(expr);
                    let end = self.toks[name_index].end;
                    expr = self.mk((EK::Attr, start, end, name_index as u32, expr, NONE, NONE));
                }
                b'(' => {
                    self.bump()?;
                    self.nest += 1;
                    let mut local_args: Vec<CallArg> = Vec::new();
                    let mut count = 0u32;
                    let mut genexp: Option<(u32, u32, u32, usize)> = None;
                    loop {
                        if self
                            .peek()
                            .is_some_and(|next| self.is_punct_tok(next, b')'))
                        {
                            break;
                        }
                        let arg = self.parse_call_arg()?;
                        let is_first_pos = count == 0 && arg.kind == ArgKind::Pos;
                        local_args.push(arg);
                        count += 1;
                        if is_first_pos && self.at_comp_start() {
                            let element = arg.expr;
                            let (el_start, _) = self.expr_range(element);
                            let frame = self.push_frame("generator_expression", el_start);
                            let (clauses, ccount) = self.parse_comp_clauses()?;
                            genexp = Some((element, clauses, ccount, frame));
                            break;
                        }
                        if self
                            .peek()
                            .is_some_and(|next| self.is_punct_tok(next, b','))
                        {
                            self.bump()?;
                            continue;
                        }
                        break;
                    }
                    let close = self.expect_punct(b')')?;
                    self.nest -= 1;
                    let (start, _) = self.expr_range(expr);
                    let end = self.toks[close].end;
                    if let Some((element, clauses, ccount, frame)) = genexp {
                        let (el_start, _) = self.expr_range(element);
                        self.fix_comp_range(frame, el_start, end);
                        self.pop_frame(frame, end);
                        let comp = self.mk((
                            EK::Comprehension,
                            el_start,
                            end,
                            NONE,
                            element,
                            clauses,
                            ccount,
                        ));
                        local_args[0] = CallArg {
                            kind: ArgKind::Pos,
                            expr: comp,
                            bare_genexp: true,
                        };
                    }
                    let args_start = self.args.len() as u32;
                    self.args.extend(local_args);
                    expr = self.mk((EK::Call, start, end, NONE, expr, args_start, count));
                }
                b'[' => {
                    self.bump()?;
                    self.nest += 1;
                    let mut items: Vec<u32> = Vec::new();
                    let mut count = 0u32;
                    loop {
                        let slice = self.parse_slice()?;
                        items.push(slice);
                        count += 1;
                        if self
                            .peek()
                            .is_some_and(|next| self.is_punct_tok(next, b','))
                        {
                            self.bump()?;
                            if self
                                .peek()
                                .is_some_and(|next| self.is_punct_tok(next, b']'))
                            {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                    let close = self.expect_punct(b']')?;
                    self.nest -= 1;
                    let (start, _) = self.expr_range(expr);
                    let end = self.toks[close].end;
                    let elems_start = self.elems.len() as u32;
                    self.elems.extend(items);
                    expr = self.mk((EK::Subscript, start, end, NONE, expr, elems_start, count));
                }
                _ => return Some(expr),
            }
        }
    }

    fn parse_call_arg(&mut self) -> Option<CallArg> {
        if let Some(index) = self.peek() {
            if self.is_punct_tok(index, b'*') && self.peek2_is_punct(index, b'*') {
                self.bump()?;
                self.bump()?;
                let value = self.parse_conditional()?;
                return Some(CallArg {
                    kind: ArgKind::KwStar,
                    expr: value,
                    bare_genexp: false,
                });
            }
            if self.is_punct_tok(index, b'*') {
                self.bump()?;
                let value = self.parse_conditional()?;
                return Some(CallArg {
                    kind: ArgKind::Star,
                    expr: value,
                    bare_genexp: false,
                });
            }
            // Keyword argument: `name=` with a single equals sign.
            if self.toks[index].kind == Tok::Word
                && !is_hard_keyword(self.tok_text(index))
                && self
                    .next_code(index + 1)
                    .is_some_and(|next| self.is_punct_tok(next, b'='))
                && !self
                    .next_code(index + 1)
                    .and_then(|next| self.next_code(next + 1))
                    .is_some_and(|next| self.is_punct_tok(next, b'='))
            {
                self.bump()?;
                self.bump()?;
                let value = self.parse_conditional()?;
                return Some(CallArg {
                    kind: ArgKind::Kw,
                    expr: value,
                    bare_genexp: false,
                });
            }
        }
        let value = self.parse_conditional()?;
        Some(CallArg {
            kind: ArgKind::Pos,
            expr: value,
            bare_genexp: false,
        })
    }

    fn parse_slice(&mut self) -> Option<u32> {
        let start_index = self.peek()?;
        let (start, _) = self.tok_range(start_index);
        let mut lower = NONE;
        if self.peek().is_some_and(|index| {
            self.is_punct_tok(index, b'*') && !self.peek2_is_punct(index, b'*')
        }) {
            let star = self.bump()?;
            let inner = self.parse_conditional()?;
            let (star_start, _) = self.tok_range(star);
            let inner_end = self.exprs[inner as usize].end;
            lower = self.mk((
                EK::Starred,
                star_start,
                inner_end,
                star as u32,
                inner,
                NONE,
                NONE,
            ));
        } else if !self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b':'))
        {
            lower = self.parse_conditional()?;
        }
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b':'))
        {
            self.bump()?;
            let mut upper = NONE;
            if !self.peek().is_some_and(|index| {
                self.is_punct_tok(index, b':')
                    || self.is_punct_tok(index, b',')
                    || self.is_punct_tok(index, b']')
            }) {
                upper = self.parse_conditional()?;
            }
            let mut step = NONE;
            if self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b':'))
            {
                self.bump()?;
                if !self.peek().is_some_and(|index| {
                    self.is_punct_tok(index, b',') || self.is_punct_tok(index, b']')
                }) {
                    step = self.parse_conditional()?;
                }
            }
            let end = [step, upper, lower]
                .into_iter()
                .find(|&id| id != NONE)
                .map(|id| self.exprs[id as usize].end)
                .unwrap_or(self.toks[start_index].end);
            return Some(self.mk((EK::Slice, start, end, NONE, lower, upper, step)));
        }
        Some(lower)
    }

    /// Expression or bare tuple (assignment right sides, returns, for targets).
    fn parse_tuple_expr(&mut self) -> Option<u32> {
        let first = self.parse_conditional()?;
        if !self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            return Some(first);
        }
        // A trailing comma alone still makes a tuple.
        let start = self.exprs[first as usize].start;
        let mut items: Vec<u32> = vec![first];
        let mut count = 1u32;
        let mut end = self.exprs[first as usize].end;
        while self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            self.bump()?;
            if self.at_eol()
                || self.peek().is_some_and(|index| {
                    self.is_punct_tok(index, b')')
                        || self.is_punct_tok(index, b']')
                        || self.is_punct_tok(index, b'}')
                        || self.is_punct_tok(index, b':')
                        || self.is_punct_tok(index, b';')
                        || self.is_punct_tok(index, b'=')
                })
            {
                break;
            }
            let item = self.parse_conditional()?;
            end = self.exprs[item as usize].end;
            items.push(item);
            count += 1;
        }
        let elems_start = self.elems.len() as u32;
        self.elems.extend(items);
        Some(self.mk((EK::Tuple, start, end, NONE, elems_start, count, NONE)))
    }

    fn parse_primary(&mut self) -> Option<u32> {
        if self.at_eol() {
            return bail();
        }
        let index = self.peek()?;
        let token = self.toks[index];
        match token.kind {
            Tok::Word => {
                let word = self.tok_text(index);
                if word == "lambda" {
                    return self.parse_lambda();
                }
                if word == "await" {
                    // Reached only outside factor position (defensive).
                    let op = self.bump()?;
                    let operand = self.parse_postfix()?;
                    let (start, _) = self.tok_range(op);
                    let end = self.exprs[operand as usize].end;
                    return Some(self.mk((EK::Await, start, end, op as u32, operand, NONE, NONE)));
                }
                if matches!(word, "True" | "False" | "None") {
                    self.bump()?;
                    let (start, end) = self.tok_range(index);
                    return Some(self.mk((EK::Leaf, start, end, index as u32, NONE, NONE, NONE)));
                }
                if is_hard_keyword(word) {
                    return bail();
                }
                self.bump()?;
                self.tick()?;
                let (start, end) = self.tok_range(index);
                Some(self.mk((EK::Ident, start, end, index as u32, NONE, NONE, NONE)))
            }
            Tok::Number => {
                self.bump()?;
                let (start, end) = self.tok_range(index);
                Some(self.mk((EK::Leaf, start, end, index as u32, NONE, NONE, NONE)))
            }
            Tok::Str => self.parse_string_lit(),
            Tok::Punct => match self.src[index_byte(&token)] {
                b'.' => {
                    let second_dot = self.next_code(index + 1)?;
                    if self.is_punct_tok(second_dot, b'.')
                        && self
                            .next_code(second_dot + 1)
                            .is_some_and(|third| self.is_punct_tok(third, b'.'))
                    {
                        self.bump()?;
                        self.bump()?;
                        self.bump()?;
                        let (start, _) = self.tok_range(index);
                        let end = self.toks[self.pos - 1].end;
                        return Some(self.mk((
                            EK::Leaf,
                            start,
                            end,
                            index as u32,
                            NONE,
                            NONE,
                            NONE,
                        )));
                    }
                    let digit_index = second_dot;
                    if self.toks[digit_index].kind == Tok::Number {
                        self.bump()?;
                        self.bump()?;
                        let (start, _) = self.tok_range(index);
                        let end = self.toks[digit_index].end;
                        Some(self.mk((EK::Leaf, start, end, index as u32, NONE, NONE, NONE)))
                    } else {
                        bail()
                    }
                }
                b'(' => self.parse_paren(),
                b'[' => self.parse_list_display(),
                b'{' => self.parse_brace_display(),
                _ => bail(),
            },
            _ => bail(),
        }
    }

    /// One string literal segment token: record its SQL content and report
    /// whether an interpolation `{` rides at its end.
    fn string_segment(
        &mut self,
        index: usize,
        continuation: bool,
        triple: bool,
    ) -> Option<(bool, usize, String)> {
        let token = self.toks[index];
        let raw = self.text_of(token.start, token.end);
        let interp_open = raw.ends_with('{');
        if continuation {
            // F-string segment after an interpolation: raw content, closed by
            // the next `{` or by the closing quotes.
            let strip = if interp_open {
                1
            } else if triple {
                3
            } else {
                1
            };
            let end = raw.len().checked_sub(strip)?;
            let content = raw.get(..end)?;
            return Some((interp_open, token.start as usize, content.to_owned()));
        }
        // Strip the prefix and opening quotes; the content runs to the closing
        // quotes (or the interpolation brace at the end).
        let bytes = raw.as_bytes();
        let mut at = 0usize;
        while at < bytes.len()
            && matches!(
                bytes[at],
                b'r' | b'R' | b'b' | b'B' | b'u' | b'U' | b'f' | b'F'
            )
        {
            at += 1;
        }
        let quote = *bytes.get(at)?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        let triple = bytes.get(at + 1) == Some(&quote) && bytes.get(at + 2) == Some(&quote);
        at += if triple { 3 } else { 1 };
        let mut body_end = raw.len();
        if interp_open {
            body_end -= 1;
        } else if triple {
            body_end -= 3;
        } else {
            body_end -= 1;
        }
        let content = raw.get(at..body_end.max(at))?;
        let offset = token.start as usize + at;
        Some((interp_open, offset, content.to_owned()))
    }

    fn parse_string_lit(&mut self) -> Option<u32> {
        let first = self.bump()?;
        let start = self.toks[first].start;
        let mut interp_items: Vec<u32> = Vec::new();
        let mut count = 0u32;
        let mut concatenated = false;
        let mut segment = first;
        let first_raw = self.text_of(self.toks[first].start, self.toks[first].end);
        let first_bytes = first_raw.as_bytes();
        let first_at = first_bytes
            .iter()
            .position(|byte| *byte == b'"' || *byte == b'\'')
            .unwrap_or(0);
        let quote = first_bytes.get(first_at).copied().unwrap_or(b'"');
        let triple = first_bytes.get(first_at + 1) == Some(&quote)
            && first_bytes.get(first_at + 2) == Some(&quote);
        let mut continuation = false;
        loop {
            let (interp_open, offset, content) =
                self.string_segment(segment, continuation, triple)?;
            self.sql_literals.push((offset, content));
            if interp_open {
                let inner = self.parse_interp()?;
                interp_items.push(inner);
                count += 1;
                // The closing `}` punct leads back to a literal segment.
                let next = self.bump()?;
                if self.toks[next].kind != Tok::Str {
                    return bail();
                }
                segment = next;
                continuation = true;
                continue;
            }
            continuation = false;
            // Adjacent literal: concatenation.
            if let Some(next) = self.peek()
                && self.toks[next].kind == Tok::Str
            {
                concatenated = true;
                self.bump()?;
                segment = next;
                continue;
            }
            break;
        }
        let elems_start = self.elems.len() as u32;
        self.elems.extend(interp_items);
        Some(self.mk((
            EK::StrLit,
            start,
            self.toks[segment].end,
            first as u32,
            elems_start,
            count,
            if concatenated { 1 } else { 0 },
        )))
    }

    /// One f-string interpolation, after the segment-riding `{`: expression,
    /// optional `=` debug mark, optional `!conversion`, optional `:spec` with
    /// nested replacement fields, then the closing `}` token (consumed here
    /// only as a peek; the caller bumps it via the segment logic).
    fn parse_interp(&mut self) -> Option<u32> {
        let expr = self.parse_conditional()?;
        // Optional debug `=` (a single equals that the conditional parser left).
        if let Some(index) = self.peek()
            && self.is_punct_tok(index, b'=')
            && !self.peek2_is_punct(index, b'=')
        {
            self.bump()?;
        }
        if let Some(index) = self.peek()
            && self.is_punct_tok(index, b'!')
            && !self.peek2_is_punct(index, b'=')
        {
            self.bump()?;
            let conversion = self.bump()?;
            if self.toks[conversion].kind != Tok::Word {
                return bail();
            }
        }
        if let Some(index) = self.peek()
            && self.is_punct_tok(index, b':')
        {
            self.bump()?;
            loop {
                let Some(next) = self.peek() else {
                    return bail();
                };
                if self.is_punct_tok(next, b'}') {
                    break;
                }
                if self.is_punct_tok(next, b'{') {
                    self.bump()?;
                    self.parse_interp()?;
                    self.expect_punct(b'}')?;
                    continue;
                }
                if self.toks[next].kind == Tok::Str {
                    return bail();
                }
                self.bump()?;
            }
        }
        // The interpolation close is the next punct token.
        self.expect_punct(b'}')?;
        Some(expr)
    }

    /// Comprehension clauses after the element expression: one or more
    /// `for target in iter [if cond]` groups. The enclosing frame is pushed
    /// by the caller and popped by the caller at the closing bracket.
    fn parse_comp_clauses(&mut self) -> Option<(u32, u32)> {
        let mut local_clauses: Vec<CompClause> = Vec::new();
        let mut count = 0u32;
        loop {
            if self.peek_word("async") {
                self.bump()?;
            }
            let for_tok = self.expect_word("for")?;
            let target_start_byte = self.toks[for_tok].start;
            let target = self.parse_target_tuple()?;
            let (t_start, t_end) = self.expr_range(target);
            self.list_captures.push(ListCapture {
                start: t_start,
                end: t_end,
                lambda_param: false,
            });
            self.expect_word("in")?;
            let iter = self.parse_or()?;
            let mut cond_items: Vec<u32> = Vec::new();
            while self.peek_word("if") {
                self.bump()?;
                let condition = self.parse_or()?;
                cond_items.push(condition);
            }
            let cond_count = cond_items.len() as u32;
            let conds_start = self.elems.len() as u32;
            self.elems.extend(cond_items);
            local_clauses.push(CompClause {
                target,
                iter,
                conds: conds_start,
                cond_count,
            });
            count += 1;
            // Post-parse comprehension record; the range fills at frame close
            // through the stored frame snapshot end (patched by the caller via
            // `pp_comps` index kept in `self.frame_stack` order is unnecessary:
            // the range is the whole comprehension, filled when the display
            // closes by `fix_comp_range`).
            let names = self.written_names_of(target);
            let frame = self.frame_stack.last().copied().unwrap_or(0);
            self.pp_comps.push(PpComp {
                position: target_start_byte,
                names,
                range: None,
                frame,
            });
            if !self.peek_word("for") && !self.peek_word("async") {
                break;
            }
        }
        let first_clause = self.comps.len() as u32;
        self.comps.extend(local_clauses);
        Some((first_clause, count))
    }

    fn parse_paren(&mut self) -> Option<u32> {
        let open = self.bump()?;
        let (start, _) = self.tok_range(open);
        self.nest += 1;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b')'))
        {
            let close = self.bump()?;
            self.nest -= 1;
            let end = self.toks[close].end;
            return Some(self.mk((EK::Tuple, start, end, NONE, NONE, 0, NONE)));
        }
        let first = self.parse_display_item(true)?;
        if self.at_comp_start() {
            let frame = self.push_frame("generator_expression", start);
            let (clauses, count) = self.parse_comp_clauses()?;
            let close = self.expect_punct(b')')?;
            self.nest -= 1;
            let end = self.toks[close].end;
            self.fix_comp_range(frame, start, end);
            self.pop_frame(frame, end);
            return Some(self.mk((EK::Comprehension, start, end, NONE, first, clauses, count)));
        }
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            let mut items: Vec<u32> = vec![first];
            let mut count = 1u32;
            while self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b','))
            {
                self.bump()?;
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b')'))
                {
                    break;
                }
                let item = self.parse_display_item(true)?;
                items.push(item);
                count += 1;
            }
            let close = self.expect_punct(b')')?;
            self.nest -= 1;
            let end = self.toks[close].end;
            let elems_start = self.elems.len() as u32;
            self.elems.extend(items);
            return Some(self.mk((EK::Tuple, start, end, NONE, elems_start, count, NONE)));
        }
        let close = self.expect_punct(b')')?;
        self.nest -= 1;
        let end = self.toks[close].end;
        Some(self.mk((EK::Paren, start, end, NONE, first, NONE, NONE)))
    }

    fn fix_comp_range(&mut self, frame: usize, start: u32, end: u32) {
        for record in self.pp_comps.iter_mut() {
            if record.frame == frame && record.range.is_none() {
                record.range = Some((start, end));
            }
        }
    }

    fn parse_list_display(&mut self) -> Option<u32> {
        let open = self.bump()?;
        let (start, _) = self.tok_range(open);
        self.nest += 1;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b']'))
        {
            let close = self.bump()?;
            self.nest -= 1;
            let end = self.toks[close].end;
            return Some(self.mk((EK::List, start, end, NONE, NONE, 0, NONE)));
        }
        let first = self.parse_display_item(true)?;
        if self.at_comp_start() {
            let frame = self.push_frame("list_comprehension", start);
            let (clauses, count) = self.parse_comp_clauses()?;
            let close = self.expect_punct(b']')?;
            self.nest -= 1;
            let end = self.toks[close].end;
            self.fix_comp_range(frame, start, end);
            self.pop_frame(frame, end);
            return Some(self.mk((EK::Comprehension, start, end, NONE, first, clauses, count)));
        }
        let mut items: Vec<u32> = vec![first];
        let mut count = 1u32;
        while self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            self.bump()?;
            if self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b']'))
            {
                break;
            }
            let item = self.parse_display_item(true)?;
            items.push(item);
            count += 1;
        }
        let close = self.expect_punct(b']')?;
        self.nest -= 1;
        let end = self.toks[close].end;
        let elems_start = self.elems.len() as u32;
        self.elems.extend(items);
        Some(self.mk((EK::List, start, end, NONE, elems_start, count, NONE)))
    }

    /// One list/set element: a starred expression or a conditional.
    /// One binding-target item: starred or bitwise-or expression (no comparison
    /// or conditional, so a following `in`/`if` stays with the enclosing clause).
    fn parse_target_item(&mut self) -> Option<u32> {
        if let Some(index) = self.peek()
            && self.is_punct_tok(index, b'*')
            && !self.peek2_is_punct(index, b'*')
        {
            let star = self.bump()?;
            let inner = self.parse_bitor()?;
            let (start, _) = self.tok_range(star);
            let end = self.exprs[inner as usize].end;
            return Some(self.mk((EK::Starred, start, end, star as u32, inner, NONE, NONE)));
        }
        self.parse_bitor()
    }

    fn parse_target_tuple(&mut self) -> Option<u32> {
        let first = self.parse_target_item()?;
        self.continue_target_tuple(first)
    }

    /// Extend an already parsed first item into a bare tuple with target items.
    fn continue_target_tuple(&mut self, first: u32) -> Option<u32> {
        if !self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            return Some(first);
        }
        let start = self.exprs[first as usize].start;
        let mut items: Vec<u32> = vec![first];
        let mut count = 1u32;
        let mut end = self.exprs[first as usize].end;
        while self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            self.bump()?;
            if self.at_eol()
                || self.peek().is_some_and(|index| {
                    self.is_punct_tok(index, b')')
                        || self.is_punct_tok(index, b']')
                        || self.is_punct_tok(index, b'}')
                        || self.is_punct_tok(index, b':')
                        || self.is_punct_tok(index, b';')
                        || self.is_punct_tok(index, b'=')
                })
            {
                break;
            }
            let item = self.parse_target_item()?;
            end = self.exprs[item as usize].end;
            items.push(item);
            count += 1;
        }
        let elems_start = self.elems.len() as u32;
        self.elems.extend(items);
        Some(self.mk((EK::Tuple, start, end, NONE, elems_start, count, NONE)))
    }

    fn parse_display_item(&mut self, allow_star: bool) -> Option<u32> {
        if allow_star
            && let Some(index) = self.peek()
            && self.is_punct_tok(index, b'*')
            && !self.peek2_is_punct(index, b'*')
        {
            let star = self.bump()?;
            let inner = self.parse_conditional()?;
            let (start, _) = self.tok_range(star);
            let end = self.exprs[inner as usize].end;
            return Some(self.mk((EK::Starred, start, end, star as u32, inner, NONE, NONE)));
        }
        self.parse_conditional()
    }

    fn parse_brace_display(&mut self) -> Option<u32> {
        let open = self.bump()?;
        let (start, _) = self.tok_range(open);
        self.nest += 1;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b'}'))
        {
            let close = self.bump()?;
            self.nest -= 1;
            let end = self.toks[close].end;
            return Some(self.mk((EK::Dict, start, end, NONE, NONE, 0, NONE)));
        }
        // Dict-first forms: `**rest` entries and `key: value` pairs.
        let is_dstar = self.peek().is_some_and(|index| {
            self.is_punct_tok(index, b'*') && self.peek2_is_punct(index, b'*')
        });
        if is_dstar {
            let mut pair_items: Vec<(u32, u32)> = Vec::new();
            let mut count = 0u32;
            loop {
                if self.peek().is_some_and(|index| {
                    self.is_punct_tok(index, b'*') && self.peek2_is_punct(index, b'*')
                }) {
                    self.bump()?;
                    self.bump()?;
                    let value = self.parse_conditional()?;
                    pair_items.push((NONE, value));
                } else {
                    let key = self.parse_conditional()?;
                    self.expect_punct(b':')?;
                    let pair_value = self.parse_conditional()?;
                    pair_items.push((key, pair_value));
                }
                count += 1;
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b','))
                {
                    self.bump()?;
                    if self
                        .peek()
                        .is_some_and(|index| self.is_punct_tok(index, b'}'))
                    {
                        break;
                    }
                    continue;
                }
                break;
            }
            let close = self.expect_punct(b'}')?;
            self.nest -= 1;
            let end = self.toks[close].end;
            let pairs_start = self.pairs.len() as u32;
            self.pairs.extend(pair_items);
            return Some(self.mk((EK::Dict, start, end, NONE, pairs_start, count, NONE)));
        }
        let first = self.parse_display_item(true)?;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b':'))
        {
            // Dictionary display or comprehension.
            self.bump()?;
            let value = self.parse_conditional()?;
            if self.at_comp_start() {
                let frame = self.push_frame("dictionary_comprehension", start);
                let (clauses, count) = self.parse_comp_clauses()?;
                let close = self.expect_punct(b'}')?;
                self.nest -= 1;
                let end = self.toks[close].end;
                self.fix_comp_range(frame, start, end);
                self.pop_frame(frame, end);
                let pair_at = self.pairs.len() as u32;
                self.pairs.push((first, value));
                return Some(self.mk((EK::Comprehension, start, end, 1, pair_at, clauses, count)));
            }
            let mut pair_items: Vec<(u32, u32)> = vec![(first, value)];
            let mut count = 1u32;
            while self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b','))
            {
                self.bump()?;
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b'}'))
                {
                    break;
                }
                if self.peek().is_some_and(|index| {
                    self.is_punct_tok(index, b'*') && self.peek2_is_punct(index, b'*')
                }) {
                    self.bump()?;
                    self.bump()?;
                    let starred_value = self.parse_conditional()?;
                    pair_items.push((NONE, starred_value));
                    count += 1;
                    continue;
                }
                let key = self.parse_conditional()?;
                self.expect_punct(b':')?;
                let pair_value = self.parse_conditional()?;
                pair_items.push((key, pair_value));
                count += 1;
            }
            let close = self.expect_punct(b'}')?;
            self.nest -= 1;
            let end = self.toks[close].end;
            let pairs_start = self.pairs.len() as u32;
            self.pairs.extend(pair_items);
            return Some(self.mk((EK::Dict, start, end, NONE, pairs_start, count, NONE)));
        }
        if self.at_comp_start() {
            let frame = self.push_frame("set_comprehension", start);
            let (clauses, count) = self.parse_comp_clauses()?;
            let close = self.expect_punct(b'}')?;
            self.nest -= 1;
            let end = self.toks[close].end;
            self.fix_comp_range(frame, start, end);
            self.pop_frame(frame, end);
            return Some(self.mk((EK::Comprehension, start, end, NONE, first, clauses, count)));
        }
        let mut items: Vec<u32> = vec![first];
        let mut count = 1u32;
        while self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            self.bump()?;
            if self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b'}'))
            {
                break;
            }
            let item = self.parse_display_item(true)?;
            items.push(item);
            count += 1;
        }
        let close = self.expect_punct(b'}')?;
        self.nest -= 1;
        let end = self.toks[close].end;
        let elems_start = self.elems.len() as u32;
        self.elems.extend(items);
        Some(self.mk((EK::Set, start, end, NONE, elems_start, count, NONE)))
    }

    // ---- AST helpers ----

    /// All identifier tokens in a byte range (the engine's subtree identifier walk).
    fn identifiers_in(&self, start: u32, end: u32, out: &mut Vec<(u32, String)>) {
        let from = self.toks.partition_point(|token| token.start < start);
        for token in &self.toks[from..] {
            if token.start >= end {
                break;
            }
            if token.start >= start
                && token.kind == Tok::Word
                && !is_hard_keyword(self.tok_text_of(token))
            {
                out.push((token.start, self.tok_text_of(token).to_owned()));
            }
        }
    }

    fn tok_text_of(&self, token: &Token) -> &'a str {
        &self.text[token.start as usize..token.end as usize]
    }

    fn children_of(&self, id: u32) -> Vec<u32> {
        let expr = &self.exprs[id as usize];
        let mut out = Vec::new();
        let push = |value: u32, out: &mut Vec<u32>| {
            if value != NONE {
                out.push(value);
            }
        };
        match expr.kind {
            EK::Ident | EK::Leaf => {}
            EK::Attr | EK::Starred | EK::Paren | EK::Unary | EK::Await => push(expr.x, &mut out),
            EK::Binary => {
                push(expr.x, &mut out);
                push(expr.y, &mut out);
            }
            EK::Conditional => {
                push(expr.x, &mut out);
                push(expr.y, &mut out);
                push(expr.z, &mut out);
            }
            EK::Call => {
                push(expr.x, &mut out);
                for arg in &self.args[expr.y as usize..(expr.y + expr.z) as usize] {
                    out.push(arg.expr);
                }
            }
            EK::Subscript => {
                push(expr.x, &mut out);
                for &child in &self.elems[expr.y as usize..(expr.y + expr.z) as usize] {
                    out.push(child);
                }
            }
            EK::Slice => {
                for value in [expr.x, expr.y, expr.z] {
                    push(value, &mut out);
                }
            }
            EK::List | EK::Tuple | EK::Set => {
                if expr.x != NONE {
                    for &child in &self.elems[expr.x as usize..(expr.x + expr.y) as usize] {
                        out.push(child);
                    }
                }
            }
            EK::Dict => {
                if expr.x != NONE {
                    for &(key, value) in &self.pairs[expr.x as usize..(expr.x + expr.y) as usize] {
                        push(key, &mut out);
                        push(value, &mut out);
                    }
                }
            }
            EK::StrLit => {
                if expr.x != NONE {
                    for &child in &self.elems[expr.x as usize..(expr.x + expr.y) as usize] {
                        out.push(child);
                    }
                }
            }
            EK::Lambda => {
                if expr.y != NONE {
                    for &child in &self.elems[expr.y as usize..(expr.y + expr.z) as usize] {
                        out.push(child);
                    }
                }
                push(expr.x, &mut out);
            }
            EK::Comprehension => {
                if expr.tok == 1 {
                    let (key, value) = self.pairs[expr.x as usize];
                    push(key, &mut out);
                    push(value, &mut out);
                } else {
                    push(expr.x, &mut out);
                }
                for clause in &self.comps[expr.y as usize..(expr.y + expr.z) as usize] {
                    out.push(clause.target);
                    out.push(clause.iter);
                    for &cond in &self.elems
                        [clause.conds as usize..(clause.conds + clause.cond_count) as usize]
                    {
                        out.push(cond);
                    }
                }
            }
            EK::Yield => push(expr.x, &mut out),
            EK::Named => push(expr.x, &mut out),
        }
        out
    }

    fn written_names_of(&self, id: u32) -> Vec<String> {
        let mut out = Vec::new();
        self.collect_written_names(id, &mut out);
        out
    }

    fn collect_written_names(&self, id: u32, out: &mut Vec<String>) {
        let expr = &self.exprs[id as usize];
        match expr.kind {
            EK::Ident => {
                out.push(self.tok_text(expr.tok as usize).to_owned());
            }
            EK::Attr | EK::Subscript => {}
            _ => {
                for child in self.children_of(id) {
                    self.collect_written_names(child, out);
                }
            }
        }
    }

    fn written_attributes_of(&self, id: u32) -> Vec<(String, String)> {
        let mut out = Vec::new();
        self.collect_written_attributes(id, &mut out);
        out
    }

    fn collect_written_attributes(&self, id: u32, out: &mut Vec<(String, String)>) {
        let expr = &self.exprs[id as usize];
        if expr.kind == EK::Attr {
            let object = &self.exprs[expr.x as usize];
            if object.kind == EK::Ident {
                out.push((
                    self.tok_text(object.tok as usize).to_owned(),
                    self.tok_text(expr.tok as usize).to_owned(),
                ));
            }
            return;
        }
        for child in self.children_of(id) {
            self.collect_written_attributes(child, out);
        }
    }

    /// Callee text when every branch of a conditional calls the same callee.
    fn agreeing_callee(&self, id: u32) -> Option<String> {
        let expr = &self.exprs[id as usize];
        match expr.kind {
            EK::Call => {
                let func = &self.exprs[expr.x as usize];
                match func.kind {
                    EK::Ident | EK::Attr => Some(self.text_of(func.start, func.end).to_owned()),
                    _ => None,
                }
            }
            EK::Conditional => {
                let first = self.agreeing_callee(expr.x)?;
                let second = self.agreeing_callee(expr.z)?;
                (first == second).then_some(first)
            }
            _ => None,
        }
    }

    /// Whether the bytes before `start` end with the `await` keyword.
    fn awaited_call(&self, start: u32) -> bool {
        let before = self.src[..(start as usize).min(self.src.len())].trim_ascii_end();
        before.strip_suffix(b"await").is_some_and(|head| {
            before.len() < start as usize
                && !head.last().is_some_and(|byte| {
                    byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80
                })
        })
    }

    /// Tagged chain form of a long qualifier, mirroring `tagged_chain` over the AST.
    fn tagged_qualifier(&self, object: u32) -> Option<String> {
        fn is_step(text: &str) -> bool {
            !text.is_empty()
                && text.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(byte, b'_' | b'#' | b'$' | b':')
                        || byte >= 0x80
                })
        }
        // (name, is_call), tail first.
        let mut steps: Vec<(String, bool)> = Vec::new();
        let mut node = object;
        loop {
            if steps.len() >= 32 {
                return None;
            }
            let expr = &self.exprs[node as usize];
            match expr.kind {
                EK::Call => {
                    let func = &self.exprs[expr.x as usize];
                    if func.kind == EK::Attr {
                        steps.push((self.tok_text(func.tok as usize).to_owned(), true));
                        node = func.x;
                    } else {
                        steps.push((self.text_of(func.start, func.end).to_owned(), true));
                        break;
                    }
                }
                EK::Attr => {
                    steps.push((self.tok_text(expr.tok as usize).to_owned(), false));
                    node = expr.x;
                }
                _ => {
                    steps.push((self.text_of(expr.start, expr.end).to_owned(), false));
                    break;
                }
            }
        }
        if steps.len() < 2 || steps.iter().any(|(name, _)| !is_step(name)) {
            return None;
        }
        let mut tagged = String::from(crate::domain::facts::CHAIN_QUALIFIER_PREFIX);
        for (index, (name, call)) in steps.iter().rev().enumerate() {
            if index > 0 {
                tagged.push(',');
            }
            tagged.push_str(name);
            if *call {
                tagged.push_str("()");
            }
        }
        Some(tagged)
    }

    /// Qualifier for a reference on an attribute chain: the object text past
    /// the text budget becomes its tagged chain form when one exists, else
    /// the clipped text (never dropped), mirroring the engine.
    fn qualifier_of(&self, object: u32) -> Option<String> {
        let (start, end) = self.expr_range(object);
        let text = self.text_of(start, end);
        if text.len() > crate::domain::facts::QUALIFIER_TEXT_BUDGET
            && text
                .chars()
                .nth(crate::domain::facts::QUALIFIER_TEXT_BUDGET)
                .is_some()
            && let Some(tagged) = self.tagged_qualifier(object)
        {
            return Some(tagged);
        }
        Some(crate::domain::facts::clip_space(
            text,
            crate::domain::facts::QUALIFIER_TEXT_BUDGET,
        ))
    }

    fn arity_of_call(&self, id: u32) -> u8 {
        let expr = &self.exprs[id as usize];
        let mut count = expr.z as usize;
        // A bare generator expression flattens into the argument list: the
        // engine counts the element plus every for/if clause as children.
        if count == 1 && self.args[expr.y as usize].bare_genexp {
            let comp = &self.exprs[self.args[expr.y as usize].expr as usize];
            let mut clause_count = 1usize;
            for index in comp.y..(comp.y + comp.z) {
                clause_count += 1 + self.comps[index as usize].cond_count as usize;
            }
            count = clause_count;
        }
        u8::try_from(count).unwrap_or(crate::domain::facts::NO_ARITY - 1)
    }

    // ---- walker ----

    fn emit_ref(
        &mut self,
        name: String,
        kind: RefKind,
        qualifier: Option<String>,
        tok: usize,
        arity: u8,
    ) -> Option<()> {
        self.tick()?;
        let token = self.toks[tok];
        self.refs.push(RawRef {
            name,
            kind,
            qualifier,
            byte: token.start,
            line: token.line,
            arity,
            in_list: false,
            in_default: self.in_default > 0,
        });
        Some(())
    }

    /// A direct identifier or attribute in a value position (`@reference.value`
    /// callback patterns): identifiers emit here, attributes walk normally.
    fn direct_value(&mut self, id: u32) -> Option<()> {
        if self.exprs[id as usize].kind == EK::Ident {
            let tok = self.exprs[id as usize].tok as usize;
            let name = self.tok_text(tok).to_owned();
            return self.emit_ref(
                name,
                RefKind::Value,
                None,
                tok,
                crate::domain::facts::NO_ARITY,
            );
        }
        self.walk(id)
    }

    /// Reference on an attribute name with the given kind (`Value`, `Call`,
    /// `Type`, `Inherit`): dropped when a long qualifier has no tagged form.
    fn emit_attr_ref(&mut self, id: u32, kind: RefKind, arity: u8) -> Option<()> {
        let expr = &self.exprs[id as usize];
        let qualifier = self.qualifier_of(expr.x)?;
        let name = self.tok_text(expr.tok as usize).to_owned();
        self.emit_ref(name, kind, Some(qualifier), expr.tok as usize, arity)
    }

    fn walk(&mut self, id: u32) -> Option<()> {
        let expr = self.exprs[id as usize];
        match expr.kind {
            EK::Ident | EK::Leaf => Some(()),
            EK::StrLit => {
                for index in expr.x..(expr.x + expr.y) {
                    let child = self.elems[index as usize];
                    self.walk(child)?;
                }
                Some(())
            }
            EK::Attr => {
                self.emit_attr_ref(id, RefKind::Value, crate::domain::facts::NO_ARITY)?;
                self.walk(expr.x)
            }
            EK::Call => self.walk_call(id),
            EK::Subscript => {
                self.env_subscript(id)?;
                self.walk(expr.x)?;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    self.walk(child)?;
                }
                Some(())
            }
            EK::Slice => {
                for part in [expr.x, expr.y, expr.z] {
                    if part != NONE {
                        self.walk(part)?;
                    }
                }
                Some(())
            }
            EK::Binary => {
                self.walk(expr.x)?;
                self.walk(expr.y)
            }
            EK::Unary | EK::Await | EK::Yield => {
                if expr.x != NONE {
                    self.walk(expr.x)?;
                }
                Some(())
            }
            EK::Conditional => {
                self.walk(expr.x)?;
                self.walk(expr.y)?;
                self.walk(expr.z)
            }
            EK::Lambda => {
                self.in_default += 1;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    self.walk(child)?;
                }
                self.in_default -= 1;
                self.walk(expr.x)
            }
            EK::List => {
                for index in expr.x..(expr.x + expr.y) {
                    let child = self.elems[index as usize];
                    if self.exprs[child as usize].kind == EK::Ident {
                        let tok = self.exprs[child as usize].tok as usize;
                        let name = self.tok_text(tok).to_owned();
                        self.emit_ref(
                            name,
                            RefKind::Value,
                            None,
                            tok,
                            crate::domain::facts::NO_ARITY,
                        )?;
                        if let Some(last) = self.refs.last_mut() {
                            last.in_list = true;
                        }
                    } else {
                        self.walk(child)?;
                    }
                }
                Some(())
            }
            EK::Tuple | EK::Set => {
                for index in expr.x..(expr.x + expr.y) {
                    let child = self.elems[index as usize];
                    self.walk(child)?;
                }
                Some(())
            }
            EK::Dict => {
                for index in expr.x..(expr.x + expr.y) {
                    let (key, value) = self.pairs[index as usize];
                    if key != NONE {
                        self.walk(key)?;
                        self.direct_value(value)?;
                    } else {
                        self.walk(value)?;
                    }
                }
                Some(())
            }
            EK::Starred | EK::Paren => self.walk(expr.x),
            EK::Comprehension => {
                if expr.tok == 1 {
                    let (key, value) = self.pairs[expr.x as usize];
                    self.walk(key)?;
                    self.direct_value(value)?;
                } else {
                    self.walk(expr.x)?;
                }
                for index in expr.y..(expr.y + expr.z) {
                    let clause = self.comps[index as usize];
                    self.walk_target(clause.target, RefKind::Write)?;
                    self.walk(clause.iter)?;
                    for cond_index in clause.conds..(clause.conds + clause.cond_count) {
                        let condition = self.elems[cond_index as usize];
                        self.walk(condition)?;
                    }
                }
                Some(())
            }
            EK::Named => {
                let target_tok = expr.tok as usize;
                let token = self.toks[target_tok];
                self.tick()?;
                self.pp_writes.push(PpWrite {
                    position: token.start,
                    names: vec![self.tok_text(target_tok).to_owned()],
                    attributes: Vec::new(),
                    optional_left: None,
                    optional_none_chain: false,
                    try_frame: None,
                    typing_type_checking: false,
                });
                self.list_captures.push(ListCapture {
                    start: token.start,
                    end: token.end,
                    lambda_param: false,
                });
                self.walk(expr.x)
            }
        }
    }

    fn walk_call(&mut self, id: u32) -> Option<()> {
        let expr = self.exprs[id as usize];
        let arity = self.arity_of_call(id);
        let func = self.exprs[expr.x as usize];
        match func.kind {
            EK::Ident => {
                let name = self.tok_text(func.tok as usize).to_owned();
                self.emit_ref(name, RefKind::Call, None, func.tok as usize, arity)?;
            }
            EK::Attr => {
                self.emit_attr_ref(expr.x, RefKind::Call, arity)?;
                self.walk(func.x)?;
            }
            _ => {
                self.walk(expr.x)?;
            }
        }
        self.env_call(id)?;
        for index in expr.y..(expr.y + expr.z) {
            let arg = self.args[index as usize];
            match arg.kind {
                ArgKind::Kw => {
                    self.direct_value(arg.expr)?;
                }
                ArgKind::Pos => {
                    self.direct_value(arg.expr)?;
                }
                ArgKind::Star | ArgKind::KwStar => {
                    self.walk(arg.expr)?;
                }
            }
        }
        Some(())
    }

    fn os_environ_object(&self, id: u32) -> bool {
        let expr = &self.exprs[id as usize];
        expr.kind == EK::Attr
            && self.tok_text(expr.tok as usize) == "environ"
            && self.exprs[expr.x as usize].kind == EK::Ident
            && self.tok_text(self.exprs[expr.x as usize].tok as usize) == "os"
    }

    fn env_name_of(&mut self, arg: u32, line: u32, position: u32) -> Option<()> {
        let expr = &self.exprs[arg as usize];
        if expr.kind != EK::StrLit || expr.z == 1 {
            return Some(());
        }
        let (start, end) = self.expr_range(arg);
        let raw = self.text_of(start, end).trim();
        let name = raw
            .trim_matches(|ch| matches!(ch, '"' | '\'' | '`'))
            .to_owned();
        self.tick()?;
        self.envs.push(RawEnv {
            name,
            line,
            position,
        });
        Some(())
    }

    fn env_call(&mut self, id: u32) -> Option<()> {
        let expr = &self.exprs[id as usize];
        let func = &self.exprs[expr.x as usize];
        if func.kind != EK::Attr {
            return Some(());
        }
        let attr = self.tok_text(func.tok as usize);
        let matched = (attr == "getenv"
            && self.exprs[func.x as usize].kind == EK::Ident
            && self.tok_text(self.exprs[func.x as usize].tok as usize) == "os")
            || (attr == "get" && self.os_environ_object(func.x));
        if !matched || expr.z == 0 {
            return Some(());
        }
        let first = self.args[expr.y as usize];
        if first.kind != ArgKind::Pos {
            return Some(());
        }
        let line = self.line_of_byte(expr.start);
        self.env_name_of(first.expr, line, expr.start)
    }

    fn env_subscript(&mut self, id: u32) -> Option<()> {
        let expr = &self.exprs[id as usize];
        if !self.os_environ_object(expr.x) || expr.z != 1 {
            return Some(());
        }
        let slice = self.elems[expr.y as usize];
        let line = self.line_of_byte(expr.start);
        self.env_name_of(slice, line, expr.start)
    }

    /// Type-context walk: annotations and base-class type expressions.
    fn walk_type(&mut self, id: u32) -> Option<()> {
        let expr = self.exprs[id as usize];
        match expr.kind {
            EK::Ident => {
                let tok = expr.tok as usize;
                let name = self.tok_text(tok).to_owned();
                self.emit_ref(
                    name,
                    RefKind::Type,
                    None,
                    tok,
                    crate::domain::facts::NO_ARITY,
                )
            }
            EK::Attr => {
                self.emit_attr_ref(id, RefKind::Type, crate::domain::facts::NO_ARITY)?;
                self.walk(expr.x)
            }
            EK::Subscript => {
                let head_is_ident = self.exprs[expr.x as usize].kind == EK::Ident;
                self.walk(expr.x)?;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    if head_is_ident {
                        self.walk_generic_arg(child)?;
                    } else {
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Slice => {
                for part in [expr.x, expr.y, expr.z] {
                    if part != NONE {
                        self.walk_generic(part)?;
                    }
                }
                Some(())
            }
            EK::Binary => {
                self.walk_generic(expr.x)?;
                self.walk_generic(expr.y)
            }
            EK::Tuple | EK::List | EK::Set => {
                for index in expr.x..(expr.x + expr.y) {
                    let child = self.elems[index as usize];
                    self.walk_type(child)?;
                }
                Some(())
            }
            EK::Paren => self.walk_type(expr.x),
            EK::StrLit | EK::Leaf => Some(()),
            _ => self.walk(id),
        }
    }

    /// One generic-type argument: the engine wraps arguments in `type` nodes,
    /// so an attribute argument is a Type reference while a bare name is silent.
    fn walk_generic_arg(&mut self, id: u32) -> Option<()> {
        let expr = self.exprs[id as usize];
        match expr.kind {
            EK::Ident => {
                let tok = expr.tok as usize;
                let name = self.tok_text(tok).to_owned();
                self.emit_ref(
                    name,
                    RefKind::Type,
                    None,
                    tok,
                    crate::domain::facts::NO_ARITY,
                )
            }
            EK::Leaf | EK::StrLit => Some(()),
            EK::Attr => {
                self.emit_attr_ref(id, RefKind::Type, crate::domain::facts::NO_ARITY)?;
                self.walk(expr.x)
            }
            EK::Subscript => {
                let head_is_ident = self.exprs[expr.x as usize].kind == EK::Ident;
                self.walk(expr.x)?;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    if head_is_ident {
                        self.walk_generic_arg(child)?;
                    } else {
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Slice => {
                for part in [expr.x, expr.y, expr.z] {
                    if part != NONE {
                        self.walk_generic(part)?;
                    }
                }
                Some(())
            }
            EK::Binary => {
                self.walk_generic(expr.x)?;
                self.walk_generic(expr.y)
            }
            EK::List => {
                if expr.x != NONE {
                    for index in expr.x..(expr.x + expr.y) {
                        let child = self.elems[index as usize];
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Tuple | EK::Set => {
                if expr.x != NONE {
                    for index in expr.x..(expr.x + expr.y) {
                        let child = self.elems[index as usize];
                        self.walk_generic_arg(child)?;
                    }
                }
                Some(())
            }
            EK::Paren | EK::Starred => self.walk_generic_arg(expr.x),
            _ => self.walk(id),
        }
    }

    /// Generic argument reached through an unwrapped context (union member,
    /// attribute-headed subscript): bare names still surface as types, but
    /// attributes only as plain value references.
    fn walk_generic_arg_loose(&mut self, id: u32) -> Option<()> {
        let expr = self.exprs[id as usize];
        match expr.kind {
            EK::Ident => {
                let tok = expr.tok as usize;
                let name = self.tok_text(tok).to_owned();
                self.emit_ref(
                    name,
                    RefKind::Type,
                    None,
                    tok,
                    crate::domain::facts::NO_ARITY,
                )
            }
            EK::Leaf | EK::StrLit => Some(()),
            EK::Attr => self.walk(id),
            EK::Subscript => {
                let head_is_ident = self.exprs[expr.x as usize].kind == EK::Ident;
                self.walk(expr.x)?;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    if head_is_ident {
                        self.walk_generic_arg_loose(child)?;
                    } else {
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Slice => {
                for part in [expr.x, expr.y, expr.z] {
                    if part != NONE {
                        self.walk_generic(part)?;
                    }
                }
                Some(())
            }
            EK::Binary => {
                self.walk_generic(expr.x)?;
                self.walk_generic(expr.y)
            }
            EK::List => {
                if expr.x != NONE {
                    for index in expr.x..(expr.x + expr.y) {
                        let child = self.elems[index as usize];
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Tuple | EK::Set => {
                if expr.x != NONE {
                    for index in expr.x..(expr.x + expr.y) {
                        let child = self.elems[index as usize];
                        self.walk_generic_arg_loose(child)?;
                    }
                }
                Some(())
            }
            EK::Paren => self.walk(expr.x),
            EK::Starred => self.walk_generic_arg_loose(expr.x),
            _ => self.walk(id),
        }
    }

    /// Inside a generic argument list or union: the engine query has no
    /// `(type (identifier))` capture there, so bare names are silent and
    /// attributes surface as plain value references.
    fn walk_generic(&mut self, id: u32) -> Option<()> {
        let expr = self.exprs[id as usize];
        match expr.kind {
            EK::Ident | EK::Leaf | EK::StrLit => Some(()),
            EK::Attr => self.walk(id),
            EK::Subscript => {
                let head_is_ident = self.exprs[expr.x as usize].kind == EK::Ident;
                self.walk(expr.x)?;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    if head_is_ident {
                        self.walk_generic_arg_loose(child)?;
                    } else {
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Slice => {
                for part in [expr.x, expr.y, expr.z] {
                    if part != NONE {
                        self.walk_generic(part)?;
                    }
                }
                Some(())
            }
            EK::Binary => {
                self.walk_generic(expr.x)?;
                self.walk_generic(expr.y)
            }
            EK::Tuple | EK::List | EK::Set => {
                if expr.x != NONE {
                    for index in expr.x..(expr.x + expr.y) {
                        let child = self.elems[index as usize];
                        self.walk_generic(child)?;
                    }
                }
                Some(())
            }
            EK::Paren => self.walk(expr.x),
            EK::Starred => self.walk_generic(expr.x),
            _ => self.walk(id),
        }
    }

    /// Load walk of an assignment or pattern target: bare identifiers are
    /// writes (no reference), only the outermost attribute inherits the target role.
    fn walk_target(&mut self, id: u32, access: RefKind) -> Option<()> {
        let expr = self.exprs[id as usize];
        match expr.kind {
            EK::Ident | EK::Leaf => Some(()),
            EK::Attr => {
                self.emit_attr_ref(id, access, crate::domain::facts::NO_ARITY)?;
                self.walk(expr.x)
            }
            EK::Subscript => {
                self.env_subscript(id)?;
                self.walk(expr.x)?;
                for index in expr.y..(expr.y + expr.z) {
                    let child = self.elems[index as usize];
                    self.walk(child)?;
                }
                Some(())
            }
            EK::List | EK::Tuple | EK::Set => {
                for index in expr.x..(expr.x + expr.y) {
                    let child = self.elems[index as usize];
                    self.walk_target(child, access)?;
                }
                Some(())
            }
            EK::Starred | EK::Paren => self.walk_target(expr.x, access),
            _ => bail(),
        }
    }

    fn valid_target(&self, id: u32) -> bool {
        let expr = &self.exprs[id as usize];
        match expr.kind {
            EK::Ident | EK::Attr | EK::Subscript => true,
            EK::List | EK::Tuple | EK::Set => (expr.x..(expr.x + expr.y))
                .all(|index| self.valid_target(self.elems[index as usize])),
            EK::Starred | EK::Paren => self.valid_target(expr.x),
            _ => false,
        }
    }

    // ---- statement parser ----

    fn end_line_of(&self, end: u32) -> u32 {
        if end == 0 {
            return 1;
        }
        self.line_starts.partition_point(|&start| start < end) as u32
    }

    fn parse_module(&mut self) -> Option<()> {
        let frame = self.push_frame("module", 0);
        let (sigs, _, _, docstring) = self.parse_statements(0, Ctx::Module)?;
        if self.peek().is_some() {
            return bail();
        }
        self.module_docstring = docstring;
        let _ = sigs;
        let end = u32::try_from(self.src.len()).unwrap_or(u32::MAX);
        self.pop_frame(frame, end);
        Some(())
    }

    /// Parse statements at one indent level. Returns statement signatures,
    /// the last statement end, and the first statement's docstring candidate.
    fn parse_statements(&mut self, level: u32, ctx: Ctx) -> Option<StmtBlock> {
        let mut sigs = Vec::new();
        let mut kinds: Vec<&'static str> = Vec::new();
        let mut end = 0u32;
        let mut docstring = None;
        let mut first = true;
        // A comment before the first statement makes the docstring lookup miss
        // in the engine (its first named child is the comment).
        let first_is_comment = self.toks.get(self.pos).is_some_and(|token| {
            token.kind == Tok::LineComment
                && self
                    .line_indent
                    .get(token.line as usize)
                    .copied()
                    .unwrap_or(0)
                    >= level
        });
        while let Some(index) = self.peek() {
            let indent = self.indent_of(index);
            if indent < level {
                break;
            }
            if indent > level {
                return bail();
            }
            if self.toks[index].kind == Tok::Word
                && matches!(self.tok_text(index), "elif" | "else" | "except" | "finally")
            {
                return bail();
            }
            if let Some(index) = self.peek() {
                self.last_line = self.toks[index].line;
            }
            let outs = self.parse_statement(level, ctx)?;
            for out in outs {
                self.stmt_ends.push(out.end);
                if let Some(frame_id) = self
                    .frame_stack
                    .iter()
                    .rev()
                    .copied()
                    .find(|&id| matches!(self.frames[id].kind, "block" | "module"))
                {
                    self.frames[frame_id].stmt_count += 1;
                }
                if first && !first_is_comment {
                    docstring = out.docstring;
                }
                first = false;
                end = out.end;
                kinds.push(out.kind);
                sigs.push(out.sig);
            }
        }
        Some((sigs, kinds, end, docstring))
    }

    /// The engine block end includes trailing comment children after the last
    /// statement (same-line or indented at least to the block level).
    fn comment_extended_end(&self, end: u32, min_indent: u32) -> u32 {
        let mut extended = end;
        for (index, token) in self.toks.iter().enumerate().skip(self.pos) {
            if token.kind != Tok::LineComment {
                break;
            }
            if token.line == self.last_line || self.indent_of(index) >= min_indent {
                extended = token.end;
            } else {
                break;
            }
        }
        extended
    }

    fn parse_suite(&mut self, owner_indent: u32, ctx: Ctx) -> Option<SuiteOut> {
        // The colon is consumed by the caller.
        let same_line = self
            .peek()
            .is_some_and(|index| self.toks[index].line == self.last_line);
        let frame = self.push_frame("block", 0);
        if same_line {
            let first = self.peek()?;
            let block_start = self.toks[first].start;
            self.frames[frame].start = block_start;
            let outs = self.parse_simple_line(ctx, true)?;
            let sigs: Vec<StmtSig> = outs.iter().map(|out| out.sig.clone()).collect();
            let kinds: Vec<&'static str> = outs.iter().map(|out| out.kind).collect();
            let end = outs.last().map_or(block_start, |out| out.end);
            let end = self.comment_extended_end(end, u32::MAX);
            let docstring = outs.first().and_then(|out| out.docstring.clone());
            self.pop_frame(frame, end);
            return Some(SuiteOut {
                block_start,
                block_end: end,
                sigs,
                kinds,
                docstring,
            });
        }
        let Some(first) = self.peek() else {
            return bail();
        };
        let indent = self.indent_of(first);
        if indent <= owner_indent {
            return bail();
        }
        let block_start = self.toks[first].start;
        self.frames[frame].start = block_start;
        let (sigs, kinds, end, docstring) = self.parse_statements(indent, ctx)?;
        if sigs.is_empty() {
            return bail();
        }
        let end = self.comment_extended_end(end, indent);
        self.pop_frame(frame, end);
        Some(SuiteOut {
            block_start,
            block_end: end,
            sigs,
            kinds,
            docstring,
        })
    }

    /// One or more `;`-separated simple statements on one logical line.
    fn parse_simple_line(&mut self, ctx: Ctx, simple_only: bool) -> Option<Vec<StmtOut>> {
        let mut outs = Vec::new();
        loop {
            let out = self.parse_simple_stmt(ctx, simple_only)?;
            outs.push(out);
            if let Some(index) = self.peek()
                && self.is_punct_tok(index, b';')
                && self.toks[index].line == self.last_line
            {
                self.bump()?;
                if self.at_eol() || self.peek().is_none() {
                    break;
                }
                continue;
            }
            break;
        }
        Some(outs)
    }

    fn expect_eol(&mut self) -> Option<()> {
        if self.at_eol() || self.peek().is_none() {
            return Some(());
        }
        if let Some(index) = self.peek()
            && self.is_punct_tok(index, b';')
        {
            return Some(());
        }
        bail()
    }

    fn parse_statement(&mut self, level: u32, ctx: Ctx) -> Option<Vec<StmtOut>> {
        let first = self.peek()?;
        // Decorators: one or more `@expr` lines before a definition.
        if self.is_punct_tok(first, b'@') {
            return self.parse_decorated(level, ctx);
        }
        if self.toks[first].kind == Tok::Word {
            match self.tok_text(first) {
                "async" => {
                    let second = self.next_code(first + 1)?;
                    if self.toks[second].line != self.toks[first].line
                        || self.toks[second].kind != Tok::Word
                    {
                        return bail();
                    }
                    return match self.tok_text(second) {
                        "def" => {
                            let mut out = self.parse_function(true, "", false, None)?;
                            out.kind = "function_definition";
                            Some(vec![out])
                        }
                        "for" => Some(vec![self.parse_for(true, level)?]),
                        "with" => Some(vec![self.parse_with(true, level)?]),
                        _ => bail(),
                    };
                }
                "def" => {
                    let mut out = self.parse_function(false, "", false, None)?;
                    out.kind = "function_definition";
                    return Some(vec![out]);
                }
                "class" => {
                    let mut out = self.parse_class("", false, None)?;
                    out.kind = "class_definition";
                    return Some(vec![out]);
                }
                "if" => return Some(vec![self.parse_if(level)?]),
                "while" => return Some(vec![self.parse_while(level)?]),
                "for" => return Some(vec![self.parse_for(false, level)?]),
                "try" => return Some(vec![self.parse_try(level)?]),
                "with" => return Some(vec![self.parse_with(false, level)?]),
                "match" => {
                    if let Some(out) = self.try_parse_match(level)? {
                        return Some(vec![out]);
                    }
                }
                _ => {}
            }
        }
        self.parse_simple_line(ctx, false)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Module,
    FunctionBody,
    ClassBody,
    Suite,
}

struct StmtOut {
    sig: StmtSig,
    end: u32,
    docstring: Option<String>,
    /// Statement shape for structural-identity checks (`function_definition`, ...).
    kind: &'static str,
}

struct SuiteOut {
    block_start: u32,
    block_end: u32,
    sigs: Vec<StmtSig>,
    kinds: Vec<&'static str>,
    docstring: Option<String>,
}

impl<'a> Parser<'a> {
    fn last_end(&self) -> u32 {
        let mut index = self.pos;
        while index > 0 {
            index -= 1;
            if self.toks[index].kind != Tok::LineComment {
                return self.toks[index].end;
            }
        }
        0
    }

    fn at_single_equals(&self) -> bool {
        let Some(index) = self.peek() else {
            return false;
        };
        self.is_punct_tok(index, b'=')
            && !self.peek2_is_punct(index, b'=')
            && self.toks[index].line == self.last_line
    }

    /// Augmented-assignment operator token count at the cursor (`+=`, `<<=`, ...).
    fn augop_len(&self) -> Option<usize> {
        let first = self.peek()?;
        if self.toks[first].kind != Tok::Punct {
            return None;
        }
        let b1 = self.src[index_byte(&self.toks[first])];
        let second = self.next_code(first + 1)?;
        if self.toks[second].kind != Tok::Punct || self.toks[second].start != self.toks[first].end {
            return None;
        }
        let b2 = self.src[index_byte(&self.toks[second])];
        let third = self.next_code(second + 1);
        let third_eq = third.is_some_and(|index| {
            self.is_punct_tok(index, b'=') && self.toks[index].start == self.toks[second].end
        });
        match (b1, b2) {
            (b'+' | b'-' | b'*' | b'/' | b'%' | b'@' | b'&' | b'|' | b'^', b'=') if !third_eq => {
                Some(2)
            }
            (b'*', b'*') if third_eq => Some(3),
            (b'<', b'<') if third_eq => Some(3),
            (b'>', b'>') if third_eq => Some(3),
            (b'/', b'/') if third_eq => Some(3),
            _ => None,
        }
    }

    fn expect_ident_token(&mut self) -> Option<usize> {
        let index = self.peek()?;
        if self.toks[index].kind == Tok::Word && !is_hard_keyword(self.tok_text(index)) {
            self.bump()
        } else {
            bail()
        }
    }

    fn is_none_word(&self, id: u32) -> bool {
        let expr = &self.exprs[id as usize];
        expr.kind == EK::Leaf && self.tok_text(expr.tok as usize) == "None"
    }

    fn except_try_frame(&self) -> Option<usize> {
        let stack = &self.frame_stack;
        if stack.len() < 3 {
            return None;
        }
        let top = self.frames[*stack.last()?].kind;
        let below = self.frames[*stack.get(stack.len() - 2)?].kind;
        let under = self.frames[*stack.get(stack.len() - 3)?].kind;
        if top == "block" && below == "except_clause" && under == "try_statement" {
            stack.get(stack.len() - 3).copied()
        } else {
            None
        }
    }

    fn typing_type_checking_target(&self, target: u32) -> bool {
        let expr = &self.exprs[target as usize];
        expr.kind == EK::Attr
            && self.tok_text(expr.tok as usize) == "TYPE_CHECKING"
            && self.exprs[expr.x as usize].kind == EK::Ident
            && self.tok_text(self.exprs[expr.x as usize].tok as usize) == "typing"
    }

    fn push_pp_write(&mut self, target: u32, optional_left: Option<String>, none_chain: bool) {
        let (start, _) = self.expr_range(target);
        let typing = self.typing_type_checking_target(target);
        self.pp_writes.push(PpWrite {
            position: start,
            names: self.written_names_of(target),
            attributes: self.written_attributes_of(target),
            optional_left,
            optional_none_chain: none_chain,
            try_frame: self.except_try_frame(),
            typing_type_checking: typing,
        });
    }

    fn walk_assignment_rhs(&mut self, id: u32) -> Option<()> {
        self.direct_value(id)
    }

    fn callee_text(&self, call: u32) -> Option<String> {
        let expr = &self.exprs[call as usize];
        if expr.kind != EK::Call {
            return None;
        }
        let func = &self.exprs[expr.x as usize];
        match func.kind {
            EK::Ident | EK::Attr => Some(self.text_of(func.start, func.end).to_owned()),
            _ => None,
        }
    }

    fn parse_simple_stmt(&mut self, ctx: Ctx, simple_only: bool) -> Option<StmtOut> {
        let first = self.peek()?;
        if self.toks[first].kind == Tok::Word {
            let word = self.tok_text(first);
            if simple_only
                && matches!(
                    word,
                    "def" | "class" | "if" | "while" | "for" | "try" | "with" | "async" | "match"
                )
            {
                return bail();
            }
            match word {
                "import" => return self.parse_import_stmt(false),
                "from" => return self.parse_import_stmt(true),
                "global" | "nonlocal" => return self.parse_global_stmt(word == "global"),
                "return" => return self.parse_return_stmt(),
                "raise" => return self.parse_raise_stmt(),
                "assert" => return self.parse_assert_stmt(),
                "del" => return self.parse_del_stmt(),
                "pass" | "break" | "continue" => {
                    let tok = self.bump()?;
                    let end = self.toks[tok].end;
                    self.expect_eol()?;
                    return Some(StmtOut {
                        kind: if word == "pass" {
                            "pass_statement"
                        } else {
                            "other"
                        },
                        sig: StmtSig::Other,
                        end,
                        docstring: None,
                    });
                }
                "type" => {
                    if let Some(out) = self.try_parse_type_alias() {
                        return Some(out);
                    }
                }
                _ => {}
            }
        }
        if self.is_punct_tok(first, b'@') {
            return bail();
        }
        self.parse_expr_stmt(ctx)
    }

    fn parse_import_stmt(&mut self, from_import: bool) -> Option<StmtOut> {
        let kw = self.bump()?;
        let start = self.toks[kw].start;
        let line = self.toks[kw].line;
        let mut expanded: Vec<Import> = Vec::new();
        if from_import {
            // Leading dots and the module name.
            let spec_first = self.peek()?;
            let mut spec_end = self.toks[spec_first].end;
            let mut saw_dot = false;
            while self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b'.'))
            {
                let dot = self.bump()?;
                spec_end = self.toks[dot].end;
                saw_dot = true;
            }
            if self.peek().is_some_and(|index| {
                self.toks[index].kind == Tok::Word && !self.is_word_tok(index, "import")
            }) {
                let name = self.bump()?;
                spec_end = self.toks[name].end;
                while self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b'.'))
                {
                    self.bump()?;
                    let part = self.expect_ident_token()?;
                    spec_end = self.toks[part].end;
                }
            } else if !saw_dot {
                return bail();
            }
            let spec = self
                .text_of(self.toks[spec_first].start, spec_end)
                .to_owned();
            self.expect_word("import")?;
            let parenthesized = self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b'('));
            if parenthesized {
                self.bump()?;
                self.nest += 1;
            }
            loop {
                let name = if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b'*'))
                {
                    self.bump()?;
                    "*".to_owned()
                } else {
                    let tok = self.expect_ident_token()?;
                    self.tok_text(tok).to_owned()
                };
                let alias = if self.peek_word("as") {
                    self.bump()?;
                    let tok = self.expect_ident_token()?;
                    Some(Name::from(self.tok_text(tok)))
                } else {
                    None
                };
                expanded.push(Import {
                    spec: Name::from(spec.as_str()),
                    names: vec![Name::from(name.as_str())],
                    alias,
                    line,
                    reexport: false,
                    type_only: false,
                });
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b','))
                {
                    self.bump()?;
                    if parenthesized
                        && self
                            .peek()
                            .is_some_and(|index| self.is_punct_tok(index, b')'))
                    {
                        break;
                    }
                    if self.at_eol() && !parenthesized {
                        break;
                    }
                    continue;
                }
                break;
            }
            if parenthesized {
                self.expect_punct(b')')?;
                self.nest -= 1;
            }
        } else {
            loop {
                let first_tok = self.expect_ident_token()?;
                let mut spec_end = self.toks[first_tok].end;
                while self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b'.'))
                {
                    self.bump()?;
                    let part = self.expect_ident_token()?;
                    spec_end = self.toks[part].end;
                }
                let spec = self
                    .text_of(self.toks[first_tok].start, spec_end)
                    .to_owned();
                let alias = if self.peek_word("as") {
                    self.bump()?;
                    let tok = self.expect_ident_token()?;
                    Some(Name::from(self.tok_text(tok)))
                } else {
                    None
                };
                expanded.push(Import {
                    spec: Name::from(spec.as_str()),
                    names: Vec::new(),
                    alias,
                    line,
                    reexport: false,
                    type_only: false,
                });
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b','))
                {
                    self.bump()?;
                    continue;
                }
                break;
            }
        }
        let end = self.last_end();
        // The engine expands the statement text through the language hook; the
        // token parse above only validates the shape and finds the end.
        if let engine::ImportExpansion::Text(expand) = self.hooks.expand_import {
            expanded = expand(self.text_of(start, end), line, false);
        }
        let is_future = from_import
            && !expanded.is_empty()
            && expanded.iter().all(|import| import.spec == "__future__");
        if is_future {
            expanded.clear();
        }
        self.tick()?;
        self.tick()?;
        self.tick()?;
        self.imports.extend(expanded.iter().cloned());
        let direct = self
            .frame_stack
            .last()
            .is_some_and(|&id| self.frames[id].kind == "module");
        self.pp_imports.push(PpImport {
            start,
            end,
            line,
            direct,
            from_import,
            ancestors: self.ancestors(),
            expanded: expanded.clone(),
        });
        if !is_future {
            self.list_captures.push(ListCapture {
                start,
                end,
                lambda_param: false,
            });
        }
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Import(expanded),
            end,
            docstring: None,
        })
    }

    fn parse_global_stmt(&mut self, is_global: bool) -> Option<StmtOut> {
        self.bump()?;
        self.tick()?;
        loop {
            let tok = self.expect_ident_token()?;
            let name = self.tok_text(tok).to_owned();
            self.tick()?;
            if is_global {
                self.list_globals.push((self.toks[tok].start, name.clone()));
            }
            self.pp_externals.push(name);
            if self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b','))
            {
                self.bump()?;
                continue;
            }
            break;
        }
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end: self.last_end(),
            docstring: None,
        })
    }

    fn parse_return_stmt(&mut self) -> Option<StmtOut> {
        let kw = self.bump()?;
        let mut end = self.toks[kw].end;
        let mut value: Option<u32> = None;
        if !self.at_eol()
            && !self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b';'))
        {
            let expr = self.parse_tuple_expr()?;
            value = Some(expr);
            end = self.exprs[expr as usize].end;
            if self.exprs[expr as usize].kind == EK::Tuple {
                let node = self.exprs[expr as usize];
                for index in node.x..(node.x + node.y) {
                    let child = self.elems[index as usize];
                    self.walk(child)?;
                }
            } else {
                self.direct_value(expr)?;
            }
        }
        self.return_stmts.push((self.toks[kw].start, value));
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Return,
            end,
            docstring: None,
        })
    }

    fn parse_raise_stmt(&mut self) -> Option<StmtOut> {
        let kw = self.bump()?;
        let mut end = self.toks[kw].end;
        let mut not_implemented = false;
        let mut has_from = false;
        if !self.at_eol()
            && !self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b';'))
        {
            let expr = self.parse_conditional()?;
            self.walk(expr)?;
            end = self.exprs[expr as usize].end;
            let node = &self.exprs[expr as usize];
            not_implemented = (node.kind == EK::Ident
                && self.tok_text(node.tok as usize) == "NotImplementedError")
                || (node.kind == EK::Call
                    && self.exprs[node.x as usize].kind == EK::Ident
                    && self.tok_text(self.exprs[node.x as usize].tok as usize)
                        == "NotImplementedError");
            if !self.at_eol() && self.peek_word("from") {
                has_from = true;
                self.bump()?;
                let cause = self.parse_conditional()?;
                self.walk(cause)?;
                end = self.exprs[cause as usize].end;
            }
        }
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Raise(not_implemented && !has_from),
            end,
            docstring: None,
        })
    }

    fn parse_assert_stmt(&mut self) -> Option<StmtOut> {
        let kw = self.bump()?;
        let test = self.parse_conditional()?;
        self.walk(test)?;
        let mut end = self.exprs[test as usize].end;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            self.bump()?;
            let message = self.parse_conditional()?;
            self.walk(message)?;
            end = self.exprs[message as usize].end;
        }
        let _ = kw;
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn parse_del_stmt(&mut self) -> Option<StmtOut> {
        let kw = self.bump()?;
        let start = self.toks[kw].start;
        let target = self.parse_target_tuple()?;
        if !self.valid_target(target) {
            return bail();
        }
        self.tick()?;
        self.walk_target(target, RefKind::Delete)?;
        let end = self.exprs[target as usize].end;
        self.pp_writes.push(PpWrite {
            position: start,
            names: self.written_names_of(target),
            attributes: self.written_attributes_of(target),
            optional_left: None,
            optional_none_chain: false,
            try_frame: None,
            typing_type_checking: false,
        });
        self.list_captures.push(ListCapture {
            start,
            end,
            lambda_param: false,
        });
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn try_parse_type_alias(&mut self) -> Option<StmtOut> {
        // `type NAME = expr`: only when the shape is unambiguous.
        let first = self.peek()?;
        let second = self.next_code(first + 1)?;
        if self.toks[second].kind != Tok::Word || is_hard_keyword(self.tok_text(second)) {
            return None;
        }
        let third = self.next_code(second + 1)?;
        if !(self.is_punct_tok(third, b'=') && !self.peek2_is_punct(third, b'=')) {
            return None;
        }
        bail()
    }

    fn declared_type_of(&self, type_expr: u32) -> String {
        let (start, end) = self.expr_range(type_expr);
        engine::declared_type(".py", self.text_of(start, end))
            .unwrap_or_else(|| crate::domain::facts::PATTERN_BINDING.to_owned())
    }

    fn field_type_of(&self, type_expr: u32) -> String {
        let (start, end) = self.expr_range(type_expr);
        engine::declared_type(".py", self.text_of(start, end)).unwrap_or_default()
    }

    fn self_field_name(&self, target: u32) -> Option<usize> {
        let expr = &self.exprs[target as usize];
        if expr.kind == EK::Attr
            && self.exprs[expr.x as usize].kind == EK::Ident
            && self.tok_text(self.exprs[expr.x as usize].tok as usize) == "self"
        {
            Some(expr.tok as usize)
        } else {
            None
        }
    }

    fn parse_expr_stmt(&mut self, ctx: Ctx) -> Option<StmtOut> {
        let first = self.parse_conditional()?;
        if self.at_single_equals() {
            return self.parse_assignment_chain(ctx, first);
        }
        if let Some(op_len) = self.augop_len() {
            return self.parse_augmented(first, op_len);
        }
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            // Bare tuple target or expression statement.
            let target = self.continue_target_tuple(first)?;
            if self.at_single_equals() {
                return self.parse_assignment_chain(ctx, target);
            }
            // Not a target shape (e.g. a yielded tuple): a plain expression
            // statement whose elements walk as expressions.
            self.walk(target)?;
            let (_, end) = self.expr_range(target);
            self.expect_eol()?;
            return Some(StmtOut {
                kind: "other",
                sig: StmtSig::Other,
                end,
                docstring: None,
            });
        }
        if matches!(
            self.peek().map(|index| self.is_punct_tok(index, b':')),
            Some(true)
        ) && !self.peek2_is_punct(self.peek()?, b'=')
        {
            return self.parse_annotated(ctx, first);
        }
        // Plain expression statement.
        let expr = &self.exprs[first as usize];
        let end = expr.end;
        let docstring = (expr.kind == EK::StrLit && expr.z == 0).then(|| {
            self.text_of(expr.start, expr.end)
                .trim_matches(|ch| ch == '"' || ch == '\'')
                .to_owned()
        });
        self.walk(first)?;
        self.expect_eol()?;
        Some(StmtOut {
            kind: if self.exprs[first as usize].kind == EK::StrLit {
                "docstring"
            } else {
                "other"
            },
            sig: if self.exprs[first as usize].kind == EK::StrLit {
                StmtSig::Docstring
            } else {
                StmtSig::Other
            },
            end,
            docstring,
        })
    }

    fn parse_assignment_chain(&mut self, ctx: Ctx, first: u32) -> Option<StmtOut> {
        let mut targets = vec![first];
        let rhs_final;
        loop {
            self.bump()?; // '='
            self.tick()?;
            let segment = self.parse_conditional()?;
            if self.at_single_equals() {
                targets.push(segment);
                continue;
            }
            rhs_final = segment;
            break;
        }
        // Bare tuple on the right side.
        let mut rhs = rhs_final;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b','))
        {
            let node = self.exprs[rhs as usize];
            let mut items: Vec<u32> = vec![rhs];
            let mut count = 1u32;
            let mut end = node.end;
            while self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b','))
            {
                self.bump()?;
                if self.at_eol()
                    || self
                        .peek()
                        .is_some_and(|index| self.is_punct_tok(index, b';'))
                {
                    break;
                }
                let item = self.parse_conditional()?;
                end = self.exprs[item as usize].end;
                items.push(item);
                count += 1;
            }
            let elems_start = self.elems.len() as u32;
            self.elems.extend(items);
            rhs = self.mk((EK::Tuple, node.start, end, NONE, elems_start, count, NONE));
        }
        for &target in &targets {
            if !self.valid_target(target) {
                return bail();
            }
        }
        let rhs_end = self.exprs[rhs as usize].end;
        let rhs_none = self.is_none_word(rhs);
        // Per-level semantics, innermost (last target) first for bindings:
        // the engine folds patterns in query order per assignment node.
        let level_count = targets.len();
        for level in 0..level_count {
            let target = targets[level];
            let is_final = level + 1 == level_count;
            let right = if is_final { rhs } else { targets[level + 1] };
            let target_expr = self.exprs[target as usize];
            if target_expr.kind == EK::Ident {
                let name_tok = target_expr.tok as usize;
                self.apply_assignment_binding(name_tok, target, right, is_final)?;
            } else if is_final && let Some(field_tok) = self.self_field_name(target) {
                self.apply_self_field(field_tok, right)?;
            }
            self.walk_target(target, RefKind::Write)?;
            // Post-parse write node for this assignment level.
            let none_chain_from_here = rhs_none
                && targets[level..]
                    .iter()
                    .all(|&item| self.exprs[item as usize].kind == EK::Ident);
            let optional_left = (target_expr.kind == EK::Ident)
                .then(|| self.tok_text(target_expr.tok as usize).to_owned());
            self.push_pp_write(target, optional_left, none_chain_from_here);
            let (t_start, t_end) = self.expr_range(target);
            self.list_captures.push(ListCapture {
                start: t_start,
                end: t_end,
                lambda_param: false,
            });
        }
        self.walk_assignment_rhs(rhs)?;
        // Module-level variable definition from the outermost assignment.
        if ctx == Ctx::Module && self.exprs[targets[0] as usize].kind == EK::Ident {
            self.tick()?;
            let target_expr = self.exprs[targets[0] as usize];
            let (start, _) = self.expr_range(targets[0]);
            self.defs.push(RawDef {
                name: self.tok_text(target_expr.tok as usize).to_owned(),
                kind: SymKind::Var,
                start,
                line_byte: start,
                end: rhs_end,
                end_line: self.end_line_of(rhs_end),
                body_start: None,
                decorations: String::new(),
                docstring: None,
                stub: false,
                block_frame: None,
            });
        }
        let sig = if level_count == 1
            && self.exprs[targets[0] as usize].kind == EK::Ident
            && self.exprs[rhs as usize].kind == EK::Ident
        {
            StmtSig::AssignIdent(
                self.tok_text(self.exprs[targets[0] as usize].tok as usize)
                    .to_owned(),
                self.tok_text(self.exprs[rhs as usize].tok as usize)
                    .to_owned(),
            )
        } else if targets
            .iter()
            .all(|&item| self.exprs[item as usize].kind == EK::Ident)
            && rhs_none
        {
            StmtSig::NoneAssign(Some(
                targets
                    .iter()
                    .map(|&item| {
                        self.tok_text(self.exprs[item as usize].tok as usize)
                            .to_owned()
                    })
                    .collect(),
            ))
        } else {
            StmtSig::NoneAssign(None)
        };
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig,
            end: rhs_end,
            docstring: None,
        })
    }

    /// Binding patterns for one assignment level, folded in query order:
    /// identifier right, then constructor, lowercase call, awaited call,
    /// conditional. Only the innermost level (right is the final value) can
    /// match the call-shaped patterns.
    fn apply_assignment_binding(
        &mut self,
        name_tok: usize,
        target: u32,
        right: u32,
        is_final: bool,
    ) -> Option<()> {
        if !is_final {
            // Right is a nested assignment: no binding pattern matches.
            return Some(());
        }
        let right_expr = self.exprs[right as usize];
        let mut type_name = String::new();
        let mut declared = false;
        let mut call = false;
        let mut matched = false;
        match right_expr.kind {
            EK::Ident => {
                matched = true;
            }
            EK::Call => {
                let Some(callee) = self.callee_text(right) else {
                    return Some(());
                };
                if ctor_pattern(&callee) {
                    type_name = engine::type_name(&callee);
                    declared = true;
                    matched = true;
                } else if lower_pattern(&callee) {
                    let awaited = self.awaited_call(right_expr.start);
                    type_name = if awaited {
                        format!("await:{}", facts_normalize(&callee))
                    } else {
                        facts_normalize(&callee)
                    };
                    call = true;
                    matched = true;
                }
            }
            EK::Await => {
                let inner = right_expr.x;
                if self.exprs[inner as usize].kind == EK::Call
                    && let Some(callee) = self.callee_text(inner)
                    && lower_pattern(&callee)
                {
                    type_name = format!("await:{}", facts_normalize(&callee));
                    call = true;
                    matched = true;
                }
            }
            EK::Conditional => {
                if let Some(callee) = self.agreeing_callee(right) {
                    type_name = callee;
                    call = true;
                    matched = true;
                }
            }
            _ => {}
        }
        let _ = target;
        if !matched && right_expr.kind != EK::Conditional {
            return Some(());
        }
        let (owner, conditional, in_loop) = self.binding_place();
        let token = self.toks[name_tok];
        self.tick()?;
        self.bindings.push(RawBinding {
            name: self.tok_text(name_tok).to_owned(),
            type_name,
            declared,
            call,
            position: token.start,
            line: token.line,
            place_owner: owner,
            place_conditional: conditional,
            place_loop: in_loop,
        });
        Some(())
    }

    fn apply_self_field(&mut self, name_tok: usize, right: u32) -> Option<()> {
        let right_expr = self.exprs[right as usize];
        let token = self.toks[name_tok];
        match right_expr.kind {
            EK::Call => {
                let Some(callee) = self.callee_text(right) else {
                    return Some(());
                };
                let type_name = engine::declared_type(".py", &callee).unwrap_or_default();
                self.tick()?;
                self.fields.push(RawField {
                    name: self.tok_text(name_tok).to_owned(),
                    type_name,
                    conditional_callee: None,
                    position: token.start,
                });
            }
            EK::Conditional => {
                let conditional = self.agreeing_callee(right).and_then(|callee| {
                    (!callee.contains('.'))
                        .then(|| engine::declared_type(".py", &callee))
                        .flatten()
                });
                self.tick()?;
                self.fields.push(RawField {
                    name: self.tok_text(name_tok).to_owned(),
                    type_name: String::new(),
                    conditional_callee: conditional,
                    position: token.start,
                });
            }
            _ => {}
        }
        Some(())
    }

    fn parse_augmented(&mut self, target: u32, op_len: usize) -> Option<StmtOut> {
        if !self.valid_target(target) {
            return bail();
        }
        for _ in 0..op_len {
            self.bump()?;
        }
        self.tick()?;
        let rhs = self.parse_conditional()?;
        self.walk_target(target, RefKind::ReadWrite)?;
        self.walk(rhs)?;
        self.push_pp_write(target, None, false);
        let (t_start, t_end) = self.expr_range(target);
        self.list_captures.push(ListCapture {
            start: t_start,
            end: t_end,
            lambda_param: false,
        });
        let end = self.exprs[rhs as usize].end;
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn parse_annotated(&mut self, ctx: Ctx, target: u32) -> Option<StmtOut> {
        let target_expr = self.exprs[target as usize];
        if !matches!(target_expr.kind, EK::Ident | EK::Attr | EK::Subscript) {
            return bail();
        }
        self.bump()?; // ':'
        let type_expr = self.parse_conditional()?;
        self.walk_type(type_expr)?;
        let mut rhs: Option<u32> = None;
        if self.at_single_equals() {
            self.bump()?;
            self.tick()?;
            let value = self.parse_tuple_expr()?;
            rhs = Some(value);
        }
        let (t_start, t_end) = self.expr_range(target);
        let stmt_end = rhs.map_or(self.exprs[type_expr as usize].end, |value| {
            self.exprs[value as usize].end
        });
        // Field forms first (query order does not matter across records).
        if let Some(field_tok) = self.self_field_name(target) {
            let token = self.toks[field_tok];
            self.tick()?;
            self.fields.push(RawField {
                name: self.tok_text(field_tok).to_owned(),
                type_name: self.field_type_of(type_expr),
                conditional_callee: None,
                position: token.start,
            });
        }
        if ctx == Ctx::ClassBody && target_expr.kind == EK::Ident {
            let token = self.toks[target_expr.tok as usize];
            self.tick()?;
            self.fields.push(RawField {
                name: self.tok_text(target_expr.tok as usize).to_owned(),
                type_name: self.field_type_of(type_expr),
                conditional_callee: None,
                position: token.start,
            });
        }
        // Binding form (annotated assignment), folded with the right-side
        // patterns in query order: type first, then call-shaped patterns.
        if target_expr.kind == EK::Ident {
            let name_tok = target_expr.tok as usize;
            let token = self.toks[name_tok];
            let (owner, conditional, in_loop) = self.binding_place();
            let mut type_name = self.declared_type_of(type_expr);
            let mut declared = true;
            let mut call = false;
            self.tick()?;
            if let Some(value) = rhs {
                let value_expr = self.exprs[value as usize];
                match value_expr.kind {
                    EK::Call => {
                        if let Some(callee) = self.callee_text(value) {
                            if ctor_pattern(&callee) {
                                type_name = engine::type_name(&callee);
                                declared = true;
                                call = false;
                            } else if lower_pattern(&callee) {
                                let awaited = self.awaited_call(value_expr.start);
                                type_name = if awaited {
                                    format!("await:{}", facts_normalize(&callee))
                                } else {
                                    facts_normalize(&callee)
                                };
                                declared = false;
                                call = true;
                            }
                        }
                    }
                    EK::Await => {
                        let inner = value_expr.x;
                        if self.exprs[inner as usize].kind == EK::Call
                            && let Some(callee) = self.callee_text(inner)
                            && lower_pattern(&callee)
                        {
                            type_name = format!("await:{}", facts_normalize(&callee));
                            declared = false;
                            call = true;
                        }
                    }
                    EK::Conditional => {
                        if let Some(callee) = self.agreeing_callee(value) {
                            type_name = callee;
                            declared = false;
                            call = true;
                        }
                    }
                    EK::Ident => {}
                    _ => {}
                }
            }
            self.bindings.push(RawBinding {
                name: self.tok_text(name_tok).to_owned(),
                type_name,
                declared,
                call,
                position: token.start,
                line: token.line,
                place_owner: owner,
                place_conditional: conditional,
                place_loop: in_loop,
            });
        }
        if rhs.is_none() && target_expr.kind == EK::Attr {
            self.walk(target_expr.x)?;
        } else {
            self.walk_target(target, RefKind::Write)?;
        }
        if let Some(value) = rhs {
            self.walk_assignment_rhs(value)?;
        }
        let none_chain = rhs.is_some_and(|value| self.is_none_word(value));
        let optional_left = (target_expr.kind == EK::Ident)
            .then(|| self.tok_text(target_expr.tok as usize).to_owned());
        self.push_pp_write(target, optional_left, none_chain);
        self.list_captures.push(ListCapture {
            start: t_start,
            end: t_end,
            lambda_param: false,
        });
        if ctx == Ctx::Module && target_expr.kind == EK::Ident {
            self.tick()?;
            self.defs.push(RawDef {
                name: self.tok_text(target_expr.tok as usize).to_owned(),
                kind: SymKind::Var,
                start: t_start,
                line_byte: t_start,
                end: stmt_end,
                end_line: self.end_line_of(stmt_end),
                body_start: None,
                decorations: String::new(),
                docstring: None,
                stub: false,
                block_frame: None,
            });
        }
        let sig = if target_expr.kind == EK::Ident && none_chain {
            StmtSig::NoneAssign(Some(vec![
                self.tok_text(target_expr.tok as usize).to_owned(),
            ]))
        } else {
            StmtSig::NoneAssign(None)
        };
        self.expect_eol()?;
        Some(StmtOut {
            kind: "other",
            sig,
            end: stmt_end,
            docstring: None,
        })
    }
}

fn facts_normalize(text: &str) -> String {
    crate::domain::facts::normalize_space(text)
}

/// `(^|[.])[A-Z][A-Za-z0-9_]*$` without a regex engine.
fn ctor_pattern(callee: &str) -> bool {
    let tail = callee.rsplit('.').next().unwrap_or(callee);
    let mut chars = tail.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_uppercase())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// `(^|[.])[a-z_][A-Za-z0-9_]*$` without a regex engine.
fn lower_pattern(callee: &str) -> bool {
    let tail = callee.rsplit('.').next().unwrap_or(callee);
    let mut chars = tail.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_lowercase() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

impl<'a> Parser<'a> {
    fn has_yield_in(&self, start: u32, end: u32) -> bool {
        for token in &self.toks {
            if token.start >= end {
                break;
            }
            if token.start < start || token.kind != Tok::Word || self.tok_text_of(token) != "yield"
            {
                continue;
            }
            let nested = self
                .scope_spans
                .iter()
                .any(|&(s, e)| s > start && token.start >= s && token.start < e);
            if !nested {
                return true;
            }
        }
        false
    }

    fn parse_decorated(&mut self, level: u32, ctx: Ctx) -> Option<Vec<StmtOut>> {
        let first = self.peek()?;
        let wrapper_start = self.toks[first].start;
        let frame = self.push_frame("decorated_definition", wrapper_start);
        let mut texts: Vec<String> = Vec::new();
        let mut plain_name: Option<String> = None;
        let mut single_ident_decorator = false;
        let mut count = 0u32;
        while self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b'@'))
        {
            let at = self.bump()?;
            let at_line = self.toks[at].line;
            let expr = self.parse_conditional()?;
            if !self.at_eol() && self.peek().is_some() {
                return bail();
            }
            let (_, d_end) = self.expr_range(expr);
            let end_line = self.end_line_of(d_end);
            self.decorators
                .push((self.toks[at].start, d_end, at_line, end_line));
            texts.push(self.text_of(self.toks[at].start, d_end).to_owned());
            self.tick()?;
            match self.exprs[expr as usize].kind {
                EK::Ident => {
                    let tok = self.exprs[expr as usize].tok as usize;
                    let name = self.tok_text(tok).to_owned();
                    self.emit_ref(
                        name.clone(),
                        RefKind::Call,
                        None,
                        tok,
                        crate::domain::facts::NO_ARITY,
                    )?;
                    plain_name = Some(name);
                    single_ident_decorator = true;
                }
                EK::Attr => {
                    self.emit_attr_ref(expr, RefKind::Call, crate::domain::facts::NO_ARITY)?;
                    let data = self.exprs[expr as usize];
                    let attr = self.tok_text(data.tok as usize);
                    // `@name.setter`/`@name.getter`/`@name.deleter` read the property
                    // `name`; the call to `setter` itself resolves to nothing (TASK 264).
                    if matches!(attr, "setter" | "getter" | "deleter")
                        && self.exprs[data.x as usize].kind == EK::Ident
                    {
                        let tok = self.exprs[data.x as usize].tok as usize;
                        let name = self.tok_text(tok).to_owned();
                        self.emit_ref(
                            name,
                            RefKind::Value,
                            None,
                            tok,
                            crate::domain::facts::NO_ARITY,
                        )?;
                    }
                    self.walk(data.x)?;
                    single_ident_decorator = false;
                }
                _ => {
                    self.walk(expr)?;
                    single_ident_decorator = false;
                }
            }
            count += 1;
            if count > 1 {
                single_ident_decorator = false;
                plain_name = None;
            }
        }
        let decorations = texts.join(" ");
        let next = self.peek()?;
        let out = if self.toks[next].kind == Tok::Word && self.tok_text(next) == "def" {
            self.parse_function(false, &decorations, true, Some(wrapper_start))?
        } else if self.toks[next].kind == Tok::Word && self.tok_text(next) == "async" {
            self.parse_function(true, &decorations, true, Some(wrapper_start))?
        } else if self.toks[next].kind == Tok::Word && self.tok_text(next) == "class" {
            self.parse_class(&decorations, true, Some(wrapper_start))?
        } else {
            return bail();
        };
        let mut out = out;
        out.kind = "decorated_definition";
        let _ = (level, ctx, single_ident_decorator);
        self.pop_frame(frame, out.end);
        // Context-manager detector data (used only when the file tracks them).
        if out.end > 0
            && let Some(def) = self.defs.last()
            && def.start >= wrapper_start
            && def.kind == SymKind::Fn
            && count == 1
        {
            let return_annotation = self
                .last_return_annotation
                .clone()
                .filter(|text| !text.is_empty());
            let asynchronous = self.text_of(def.line_byte, def.end).starts_with("async");
            let has_yield = def
                .body_start
                .is_some_and(|body| self.has_yield_in(body, def.end));
            self.context_managers.push(CmRecord {
                wrapper_start,
                decorator_name: plain_name,
                asynchronous,
                return_annotation,
                has_yield,
            });
        }
        Some(vec![out])
    }

    /// Engine `signature_identity` over the header tokens: `:len:text` per leaf
    /// token in `[start, end)`, comments skipped. `None` on an f-string token,
    /// whose leaf split the skim cannot mirror.
    fn signature_fragments(&self, start: u32, end: u32) -> Option<String> {
        const MERGED: &[&str] = &[
            "<<=", ">>=", "//=", "**=", "->", ":=", "**", "<<", ">>", "//", "==", "!=", "<=", ">=",
            "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "@=", "...",
        ];
        let mut identity = String::new();
        let mut index = 0usize;
        while index < self.toks.len() {
            let token = &self.toks[index];
            index += 1;
            if token.start >= end {
                break;
            }
            if token.start < start || token.kind == Tok::LineComment {
                continue;
            }
            if token.kind == Tok::Punct {
                let mut merged: Option<&str> = None;
                let mut take = 0usize;
                for candidate in MERGED {
                    let need = candidate.len();
                    if need < 2 {
                        continue;
                    }
                    let mut cursor = index;
                    let mut ok = true;
                    let mut prev_end = token.end;
                    for (offset, byte) in candidate.bytes().enumerate() {
                        let part = if offset == 0 {
                            token
                        } else {
                            match self.toks.get(cursor) {
                                Some(next)
                                    if next.kind == Tok::Punct
                                        && next.start == prev_end
                                        && self.src[next.start as usize] == byte =>
                                {
                                    cursor += 1;
                                    next
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        };
                        prev_end = part.end;
                        let _ = part;
                    }
                    if ok && cursor - index + 1 > take {
                        take = cursor - index + 1;
                        merged = Some(candidate);
                    }
                }
                if let Some(candidate) = merged {
                    identity.push(':');
                    identity.push_str(&candidate.len().to_string());
                    identity.push(':');
                    identity.push_str(candidate);
                    index += take - 1;
                    continue;
                }
            }
            if token.kind == Tok::Str {
                let text = self.tok_text_of(token);
                let bytes = text.as_bytes();
                let mut at = 0usize;
                while at < bytes.len()
                    && matches!(
                        bytes[at],
                        b'r' | b'R' | b'b' | b'B' | b'u' | b'U' | b'f' | b'F'
                    )
                {
                    if matches!(bytes[at], b'f' | b'F') {
                        return None;
                    }
                    at += 1;
                }
            }
            let fragment = self.tok_text_of(token);
            identity.push(':');
            identity.push_str(&fragment.len().to_string());
            identity.push(':');
            identity.push_str(fragment);
        }
        Some(identity)
    }

    fn parse_function(
        &mut self,
        asynchronous: bool,
        decorations: &str,
        decorated: bool,
        range_start: Option<u32>,
    ) -> Option<StmtOut> {
        let root = self.frame_stack.len() == 1;
        let parent_is_class = self.frame_stack.last().is_some_and(|&id| {
            self.frames[id].kind == "block"
                && self.frames[id]
                    .parent
                    .is_some_and(|parent| self.frames[parent].kind == "class_definition")
        });
        let kw = self.peek()?;
        let owner_indent = self.indent_of(kw);
        let start_tok = self.bump()?;
        if asynchronous {
            self.expect_word("def")?;
        }
        let def_start = self.toks[start_tok].start;
        let range_start = range_start.unwrap_or(def_start);
        let frame = self.push_frame("function_definition", def_start);
        let name_tok = self.expect_ident_token()?;
        if self.toks[name_tok].line != self.toks[kw].line && self.indent_of(name_tok) < owner_indent
        {
            return bail();
        }
        let name = self.tok_text(name_tok).to_owned();
        self.tick()?;
        self.expect_punct(b'(')?;
        let (_, first_param) = self.parse_def_params()?;
        self.expect_punct(b')')?;
        self.last_return_annotation = None;
        let mut return_type: Option<String> = None;
        let arrow = self.peek().is_some_and(|index| {
            self.is_punct_tok(index, b'-')
                && self
                    .next_code(index + 1)
                    .is_some_and(|next| self.is_punct_tok(next, b'>'))
        });
        if arrow {
            self.bump()?;
            self.bump()?;
            let ret = self.parse_conditional()?;
            self.walk_type(ret)?;
            let (rs, re) = self.expr_range(ret);
            return_type = Some(self.text_of(rs, re).to_owned());
            self.last_return_annotation = Some(self.text_of(rs, re).trim().to_owned());
            self.tick()?;
        }
        self.expect_punct(b':')?;
        let writes_before = self.pp_writes.len();
        let spans_before = self.scope_spans.len();
        let returns_before = self.return_stmts.len();
        let suite = self.parse_suite(owner_indent, Ctx::FunctionBody)?;
        let end = suite.block_end;
        self.pop_frame(frame, end);
        self.scope_spans.push((def_start, end));
        if !decorated && root {
            self.pp_root_defs.push(def_start);
        }
        self.tick()?;
        // Abstract stub: docstring and bare NotImplementedError raises only.
        let stub = {
            let mut found_raise = false;
            let mut ok = true;
            for sig in &suite.sigs {
                match sig {
                    StmtSig::Docstring if !found_raise => {}
                    StmtSig::Raise(true) if !found_raise => found_raise = true,
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            ok && found_raise
        };
        if let Some(text) = return_type {
            let final_type = self.context_manager_result_type(
                &name,
                &text,
                decorated,
                parent_is_class,
                first_param.as_deref(),
                suite.block_start,
                end,
                writes_before,
                spans_before,
                returns_before,
                &suite.sigs,
            );
            self.returns.push((def_start, end, final_type));
        }
        self.defs.push(RawDef {
            name,
            kind: SymKind::Fn,
            start: range_start,
            line_byte: def_start,
            end,
            end_line: self.end_line_of(end),
            body_start: Some(suite.block_start),
            decorations: decorations.to_owned(),
            docstring: suite.docstring.clone(),
            stub,
            block_frame: self.enclosing_block_frame(),
        });
        if !decorated && parent_is_class {
            let class_at_module = self
                .frame_stack
                .last()
                .and_then(|&block| self.frames[block].parent)
                .and_then(|class| self.frames[class].parent)
                .is_some_and(|grandparent| self.frames[grandparent].kind == "module");
            if class_at_module && suite.block_start - def_start <= 1024 {
                let Some(fragments) = self.signature_fragments(def_start, suite.block_start) else {
                    return bail();
                };
                self.structural.push((
                    def_start,
                    format!("python:method:function_definition{fragments}"),
                ));
            }
        }
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    /// The return-binding type for one definition, mirroring the engine:
    /// protocol `__enter__` annotations stay intact, `Self` when every exit
    /// returns the receiver, unwrapped otherwise.
    #[allow(clippy::too_many_arguments)]
    fn context_manager_result_type(
        &self,
        name: &str,
        annotation: &str,
        decorated: bool,
        parent_is_class: bool,
        first_param: Option<&str>,
        body_start: u32,
        body_end: u32,
        writes_before: usize,
        spans_before: usize,
        returns_before: usize,
        sigs: &[StmtSig],
    ) -> String {
        if matches!(name, "__enter__" | "__aenter__") {
            if !decorated
                && parent_is_class
                && let Some(receiver) = first_param
                && self.receiver_returned(
                    receiver,
                    body_start,
                    body_end,
                    writes_before,
                    spans_before,
                    returns_before,
                    sigs,
                )
            {
                return "Self".to_owned();
            }
            let text = annotation.trim();
            let unquoted = text
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .or_else(|| {
                    text.strip_prefix('\'')
                        .and_then(|inner| inner.strip_suffix('\''))
                })
                .filter(|inner| !inner.contains('\\'))
                .unwrap_or(text);
            return crate::domain::facts::normalize_space(unquoted);
        }
        engine::result_type(".py", annotation)
    }

    #[allow(clippy::too_many_arguments)]
    fn receiver_returned(
        &self,
        receiver: &str,
        body_start: u32,
        body_end: u32,
        writes_before: usize,
        spans_before: usize,
        returns_before: usize,
        sigs: &[StmtSig],
    ) -> bool {
        if !matches!(sigs.last(), Some(StmtSig::Return)) {
            return false;
        }
        // Forbidden nested constructs anywhere in the body.
        for &(start, _) in &self.scope_spans[spans_before..] {
            if start > body_start {
                return false;
            }
        }
        for frame in &self.frames {
            if frame.start > body_start
                && frame.start < body_end
                && matches!(frame.kind, "match_statement" | "except_clause")
            {
                return false;
            }
        }
        for token in &self.toks {
            if token.start >= body_end {
                break;
            }
            if token.start >= body_start
                && token.kind == Tok::Word
                && matches!(
                    self.tok_text_of(token),
                    "yield" | "import" | "from" | "global" | "nonlocal" | "del"
                )
            {
                return false;
            }
        }
        // Every return yields the receiver unchanged.
        for &(_, value) in &self.return_stmts[returns_before..] {
            let Some(value) = value else {
                return false;
            };
            let node = &self.exprs[value as usize];
            let single = match node.kind {
                EK::Ident => Some(node.tok as usize),
                EK::Tuple if node.y == 1 => {
                    let child = &self.exprs[self.elems[node.x as usize] as usize];
                    (child.kind == EK::Ident).then_some(child.tok as usize)
                }
                _ => None,
            };
            match single {
                Some(tok) if self.tok_text(tok) == receiver => {}
                _ => return false,
            }
        }
        // No write retargets the receiver or its `__class__`. The first
        // body statement starts exactly at `body_start`, so the bound is
        // inclusive (a leading `self = ...` rebind must count).
        for write in &self.pp_writes[writes_before..] {
            if write.position >= body_start && write.names.iter().any(|written| written == receiver)
            {
                return false;
            }
            if write
                .attributes
                .iter()
                .any(|(_, member)| member == "__class__")
            {
                return false;
            }
        }
        true
    }

    fn parse_class(
        &mut self,
        decorations: &str,
        decorated: bool,
        range_start: Option<u32>,
    ) -> Option<StmtOut> {
        let root = self.frame_stack.len() == 1;
        let kw = self.peek()?;
        let owner_indent = self.indent_of(kw);
        let class_tok = self.bump()?;
        let class_start = self.toks[class_tok].start;
        let frame = self.push_frame("class_definition", class_start);
        let name_tok = self.expect_ident_token()?;
        if self.toks[name_tok].line != self.toks[kw].line && self.indent_of(name_tok) < owner_indent
        {
            return bail();
        }
        let name = self.tok_text(name_tok).to_owned();
        self.tick()?;
        let has_bases = self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b'('));
        if has_bases {
            self.bump()?;
            self.nest += 1;
            loop {
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b')'))
                {
                    break;
                }
                // Keyword base argument (`metaclass=...`): no inherit reference.
                let is_kw = self.peek().is_some_and(|index| {
                    self.toks[index].kind == Tok::Word
                        && !is_hard_keyword(self.tok_text(index))
                        && self
                            .next_code(index + 1)
                            .is_some_and(|next| self.is_punct_tok(next, b'='))
                        && !self
                            .next_code(index + 1)
                            .and_then(|next| self.next_code(next + 1))
                            .is_some_and(|next| self.is_punct_tok(next, b'='))
                });
                if is_kw {
                    self.bump()?;
                    self.bump()?;
                    let value = self.parse_conditional()?;
                    self.walk(value)?;
                } else {
                    let base = self.parse_conditional()?;
                    match self.exprs[base as usize].kind {
                        EK::Ident => {
                            let tok = self.exprs[base as usize].tok as usize;
                            let base_name = self.tok_text(tok).to_owned();
                            self.tick()?;
                            self.emit_ref(base_name, RefKind::Inherit, None, tok, 0)?;
                        }
                        EK::Attr => {
                            self.tick()?;
                            self.emit_attr_ref(base, RefKind::Inherit, 0)?;
                            self.walk(self.exprs[base as usize].x)?;
                        }
                        _ => {
                            self.walk(base)?;
                        }
                    }
                }
                if self
                    .peek()
                    .is_some_and(|index| self.is_punct_tok(index, b','))
                {
                    self.bump()?;
                    continue;
                }
                break;
            }
            self.expect_punct(b')')?;
            self.nest -= 1;
        }
        self.expect_punct(b':')?;
        let suite = self.parse_suite(owner_indent, Ctx::ClassBody)?;
        let end = suite.block_end;
        self.pop_frame(frame, end);
        self.scope_spans.push((class_start, end));
        let _ = root;
        let _ = decorated;
        self.tick()?;
        self.defs.push(RawDef {
            name,
            kind: SymKind::Class,
            start: range_start.unwrap_or(class_start),
            line_byte: class_start,
            end,
            end_line: self.end_line_of(end),
            body_start: Some(suite.block_start),
            decorations: decorations.to_owned(),
            docstring: suite.docstring.clone(),
            stub: false,
            block_frame: self.enclosing_block_frame(),
        });
        if root
            && suite.kinds.iter().all(|kind| {
                matches!(
                    *kind,
                    "function_definition" | "pass_statement" | "docstring"
                )
            })
        {
            let identity = if has_bases {
                let lines: Vec<String> = self
                    .pp_imports
                    .iter()
                    .filter(|record| {
                        record.direct
                            && record.from_import
                            && record.start < class_start
                            && record.expanded.iter().any(|import| {
                                import.spec == "typing" || import.spec == "typing_extensions"
                            })
                    })
                    .map(|record| record.line.to_string())
                    .collect();
                format!("python:plain-class:{}", lines.join(","))
            } else {
                "python:plain-class:".to_owned()
            };
            self.structural.push((class_start, identity));
        }
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    /// Definition parameter list (the opening paren is already consumed).
    /// Returns the written names and the first plain/typed parameter name.
    fn parse_def_params(&mut self) -> Option<(Vec<String>, Option<String>)> {
        let open_start = self.toks[self.pos.saturating_sub(1)].start;
        self.nest += 1;
        let mut names: Vec<String> = Vec::new();
        let mut first_param: Option<String> = None;
        loop {
            let Some(index) = self.peek() else {
                return bail();
            };
            if self.is_punct_tok(index, b')') {
                break;
            }
            if self.is_punct_tok(index, b'/') {
                self.bump()?;
            } else if self.is_punct_tok(index, b'*') && self.peek2_is_punct(index, b'*') {
                let star = self.bump()?;
                self.bump()?;
                let name_tok = self.expect_ident_token()?;
                let mut end = self.toks[name_tok].end;
                if self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b':'))
                {
                    self.bump()?;
                    let annotation = self.parse_conditional()?;
                    self.walk_type(annotation)?;
                    end = self.exprs[annotation as usize].end;
                }
                self.tick()?;
                self.list_captures.push(ListCapture {
                    start: self.toks[star].start,
                    end,
                    lambda_param: false,
                });
                names.push(self.tok_text(name_tok).to_owned());
            } else if self.is_punct_tok(index, b'*') {
                let star = self.bump()?;
                if self.peek().is_some_and(|next| {
                    self.is_punct_tok(next, b',') || self.is_punct_tok(next, b')')
                }) {
                    // Bare `*` keyword separator: no capture.
                } else {
                    let name_tok = self.expect_ident_token()?;
                    let mut end = self.toks[name_tok].end;
                    if self
                        .peek()
                        .is_some_and(|next| self.is_punct_tok(next, b':'))
                    {
                        self.bump()?;
                        let annotation = self.parse_conditional()?;
                        self.walk_type(annotation)?;
                        end = self.exprs[annotation as usize].end;
                    }
                    self.tick()?;
                    self.list_captures.push(ListCapture {
                        start: self.toks[star].start,
                        end,
                        lambda_param: false,
                    });
                    names.push(self.tok_text(name_tok).to_owned());
                }
            } else {
                let name_tok = self.expect_ident_token()?;
                let name_token = self.toks[name_tok];
                let mut typed = false;
                let mut annotation_id = NONE;
                if self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b':'))
                {
                    self.bump()?;
                    typed = true;
                    annotation_id = self.parse_conditional()?;
                    self.walk_type(annotation_id)?;
                }
                let mut has_default = false;
                if self.at_single_equals() {
                    self.bump()?;
                    has_default = true;
                    let default = self.parse_conditional()?;
                    self.in_default += 1;
                    let walked = if self.exprs[default as usize].kind == EK::Ident {
                        self.direct_value(default)
                    } else {
                        self.walk(default)
                    };
                    self.in_default -= 1;
                    walked?;
                }
                if names.is_empty() && !has_default {
                    first_param = Some(self.tok_text(name_tok).to_owned());
                }
                let _ = has_default;
                self.tick()?;
                self.list_captures.push(ListCapture {
                    start: name_token.start,
                    end: name_token.end,
                    lambda_param: false,
                });
                if typed {
                    self.tick()?;
                    let (owner, conditional, in_loop) = self.binding_place();
                    self.bindings.push(RawBinding {
                        name: self.tok_text(name_tok).to_owned(),
                        type_name: self.declared_type_of(annotation_id),
                        declared: true,
                        call: false,
                        position: name_token.start,
                        line: name_token.line,
                        place_owner: owner,
                        place_conditional: conditional,
                        place_loop: in_loop,
                    });
                }
                names.push(self.tok_text(name_tok).to_owned());
            }
            if self
                .peek()
                .is_some_and(|next| self.is_punct_tok(next, b','))
            {
                self.bump()?;
                continue;
            }
            if self
                .peek()
                .is_some_and(|next| self.is_punct_tok(next, b')'))
            {
                break;
            }
            return bail();
        }
        self.nest -= 1;
        self.tick()?;
        self.pp_writes.push(PpWrite {
            position: open_start,
            names,
            attributes: Vec::new(),
            optional_left: None,
            optional_none_chain: false,
            try_frame: None,
            typing_type_checking: false,
        });
        Some((Vec::new(), first_param))
    }

    fn parse_lambda(&mut self) -> Option<u32> {
        let lam_tok = self.bump()?;
        let start = self.toks[lam_tok].start;
        let frame = self.push_frame("lambda", start);
        self.tick()?;
        let params_start = self
            .peek()
            .map_or(self.toks[lam_tok].end, |index| self.toks[index].start);
        let mut names: Vec<String> = Vec::new();
        let mut default_items: Vec<u32> = Vec::new();
        let mut default_count = 0u32;
        if !self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b':'))
        {
            loop {
                let index = self.peek()?;
                if self.is_punct_tok(index, b':') {
                    break;
                }
                if self.is_punct_tok(index, b'/') {
                    self.bump()?;
                } else if self.is_punct_tok(index, b'*') && self.peek2_is_punct(index, b'*') {
                    let star = self.bump()?;
                    self.bump()?;
                    let name_tok = self.expect_ident_token()?;
                    self.tick()?;
                    self.lambda_captures.push((
                        self.toks[star].start,
                        self.toks[name_tok].end,
                        params_start,
                    ));
                    names.push(self.tok_text(name_tok).to_owned());
                } else if self.is_punct_tok(index, b'*') {
                    let star = self.bump()?;
                    if self.peek().is_some_and(|next| {
                        self.is_punct_tok(next, b',') || self.is_punct_tok(next, b':')
                    }) {
                        // Bare `*` separator.
                    } else {
                        let name_tok = self.expect_ident_token()?;
                        self.tick()?;
                        self.lambda_captures.push((
                            self.toks[star].start,
                            self.toks[name_tok].end,
                            params_start,
                        ));
                        names.push(self.tok_text(name_tok).to_owned());
                    }
                } else {
                    let name_tok = self.expect_ident_token()?;
                    let name_token = self.toks[name_tok];
                    self.tick()?;
                    self.lambda_captures
                        .push((name_token.start, name_token.end, params_start));
                    names.push(self.tok_text(name_tok).to_owned());
                    if self.at_single_equals() {
                        self.bump()?;
                        let default = self.parse_conditional()?;
                        default_items.push(default);
                        default_count += 1;
                        self.list_captures.push(ListCapture {
                            start: name_token.start,
                            end: name_token.end,
                            lambda_param: true,
                        });
                    }
                }
                if self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b','))
                {
                    self.bump()?;
                    continue;
                }
                break;
            }
        }
        self.expect_punct(b':')?;
        let body = self.parse_conditional()?;
        let (body_start, body_end) = self.expr_range(body);
        self.pop_frame(frame, body_end);
        self.scope_spans.push((start, body_end));
        self.pp_lambdas.push(PpLambda {
            position: params_start,
            names,
            body: Some((body_start, body_end)),
        });
        let defaults_start = self.elems.len() as u32;
        self.elems.extend(default_items);
        Some(self.mk((
            EK::Lambda,
            start,
            body_end,
            lam_tok as u32,
            body,
            defaults_start,
            default_count,
        )))
    }

    fn parse_if(&mut self, level: u32) -> Option<StmtOut> {
        let kw = self.bump()?;
        let start = self.toks[kw].start;
        let frame = self.push_frame("if_statement", start);
        let condition = self.parse_conditional()?;
        self.check_entry(condition)?;
        {
            let node = &self.exprs[condition as usize];
            if node.kind == EK::Attr
                && self.tok_text(node.tok as usize) == "TYPE_CHECKING"
                && self.exprs[node.x as usize].kind == EK::Ident
                && self.tok_text(self.exprs[node.x as usize].tok as usize) == "typing"
            {
                self.frames[frame].typing_tc = true;
            }
        }
        self.walk(condition)?;
        self.expect_punct(b':')?;
        let suite = self.parse_suite(level, Ctx::Suite)?;
        let mut end = suite.block_end;
        while let Some(index) = self.peek() {
            if self.indent_of(index) != level || self.toks[index].kind != Tok::Word {
                break;
            }
            let word = self.tok_text(index);
            if word == "elif" {
                let elif_tok = self.bump()?;
                let eframe = self.push_frame("elif_clause", self.toks[elif_tok].start);
                let cond = self.parse_conditional()?;
                self.walk(cond)?;
                self.expect_punct(b':')?;
                let branch = self.parse_suite(level, Ctx::Suite)?;
                end = branch.block_end;
                self.pop_frame(eframe, end);
                continue;
            }
            if word == "else" {
                let else_tok = self.bump()?;
                let eframe = self.push_frame("else_clause", self.toks[else_tok].start);
                self.expect_punct(b':')?;
                let branch = self.parse_suite(level, Ctx::Suite)?;
                end = branch.block_end;
                self.pop_frame(eframe, end);
            }
            break;
        }
        self.pop_frame(frame, end);
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn check_entry(&mut self, _condition: u32) -> Option<()> {
        // The engine `@entry` query pattern matches a `comparison_operator`
        // node kind the Python grammar never emits for `==`, so no main
        // guard ever sets the flag there. Mirror the engine, not the intent.
        Some(())
    }

    fn parse_else(&mut self, level: u32) -> Option<Option<u32>> {
        let Some(index) = self.peek() else {
            return Some(None);
        };
        if self.indent_of(index) != level
            || self.toks[index].kind != Tok::Word
            || self.tok_text(index) != "else"
        {
            return Some(None);
        }
        let tok = self.bump()?;
        let frame = self.push_frame("else_clause", self.toks[tok].start);
        self.expect_punct(b':')?;
        let suite = self.parse_suite(level, Ctx::Suite)?;
        let end = suite.block_end;
        self.pop_frame(frame, end);
        Some(Some(end))
    }

    fn parse_while(&mut self, level: u32) -> Option<StmtOut> {
        let kw = self.bump()?;
        let start = self.toks[kw].start;
        let frame = self.push_frame("while_statement", start);
        let condition = self.parse_conditional()?;
        self.walk(condition)?;
        self.expect_punct(b':')?;
        let suite = self.parse_suite(level, Ctx::Suite)?;
        let mut end = suite.block_end;
        if let Some(else_end) = self.parse_else(level)? {
            end = else_end;
        }
        self.pop_frame(frame, end);
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn parse_for(&mut self, asynchronous: bool, level: u32) -> Option<StmtOut> {
        let first = self.peek()?;
        let start = self.toks[first].start;
        let frame = self.push_frame("for_statement", start);
        if asynchronous {
            self.bump()?;
        }
        self.expect_word("for")?;
        let target = self.parse_target_tuple()?;
        if !self.valid_target(target) {
            return bail();
        }
        self.tick()?;
        self.walk_target(target, RefKind::Write)?;
        self.push_pp_write(target, None, false);
        let (t_start, t_end) = self.expr_range(target);
        self.list_captures.push(ListCapture {
            start: t_start,
            end: t_end,
            lambda_param: false,
        });
        self.expect_word("in")?;
        let condition = self.parse_conditional()?;
        self.walk(condition)?;
        self.expect_punct(b':')?;
        let suite = self.parse_suite(level, Ctx::Suite)?;
        let mut end = suite.block_end;
        if let Some(else_end) = self.parse_else(level)? {
            end = else_end;
        }
        self.pop_frame(frame, end);
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn parse_with(&mut self, asynchronous: bool, level: u32) -> Option<StmtOut> {
        let first = self.peek()?;
        let start = self.toks[first].start;
        let frame = self.push_frame("with_statement", start);
        if asynchronous {
            self.bump()?;
        }
        self.expect_word("with")?;
        loop {
            let value = self.parse_conditional()?;
            let mut target: Option<u32> = None;
            if self.peek_word("as") {
                let as_tok = self.peek()?;
                if self.toks[as_tok].line != self.toks[first].line
                    && self.indent_of(as_tok) < self.indent_of(first)
                    && self.continued_before.binary_search(&as_tok).is_err()
                {
                    return bail();
                }
                self.bump()?;
                let parsed = self.parse_conditional()?;
                if !self.valid_target(parsed) {
                    return bail();
                }
                target = Some(parsed);
            }
            if let Some(target_id) = target {
                self.walk(value)?;
                self.walk_target(target_id, RefKind::Write)?;
                let target_expr = self.exprs[target_id as usize];
                if target_expr.kind == EK::Ident {
                    let name_tok = target_expr.tok as usize;
                    let token = self.toks[name_tok];
                    let value_expr = self.exprs[value as usize];
                    let type_name = match value_expr.kind {
                        EK::Call => self.callee_text(value).map(|callee| {
                            let call_form = format!("{callee}()");
                            let method = if asynchronous {
                                "__aenter__"
                            } else {
                                "__enter__"
                            };
                            let formed = format!("{call_form}.{method}");
                            if asynchronous {
                                format!("await:{formed}")
                            } else {
                                formed
                            }
                        }),
                        EK::Ident | EK::Attr => {
                            let (vs, ve) = self.expr_range(value);
                            let text = self.text_of(vs, ve).to_owned();
                            let method = if asynchronous {
                                "__aenter__"
                            } else {
                                "__enter__"
                            };
                            let formed = format!("{text}.{method}");
                            Some(if asynchronous {
                                format!("await:{formed}")
                            } else {
                                formed
                            })
                        }
                        _ => None,
                    };
                    if let Some(type_name) = type_name {
                        self.tick()?;
                        let (owner, conditional, in_loop) = self.binding_place();
                        self.bindings.push(RawBinding {
                            name: self.tok_text(name_tok).to_owned(),
                            type_name,
                            declared: false,
                            call: true,
                            position: value_expr.start,
                            line: self.line_of_byte(value_expr.start),
                            place_owner: owner,
                            place_conditional: conditional,
                            place_loop: in_loop,
                        });
                    }
                    let _ = token;
                }
                self.pp_writes.push(PpWrite {
                    position: self.exprs[target_id as usize].start,
                    names: self.written_names_of(target_id),
                    attributes: self.written_attributes_of(target_id),
                    optional_left: None,
                    optional_none_chain: false,
                    try_frame: None,
                    typing_type_checking: false,
                });
                if target_expr.kind == EK::Ident {
                    let tok = target_expr.tok as usize;
                    let token = self.toks[tok];
                    self.tick()?;
                    self.list_captures.push(ListCapture {
                        start: token.start,
                        end: token.end,
                        lambda_param: false,
                    });
                }
            } else {
                self.walk(value)?;
            }
            if self
                .peek()
                .is_some_and(|index| self.is_punct_tok(index, b','))
            {
                self.bump()?;
                continue;
            }
            break;
        }
        self.expect_punct(b':')?;
        let suite = self.parse_suite(level, Ctx::Suite)?;
        let end = suite.block_end;
        self.pop_frame(frame, end);
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn parse_try(&mut self, level: u32) -> Option<StmtOut> {
        let kw = self.bump()?;
        let start = self.toks[kw].start;
        let frame = self.push_frame("try_statement", start);
        let parent_module = self.frames[frame]
            .parent
            .is_some_and(|parent| self.frames[parent].kind == "module");
        self.tick()?;
        self.expect_punct(b':')?;
        let body = self.parse_suite(level, Ctx::Suite)?;
        let mut end = body.block_end;
        let mut handlers: Vec<(bool, Vec<StmtSig>)> = Vec::new();
        let mut has_else = false;
        let mut has_finally = false;
        while let Some(index) = self.peek() {
            if self.indent_of(index) != level
                || self.toks[index].kind != Tok::Word
                || self.tok_text(index) != "except"
            {
                break;
            }
            let except_tok = self.bump()?;
            let eframe = self.push_frame("except_clause", self.toks[except_tok].start);
            let star = self
                .peek()
                .is_some_and(|next| self.is_punct_tok(next, b'*'));
            if star {
                self.bump()?;
            }
            if !self
                .peek()
                .is_some_and(|next| self.is_punct_tok(next, b':'))
            {
                let type_expr = self.parse_conditional()?;
                self.walk(type_expr)?;
                if self.peek_word("as") {
                    self.bump()?;
                    self.expect_ident_token()?;
                }
            }
            self.expect_punct(b':')?;
            let suite = self.parse_suite(level, Ctx::Suite)?;
            end = suite.block_end;
            handlers.push((star, suite.sigs));
            self.pop_frame(eframe, end);
        }
        if self.peek().is_some_and(|index| {
            self.indent_of(index) == level
                && self.toks[index].kind == Tok::Word
                && self.tok_text(index) == "else"
        }) {
            has_else = true;
            if let Some(else_end) = self.parse_else(level)? {
                end = else_end;
            }
        }
        if self.peek().is_some_and(|index| {
            self.indent_of(index) == level
                && self.toks[index].kind == Tok::Word
                && self.tok_text(index) == "finally"
        }) {
            let finally_tok = self.bump()?;
            let fframe = self.push_frame("finally_clause", self.toks[finally_tok].start);
            has_finally = true;
            self.expect_punct(b':')?;
            let suite = self.parse_suite(level, Ctx::Suite)?;
            end = suite.block_end;
            self.pop_frame(fframe, end);
        }
        self.pop_frame(frame, end);
        self.pp_tries.push(TrySig {
            end,
            frame,
            parent_module,
            body: body.sigs,
            handlers,
            has_else,
            has_finally,
        });
        Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        })
    }

    fn snapshot(&self) -> Snap {
        Snap {
            pos: self.pos,
            last_line: self.last_line,
            exprs: self.exprs.len(),
            args: self.args.len(),
            elems: self.elems.len(),
            pairs: self.pairs.len(),
            comps: self.comps.len(),
            scope_spans: self.scope_spans.len(),
            stmt_ends: self.stmt_ends.len(),
            defs: self.defs.len(),
            refs: self.refs.len(),
            bindings: self.bindings.len(),
            fields: self.fields.len(),
            envs: self.envs.len(),
            imports: self.imports.len(),
            returns: self.returns.len(),
            matches: self.matches,
            frames: self.frames.len(),
            frame_stack: self.frame_stack.len(),
            decorators: self.decorators.len(),
            pp_writes: self.pp_writes.len(),
            pp_imports: self.pp_imports.len(),
            pp_lambdas: self.pp_lambdas.len(),
            pp_comps: self.pp_comps.len(),
            pp_externals: self.pp_externals.len(),
            pp_tries: self.pp_tries.len(),
            pp_root_defs: self.pp_root_defs.len(),
            context_managers: self.context_managers.len(),
            list_captures: self.list_captures.len(),
            lambda_captures: self.lambda_captures.len(),
            list_globals: self.list_globals.len(),
            lambdas: self.lambdas.len(),
            sql_literals: self.sql_literals.len(),
            entry: self.entry,
            saw_code: self.saw_code,
            nest: self.nest,
            in_default: self.in_default,
        }
    }

    fn restore(&mut self, snap: Snap) {
        self.pos = snap.pos;
        self.last_line = snap.last_line;
        self.exprs.truncate(snap.exprs);
        self.args.truncate(snap.args);
        self.elems.truncate(snap.elems);
        self.pairs.truncate(snap.pairs);
        self.comps.truncate(snap.comps);
        self.scope_spans.truncate(snap.scope_spans);
        self.stmt_ends.truncate(snap.stmt_ends);
        self.defs.truncate(snap.defs);
        self.refs.truncate(snap.refs);
        self.bindings.truncate(snap.bindings);
        self.fields.truncate(snap.fields);
        self.envs.truncate(snap.envs);
        self.imports.truncate(snap.imports);
        self.returns.truncate(snap.returns);
        self.matches = snap.matches;
        self.frames.truncate(snap.frames);
        self.frame_stack.truncate(snap.frame_stack);
        self.decorators.truncate(snap.decorators);
        self.pp_writes.truncate(snap.pp_writes);
        self.pp_imports.truncate(snap.pp_imports);
        self.pp_lambdas.truncate(snap.pp_lambdas);
        self.pp_comps.truncate(snap.pp_comps);
        self.pp_externals.truncate(snap.pp_externals);
        self.pp_tries.truncate(snap.pp_tries);
        self.pp_root_defs.truncate(snap.pp_root_defs);
        self.context_managers.truncate(snap.context_managers);
        self.list_captures.truncate(snap.list_captures);
        self.lambda_captures.truncate(snap.lambda_captures);
        self.list_globals.truncate(snap.list_globals);
        self.lambdas.truncate(snap.lambdas);
        self.sql_literals.truncate(snap.sql_literals);
        self.entry = snap.entry;
        self.saw_code = snap.saw_code;
        self.nest = snap.nest;
        self.in_default = snap.in_default;
    }

    fn try_parse_match(&mut self, level: u32) -> Option<Option<StmtOut>> {
        let snap = self.snapshot();
        let subject = match self.parse_match_head() {
            Some(subject) => subject,
            None => {
                self.restore(snap);
                return Some(None);
            }
        };
        self.walk(subject)?;
        let match_tok = self.toks[subject as usize];
        let _ = match_tok;
        let frame = self.push_frame("match_statement", self.match_start);
        self.tick()?;
        self.expect_punct(b':')?;
        let Some(first_case) = self.peek() else {
            return bail();
        };
        let body_indent = self.indent_of(first_case);
        if body_indent <= level {
            return bail();
        }
        let block_frame = self.push_frame("block", self.toks[first_case].start);
        let mut end = self.toks[first_case].start;
        let mut cases = 0u32;
        while let Some(index) = self.peek() {
            if self.indent_of(index) != body_indent
                || self.toks[index].kind != Tok::Word
                || self.tok_text(index) != "case"
            {
                break;
            }
            let case_tok = self.bump()?;
            let case_frame = self.push_frame("case_clause", self.toks[case_tok].start);
            self.parse_match_pattern()?;
            self.tick()?;
            if !self.at_eol() && self.peek_word("if") {
                self.bump()?;
                let guard = self.parse_conditional()?;
                self.walk(guard)?;
            }
            self.expect_punct(b':')?;
            let suite = self.parse_suite(body_indent, Ctx::Suite)?;
            end = suite.block_end;
            self.pop_frame(case_frame, end);
            cases += 1;
        }
        if cases == 0 {
            return bail();
        }
        self.pop_frame(block_frame, end);
        self.pop_frame(frame, end);
        Some(Some(StmtOut {
            kind: "other",
            sig: StmtSig::Other,
            end,
            docstring: None,
        }))
    }

    fn parse_match_head(&mut self) -> Option<u32> {
        let kw = self.peek()?;
        self.match_start = self.toks[kw].start;
        self.bump()?;
        let subject = self.parse_conditional()?;
        if self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b':'))
            && !self.peek2_is_punct(self.peek()?, b'=')
        {
            Some(subject)
        } else {
            None
        }
    }

    /// One match pattern with optional `as` capture. Returns written names
    /// and written attribute pairs for the post-parse records.
    fn parse_match_pattern(&mut self) -> Option<PatternNames> {
        let first = self.peek()?;
        let start = self.toks[first].start;
        let (mut names, attributes) = self.parse_or_pattern()?;
        if self.peek_word("as") {
            self.bump()?;
            let alias_tok = self.expect_ident_token()?;
            let alias = self.tok_text(alias_tok).to_owned();
            let token = self.toks[alias_tok];
            self.tick()?;
            self.pp_writes.push(PpWrite {
                position: token.start,
                names: vec![alias.clone()],
                attributes: Vec::new(),
                optional_left: None,
                optional_none_chain: false,
                try_frame: None,
                typing_type_checking: false,
            });
            self.list_captures.push(ListCapture {
                start: token.start,
                end: token.end,
                lambda_param: false,
            });
            names.push(alias);
        }
        let end = self.last_end();
        self.list_captures.push(ListCapture {
            start,
            end,
            lambda_param: false,
        });
        self.pp_writes.push(PpWrite {
            position: start,
            names: names.clone(),
            attributes: attributes.clone(),
            optional_left: None,
            optional_none_chain: false,
            try_frame: None,
            typing_type_checking: false,
        });
        Some((names, attributes))
    }

    fn parse_or_pattern(&mut self) -> Option<PatternNames> {
        let (mut names, mut attributes) = self.parse_pattern_atom()?;
        while self
            .peek()
            .is_some_and(|index| self.is_punct_tok(index, b'|'))
        {
            self.bump()?;
            let (more_names, more_attributes) = self.parse_pattern_atom()?;
            names.extend(more_names);
            attributes.extend(more_attributes);
        }
        Some((names, attributes))
    }

    fn dotted_pattern_refs(&mut self, chain: &[usize]) -> Option<Vec<(String, String)>> {
        // Value references for each attribute prefix of a dotted name.
        let mut attributes = Vec::new();
        for depth in 1..chain.len() {
            let name_tok = chain[depth];
            let object_start = self.toks[chain[0]].start;
            let object_end = self.toks[chain[depth - 1]].end;
            let qualifier = self.text_of(object_start, object_end).to_owned();
            let qualifier = if qualifier.len() > crate::domain::facts::QUALIFIER_TEXT_BUDGET
                && qualifier
                    .chars()
                    .nth(crate::domain::facts::QUALIFIER_TEXT_BUDGET)
                    .is_some()
            {
                // No AST chain to tag from; clipped text is the engine fallback
                // when its tagged form does not exist either.
                crate::domain::facts::clip_space(
                    &qualifier,
                    crate::domain::facts::QUALIFIER_TEXT_BUDGET,
                )
            } else {
                qualifier
            };
            let name = self.tok_text(name_tok).to_owned();
            self.emit_ref(
                name.clone(),
                RefKind::Value,
                Some(qualifier),
                name_tok,
                crate::domain::facts::NO_ARITY,
            )?;
            if depth == 1 {
                attributes.push((self.tok_text(chain[0]).to_owned(), name));
            }
        }
        Some(attributes)
    }

    fn parse_pattern_atom(&mut self) -> Option<PatternNames> {
        let index = self.peek()?;
        let token = self.toks[index];
        match token.kind {
            Tok::Word => {
                let word = self.tok_text(index);
                if matches!(word, "True" | "False" | "None") {
                    self.bump()?;
                    return Some((Vec::new(), Vec::new()));
                }
                if is_hard_keyword(word) {
                    return bail();
                }
                // Dotted name or class pattern.
                let mut chain = vec![self.bump()?];
                while self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b'.'))
                {
                    self.bump()?;
                    let part = self.expect_ident_token()?;
                    chain.push(part);
                }
                if self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b'('))
                {
                    let attributes = self.dotted_pattern_refs(&chain)?;
                    self.bump()?;
                    self.nest += 1;
                    let mut names = Vec::new();
                    let mut more_attributes = attributes;
                    loop {
                        if self
                            .peek()
                            .is_some_and(|next| self.is_punct_tok(next, b')'))
                        {
                            break;
                        }
                        // Keyword pattern argument `name=pattern`.
                        let is_kw = self.peek().is_some_and(|next| {
                            self.toks[next].kind == Tok::Word
                                && !is_hard_keyword(self.tok_text(next))
                                && self
                                    .next_code(next + 1)
                                    .is_some_and(|after| self.is_punct_tok(after, b'='))
                                && !self
                                    .next_code(next + 1)
                                    .and_then(|after| self.next_code(after + 1))
                                    .is_some_and(|after| self.is_punct_tok(after, b'='))
                        });
                        if is_kw {
                            self.bump()?;
                            self.bump()?;
                        }
                        let (inner_names, inner_attributes) = self.parse_pattern_with_as()?;
                        names.extend(inner_names);
                        more_attributes.extend(inner_attributes);
                        if self
                            .peek()
                            .is_some_and(|next| self.is_punct_tok(next, b','))
                        {
                            self.bump()?;
                            continue;
                        }
                        break;
                    }
                    self.expect_punct(b')')?;
                    self.nest -= 1;
                    return Some((names, more_attributes));
                }
                if chain.len() == 1 {
                    return Some((vec![self.tok_text(chain[0]).to_owned()], Vec::new()));
                }
                let attributes = self.dotted_pattern_refs(&chain)?;
                Some((Vec::new(), attributes))
            }
            Tok::Number => {
                self.bump()?;
                // A signed literal continues with the number token itself.
                Some((Vec::new(), Vec::new()))
            }
            Tok::Str => {
                self.parse_string_lit()?;
                Some((Vec::new(), Vec::new()))
            }
            Tok::Punct => match self.src[index_byte(&token)] {
                b'[' | b'(' => self.parse_sequence_pattern(token),
                b'{' => self.parse_mapping_pattern(),
                b'-' | b'+' => {
                    self.bump()?;
                    let next = self.peek()?;
                    if self.toks[next].kind == Tok::Number {
                        self.bump()?;
                    }
                    Some((Vec::new(), Vec::new()))
                }
                b'*' => {
                    self.bump()?;
                    let name_tok = self.expect_ident_token()?;
                    Some((vec![self.tok_text(name_tok).to_owned()], Vec::new()))
                }
                _ => bail(),
            },
            _ => bail(),
        }
    }

    fn parse_pattern_with_as(&mut self) -> Option<PatternNames> {
        let (mut names, attributes) = self.parse_or_pattern()?;
        if self.peek_word("as") {
            self.bump()?;
            let alias_tok = self.expect_ident_token()?;
            let alias = self.tok_text(alias_tok).to_owned();
            let token = self.toks[alias_tok];
            self.tick()?;
            self.pp_writes.push(PpWrite {
                position: token.start,
                names: vec![alias.clone()],
                attributes: Vec::new(),
                optional_left: None,
                optional_none_chain: false,
                try_frame: None,
                typing_type_checking: false,
            });
            self.list_captures.push(ListCapture {
                start: token.start,
                end: token.end,
                lambda_param: false,
            });
            names.push(alias);
        }
        Some((names, attributes))
    }

    fn parse_sequence_pattern(&mut self, open: Token) -> Option<PatternNames> {
        let close = if self.src[index_byte(&open)] == b'[' {
            b']'
        } else {
            b')'
        };
        self.bump()?;
        self.nest += 1;
        let mut names = Vec::new();
        let mut attributes = Vec::new();
        if !self
            .peek()
            .is_some_and(|next| self.is_punct_tok(next, close))
        {
            loop {
                if self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b'*'))
                {
                    self.bump()?;
                    let name_tok = self.expect_ident_token()?;
                    names.push(self.tok_text(name_tok).to_owned());
                } else {
                    let (inner_names, inner_attributes) = self.parse_pattern_with_as()?;
                    names.extend(inner_names);
                    attributes.extend(inner_attributes);
                }
                if self
                    .peek()
                    .is_some_and(|next| self.is_punct_tok(next, b','))
                {
                    self.bump()?;
                    if self
                        .peek()
                        .is_some_and(|next| self.is_punct_tok(next, close))
                    {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        self.expect_punct(close)?;
        self.nest -= 1;
        let _ = open;
        Some((names, attributes))
    }

    fn parse_mapping_pattern(&mut self) -> Option<PatternNames> {
        self.bump()?;
        self.nest += 1;
        let mut names = Vec::new();
        let mut attributes = Vec::new();
        loop {
            if self
                .peek()
                .is_some_and(|next| self.is_punct_tok(next, b'}'))
            {
                break;
            }
            if self.peek().is_some_and(|next| {
                self.is_punct_tok(next, b'*') && self.peek2_is_punct(next, b'*')
            }) {
                self.bump()?;
                self.bump()?;
                let name_tok = self.expect_ident_token()?;
                names.push(self.tok_text(name_tok).to_owned());
            } else {
                self.parse_postfix()?;
                self.expect_punct(b':')?;
                let (inner_names, inner_attributes) = self.parse_pattern_with_as()?;
                names.extend(inner_names);
                attributes.extend(inner_attributes);
            }
            if self
                .peek()
                .is_some_and(|next| self.is_punct_tok(next, b','))
            {
                self.bump()?;
                continue;
            }
            break;
        }
        self.expect_punct(b'}')?;
        self.nest -= 1;
        Some((names, attributes))
    }
}

struct Snap {
    pos: usize,
    stmt_ends: usize,
    last_line: u32,
    exprs: usize,
    args: usize,
    elems: usize,
    pairs: usize,
    comps: usize,
    scope_spans: usize,
    defs: usize,
    refs: usize,
    bindings: usize,
    fields: usize,
    envs: usize,
    imports: usize,
    returns: usize,
    matches: u32,
    frames: usize,
    frame_stack: usize,
    decorators: usize,
    pp_writes: usize,
    pp_imports: usize,
    pp_lambdas: usize,
    pp_comps: usize,
    pp_externals: usize,
    pp_tries: usize,
    pp_root_defs: usize,
    context_managers: usize,
    list_captures: usize,
    lambda_captures: usize,
    list_globals: usize,
    lambdas: usize,
    sql_literals: usize,
    entry: bool,
    saw_code: bool,
    nest: u32,
    in_default: u32,
}

fn scope_of(ranges: &[(u32, u32)], parents: &[Option<u32>], position: u32) -> Option<u32> {
    let after = ranges.partition_point(|&(start, _)| start <= position);
    let mut candidate = after.checked_sub(1)?;
    loop {
        if ranges[candidate].0 <= position && position < ranges[candidate].1 {
            return u32::try_from(candidate).ok();
        }
        candidate = parents[candidate]? as usize;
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

fn ref_priority(kind: Option<RefKind>) -> u8 {
    match kind {
        Some(RefKind::Inherit | RefKind::Implement) => 3,
        Some(RefKind::Call) => 2,
        Some(RefKind::Value) => 0,
        Some(_) => 1,
        None => 0,
    }
}

impl<'a> Parser<'a> {
    fn doc_comment_for(&self, def: &RawDef) -> String {
        // Comments above a suite block are siblings of the block, not of its
        // first statement: the engine reaches them only when the block holds
        // that single statement (anchor climb). First statement of a larger
        // block therefore sees no comment doc, only its own docstring.
        if let Some(frame) = def.block_frame.and_then(|id| self.frames.get(id))
            && frame.stmt_count > 1
        {
            let between = self.stmt_ends.partition_point(|&end| end <= frame.start);
            let is_first =
                !(between < self.stmt_ends.len() && self.stmt_ends[between] < def.line_byte);
            if is_first {
                return match &def.docstring {
                    Some(docstring) => crate::domain::facts::first_sentence(docstring),
                    None => String::new(),
                };
            }
        }
        let anchor_byte = def.line_byte;
        let mut expected_row = self.line_of_byte(anchor_byte);
        let mut lines: Vec<String> = Vec::new();
        // Comment and decorator items before the definition, nearest first.
        let mut items: Vec<(u32, u32, u32, u32, bool)> = Vec::new();
        for &(start, end, line, end_line) in &self.comments {
            if end <= anchor_byte {
                items.push((start, end, line, end_line, false));
            }
        }
        for &(start, end, line, end_line) in &self.decorators {
            if end <= anchor_byte {
                items.push((start, end, line, end_line, true));
            }
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.1));
        let mut boundary = anchor_byte;
        let mut passed_decorator = false;
        let mut prev_start = anchor_byte;
        for position in 0..items.len() {
            let (start, end, line, end_line, is_decorator) = items[position];
            if end > boundary {
                continue;
            }
            if end_line + 1 < expected_row {
                break;
            }
            let between = self.stmt_ends.partition_point(|&stmt_end| stmt_end <= end);
            if between < self.stmt_ends.len() && self.stmt_ends[between] <= prev_start {
                break;
            }
            prev_start = start;
            if is_decorator {
                passed_decorator = true;
                boundary = start;
                expected_row = line;
                continue;
            }
            if passed_decorator
                && !items[position + 1..]
                    .iter()
                    .any(|item| item.4 && item.1 <= start && item.3 + 1 >= line)
            {
                break;
            }
            let text = self.text_of(start, end);
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            if start != 0 || !text.starts_with("#!") {
                lines.push(strip_comment(text));
            }
            expected_row = line;
        }
        lines.reverse();
        if lines.is_empty()
            && let Some(docstring) = &def.docstring
        {
            return crate::domain::facts::first_sentence(docstring);
        }
        crate::domain::facts::first_sentence(&lines.join(" "))
    }

    fn file_doc(&self) -> String {
        if let Some(docstring) = &self.module_docstring {
            return crate::domain::facts::clip_space(docstring, 400);
        }
        let first_code = self
            .toks
            .iter()
            .find(|token| token.kind != Tok::LineComment)
            .map_or(u32::MAX, |token| token.start);
        let mut lines = Vec::new();
        for &(start, end, _, _) in &self.comments {
            if start >= first_code {
                break;
            }
            let text = self.text_of(start, end);
            if text.starts_with("#!") {
                continue;
            }
            lines.push(strip_comment(
                text.trim_start_matches("//!").trim_start_matches("/*!"),
            ));
        }
        crate::domain::facts::clip_space(&lines.join(" "), 400)
    }

    fn signature_for(&self, def: &RawDef) -> String {
        let raw: &str = match def.body_start {
            Some(body) => self.text_of(def.line_byte, body),
            None => {
                let text = self.text_of(def.line_byte, def.end);
                text.split(['{', '\n']).next().unwrap_or_default()
            }
        };
        let text = engine::tidy_brackets(&crate::domain::facts::normalize_space(raw));
        let trimmed = text
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =")
            .to_owned();
        crate::domain::facts::clip(&engine::compact_parameters(&trimmed, &def.name, 160), 160)
    }

    fn assemble(&mut self, hooks: &Hooks, capture_sql: bool) -> Parsed {
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(u32, u32)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let context = FileContext {
            path: self.path,
            package: None,
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut parents: Vec<Option<u32>> = Vec::with_capacity(defs.len());
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if ranges[top].1 <= def.start {
                    stack.pop();
                } else {
                    break;
                }
            }
            let parent = stack.last().copied();
            stack.push(index);
            parents.push(parent.and_then(|p| u32::try_from(p).ok()));
            let parent_is_type = parent.is_some_and(|p| symbols[p].kind().is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(symbols[p].kind(), SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            let owner: String = parent
                .filter(|&p| kind == SymKind::Method && symbols[p].kind().is_type())
                .map_or_else(String::new, |p| symbols[p].name.to_string());
            let inherited =
                parent.map_or(0, |p| symbols[p].flags & crate::domain::facts::FLAG_TEST);
            let node_kind = match def.kind {
                SymKind::Fn => "function_definition",
                SymKind::Class => "class_definition",
                _ => "expression_statement",
            };
            let definition = Definition {
                node_kind,
                kind,
                name: &def.name,
                text: self.text_of(def.line_byte, def.end),
                decorations: &def.decorations,
                test_declaration: false,
                inherited,
                parent: parent.map(|p| (symbols[p].kind(), symbols[p].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (hooks.exported)(&definition);
            let flags = (hooks.flags)(&definition, &context)
                | inherited
                | if kind == SymKind::Method && def.stub {
                    crate::domain::facts::FLAG_PYTHON_ABSTRACT_STUB
                } else {
                    0
                };
            symbols.push(Symbol {
                kind: Some(kind),
                name: Name::from(def.name.as_str()),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: Name::from(owner.as_str()),
                line: self.line_of_byte(def.line_byte),
                end_line: def.end_line,
                signature: Name::from(self.signature_for(def).as_str()),
                doc: self.doc_comment_for(def).into_boxed_str(),
                terms: String::new().into_boxed_str(),
                exported,
                flags,
            });
        }
        let spans: Vec<(usize, usize)> = ranges
            .iter()
            .map(|&(start, end)| (start as usize, end as usize))
            .collect();

        // --- references ---
        let def_name_bytes: FastSet<u32> = defs
            .iter()
            .filter_map(|def| {
                let target = self.def_name_byte(def);
                self.toks
                    .binary_search_by_key(&target, |token| token.start)
                    .ok()
                    .map(|_| target)
            })
            .collect();
        let list_value_names: FastSet<String> = self
            .refs
            .iter()
            .filter(|raw| raw.in_list)
            .map(|raw| raw.name.clone())
            .collect();
        let mut raw_refs = std::mem::take(&mut self.refs);
        raw_refs.retain(|raw| !def_name_bytes.contains(&raw.byte));
        raw_refs.sort_by_key(|raw| raw.byte);
        let mut folded: Vec<RawRef> = Vec::with_capacity(raw_refs.len());
        for raw in raw_refs {
            if let Some(existing) = folded.last_mut()
                && existing.byte == raw.byte
            {
                if ref_priority(Some(existing.kind)) >= ref_priority(Some(raw.kind)) {
                    *existing = raw;
                }
                continue;
            }
            folded.push(raw);
        }
        // Python records the list-value names before folding drops duplicates.
        let _ = &list_value_names;
        let local_functions: FastSet<String> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.to_string())
            .collect();
        struct FoldedRef {
            name: String,
            kind: RefKind,
            qualifier: Option<String>,
            scope: Option<u32>,
            line: u32,
            byte: u32,
            arity: u8,
            in_list: bool,
            identity: Option<String>,
        }
        let mut facts_refs: Vec<FoldedRef> = Vec::with_capacity(folded.len());
        for raw in folded {
            let builtin = raw.qualifier.is_none() && (hooks.builtin)(&raw.name);
            if builtin && !local_functions.contains(&raw.name) {
                continue;
            }
            let mut scope = scope_of(&ranges, &parents, raw.byte);
            if raw.kind == RefKind::Value
                && raw.qualifier.is_none()
                && raw.in_list
                && let Some(current) = scope
            {
                let decorator = raw.byte < defs[current as usize].line_byte;
                if decorator || raw.in_default {
                    scope = symbols[current as usize].parent;
                }
            }
            facts_refs.push(FoldedRef {
                name: raw.name,
                kind: raw.kind,
                qualifier: raw.qualifier,
                scope,
                line: raw.line,
                byte: raw.byte,
                arity: raw.arity,
                in_list: raw.in_list,
                identity: None,
            });
        }

        // --- python list locals, lambdas, globals ---
        let binds_list = |text: &str, values: &FastSet<String>| {
            values.iter().any(|name| text.contains(name.as_str()))
        };
        let mut locals: Vec<(u32, String)> = Vec::new();
        for capture in &self.list_captures {
            if capture.lambda_param {
                continue;
            }
            if !binds_list(self.text_of(capture.start, capture.end), &list_value_names) {
                continue;
            }
            self.identifiers_in(capture.start, capture.end, &mut locals);
        }
        let mut lambda_spans: std::collections::HashMap<String, Vec<(u32, u32)>> =
            std::collections::HashMap::new();
        for &(cap_start, cap_end, params_start) in &self.lambda_captures {
            if !binds_list(self.text_of(cap_start, cap_end), &list_value_names) {
                continue;
            }
            let Some(body) = self
                .pp_lambdas
                .iter()
                .find(|record| record.position == params_start)
                .and_then(|record| record.body)
            else {
                continue;
            };
            let mut found: Vec<(u32, String)> = Vec::new();
            self.identifiers_in(cap_start, cap_end, &mut found);
            let Some((_, name)) = found.into_iter().next() else {
                continue;
            };
            lambda_spans.entry(name).or_default().push(body);
        }
        for spans in lambda_spans.values_mut() {
            spans.sort_unstable();
            let mut end = 0;
            for span in spans.iter_mut() {
                end = end.max(span.1);
                span.1 = end;
            }
        }
        let globals: FastSet<(Option<u32>, String)> = self
            .list_globals
            .iter()
            .map(|&(pos, ref name)| (scope_of(&ranges, &parents, pos), name.clone()))
            .collect();
        let shadowed: FastSet<(Option<u32>, String)> = locals
            .iter()
            .map(|&(pos, ref name)| (scope_of(&ranges, &parents, pos), name.clone()))
            .collect();
        let mut definitions: std::collections::HashMap<(Option<u32>, String), u32> =
            std::collections::HashMap::new();
        for symbol in &symbols {
            if symbol.kind == Some(SymKind::Fn) {
                definitions
                    .entry((symbol.parent, symbol.name.to_string()))
                    .and_modify(|line| *line = (*line).min(symbol.line))
                    .or_insert(symbol.line);
            }
        }

        // --- fields: merge, conditional resolution, grouping ---
        let mut merged_fields: Vec<RawField> = Vec::new();
        for field in std::mem::take(&mut self.fields) {
            if let Some(existing) = merged_fields
                .iter_mut()
                .find(|existing| existing.position == field.position && existing.name == field.name)
            {
                if !field.type_name.is_empty() {
                    existing.type_name = field.type_name;
                }
                if existing.type_name.is_empty() && existing.conditional_callee.is_none() {
                    existing.conditional_callee = field.conditional_callee;
                }
            } else {
                merged_fields.push(field);
            }
        }
        merged_fields.sort_by_key(|field| field.position);
        let list_block = !locals.is_empty()
            || !lambda_spans.is_empty()
            || !self.list_globals.is_empty()
            || merged_fields
                .iter()
                .any(|field| field.conditional_callee.is_some());
        if list_block {
            for field in &mut merged_fields {
                let Some(callee) = field.conditional_callee.take() else {
                    continue;
                };
                if !field.type_name.is_empty() {
                    continue;
                }
                let mut scope = scope_of(&ranges, &parents, field.position);
                while let Some(current) = scope {
                    if shadowed.contains(&(scope, callee.clone()))
                        || definitions.contains_key(&(scope, callee.clone()))
                    {
                        break;
                    }
                    scope = symbols[current as usize].parent;
                }
                if scope.is_none() && !definitions.contains_key(&(None, callee.clone())) {
                    field.type_name = callee;
                }
            }
            facts_refs.retain_mut(|entry| {
                if entry.kind != RefKind::Value || entry.qualifier.is_some() || !entry.in_list {
                    return true;
                }
                if lambda_spans.get(&entry.name).is_some_and(|spans| {
                    spans
                        .iter()
                        .any(|&(s, e)| s <= entry.byte && entry.byte < e)
                }) {
                    return false;
                }
                let mut scope = entry.scope;
                loop {
                    if shadowed.contains(&(scope, entry.name.clone())) {
                        return false;
                    }
                    if globals.contains(&(scope, entry.name.clone())) {
                        entry.identity = Some("python-list-global".to_owned());
                        return true;
                    }
                    if definitions
                        .get(&(scope, entry.name.clone()))
                        .is_some_and(|&line| line < entry.line)
                    {
                        return true;
                    }
                    let Some(current) = scope else {
                        return true;
                    };
                    scope = symbols[current as usize].parent;
                }
            });
        }
        let list_global_bytes: Vec<u32> = facts_refs
            .iter()
            .filter(|entry| entry.identity.is_some())
            .map(|entry| entry.byte)
            .collect();
        let mut refs: Vec<Ref> = facts_refs
            .iter()
            .map(|entry| Ref {
                kind: entry.kind,
                name: Name::from(entry.name.as_str()),
                qualifier: entry.qualifier.as_deref().map(Name::from),
                scope: entry.scope,
                line: entry.line,
                byte: entry.byte,
                arity: entry.arity,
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
        {
            let mut seen: FastSet<(RefKind, String, Option<String>, Option<u32>)> =
                FastSet::default();
            refs.retain(|reference| {
                !reference.kind.is_value_access()
                    || seen.insert((
                        reference.kind,
                        reference.name.to_string(),
                        reference.qualifier.as_deref().map(str::to_owned),
                        reference.scope,
                    ))
            });
        }

        // --- imports ---
        let mut facts_imports = std::mem::take(&mut self.imports);
        facts_imports.sort_by(|a, b| {
            (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
                b.line,
                &b.spec,
                &b.names,
                &b.alias,
                b.reexport,
                b.type_only,
            ))
        });

        // --- bindings ---
        let mut raw_bindings = std::mem::take(&mut self.bindings);
        self.unprove_rebound(&mut raw_bindings);
        let typed_scopes: FastSet<(Option<u32>, String)> = raw_bindings
            .iter()
            .filter(|raw| !raw.type_name.is_empty())
            .map(|raw| (scope_of(&ranges, &parents, raw.position), raw.name.clone()))
            .collect();
        let mut facts_bindings: Vec<Binding> = Vec::new();
        for raw in &raw_bindings {
            let scope = scope_of(&ranges, &parents, raw.position);
            if raw.type_name.is_empty() && !typed_scopes.contains(&(scope, raw.name.clone())) {
                continue;
            }
            let type_name = if raw.call {
                format!("{}()", raw.type_name)
            } else {
                raw.type_name.clone()
            };
            facts_bindings.push(Binding {
                scope,
                name: Name::from(raw.name.as_str()),
                type_name: Name::from(type_name.as_str()),
                line: raw.line,
                visibility: None,
                value_byte: raw.position,
                declared: raw.declared,
            });
        }
        for &(position, _, ref type_name) in &self.returns {
            if let Some(scope) = scope_of(&ranges, &parents, position) {
                facts_bindings.push(Binding {
                    scope: Some(scope),
                    name: Name::from(""),
                    type_name: Name::from(type_name.as_str()),
                    line: symbols[scope as usize].line,
                    visibility: None,
                    value_byte: crate::domain::facts::NO_BYTE,
                    declared: true,
                });
            }
        }
        facts_bindings.sort_by(|a, b| {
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
        facts_bindings.dedup();

        // --- fields grouping ---
        let mut grouped: Vec<Fields> = Vec::new();
        for field in merged_fields {
            let Some(mut owner) = scope_of(&ranges, &parents, field.position) else {
                continue;
            };
            while !symbols[owner as usize].kind().is_type() {
                match symbols[owner as usize].parent {
                    Some(parent) => owner = parent,
                    None => break,
                }
            }
            if !symbols[owner as usize].kind().is_type() {
                continue;
            }
            match grouped.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(FieldName::Text(field.name));
                    group.types.push(field.type_name);
                }
                None => grouped.push(Fields {
                    owner,
                    names: vec![FieldName::Text(field.name)],
                    types: vec![field.type_name],
                }),
            }
        }

        // --- envs ---
        let mut facts_envs: Vec<EnvRead> = Vec::new();
        for env in &self.envs {
            if env.name.is_empty() {
                continue;
            }
            facts_envs.push(EnvRead {
                name: env.name.clone(),
                scope: scope_of(&ranges, &parents, env.position),
                line: env.line,
                access: EnvAccess::Read,
            });
        }
        facts_envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });

        let mut facts = crate::domain::facts::Facts {
            symbols,
            imports: facts_imports,
            refs,
            bindings: facts_bindings,
            envs: facts_envs,
            fields: grouped,
            doc: self.file_doc(),
            entry: self.entry,
            coverage: Coverage::Complete,
            ..crate::domain::facts::Facts::default()
        };
        if !self.structural.is_empty() {
            let mut collect_ids: Vec<SourceIdentity> = Vec::new();
            for (start, identity) in &self.structural {
                if let Some(index) = spans
                    .iter()
                    .position(|&(span_start, _)| span_start == *start as usize)
                    && let Ok(index) = u32::try_from(index)
                {
                    collect_ids.push(SourceIdentity {
                        kind: SourceIdentityKind::Symbol,
                        index,
                        identity: identity.clone(),
                    });
                }
            }
            collect_ids.sort_unstable_by_key(|item| (item.kind, item.index));
            if !collect_ids.is_empty() {
                facts.source_identities = Some(collect_ids.into_boxed_slice());
            }
        }
        if !list_global_bytes.is_empty() {
            let mut ids: Vec<SourceIdentity> = facts
                .source_identities
                .take()
                .map_or_else(Vec::new, |items| items.into_vec());
            for (index, reference) in facts.refs.iter().enumerate() {
                if list_global_bytes.contains(&reference.byte)
                    && let Ok(index) = u32::try_from(index)
                {
                    ids.push(SourceIdentity {
                        kind: SourceIdentityKind::Reference,
                        index,
                        identity: "python-list-global".to_owned(),
                    });
                }
            }
            ids.sort_unstable_by_key(|item| (item.kind, item.index));
            ids.dedup_by_key(|item| (item.kind, item.index));
            if !ids.is_empty() {
                facts.source_identities = Some(ids.into_boxed_slice());
            }
        }
        if capture_sql {
            let literals: Vec<(usize, &str)> = self
                .sql_literals
                .iter()
                .map(|(offset, content)| (*offset, content.as_str()))
                .collect();
            crate::extract::sql::embedded_from_literals(self.text, &literals, &mut facts);
        }
        Parsed {
            facts,
            spans,
            identities: Vec::new(),
            incomplete: false,
        }
    }

    fn def_name_byte(&self, def: &RawDef) -> u32 {
        // The name token right after the definition keyword (or the target).
        let index = self
            .toks
            .partition_point(|token| token.start < def.line_byte);
        if let Some(token) = self.toks.get(index) {
            if token.start == def.line_byte {
                // `def`/`class`/`async` keyword: the name is the next word.
                return self
                    .next_code(index + 1)
                    .and_then(|next| {
                        (self.toks[next].kind == Tok::Word).then_some(self.toks[next].start)
                    })
                    .unwrap_or(def.line_byte);
            }
            return token.start;
        }
        def.line_byte
    }

    fn unprove_rebound(&self, bindings: &mut [RawBinding]) {
        use std::collections::HashMap;
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, raw) in bindings.iter().enumerate() {
            by_name.entry(raw.name.clone()).or_default().push(index);
        }
        let mut unproven: Vec<usize> = Vec::new();
        for keys in by_name.values().filter(|keys| keys.len() > 1) {
            let kind_of = |index: usize| {
                (
                    (!bindings[index].type_name.is_empty())
                        .then(|| bindings[index].type_name.clone()),
                    bindings[index].call,
                )
            };
            if keys.iter().all(|&key| kind_of(key) == kind_of(keys[0])) {
                continue;
            }
            for &key in keys {
                let place = &bindings[key];
                let reached = keys.iter().any(|&other| {
                    let other_raw = &bindings[other];
                    other_raw.place_owner == place.place_owner
                        && kind_of(other) != kind_of(key)
                        && if other_raw.position < place.position {
                            place.place_conditional
                        } else {
                            other_raw.place_loop
                        }
                });
                if reached {
                    unproven.push(key);
                }
            }
        }
        for key in unproven {
            bindings[key].declared = false;
        }
    }

    fn enclosing_block_frame(&self) -> Option<usize> {
        self.frame_stack
            .iter()
            .rev()
            .copied()
            .find(|&id| self.frames[id].kind == "block")
    }

    fn owner_at(&self, parsed: &Parsed, position: u32) -> Option<u32> {
        import_owner_parsed(&parsed.spans, &parsed.facts.symbols, position)
    }

    fn try_sig(&self, frame: usize) -> Option<&TrySig> {
        self.pp_tries.iter().find(|sig| sig.frame == frame)
    }

    fn optional_import_try(&self, sig: &TrySig, name: &str) -> bool {
        let found = sig.body.iter().any(|stmt| {
            matches!(stmt, StmtSig::Import(imports)
                if imports.iter().any(|import| bound_name(import).as_deref() == Some(name)))
        });
        if !found || sig.handlers.is_empty() || sig.has_else || sig.has_finally {
            return false;
        }
        for &(star, ref handler) in &sig.handlers {
            if star {
                return false;
            }
            let mut bound = false;
            for stmt in handler {
                let StmtSig::NoneAssign(Some(names)) = stmt else {
                    return false;
                };
                bound |= names.iter().any(|written| written == name);
            }
            if !bound {
                return false;
            }
        }
        true
    }

    fn function_local_import_try(&self, sig: &TrySig, parsed: &Parsed, position: u32) -> bool {
        if sig.has_else || sig.has_finally || sig.handlers.iter().any(|&(star, _)| star) {
            return false;
        }
        let callable = self
            .owner_at(parsed, position)
            .and_then(|owner| parsed.facts.symbols.get(owner as usize))
            .is_some_and(|symbol| symbol.kind().is_callable());
        callable && !sig.handlers.is_empty()
    }

    fn callable_fallback(&self, sig: &TrySig, facts_imports: &[Import]) -> Option<(usize, usize)> {
        if sig.has_else || sig.has_finally || sig.handlers.is_empty() {
            return None;
        }
        let [StmtSig::Import(imports)] = sig.body.as_slice() else {
            return None;
        };
        let [import] = imports.as_slice() else {
            return None;
        };
        let name = bound_name(import)?.to_owned();
        let mut fallback: Option<String> = None;
        for &(star, ref handler) in &sig.handlers {
            if star {
                return None;
            }
            let [StmtSig::AssignIdent(left, right)] = handler.as_slice() else {
                return None;
            };
            if *left != name || fallback.is_some() {
                return None;
            }
            fallback = Some(right.clone());
        }
        let fallback = fallback?;
        let selected = facts_imports.iter().position(|value| value == import)?;
        let fallback_index = facts_imports
            .iter()
            .position(|value| bound_name(value).as_deref() == Some(fallback.as_str()))?;
        Some((selected, fallback_index))
    }

    fn post_parse(&mut self, parsed: &mut Parsed) {
        let symbols = &parsed.facts.symbols;
        // Duplicate top-level function names.
        let mut name_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for symbol in symbols {
            if symbol.kind == Some(SymKind::Fn) && symbol.parent.is_none() {
                *name_counts.entry(symbol.name.to_string()).or_default() += 1;
            }
        }
        let duplicates: FastSet<String> = name_counts
            .iter()
            .filter(|(_, count)| **count > 1)
            .map(|(name, _)| name.clone())
            .collect();
        if parsed.facts.imports.is_empty() && duplicates.is_empty() {
            return;
        }
        let mut identities: Vec<SourceIdentity> = parsed
            .facts
            .source_identities
            .take()
            .map_or_else(Vec::new, |items| items.into_vec());
        // Direct (module-level) imports by value equality.
        let direct_values: Vec<Import> = self
            .pp_imports
            .iter()
            .filter(|record| record.direct)
            .flat_map(|record| record.expanded.clone())
            .collect();
        let direct_imports: Vec<bool> = parsed
            .facts
            .imports
            .iter()
            .map(|import| direct_values.contains(import))
            .collect();
        let facts_imports = parsed.facts.imports.clone();
        for record in self.pp_imports.iter().filter(|record| record.direct) {
            for import in &record.expanded {
                let Some(index) = facts_imports.iter().position(|value| value == import) else {
                    continue;
                };
                if let Ok(index) = u32::try_from(index) {
                    identities.push(SourceIdentity {
                        kind: SourceIdentityKind::PythonDirectImport,
                        index,
                        identity: "direct".to_owned(),
                    });
                }
            }
        }
        // Direct definitions (undecorated top-level functions).
        let mut direct_definitions: Vec<usize> = Vec::new();
        for &node_start in &self.pp_root_defs {
            let mut index = parsed
                .spans
                .partition_point(|&(start, _)| (start as u32) < node_start);
            while parsed
                .spans
                .get(index)
                .is_some_and(|&(start, _)| start as u32 == node_start)
            {
                if parsed.facts.symbols[index].kind == Some(SymKind::Fn)
                    && parsed.facts.symbols[index].parent.is_none()
                {
                    direct_definitions.push(index);
                }
                index += 1;
            }
        }
        // Write evidence.
        let mut writes: std::collections::HashMap<Option<u32>, FastSet<String>> =
            std::collections::HashMap::new();
        let mut context_writes: Vec<(Option<u32>, String, String)> = Vec::new();
        let mut context_names: std::collections::HashMap<Option<u32>, FastSet<String>> =
            std::collections::HashMap::new();
        let mut external_writes: FastSet<String> = FastSet::default();
        let mut module_write_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut module_definition_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut expression_writes: std::collections::HashMap<String, Vec<std::ops::Range<u32>>> =
            std::collections::HashMap::new();
        let track_context_writes = parsed
            .facts
            .imports
            .iter()
            .any(|import| import.spec == "contextlib")
            || parsed.facts.bindings.iter().any(|binding| {
                binding.type_name.ends_with("().__enter__()")
                    || binding.type_name.ends_with("().__aenter__()")
            });
        for write in &self.pp_writes {
            let owner = self.owner_at(parsed, write.position);
            let optional_fallback = write.optional_left.as_ref().is_some_and(|name| {
                write.optional_none_chain
                    && write.try_frame.is_some_and(|frame| {
                        self.try_sig(frame)
                            .is_some_and(|sig| self.optional_import_try(sig, name))
                    })
            });
            if !optional_fallback && write.typing_type_checking {
                external_writes.insert("typing".to_owned());
            }
            if track_context_writes {
                for (object, member) in &write.attributes {
                    context_writes.push((owner, object.clone(), member.clone()));
                }
            }
            for name in &write.names {
                if track_context_writes {
                    context_names.entry(owner).or_default().insert(name.clone());
                }
                if owner.is_none() {
                    *module_write_counts.entry(name.clone()).or_default() += 1;
                }
                if !optional_fallback {
                    writes.entry(owner).or_default().insert(name.clone());
                }
            }
        }
        for record in &self.pp_lambdas {
            let owner = self.owner_at(parsed, record.position);
            for name in &record.names {
                if let Some((body_start, body_end)) = record.body {
                    expression_writes
                        .entry(name.clone())
                        .or_default()
                        .push(body_start..body_end);
                } else {
                    writes.entry(owner).or_default().insert(name.clone());
                }
            }
        }
        for record in &self.pp_comps {
            let owner = self.owner_at(parsed, record.position);
            for name in &record.names {
                if let Some((range_start, range_end)) = record.range {
                    expression_writes
                        .entry(name.clone())
                        .or_default()
                        .push(range_start..range_end);
                } else {
                    writes.entry(owner).or_default().insert(name.clone());
                }
            }
        }
        for name in self.pp_externals.clone() {
            external_writes.insert(name);
        }
        // Function/class definitions as writes of their parent scope. The
        // raw defs were taken by assemble; derive from the folded symbols.
        for (index, symbol) in parsed.facts.symbols.iter().enumerate() {
            if !matches!(
                symbol.kind(),
                SymKind::Fn | SymKind::Method | SymKind::Class
            ) {
                continue;
            }
            let start =
                u32::try_from(parsed.spans.get(index).map_or(0, |span| span.0)).unwrap_or(0);
            let owner = self
                .owner_at(parsed, start)
                .and_then(|owner_index| parsed.facts.symbols[owner_index as usize].parent);
            if owner.is_none() {
                *module_definition_counts
                    .entry(symbol.name.to_string())
                    .or_default() += 1;
            }
            writes
                .entry(owner)
                .or_default()
                .insert(symbol.name.to_string());
        }

        // Non-direct imports: scopes, after-try, optional-try, TYPE_CHECKING.
        let mut scopes: Vec<(usize, String)> = Vec::new();
        let mut after_tries: Vec<(usize, String)> = Vec::new();
        let mut optional_tries: Vec<(usize, String)> = Vec::new();
        let mut type_candidates: Vec<usize> = Vec::new();
        let mut repeated: FastSet<usize> = FastSet::default();
        for record in self.pp_imports.iter().filter(|record| !record.direct) {
            let ancestors = &record.ancestors;
            let scope_identity = self.import_scope_identity(parsed, record);
            let after_try_identity = self.import_after_try_identity(parsed, record);
            let type_checking = self.is_type_checking_import(ancestors);
            for import in &record.expanded {
                let first = parsed
                    .facts
                    .imports
                    .partition_point(|value| value.line < record.line);
                let last = parsed
                    .facts
                    .imports
                    .partition_point(|value| value.line <= record.line);
                let Some(index) =
                    (first..last).find(|&index| &parsed.facts.imports[index] == import)
                else {
                    continue;
                };
                let optional_identity = self.import_optional_try_identity(parsed, record, import);
                let already = scopes.iter().any(|(i, _)| *i == index)
                    || after_tries.iter().any(|(i, _)| *i == index)
                    || optional_tries.iter().any(|(i, _)| *i == index)
                    || type_candidates.contains(&index);
                if already {
                    repeated.insert(index);
                } else {
                    if let Some(identity) = &scope_identity {
                        scopes.push((index, identity.clone()));
                    }
                    if let Some(identity) = &after_try_identity {
                        after_tries.push((index, identity.clone()));
                    }
                    if let Some(identity) = optional_identity {
                        optional_tries.push((index, identity));
                    }
                    if type_checking {
                        type_candidates.push(index);
                    }
                }
            }
        }
        // TYPE_CHECKING type-only marking.
        let typing_bound: Vec<usize> = parsed
            .facts
            .imports
            .iter()
            .enumerate()
            .filter(|(_, import)| bound_name(import).as_deref() == Some("typing"))
            .map(|(index, _)| index)
            .collect();
        let typing_proven = matches!(typing_bound.as_slice(), [index]
            if facts_imports[*index].spec == "typing"
                && facts_imports[*index].names.is_empty()
                && direct_imports[*index])
            && !writes
                .get(&None)
                .is_some_and(|names| names.contains("typing"))
            && !external_writes.contains("typing");
        if typing_proven {
            for &index in &type_candidates {
                if !repeated.contains(&index) {
                    parsed.facts.imports[index].type_only = true;
                }
            }
        }
        // Unique scopes / after-tries / optional-tries.
        let import_safe = |index: usize, identity: &str| -> bool {
            let Some(name) = bound_name(&facts_imports[index]) else {
                return false;
            };
            let Some((owner, _)) = crate::domain::facts::python_import_scope(identity) else {
                return false;
            };
            !writes
                .get(&owner)
                .is_some_and(|names| names.contains(&name))
                && !external_writes.contains(&name)
        };
        for (index, identity) in &scopes {
            if import_safe(*index, identity)
                && !repeated.contains(index)
                && let Ok(index) = u32::try_from(*index)
            {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonImportScope,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        for (index, identity) in &after_tries {
            if import_safe(*index, identity)
                && !repeated.contains(index)
                && let Ok(index) = u32::try_from(*index)
            {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonImportAfterTry,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        for (index, identity) in &optional_tries {
            if import_safe(*index, identity)
                && !repeated.contains(index)
                && let Ok(index) = u32::try_from(*index)
            {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonImportOptionalTry,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        // Module-level definitions suppressing imports, direct definitions.
        for (index, import) in facts_imports.iter().enumerate() {
            let Some(name) = bound_name(import) else {
                continue;
            };
            if module_definition_counts.contains_key(&name)
                && !module_write_counts.contains_key(&name)
                && !external_writes.contains(&name)
                && direct_imports[index]
                && let Ok(index) = u32::try_from(index)
            {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonImportNoModuleWrite,
                    index,
                    identity: "unwritten".to_owned(),
                });
            }
        }
        let imported: FastSet<String> = facts_imports.iter().filter_map(bound_name).collect();
        for &index in &direct_definitions {
            let name = parsed.facts.symbols[index].name.to_string();
            if (imported.contains(&name)
                || module_definition_counts
                    .get(&name)
                    .is_some_and(|count| *count > 1))
                && !module_write_counts.contains_key(&name)
                && !external_writes.contains(&name)
                && let Ok(index) = u32::try_from(index)
            {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonDirectDefinition,
                    index,
                    identity: "direct".to_owned(),
                });
            }
        }
        // Callable fallbacks from module-level try statements.
        let mut callable_fallbacks: Vec<(usize, usize, u32)> = Vec::new();
        for sig in self.pp_tries.iter().filter(|sig| sig.parent_module) {
            if let Some((selected, fallback)) = self.callable_fallback(sig, &facts_imports) {
                callable_fallbacks.push((selected, fallback, sig.end));
            }
        }
        let callable_fallbacks: Vec<(usize, usize, u32)> = callable_fallbacks
            .into_iter()
            .filter(|(selected, fallback, _)| {
                let Some(selected_name) = bound_name(&facts_imports[*selected]) else {
                    return false;
                };
                let Some(fallback_name) = bound_name(&facts_imports[*fallback]) else {
                    return false;
                };
                selected_name != fallback_name
                    && module_write_counts.get(&selected_name) == Some(&1)
                    && !module_definition_counts.contains_key(&selected_name)
                    && !writes
                        .get(&None)
                        .is_some_and(|names| names.contains(&fallback_name))
                    && !external_writes.contains(&selected_name)
                    && !external_writes.contains(&fallback_name)
                    && direct_imports[*fallback]
                    && facts_imports[*fallback].line < facts_imports[*selected].line
                    && facts_imports
                        .iter()
                        .filter(|import| {
                            bound_name(import).as_deref() == Some(selected_name.as_str())
                        })
                        .count()
                        == 1
                    && facts_imports
                        .iter()
                        .filter(|import| {
                            bound_name(import).as_deref() == Some(fallback_name.as_str())
                        })
                        .count()
                        == 1
            })
            .collect();
        // Shadowed-import references and callable fallbacks per reference.
        let mut shadowed_refs: FastSet<u32> = FastSet::default();
        for (index, reference) in parsed.facts.refs.iter().enumerate() {
            let head = reference
                .qualifier
                .as_deref()
                .map_or(reference.name.as_str(), |qualifier| {
                    qualifier.split('.').next().unwrap_or_default()
                });
            if !imported.contains(head) {
                continue;
            }
            let callable = reference
                .scope
                .and_then(|scope| parsed.facts.symbols.get(scope as usize))
                .is_some_and(|symbol| symbol.kind().is_callable());
            let mut owner = reference.scope;
            let mut shadowed = external_writes.contains(head)
                || expression_writes.get(head).is_some_and(|ranges| {
                    ranges.iter().any(|range| range.contains(&reference.byte))
                });
            let mut local_shadowed = shadowed;
            loop {
                let skip_class = callable
                    && owner != reference.scope
                    && owner
                        .and_then(|owner_index| parsed.facts.symbols.get(owner_index as usize))
                        .is_some_and(|symbol| symbol.kind() == SymKind::Class);
                if !skip_class && writes.get(&owner).is_some_and(|names| names.contains(head)) {
                    shadowed = true;
                    if owner.is_some() {
                        local_shadowed = true;
                    }
                }
                let Some(current) = owner else { break };
                owner = parsed
                    .facts
                    .symbols
                    .get(current as usize)
                    .and_then(|symbol| symbol.parent);
            }
            if callable
                && !local_shadowed
                && reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && let Some((selected, fallback, _)) =
                    callable_fallbacks.iter().find(|(selected, _, end)| {
                        reference.byte >= *end
                            && bound_name(&facts_imports[*selected]).as_deref() == Some(head)
                    })
                && let Ok(index) = u32::try_from(index)
            {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonCallableImportFallback,
                    index,
                    identity: format!("{selected}:{fallback}"),
                });
            }
            if shadowed && let Ok(index) = u32::try_from(index) {
                shadowed_refs.insert(index);
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonShadowedImport,
                    index,
                    identity: "shadowed".to_owned(),
                });
            }
        }
        // Context managers and their binding calls.
        for record in &self.context_managers {
            if let Some(identity) = self.context_manager_identity(
                parsed,
                record,
                &direct_imports,
                &CmMaps {
                    writes: &writes,
                    context_names: &context_names,
                    attribute_writes: &context_writes,
                    external_writes: &external_writes,
                },
            ) {
                identities.push(identity);
            }
        }
        self.context_binding_calls(
            parsed,
            &writes,
            &context_writes,
            &shadowed_refs,
            &external_writes,
            &mut identities,
        );

        if identities.is_empty() {
            parsed.facts.source_identities = None;
        } else {
            identities.sort_unstable_by_key(|identity| (identity.kind, identity.index));
            identities.dedup_by_key(|identity| (identity.kind, identity.index));
            parsed.facts.source_identities = Some(identities.into_boxed_slice());
        }
    }

    /// Final end of a snapshotted frame (snapshots copy `end` before the frame pops).
    fn frame_end(&self, snap: &FrameSnap) -> u32 {
        self.frames.get(snap.id).map_or(snap.end, |frame| frame.end)
    }

    fn import_scope_identity(&self, parsed: &Parsed, record: &PpImport) -> Option<String> {
        let block = record
            .ancestors
            .iter()
            .rev()
            .find(|frame| frame.kind == "block")?;
        let start = record.end;
        let end = self.frame_end(block);
        if start >= end {
            return None;
        }
        let encoded_owner = match self.owner_at(parsed, record.start) {
            Some(owner) => owner.checked_add(1)?,
            None => 0,
        };
        Some(format!("{encoded_owner}:{start}:{end}"))
    }

    fn import_after_try_identity(&self, parsed: &Parsed, record: &PpImport) -> Option<String> {
        let ancestors = &record.ancestors;
        let body = ancestors.last()?;
        let statement = ancestors.get(ancestors.len().checked_sub(2)?)?;
        if body.kind != "block" || statement.kind != "try_statement" {
            return None;
        }
        let sig = self.try_sig(statement.id)?;
        if sig.handlers.is_empty() || sig.has_else || sig.has_finally {
            return None;
        }
        for &(star, ref handler) in &sig.handlers {
            if star {
                return None;
            }
            match handler.last() {
                Some(StmtSig::Return) | Some(StmtSig::Raise(_)) => {}
                _ => return None,
            }
        }
        let outer = ancestors.get(ancestors.len().checked_sub(3)?)?;
        if !matches!(outer.kind, "block" | "module") {
            return None;
        }
        let start = sig.end;
        let end = self.frame_end(outer);
        if start >= end {
            return None;
        }
        let owner = match self.owner_at(parsed, record.start) {
            Some(owner) => owner.checked_add(1)?,
            None => 0,
        };
        Some(format!("{owner}:{start}:{end}"))
    }

    fn import_optional_try_identity(
        &self,
        parsed: &Parsed,
        record: &PpImport,
        import: &Import,
    ) -> Option<String> {
        let ancestors = &record.ancestors;
        let body = ancestors.last()?;
        let statement = ancestors.get(ancestors.len().checked_sub(2)?)?;
        if body.kind != "block" || statement.kind != "try_statement" {
            return None;
        }
        let sig = self.try_sig(statement.id)?;
        let name = bound_name(import)?;
        if !(self.optional_import_try(sig, &name)
            || self.function_local_import_try(sig, parsed, record.start))
        {
            return None;
        }
        let outer = ancestors.get(ancestors.len().checked_sub(3)?)?;
        if !matches!(outer.kind, "block" | "module") {
            return None;
        }
        let start = sig.end;
        let end = self.frame_end(outer);
        if start >= end {
            return None;
        }
        let owner = match self.owner_at(parsed, record.start) {
            Some(owner) => owner.checked_add(1)?,
            None => 0,
        };
        Some(format!("{owner}:{start}:{end}"))
    }

    fn is_type_checking_import(&self, ancestors: &[FrameSnap]) -> bool {
        let Some(block) = ancestors.last() else {
            return false;
        };
        let Some(statement) = ancestors.get(ancestors.len().wrapping_sub(2)) else {
            return false;
        };
        let Some(outer) = ancestors.get(ancestors.len().wrapping_sub(3)) else {
            return false;
        };
        block.kind == "block"
            && statement.kind == "if_statement"
            && statement.typing_tc
            && outer.kind == "module"
    }

    fn context_manager_identity(
        &self,
        parsed: &Parsed,
        record: &CmRecord,
        direct_imports: &[bool],
        maps: &CmMaps<'_>,
    ) -> Option<SourceIdentity> {
        let name = record.decorator_name.as_ref()?;
        let wrapper_start = record.wrapper_start;
        let line = self.line_of_byte(wrapper_start);
        let imported = |candidate: &str, module: &str, member: Option<&str>| -> bool {
            let found: Vec<(usize, &Import)> = parsed
                .facts
                .imports
                .iter()
                .enumerate()
                .filter(|(_, import)| bound_name(import).as_deref() == Some(candidate))
                .collect();
            matches!(found.as_slice(), [(found_index, import)]
            if direct_imports[*found_index]
                && import.line < line
                && import.spec.as_str() == module
                && match member {
                    Some(member) => {
                        import.names.len() == 1 && import.names[0].as_str() == member
                    }
                    None => import.names.is_empty(),
                })
                && !maps.writes.values().any(|names| names.contains(candidate))
                && !maps.external_writes.contains(candidate)
        };
        let expected = if record.asynchronous {
            "asynccontextmanager"
        } else {
            "contextmanager"
        };
        if !imported(name, "contextlib", Some(expected)) {
            return None;
        }
        if parsed
            .facts
            .imports
            .iter()
            .any(|import| import.line < line && import.names.iter().any(|name| name == "*"))
        {
            return None;
        }
        if !record.has_yield {
            return None;
        }
        let annotation = record.return_annotation.as_deref()?.trim();
        let (container, result) = annotation.split_once('[')?;
        let result = result.strip_suffix(']')?.trim();
        if result.is_empty()
            || !result.split('.').all(|part| {
                let mut chars = part.chars();
                chars
                    .next()
                    .is_some_and(|ch| ch == '_' || ch.is_alphabetic())
                    && chars.all(|ch| ch == '_' || ch.is_alphanumeric())
            })
        {
            return None;
        }
        let expected_container = if record.asynchronous {
            "AsyncIterator"
        } else {
            "Iterator"
        };
        let container = container.trim();
        let valid_container = match container.split_once('.') {
            Some((module, member)) => {
                member == expected_container && imported(module, "typing", None)
            }
            None => imported(container, "typing", Some(expected_container)),
        };
        if !valid_container {
            return None;
        }
        let index = parsed
            .spans
            .partition_point(|&(start, _)| (start as u32) < wrapper_start);
        let symbol = parsed.facts.symbols.get(index)?;
        if parsed
            .spans
            .get(index)
            .is_none_or(|&(start, _)| start as u32 != wrapper_start)
            || !symbol.kind().is_callable()
        {
            return None;
        }
        if context_attribute_mutated(parsed, symbol, maps.attribute_writes)
            || maps
                .context_names
                .get(&symbol.parent)
                .is_some_and(|names| names.contains(symbol.name.as_str()))
            || maps.external_writes.contains(symbol.name.as_str())
            || parsed
                .facts
                .symbols
                .iter()
                .filter(|other| other.parent == symbol.parent && other.name == symbol.name)
                .count()
                != 1
            || parsed
                .facts
                .imports
                .iter()
                .any(|import| bound_name(import).as_deref() == Some(symbol.name.as_str()))
        {
            return None;
        }
        identities_push_cm(
            parsed,
            index,
            format!(
                "{}:{result}",
                if record.asynchronous { "async" } else { "sync" }
            ),
        )
    }

    fn context_binding_calls(
        &self,
        parsed: &Parsed,
        writes: &std::collections::HashMap<Option<u32>, FastSet<String>>,
        attribute_writes: &[(Option<u32>, String, String)],
        shadowed_refs: &FastSet<u32>,
        external_writes: &FastSet<String>,
        identities: &mut Vec<SourceIdentity>,
    ) {
        if !parsed.facts.bindings.iter().any(|binding| {
            binding.type_name.ends_with("().__enter__()")
                || binding.type_name.ends_with("().__aenter__()")
        }) {
            return;
        }
        let mut calls: std::collections::HashMap<(u32, Option<u32>), Option<usize>> =
            std::collections::HashMap::new();
        for (index, reference) in parsed.facts.refs.iter().enumerate() {
            if reference.kind != RefKind::Call {
                continue;
            }
            let key = (reference.byte, reference.scope);
            calls
                .entry(key)
                .and_modify(|value| *value = None)
                .or_insert(Some(index));
        }
        for (index, binding) in parsed.facts.bindings.iter().enumerate() {
            let call = binding
                .type_name
                .strip_prefix("await:")
                .unwrap_or(&binding.type_name);
            let Some(callee) = call
                .strip_suffix("().__enter__()")
                .or_else(|| call.strip_suffix("().__aenter__()"))
            else {
                continue;
            };
            let (qualifier, name, offset) = match callee.rsplit_once('.') {
                Some((qualifier, name)) => (Some(qualifier), name, qualifier.len() + 1),
                None => (None, callee, 0),
            };
            let Some(byte) = u32::try_from(offset)
                .ok()
                .and_then(|offset| binding.value_byte.checked_add(offset))
            else {
                continue;
            };
            let Some(Some(reference_index)) = calls.get(&(byte, binding.scope)) else {
                continue;
            };
            let Some(reference) = parsed.facts.refs.get(*reference_index) else {
                continue;
            };
            let Ok(reference_index) = u32::try_from(*reference_index) else {
                continue;
            };
            if reference.name.as_str() != name
                || reference.qualifier.as_deref() != qualifier
                || shadowed_refs.contains(&reference_index)
                || external_writes.contains(callee.split('.').next().unwrap_or_default())
                || qualifier.is_some_and(|qualifier| {
                    attribute_writes
                        .iter()
                        .any(|(_, object, member)| object == qualifier && member == name)
                })
            {
                continue;
            }
            if qualifier.is_none() {
                let mut owner = binding.scope;
                let mut shadowed = false;
                while let Some(scope) = owner {
                    if writes
                        .get(&Some(scope))
                        .is_some_and(|names| names.contains(name))
                    {
                        shadowed = true;
                        break;
                    }
                    owner = parsed
                        .facts
                        .symbols
                        .get(scope as usize)
                        .and_then(|symbol| symbol.parent);
                }
                if shadowed {
                    continue;
                }
            }
            if let Ok(index) = u32::try_from(index) {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::PythonContextBindingCall,
                    index,
                    identity: format!("{reference_index}:{}:{}", reference.byte, reference.line),
                });
            }
        }
    }
}

fn import_owner_parsed(spans: &[(usize, usize)], symbols: &[Symbol], position: u32) -> Option<u32> {
    let after = spans.partition_point(|&(start, _)| (start as u32) <= position);
    let mut owner = after.checked_sub(1);
    while let Some(index) = owner {
        if (position as usize) < spans[index].1
            && matches!(
                symbols.get(index)?.kind(),
                SymKind::Fn | SymKind::Method | SymKind::Class
            )
        {
            return u32::try_from(index).ok();
        }
        owner = symbols.get(index)?.parent.map(|parent| parent as usize);
    }
    None
}

fn bound_name(import: &Import) -> Option<String> {
    import
        .alias
        .as_deref()
        .map(str::to_owned)
        .or_else(|| import.names.first().map(|name| name.to_string()))
        .or_else(|| import.spec.split('.').next().map(str::to_owned))
}

fn context_attribute_mutated(
    parsed: &Parsed,
    symbol: &Symbol,
    writes: &[(Option<u32>, String, String)],
) -> bool {
    let Some(class_index) = symbol.parent else {
        return false;
    };
    let Some(class) = parsed.facts.symbols.get(class_index as usize) else {
        return true;
    };
    if class.kind() != SymKind::Class {
        return false;
    }
    writes.iter().any(|(scope, object, name)| {
        if name.as_str() != symbol.name.as_str() {
            return false;
        }
        if object.as_str() == class.name.as_str() {
            return true;
        }
        if object == "self" {
            let mut current = *scope;
            while let Some(index) = current {
                if index == class_index {
                    return true;
                }
                current = parsed
                    .facts
                    .symbols
                    .get(index as usize)
                    .and_then(|item| item.parent);
            }
        }
        parsed.facts.bindings.iter().any(|binding| {
            binding.name.as_str() == object.as_str()
                && binding.type_name.as_str() == class.name.as_str()
                && binding.declared
        })
    })
}

fn identities_push_cm(parsed: &Parsed, index: usize, identity: String) -> Option<SourceIdentity> {
    let _ = parsed;
    u32::try_from(index).ok().map(|index| SourceIdentity {
        kind: SourceIdentityKind::PythonContextManager,
        index,
        identity,
    })
}
