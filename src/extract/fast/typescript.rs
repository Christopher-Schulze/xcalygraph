//! TypeScript/JavaScript fact skim (TASK 227): hand-written token parser that
//! produces the same `Parsed` as the tree-sitter engine packs
//! (`lang/typescript.rs`, queries `typescript.scm`/`javascript.scm`), or bails
//! so the engine runs unchanged. Fact identity is the contract, proven by the
//! differential oracle in `super::tests` over fixtures, mutations and the
//! frozen TS/JS corpora.
//!
//! Coverage boundary: `.ts`/`.mts`/`.cts` and `.mjs`/`.js`/`.cjs` files skim;
//! `.tsx` and `.jsx` with their elements; `capture_identities` bails like every fast extractor.

use crate::domain::facts;
use crate::domain::facts::{
    Binding, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY, Ref, RefKind,
    SourceIdentity, SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::domain::typescript_text;
use crate::extract::engine::{self, Hooks, Parsed};
use crate::extract::js_parts::{self, Owner, Part};
use crate::extract::lang::typescript::{self, DynamicName};
use crate::extract::require::{self, Modules};

use super::lexer::{Lexer, Tok, Token};

type SkimResult<T> = Result<T, ()>;

const MAX_MATCHES: usize = 4_000_000;
/// Nested functions, blocks and brackets count twice or three times.
/// Frames of a debug build are many times larger.
const MAX_DEPTH: usize = if cfg!(debug_assertions) { 80 } else { 200 };

#[cfg(test)]
thread_local! {
    /// Start byte of the last token read before the last syntax bail, for the oracle report.
    pub(super) static LAST_BAIL: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// The check that refused the last file before or behind the parser, for the same report.
    pub(super) static LAST_GATE: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Names the check that the file is at, for the oracle report.
fn gate(_name: &'static str) {
    #[cfg(test)]
    LAST_GATE.set(_name);
}

/// Skim entry mirroring `go::extract`: `Some` only on a complete identical parse.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    #[cfg(test)]
    LAST_BAIL.set(None);
    gate("path or encoding");
    // A NUL byte ends the grammar's scanner early.
    if capture_identities || !skim_extension(path) || memchr::memchr(0, source).is_some() {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    if let Some(parsed) = read(path, text, text, &[], capture_sql, hooks) {
        return Some(parsed);
    }
    if !is_typescript_path(path) {
        return None;
    }
    // As the engine does when its tree has errors.
    let (separated, overloads) = typescript::separated_overloads(source)?;
    let separated = std::str::from_utf8(&separated).ok()?;
    read(path, separated, text, &overloads, capture_sql, hooks)
}

/// Reads `text`. It differs from the `written` source by the semicolons at `overloads`.
fn read(
    path: &str,
    text: &str,
    written: &str,
    overloads: &[usize],
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    let source = text.as_bytes();
    let jsx = !matches!(path.rsplit('.').next(), Some("ts" | "mts" | "cts"));
    let tokens: Vec<Token> = Lexer::new_ts(source).collect();
    let foreign = |token: &Token| {
        let word = &source[token.start as usize..token.end as usize];
        token.kind == Tok::Word
            && !word.is_ascii()
            && !text[token.start as usize..token.end as usize]
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
    };
    let ascii = source.is_ascii();
    gate("bad token");
    if let Some(token) = tokens
        .iter()
        .find(|token| token.bad || !ascii && foreign(token))
    {
        super::given_up(token.start);
        return None;
    }
    gate("refused tokens");
    if refused_tokens(&tokens, source) {
        return None;
    }
    gate("brackets");
    let pairs = bracket_pairs(&tokens, source)?;
    gate("syntax");
    let literals: Vec<(usize, &str)> = if capture_sql {
        sql_literals(text, &tokens)
    } else {
        Vec::new()
    };
    let is_ts = is_typescript_path(path);
    let modules = require::read(path, text, &tokens);
    let mut skim = Skim {
        path,
        modules,
        src: text,
        written,
        overloads,
        separated: 0,
        overloaded: false,
        tokens,
        pairs,
        pos: 0,
        last_end: 0,
        last_end_line: 1,
        peek_pos: std::cell::Cell::new(usize::MAX),
        peek_idx: std::cell::Cell::new([0; 4]),
        frames: Vec::new(),
        frame_stack: Vec::new(),
        owners: Vec::new(),
        owner_saved: Vec::new(),
        owner_counter: 0,
        cond_depth: 0,
        loop_depth: 0,
        defs: Vec::new(),
        refs: Vec::new(),
        names: Vec::new(),
        dynamic_names: Vec::new(),
        bindings: Vec::new(),
        arrow_params: Vec::new(),
        returned: None,
        last_assertion: None,
        callback_candidates: Vec::new(),
        fields: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        locals: Vec::new(),
        parts: Vec::new(),
        returns: Vec::new(),
        matches: 0,
        is_ts,
        test_role: engine::js_test_role(path),
        has_module_syntax: false,
        has_module_statement: false,
        ambient: Vec::new(),
        in_ambient: false,
        jsx,
        has_element: false,
        has_complex_export: false,
        default_object: None,
        member_values: engine::MemberValues::default(),
        in_for_init: false,
        named_class: false,
        nest_depth: 0,
        depth: 0,
        in_stmt_expr: false,
        wrappers: Vec::new(),
        direct: false,
        in_brackets: false,
        inner_comments: Vec::new(),
        doc_kills: Vec::new(),
        decorators: Vec::new(),
        decorated: None,
        opaque: Vec::new(),
        import_statements: Vec::new(),
        lifted: false,
        long_paths: 0,
        declarator_value: usize::MAX,
        suites: Vec::new(),
        named_functions: Vec::new(),
        hook_calls: Vec::new(),
        iface_members: Vec::new(),
    };
    // Each semicolon has to separate call signatures, or the source has another defect.
    if skim.file().is_err()
        || skim.separated != overloads.len()
        || !overloads.is_empty() && !skim.overloaded
    {
        super::given_up(
            skim.tokens
                .get(skim.pos)
                .map_or(u32::MAX, |token| token.start),
        );
        #[cfg(test)]
        LAST_BAIL.set(
            skim.tokens
                .get(skim.pos.saturating_sub(1))
                .map(|token| token.start),
        );
        return None;
    }
    let mut parsed = skim.assemble(hooks)?;
    if capture_sql {
        crate::extract::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

/// Bracket balance over the token stream: a truncated or damaged file
/// (unclosed construct at EOF, stray closer) bails to the engine instead
/// of producing facts from a partial parse. Template segments end at
/// `${`, which pushes the substitution brace the lexer does not emit.
/// Returns the closing token index per opening token.
fn bracket_pairs(tokens: &[Token], source: &[u8]) -> Option<Vec<u32>> {
    let mut pairs = vec![0u32; tokens.len()];
    let mut stack: Vec<(u8, usize)> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.kind {
            Tok::Punct => {
                let byte = source[token.start as usize];
                match byte {
                    b'(' => stack.push((b')', index)),
                    b'[' => stack.push((b']', index)),
                    b'{' => stack.push((b'}', index)),
                    b')' | b']' | b'}' => {
                        let (closer, open) = stack.pop()?;
                        if closer != byte {
                            return None;
                        }
                        pairs[open] = u32::try_from(index).ok()?;
                    }
                    _ => {}
                }
            }
            Tok::RawStr => {
                let text = &source[token.start as usize..token.end as usize];
                if text.ends_with(b"${") {
                    stack.push((b'}', index));
                }
            }
            _ => {}
        }
    }
    stack.is_empty().then_some(pairs)
}

/// Token sequences that are no part of the language: dots of one operator stand apart, or a number
/// runs into the next word.
fn refused_tokens(tokens: &[Token], source: &[u8]) -> bool {
    let text = |token: &Token| &source[token.start as usize..token.end as usize];
    let mut previous: Option<&Token> = None;
    let mut member = false;
    for token in tokens {
        if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            continue;
        }
        let malformed = match token.kind {
            Tok::Number => !plain_number(text(token)),
            Tok::Regex => !text(token)
                .rsplit(|byte| *byte == b'/')
                .next()
                .is_some_and(|flags| flags.iter().all(u8::is_ascii_lowercase)),
            _ => false,
        };
        if malformed {
            return true;
        }
        if let Some(last) = previous {
            let dots = text(last) == b"." && text(token) == b".";
            let exponent = last.kind == Tok::Number
                && !text(last).starts_with(b"0x")
                && !text(last).starts_with(b"0X")
                && matches!(text(last).last(), Some(b'e' | b'E'))
                && (last.end != token.start || !matches!(text(token), b"+" | b"-"));
            if last.kind == Tok::Word
                    && token.line > last.line
                    && !member
                    // Before these the word is a name, never a modifier.
                    && !matches!(text(token), b"}" | b")" | b"]" | b"," | b";" | b":")
                    && matches!(
                        text(last),
                        b"export"
                            | b"new"
                            | b"let"
                            | b"readonly"
                            | b"async"
                            | b"get"
                            | b"set"
                            | b"await"
                            | b"declare"
                            | b"static"
                            | b"private"
                            | b"protected"
                            | b"public"
                            | b"override"
                            | b"abstract"
                    )
            {
                // The grammar takes the word for a name when a line ends behind it.
                super::beyond_grammar();
            }
            if exponent
                || dots && last.end != token.start
                || matches!(last.kind, Tok::Number | Tok::Regex)
                    && last.end == token.start
                    && matches!(token.kind, Tok::Word | Tok::Number)
            {
                return true;
            }
            member = text(last) == b".";
        }
        previous = Some(token);
    }
    false
}

/// A number literal of the language; `1..toString()` and malformed digits are left to the engine.
fn plain_number(text: &[u8]) -> bool {
    let text = text.strip_suffix(b"n").unwrap_or(text);
    let digits = |part: &[u8], digit: fn(&u8) -> bool| {
        !part.is_empty()
            && part.iter().all(|byte| digit(byte) || *byte == b'_')
            && digit(&part[0])
            && part.last().is_some_and(digit)
    };
    if let [
        b'0',
        radix @ (b'x' | b'X' | b'o' | b'O' | b'b' | b'B'),
        rest @ ..,
    ] = text
    {
        return digits(
            rest,
            match radix {
                b'x' | b'X' => u8::is_ascii_hexdigit,
                b'o' | b'O' => |byte| matches!(byte, b'0'..=b'7'),
                _ => |byte| matches!(byte, b'0' | b'1'),
            },
        );
    }
    let (mantissa, exponent) = match text.iter().position(|byte| matches!(byte, b'e' | b'E')) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let (whole, fraction) = match mantissa.iter().position(|byte| *byte == b'.') {
        Some(at) => (&mantissa[..at], &mantissa[at + 1..]),
        None => (mantissa, &mantissa[mantissa.len()..]),
    };
    // A sign after the exponent mark is a token of its own.
    (digits(whole, u8::is_ascii_digit) || whole.is_empty() && !fraction.is_empty())
        && (fraction.is_empty() || digits(fraction, u8::is_ascii_digit))
        && exponent.is_none_or(|part| part.is_empty() || digits(part, u8::is_ascii_digit))
}

fn skim_extension(path: &str) -> bool {
    match path.rsplit('.').next() {
        Some(ext) => matches!(
            ext,
            "ts" | "tsx" | "mts" | "cts" | "mjs" | "js" | "jsx" | "cjs"
        ),
        None => false,
    }
}

fn is_typescript_path(path: &str) -> bool {
    match path.rsplit('.').next() {
        Some(ext) => ["ts", "tsx", "mts", "cts", "ets"]
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate)),
        None => false,
    }
}

/// The engine's SQL literal byte scan (`sql::string_literals`) over skim
/// comment ranges: quote-delimited contents in document order.
fn sql_literals<'a>(text: &'a str, tokens: &[Token]) -> Vec<(usize, &'a str)> {
    let comments: Vec<(usize, usize)> = tokens
        .iter()
        .filter(|token| matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|token| (token.start as usize, token.end as usize))
        .collect();
    let mut literals = Vec::new();
    let bytes = text.as_bytes();
    let mut next_comment = 0;
    let mut index = 0;
    while let Some(offset) = bytes
        .get(index..)
        .and_then(|rest| memchr::memchr3(b'"', b'\'', b'`', rest))
    {
        index += offset;
        let byte = bytes[index];
        while comments
            .get(next_comment)
            .is_some_and(|comment| comment.1 <= index)
        {
            next_comment += 1;
        }
        if let Some(comment) = comments.get(next_comment)
            && comment.0 <= index
        {
            index = comment.1;
            continue;
        }
        let triple = bytes[index..].starts_with(&[byte, byte, byte]);
        let delimiter = if triple { 3 } else { 1 };
        let start = index + delimiter;
        let mut end = start;
        let mut found = None;
        while end < bytes.len() {
            if bytes[end] == b'\\' {
                end += 2;
                continue;
            }
            if bytes[end] == byte && (!triple || bytes[end..].starts_with(&[byte, byte, byte])) {
                found = Some(end);
                break;
            }
            if bytes[end] == b'\n' && byte == b'\'' && !triple {
                break;
            }
            end += 1;
        }
        match found {
            Some(close) => {
                if let Some(content) = text.get(start..close) {
                    literals.push((start, content));
                }
                index = close + delimiter;
            }
            None => index = start,
        }
    }
    literals
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Program,
    StatementBlock,
    FunctionDecl,
    FunctionExpr,
    Arrow,
    GeneratorFn,
    /// Visibility and owner scope, but no scope of `is_scope_context_node`.
    GeneratorDecl,
    Method,
    ForIn,
    Catch,
    For,
}

struct Frame {
    kind: FrameKind,
    start: usize,
    end: usize,
    parent: Option<usize>,
    /// Named or written function type in the function's return annotation.
    returned: Option<ReturnedType>,
    /// Catch-clause body span (statement block start/end), for local bounds.
    body_start: usize,
    body_end: usize,
    /// Module name for namespace body frames (interface namespace paths).
    module_name: Option<String>,
    /// Body of `declare global` or `declare module "x"`.
    ambient: bool,
    /// Signature without a body: not a visibility stop (`function_signature`
    /// and `method_signature` are absent from the engine walk list).
    signature: bool,
}

#[derive(Clone, Copy)]
enum Vis {
    /// `(binding primary end, ancestor vis frame index)`; range filled at assemble.
    Ancestor(usize, usize),
    /// for-in range binding: `(body start, for statement end)`, patched when known.
    ForIn(usize, usize),
}

struct RawDef {
    kind: SymKind,
    name: String,
    start: usize,
    end: usize,
    name_byte: usize,
    node_kind: &'static str,
    test_declaration: bool,
    export_wrapper: bool,
    anchor_start: usize,
    body_start: Option<usize>,
    /// `module.exports = function name()` source identity applies.
    module_exports_fn: bool,
    /// Function declaration directly in a block or the program (definitions map).
    direct: bool,
    /// Body of the function a variable, field or member is bound to.
    value_body: Option<usize>,
    /// Enclosing statement_block/program frame at creation (definitions map).
    block_frame: Option<usize>,
    /// Innermost frame at recording (js_bound walks, lexical_names).
    frame: usize,
    /// Test defs: callee name/byte for the `js_bound` retain pass.
    test_callee_name: &'static str,
    test_callee_byte: usize,
    /// Test defs: enclosing suite function span (`js_test_suite`).
    suite_span: Option<(usize, usize)>,
    /// Interface defs: namespace path (`interface_namespace_path`).
    namespace_path: Option<Vec<String>>,
    owner: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatKind {
    /// The whole pattern is this identifier.
    Simple,
    /// Element the `@local` queries read.
    Element,
    /// Rest target or element with a default: no `@local` pattern covers it.
    Unread,
}

struct PatIdent {
    byte: usize,
    name: String,
    kind: PatKind,
}

#[derive(Default)]
struct PatternOut {
    idents: Vec<PatIdent>,
    /// Set when the pattern is exactly one identifier.
    name: Option<Token>,
    /// Elements `key` and `key: name` without default of the outermost object pattern.
    members: Vec<(Token, Option<Token>)>,
}

#[derive(Clone)]
struct RawRef {
    kind: RefKind,
    name: Name,
    qualifier: Option<Name>,
    byte: usize,
    line: u32,
    arity: u8,
    frame: usize,
    identity: Option<String>,
}

#[derive(Clone)]
struct RawBind {
    name: String,
    type_name: Option<String>,
    /// Typed binding not yet resolved (container shadowing needs the whole file).
    type_info: Option<TypeInfo>,
    call: bool,
    try_result: bool,
    declared: bool,
    reassignment: bool,
    position: usize,
    line: u32,
    vis: Option<Vis>,
    vis_local: bool,
    vis_function_scoped: bool,
    owner: u64,
    conditional: bool,
    in_loop: bool,
}

struct RawField {
    name: Option<FieldName>,
    position: usize,
    type_name: String,
}

struct RawEnv {
    name: String,
    byte: usize,
    line: u32,
    read: bool,
    write: bool,
    setup: bool,
    /// Enclosing callback frame at the assignment (`js_setup_suite`).
    mark: Option<usize>,
}

struct HookCall {
    callback_start: usize,
    hook_name: String,
    hook_byte: usize,
    call_end: usize,
    body_block_frame: usize,
}

enum IfaceMember {
    /// Index signature: key and value type text.
    Index(String, String),
    Named {
        /// `p`roperty, `m`ethod or `o`ptional method.
        tag: char,
        name: String,
        name_span: (usize, usize),
        span: (usize, usize),
        /// Plain predefined value type, with its optional marker.
        value: Option<(String, bool)>,
    },
    /// Call signature with the result it declares.
    Call(Option<(usize, usize)>),
    /// Computed name or construct signature: no member identity.
    Unnamed,
}

struct Local {
    name: String,
    byte: usize,
    /// Context frame index (innermost scope frame at the capture node).
    frame: usize,
    catch_param_of: Option<usize>,
    forin_left_of: Option<usize>,
}

/// Names of one object pattern and what it reads from.
struct RawPart {
    /// Key and bound name.
    names: Vec<(Token, Token)>,
    owner: Owner,
    vis: Vis,
    local: bool,
    function_scoped: bool,
    fixed: bool,
}

struct Skim<'a> {
    path: &'a str,
    src: &'a str,
    /// The source as it stands in the file, for the texts of facts.
    written: &'a str,
    /// Bytes of `src` where a semicolon stands for a blank, those read so far, and whether one
    /// separates two signatures.
    overloads: &'a [usize],
    separated: usize,
    overloaded: bool,
    tokens: Vec<Token>,
    /// Closing token index per opening bracket token.
    pairs: Vec<u32>,
    pos: usize,
    last_end: usize,
    last_end_line: u32,
    peek_pos: std::cell::Cell<usize>,
    peek_idx: std::cell::Cell<[usize; 4]>,
    frames: Vec<Frame>,
    frame_stack: Vec<usize>,
    owners: Vec<u64>,
    owner_saved: Vec<(usize, usize)>,
    owner_counter: u64,
    cond_depth: usize,
    loop_depth: usize,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    /// Every identifier read as an expression: start, end and scope frame. The ones that name an
    /// import or a declaration of the file become value references.
    names: Vec<(u32, u32, u32)>,
    bindings: Vec<RawBind>,
    /// Direct parameters of each parsed arrow or function expression (finish_call rewrites
    /// the simple untyped ones through the callback rule).
    arrow_params: Vec<ArrowParams>,
    /// Result type of the annotation read last, taken by its function.
    returned: Option<ReturnedType>,
    /// Last top-level `as Type` assertion of the current expression: (type end byte, type).
    /// `record_declarator` consumes it when it ends the declarator's value.
    last_assertion: Option<(usize, TypeInfo)>,
    /// Untyped parameter candidates of the callback rule, kept apart from `bindings` so the
    /// unknown-write disambiguation never sees them; assemble moves the rewritten ones over.
    callback_candidates: Vec<RawBind>,
    fields: Vec<RawField>,
    imports: Vec<Import>,
    dynamic_names: Vec<DynamicName>,
    envs: Vec<RawEnv>,
    locals: Vec<Local>,
    parts: Vec<RawPart>,
    returns: Vec<(usize, String)>,
    matches: usize,
    is_ts: bool,
    test_role: bool,
    /// The file imports or exports at its top.
    has_module_statement: bool,
    ambient: Vec<Ambient>,
    in_ambient: bool,
    has_module_syntax: bool,
    /// `<` in front of a name opens an element and asserts no type.
    jsx: bool,
    has_element: bool,
    has_complex_export: bool,
    default_object: Option<(usize, engine::DefaultObject)>,
    member_values: engine::MemberValues,
    in_for_init: bool,
    /// The class expression that comes next is the value of a variable.
    named_class: bool,
    /// Expression nesting within the current statement (setup directness).
    nest_depth: usize,
    depth: usize,
    in_stmt_expr: bool,
    /// Enclosing `export`/`declare` keyword bytes of the current declaration, outermost first.
    wrappers: Vec<usize>,
    /// The next statement is a direct child of a block or the program.
    direct: bool,
    /// Directly inside `(`, `[`, `${` or an object literal, where no automatic semicolon exists.
    in_brackets: bool,
    /// Token indices of comments that belong to the statement before them.
    inner_comments: Vec<usize>,
    /// Content-end byte of a statement that absorbed trailing same-line comments through
    /// the automatic semicolon: the comments are children of the statement node in the
    /// grammar, so the anchor chain of its definitions breaks and their doc is empty.
    doc_kills: Vec<usize>,
    /// Decorator spans `(start, end)`; siblings of the method they decorate.
    decorators: Vec<(usize, usize)>,
    /// Start of the decorators before the class declaration that comes next.
    decorated: Option<usize>,
    /// Bytes of syntax whose grammar leaves differ from the lexer's tokens.
    opaque: Vec<usize>,
    import_statements: Vec<(usize, usize)>,
    /// The last operand was a call whose function is its whole operand group.
    lifted: bool,
    /// Type names of three or more parts read so far.
    long_paths: usize,
    /// Start of the last declarator's value, where no comma expression is possible.
    declarator_value: usize,
    /// `describe` callbacks: (start, raw title).
    suites: Vec<(usize, String)>,
    /// Named function expressions: (start, name span).
    named_functions: Vec<(usize, (usize, usize))>,
    hook_calls: Vec<HookCall>,
    iface_members: Vec<(usize, Vec<IfaceMember>)>,
    /// What the file requires and exports as a CommonJS module.
    modules: Modules<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterParenthesis {
    Arrow,
    Colon,
    Other,
}

/// Operator class of the punctuation run at the cursor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Operator {
    Binary,
    Assign,
    Compound,
    Other,
}

/// Longest match first.
const OPERATORS: &[(&[u8], Operator)] = &[
    (b">>>=", Operator::Compound),
    (b"===", Operator::Binary),
    (b"!==", Operator::Binary),
    (b">>>", Operator::Binary),
    (b"**=", Operator::Compound),
    (b"<<=", Operator::Compound),
    (b">>=", Operator::Compound),
    (b"&&=", Operator::Compound),
    (b"||=", Operator::Compound),
    (b"??=", Operator::Compound),
    (b"=>", Operator::Other),
    (b"++", Operator::Other),
    (b"--", Operator::Other),
    (b"?.", Operator::Other),
    (b"<<", Operator::Binary),
    (b">>", Operator::Binary),
    (b"**", Operator::Binary),
    (b"&&", Operator::Binary),
    (b"||", Operator::Binary),
    (b"??", Operator::Binary),
    (b"==", Operator::Binary),
    (b"!=", Operator::Binary),
    (b"<=", Operator::Binary),
    (b">=", Operator::Binary),
    (b"+=", Operator::Compound),
    (b"-=", Operator::Compound),
    (b"*=", Operator::Compound),
    (b"/=", Operator::Compound),
    (b"%=", Operator::Compound),
    (b"&=", Operator::Compound),
    (b"|=", Operator::Compound),
    (b"^=", Operator::Compound),
    (b"=", Operator::Assign),
    (b"<", Operator::Binary),
    (b">", Operator::Binary),
    (b"+", Operator::Binary),
    (b"-", Operator::Binary),
    (b"*", Operator::Binary),
    (b"/", Operator::Binary),
    (b"%", Operator::Binary),
    (b"&", Operator::Binary),
    (b"|", Operator::Binary),
    (b"^", Operator::Binary),
];

/// Which of the grammar's two automatic-semicolon states applies: `(` and `[` on the next line
/// continue an expression but start a new statement after a type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ends {
    Expression,
    Type,
}

/// Expression shape the binding, field, value-reference and test rules read.
enum Shape {
    Other,
    /// A class expression.
    Class {
        body_start: usize,
    },
    Ident {
        start: usize,
        name: String,
    },
    Member {
        start: usize,
        name: String,
        name_byte: usize,
        /// Object span (the `@qualifier` of a call on a member).
        qualifier: (usize, usize),
        /// Set when the object is a plain identifier: (start, name).
        object_ident: Option<(usize, String)>,
        /// String argument when the object is exactly `require('...')`.
        require_arg: Option<Token>,
        /// Index of the environment access this expression is.
        env: Option<usize>,
    },
    /// `process.env["NAME"]`.
    EnvSubscript {
        env: usize,
    },
    Call {
        end: usize,
        func_start: usize,
        func_end: usize,
        /// The first argument when it is a string literal.
        string_arg: Option<Token>,
        /// Argument count, saturated at 254.
        argc: u8,
        /// `it.each(...)`, whose result declares a test.
        each_of_it: bool,
    },
    New {
        ctor_start: usize,
        ctor_end: usize,
        argc: Option<u8>,
    },
    Await(Box<Shape>),
    Arrow {
        start: usize,
        end: usize,
        node_kind: &'static str,
        body_start: Option<usize>,
    },
    Function {
        start: usize,
        end: usize,
        node_kind: &'static str,
        body_start: Option<usize>,
    },
    Object {
        pair_methods: Vec<PairMethod>,
    },
    Parenthesized(Box<Shape>),
    /// `a ? f : g`: where its arms that are functions start.
    Choice(smallvec::SmallVec<[usize; 2]>),
    /// Assignable expression without facts of its own (`a[0]`, `a!`).
    Target,
}

/// Function member of an object literal.
#[derive(Clone)]
struct PairMethod {
    name: String,
    start: usize,
    end: usize,
    body_start: Option<usize>,
    /// `name: function`, not method syntax.
    pair: bool,
    /// A later spread or computed key may override it.
    overridable: bool,
}

/// A parsed type as the binding and field rules read it.
/// Where the result a function declares can type the function it returns.
#[derive(Clone, Copy)]
enum ReturnedType {
    /// Start of `Handler` or `Handler<Env>`.
    Named(usize),
    /// Span of `(event: Event) => void`.
    Function(usize, usize),
}

#[derive(Clone)]
struct TypeInfo {
    start: usize,
    end: usize,
    /// `Name` or `Name<...>` (the `@literal.iface` shapes).
    single_ident: Option<String>,
    predefined: bool,
    /// `(name: Type) => Result`.
    function: bool,
}

/// One call argument; `string` when it is exactly one string literal.
struct ArgInfo {
    span: (usize, usize),
    shape: Shape,
    string: Option<Token>,
}

struct MethodTail {
    end: usize,
    params: Vec<ParamInfo>,
    body_start: Option<usize>,
    return_type: Option<(usize, usize)>,
}

/// Rollback point for speculative parses (arrows, assignment targets).
struct Snapshot {
    pos: usize,
    arrow_params: usize,
    callback_candidates: usize,
    last_assertion: Option<(usize, TypeInfo)>,
    last_end: usize,
    last_end_line: u32,
    defs: usize,
    refs: usize,
    names: usize,
    bindings: usize,
    fields: usize,
    imports: usize,
    dynamic_names: usize,
    envs: usize,
    locals: usize,
    parts: usize,
    returns: usize,
    frames: usize,
    frame_stack: usize,
    owners: usize,
    owner_saved: usize,
    owner_counter: u64,
    cond_depth: usize,
    loop_depth: usize,
    has_module_syntax: bool,
    has_complex_export: bool,
    in_for_init: bool,
    nest_depth: usize,
    in_stmt_expr: bool,
    wrappers: Vec<usize>,
    in_brackets: bool,
    inner_comments: usize,
    doc_kills: usize,
    decorators: usize,
    opaque: usize,
    suites: usize,
    named_functions: usize,
    hook_calls: usize,
    iface_members: usize,
}

/// Direct parameters of one arrow or function expression: whether a destructured, rest
/// or `this` parameter forbids the callback rule, and each parameter's position with
/// whether it is a simple untyped identifier.
#[derive(Clone)]
struct ArrowParams {
    start: usize,
    complex: bool,
    slots: Vec<(usize, bool)>,
    return_type: Option<(usize, usize)>,
}

struct ParamInfo {
    /// Plain, required identifier parameter.
    name: Option<Token>,
    type_info: Option<TypeInfo>,
    /// `private store: Store`, `readonly store: Store`: a field of its class.
    is_field: bool,
    start: usize,
    /// Simple identifier parameter without a type: candidate of the finish_call callback rule.
    simple_untyped: bool,
    /// Destructured, rest or `this` parameter: it shifts no simple index and skips the rule.
    complex: bool,
}

/// Where a variable declaration stands.
#[derive(Clone, Copy)]
struct VarScope {
    fixed: bool,
    var: bool,
    /// Directly in the program, exported or not.
    top: bool,
    /// `declare const api: Api`.
    ambient: bool,
    /// Directly in a block: its simple names are locals.
    local: bool,
}

impl<'a> Skim<'a> {
    fn bump(&mut self) -> SkimResult<()> {
        self.matches += 1;
        if self.matches > MAX_MATCHES {
            return Err(());
        }
        Ok(())
    }

    fn text(&self, token: &Token) -> &'a str {
        self.src
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        self.written.get(start..end).unwrap_or_default()
    }

    fn token_at(&self, byte: usize) -> Option<&Token> {
        self.token_index_at(byte).map(|index| &self.tokens[index])
    }

    fn token_index_at(&self, byte: usize) -> Option<usize> {
        let index = self
            .tokens
            .partition_point(|token| (token.start as usize) < byte);
        match self.tokens.get(index) {
            Some(token) if token.start as usize == byte => Some(index),
            _ => None,
        }
    }

    fn peek_indices(&self) -> [usize; 4] {
        if self.peek_pos.get() == self.pos {
            return self.peek_idx.get();
        }
        let mut found = [0usize; 4];
        let mut slot = 0;
        let mut index = self.pos;
        while slot < 4 && index < self.tokens.len() {
            if !matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            ) {
                found[slot] = index + 1;
                slot += 1;
            }
            index += 1;
        }
        self.peek_idx.set(found);
        self.peek_pos.set(self.pos);
        found
    }

    fn peek_code(&self) -> Option<&Token> {
        match self.peek_indices()[0] {
            0 => None,
            index => self.tokens.get(index - 1),
        }
    }

    fn peek_code2(&self) -> Option<&Token> {
        match self.peek_indices()[1] {
            0 => None,
            index => self.tokens.get(index - 1),
        }
    }

    fn peek_code3(&self) -> Option<&Token> {
        match self.peek_indices()[2] {
            0 => None,
            index => self.tokens.get(index - 1),
        }
    }

    fn at_eof(&self) -> bool {
        self.peek_code().is_none()
    }

    fn next_code(&mut self) -> SkimResult<Token> {
        while let Some(token) = self.tokens.get(self.pos) {
            self.pos += 1;
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            self.last_end = token.end as usize;
            // Template segments and raw strings can span lines.
            self.last_end_line = token.line
                + if token.kind == Tok::RawStr {
                    self.text(token)
                        .as_bytes()
                        .iter()
                        .filter(|&&byte| byte == b'\n')
                        .count() as u32
                } else {
                    0
                };
            return Ok(*token);
        }
        Err(())
    }

    fn at_punct(&self, byte: u8) -> bool {
        self.peek_code().is_some_and(|token| {
            token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte
        })
    }

    fn peek_punct2(&self, byte: u8) -> bool {
        self.peek_code2().is_some_and(|token| {
            token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte
        })
    }

    fn eat_punct(&mut self, byte: u8) -> bool {
        if self.at_punct(byte) {
            let _ = self.next_code();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, byte: u8) -> SkimResult<Token> {
        let token = self.next_code()?;
        if token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte {
            Ok(token)
        } else {
            Err(())
        }
    }

    #[inline(always)]
    fn at_word(&self, word: &str) -> bool {
        self.peek_code()
            .is_some_and(|token| token.kind == Tok::Word && self.text(token) == word)
    }

    #[inline(always)]
    fn peek2_word(&self, word: &str) -> bool {
        self.peek_code2()
            .is_some_and(|token| token.kind == Tok::Word && self.text(token) == word)
    }

    #[inline(always)]
    fn eat_word(&mut self, word: &str) -> bool {
        if self.at_word(word) {
            let _ = self.next_code();
            true
        } else {
            false
        }
    }

    /// The peeked word's text as a slice of the source (no borrow of `self`).
    fn peek_word(&self) -> Option<&'a str> {
        self.peek_code().and_then(|token| {
            if token.kind == Tok::Word {
                Some(self.text(token))
            } else {
                None
            }
        })
    }

    fn newline_before_next(&self) -> bool {
        self.peek_code()
            .is_some_and(|token| token.line > self.last_end_line)
    }

    fn at_program(&self) -> bool {
        self.frame_stack.len() == 1
    }

    /// Statements here are children of `declare global` or `declare module "x"`.
    fn at_ambient(&self) -> bool {
        self.frames[self.current_frame()].ambient
    }

    /// Statements here are children of the program or of a namespace body.
    fn at_module(&self) -> bool {
        self.at_program()
            || self.at_ambient()
            || self.frames[self.current_frame()].module_name.is_some()
    }

    fn push_frame(&mut self, kind: FrameKind, start: usize) -> usize {
        let parent = self.frame_stack.last().copied();
        let index = self.frames.len();
        self.frames.push(Frame {
            kind,
            start,
            end: start,
            parent,
            returned: None,
            body_start: 0,
            body_end: 0,
            module_name: None,
            ambient: false,
            signature: false,
        });
        self.frame_stack.push(index);
        index
    }

    fn pop_frame(&mut self, end: usize) {
        if let Some(index) = self.frame_stack.pop() {
            self.frames[index].end = end;
        }
    }

    fn push_owner(&mut self) {
        self.owner_counter += 1;
        self.owners.push(self.owner_counter);
        self.owner_saved.push((self.cond_depth, self.loop_depth));
        self.cond_depth = 0;
        self.loop_depth = 0;
    }

    fn pop_owner(&mut self) {
        self.owners.pop();
        if let Some((cond, loop_depth)) = self.owner_saved.pop() {
            self.cond_depth = cond;
            self.loop_depth = loop_depth;
        }
    }

    fn owner_key(&self) -> u64 {
        self.owners.last().copied().unwrap_or(0)
    }

    fn current_frame(&self) -> usize {
        self.frame_stack.last().copied().unwrap_or(0)
    }

    fn block_frame(&self) -> Option<usize> {
        self.frame_stack.iter().rev().copied().find(|&index| {
            matches!(
                self.frames[index].kind,
                FrameKind::StatementBlock | FrameKind::Program
            )
        })
    }

    fn emit_ref(
        &mut self,
        kind: RefKind,
        name: &str,
        qualifier: Option<(usize, usize)>,
        byte: usize,
        arity: u8,
    ) -> SkimResult<()> {
        self.bump()?;
        let qualifier = match qualifier {
            Some((start, end)) => Some(self.qualifier_text(start, end)?),
            None => None,
        };
        self.refs.push(RawRef {
            kind,
            name: name.into(),
            qualifier: qualifier.map(Into::into),
            byte,
            line: self.line_at(byte),
            arity,
            frame: self.current_frame(),
            identity: None,
        });
        Ok(())
    }

    fn record_name(&mut self, name: &Token) {
        let frame = u32::try_from(self.current_frame()).unwrap_or(0);
        self.names.push((name.start, name.end, frame));
    }

    /// Value reference of a stored, returned or passed identifier or member (`{ fetch: app.fetch }`).
    fn emit_value(&mut self, shape: &Shape) -> SkimResult<()> {
        if !matches!(shape, Shape::Member { name, .. } if name.starts_with('#')) {
            self.emit_named(RefKind::Value, shape, NO_ARITY)?;
        }
        Ok(())
    }

    /// The callee or base named by an identifier or member expression; other shapes have no name.
    fn emit_named(&mut self, kind: RefKind, shape: &Shape, arity: u8) -> SkimResult<bool> {
        match shape {
            Shape::Ident { start, name, .. } => {
                self.emit_ref(kind, name, None, *start, arity)?;
            }
            Shape::Member {
                name,
                name_byte,
                qualifier,
                ..
            } => self.emit_ref(kind, name, Some(*qualifier), *name_byte, arity)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Qualifier text as the engine stores it: a long member-call chain keeps its steps, other
    /// long text is clipped.
    fn qualifier_text(&self, start: usize, end: usize) -> SkimResult<String> {
        let text = self.slice(start, end);
        if text.chars().nth(facts::QUALIFIER_TEXT_BUDGET).is_some()
            && let Some(tagged) = self.tagged_chain(start, end)?
        {
            return Ok(tagged);
        }
        Ok(facts::clip_space(text, facts::QUALIFIER_TEXT_BUDGET))
    }

    /// `engine::tagged_chain` over the tokens of a qualifier: `name` and `name()` steps only.
    fn tagged_chain(&self, start: usize, end: usize) -> SkimResult<Option<String>> {
        const STEP_BUDGET: usize = 32;
        let first = self.token_index_at(start).ok_or(())?;
        let mut code: Vec<Token> = self.tokens[first..]
            .iter()
            .take_while(|token| (token.start as usize) < end)
            .filter(|token| !Self::is_comment(token))
            .copied()
            .collect();
        let sign = |token: &Token, byte: u8| {
            token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte
        };
        // `(await load()).name()`: the steps go on behind the bracket.
        if let [open, word, ..] = code.as_slice()
            && sign(open, b'(')
            && word.kind == Tok::Word
            && self.text(word) == "await"
        {
            let mut depth = 0usize;
            let close = code.iter().position(|token| {
                depth += usize::from(sign(token, b'('));
                depth -= usize::from(sign(token, b')'));
                depth == 0
            });
            let Some(close) = close.filter(|close| {
                code.get(close + 1)
                    .is_some_and(|next| sign(next, b'.') || sign(next, b'?'))
            }) else {
                return Ok(None);
            };
            code.remove(close);
            code.drain(..2);
        }
        let punct = |index: usize, byte: u8| code.get(index).is_some_and(|token| sign(token, byte));
        let Some(head) = code.first().filter(|token| token.kind == Tok::Word) else {
            return Ok(None);
        };
        match self.text(head) {
            "new" | "function" | "class" | "async" => return Ok(None),
            "import" => {
                super::beyond_grammar();
                return Ok(None);
            }
            _ => {}
        }
        let mut steps: Vec<(String, bool)> = vec![(self.text(head).to_owned(), false)];
        let mut told: smallvec::SmallVec<[(usize, String); 1]> = smallvec::SmallVec::new();
        let mut index = 1;
        while index < code.len() {
            if punct(index, b'(') {
                let mut depth = 0usize;
                let open = code[index].end as usize;
                loop {
                    let Some(token) = code.get(index) else {
                        return Err(());
                    };
                    if token.kind == Tok::Punct {
                        match self.src.as_bytes()[token.start as usize] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                    }
                    index += 1;
                    if depth == 0 {
                        break;
                    }
                }
                let at = steps.len() - 1;
                match steps.last_mut() {
                    Some((name, call)) if !*call => {
                        *call = true;
                        let arguments = self.slice(open, code[index - 1].start as usize);
                        if at > 0
                            && let Some(argument) =
                                crate::domain::typescript_text::telling_argument(name, arguments)
                        {
                            told.push((at, argument));
                        }
                    }
                    _ => return Ok(None),
                }
                continue;
            }
            if punct(index, b'?') && punct(index + 1, b'.') {
                index += 2;
                if punct(index, b'(') {
                    continue;
                }
            } else if punct(index, b'.') {
                index += 1;
            } else if punct(index, b'!') && punct(index + 1, b'.') {
                index += 2;
            } else if punct(index, b'<') {
                // Type arguments of the call that follows.
                let mut depth = 0usize;
                loop {
                    if punct(index, b'<') {
                        depth += 1;
                    } else if punct(index, b'>') && !punct(index - 1, b'=') {
                        depth -= 1;
                    }
                    index += 1;
                    if depth == 0 {
                        break;
                    }
                    if index >= code.len() {
                        return Err(());
                    }
                }
                continue;
            } else if code[index].kind == Tok::RawStr {
                return Err(());
            } else {
                return Ok(None);
            }
            let private = punct(index, b'#');
            index += usize::from(private);
            let Some(name) = code.get(index).filter(|token| token.kind == Tok::Word) else {
                return Ok(None);
            };
            let prefix = if private { "#" } else { "" };
            steps.push((format!("{prefix}{}", self.text(name)), false));
            index += 1;
        }
        if !(2..=STEP_BUDGET).contains(&steps.len()) {
            return Ok(None);
        }
        let steps: Vec<String> = steps
            .into_iter()
            .enumerate()
            .map(|(at, (name, call))| {
                let argument = told.iter().find(|(place, _)| *place == at);
                match argument {
                    Some((_, argument)) => format!("{name}({argument})"),
                    None if call => name + "()",
                    None => name,
                }
            })
            .collect();
        Ok(Some(format!(
            "{}{}",
            facts::CHAIN_QUALIFIER_PREFIX,
            steps.join(",")
        )))
    }

    /// A definition without wrapper, body or role; callers override what differs.
    fn raw_def(
        &self,
        kind: SymKind,
        name: &str,
        (start, end): (usize, usize),
        name_byte: usize,
        node_kind: &'static str,
    ) -> RawDef {
        RawDef {
            kind,
            name: name.to_owned(),
            start,
            end,
            name_byte,
            node_kind,
            test_declaration: false,
            export_wrapper: false,
            direct: false,
            anchor_start: start,
            body_start: None,
            value_body: None,
            module_exports_fn: false,
            block_frame: self.block_frame(),
            frame: self.current_frame(),
            test_callee_name: "",
            test_callee_byte: 0,
            suite_span: None,
            namespace_path: None,
            owner: None,
        }
    }

    /// Definition behind the open `export`/`declare` keywords. Its documentation sits above the
    /// outermost keyword on the same line, unless a comment inside makes it a second child.
    fn wrapped_def(
        &self,
        kind: SymKind,
        name: Token,
        span: (usize, usize),
        node_kind: &'static str,
        ambient: bool,
    ) -> RawDef {
        RawDef {
            export_wrapper: self.wrappers.len() > usize::from(ambient),
            anchor_start: self.wrapper_anchor(span.0),
            ..self.raw_def(kind, self.text(&name), span, name.start as usize, node_kind)
        }
    }

    fn wrapper_anchor(&self, start: usize) -> usize {
        let line = self.line_at(start);
        let mut anchor = start;
        for &wrapper in self.wrappers.iter().rev() {
            if self.line_at(wrapper) != line || self.has_comment(wrapper, anchor) {
                break;
            }
            anchor = wrapper;
        }
        anchor
    }

    /// A comment token starts inside `start..end`.
    fn has_comment(&self, start: usize, end: usize) -> bool {
        let first = self
            .tokens
            .partition_point(|token| (token.start as usize) < start);
        self.tokens[first..]
            .iter()
            .take_while(|token| (token.start as usize) < end)
            .any(Self::is_comment)
    }
}

/// `declare global { .. }` or `declare module "x" { .. }`, which adds to other files.
struct Ambient {
    start: usize,
    end: usize,
    /// The module as it is written, with its quotes.
    module: Option<String>,
    /// A statement of the file itself, without `export`.
    direct: bool,
    /// Its interfaces, in namespaces as well.
    interfaces: Vec<usize>,
    /// Nothing else stands in it: only then its interfaces extend those of other files.
    complete: bool,
    /// The lines of the statements of the block itself.
    lines: Vec<u32>,
}

/// An interface of an ambient block: symbol, header and members.
struct AmbientInterface {
    start: usize,
    index: u32,
    header: String,
    members: Option<String>,
}

impl AmbientInterface {
    /// `None` when its members do not tell all of it.
    fn state(
        &self,
        kind: SourceIdentityKind,
        target: &str,
        evidence: &mut Vec<SourceIdentity>,
    ) -> Option<()> {
        let members = self.members.clone()?;
        for (kind, identity) in [
            (SourceIdentityKind::InterfaceHeader, self.header.clone()),
            (SourceIdentityKind::InterfaceMembers, members),
            (kind, target.to_owned()),
        ] {
            evidence.push(SourceIdentity {
                kind,
                index: self.index,
                identity,
            });
        }
        Some(())
    }
}

impl<'a> Skim<'a> {
    fn file(&mut self) -> SkimResult<()> {
        // Behind the first statement the block around the comment would decide.
        let code = self
            .tokens
            .iter()
            .position(|token| !Self::is_comment(token));
        let code = code.unwrap_or(self.tokens.len());
        if self.tokens[code..]
            .iter()
            .any(|token| self.is_reference(token))
        {
            return Err(());
        }
        self.push_owner();
        self.push_frame(FrameKind::Program, 0);
        self.parse_statements_until_eof()?;
        let end = self.src.len();
        self.pop_frame(end);
        self.pop_owner();
        Ok(())
    }

    /// `/// <reference path="other.d.ts" />`: other files belong to the scope of this one.
    fn is_reference(&self, token: &Token) -> bool {
        token.kind == Tok::LineComment
            && self
                .text(token)
                .strip_prefix("///")
                .is_some_and(|directive| directive.trim_start().starts_with("<reference"))
    }

    fn parse_statements_until_eof(&mut self) -> SkimResult<()> {
        while !self.at_eof() {
            let before = self.pos;
            self.direct = true;
            self.parse_stmt()?;
            if self.pos == before {
                return Err(());
            }
        }
        Ok(())
    }

    fn parse_statements_in_block(&mut self) -> SkimResult<()> {
        while !self.at_eof() && !self.at_punct(b'}') {
            let before = self.pos;
            let first = self.cursor();
            self.direct = true;
            self.parse_stmt()?;
            if self.pos == before {
                return Err(());
            }
            if self.in_ambient
                && let Some(first) = first
            {
                self.note_ambient(first);
            }
        }
        Ok(())
    }

    /// Notes the statement of an ambient block or of a namespace in it that starts at a token.
    fn note_ambient(&mut self, first: usize) {
        let frame = &self.frames[self.current_frame()];
        if !frame.ambient && frame.module_name.is_none() {
            return;
        }
        let global = self
            .ambient
            .last()
            .is_some_and(|block| block.module.is_none());
        let own = frame.ambient.then_some(self.tokens[first].line);
        let first = match self.text(&self.tokens[first]) {
            "export" if global => self.code_after(first),
            _ => Some(first),
        };
        let word = first.map(|first| (self.text(&self.tokens[first]), self.tokens[first].start));
        if let Some(block) = self.ambient.last_mut() {
            block.lines.extend(own);
            match word {
                Some(("interface", start)) => block.interfaces.push(start as usize),
                Some(("namespace", _)) if global => {}
                _ => block.complete = false,
            }
        }
    }

    fn is_comment(token: &Token) -> bool {
        matches!(token.kind, Tok::LineComment | Tok::BlockComment)
    }

    /// The zero-width semicolon of the grammar's scanner after byte `end`, where `index` is the
    /// next raw token: comments that follow on the same line lie before it and so belong to the
    /// statement. `None` where the scanner refuses a semicolon.
    fn automatic_semicolon(&self, mut index: usize, mut end: usize, ends: Ends) -> Option<usize> {
        if !self.is_ts {
            return self.javascript_semicolon(index, end, ends);
        }
        let bytes = self.src.as_bytes();
        let mut gap = end;
        loop {
            let Some(token) = self.tokens.get(index) else {
                return Some(end);
            };
            let start = token.start as usize;
            if start < gap {
                index += 1;
                continue;
            }
            if bytes[gap..start].contains(&b'\n') {
                break;
            }
            if Self::is_comment(token) {
                gap = token.end as usize;
                end = gap;
                index += 1;
                continue;
            }
            if token.kind != Tok::Punct || bytes[start] != b'}' {
                return None;
            }
            let colon = self.tokens[index + 1..]
                .iter()
                .find(|next| !Self::is_comment(next))
                .is_some_and(|next| bytes[next.start as usize] == b':');
            return (!colon || ends == Ends::Expression).then_some(end);
        }
        let Some(token) = self.tokens[index..]
            .iter()
            .find(|next| !Self::is_comment(next))
        else {
            return Some(end);
        };
        let start = token.start as usize;
        let after = bytes.get(start + 1).copied();
        let refused = match token.kind {
            Tok::Punct => match bytes[start] {
                b',' | b'.' | b';' | b'*' | b'%' | b'>' | b'<' | b'=' | b'?' | b'^' | b'|'
                | b'&' | b'/' | b':' => true,
                b'(' | b'[' => ends == Ends::Expression,
                sign @ (b'+' | b'-') => after != Some(sign),
                b'!' => after == Some(b'='),
                _ => false,
            },
            Tok::RawStr | Tok::Regex => true,
            Tok::Word => ["in", "instanceof"].iter().any(|operator| {
                let rest = self.text(token).strip_prefix(operator);
                if rest
                    .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(char::is_alphabetic))
                {
                    // The name `in2` is an operator and a number for the grammar.
                    super::beyond_grammar();
                }
                // A member named `in` begins behind the type in front of it.
                if rest == Some("") && ends == Ends::Type {
                    super::beyond_grammar();
                    return false;
                }
                rest == Some("")
            }),
            _ => false,
        };
        (!refused).then_some(end)
    }

    /// `automatic_semicolon` of the JavaScript grammar: its scanner runs at `end` and, when it
    /// refuses, again behind each comment the parser then reads as an extra. Every run reads the
    /// whole gap, so a long row of comments leaves the file to the engine.
    fn javascript_semicolon(&self, mut index: usize, mut end: usize, ends: Ends) -> Option<usize> {
        const MAX_COMMENTS: usize = 64;
        for _ in 0..MAX_COMMENTS {
            if self.javascript_scanner(end, ends == Ends::Expression) {
                return Some(end);
            }
            while self
                .tokens
                .get(index)
                .is_some_and(|token| (token.start as usize) < end)
            {
                index += 1;
            }
            end = self
                .tokens
                .get(index)
                .filter(|token| Self::is_comment(token))?
                .end as usize;
        }
        super::beyond_grammar();
        Some(end)
    }

    /// `scan_automatic_semicolon` of tree-sitter-javascript at byte `at`; `operators` tells
    /// whether a binary operator could follow there.
    fn javascript_scanner(&self, mut at: usize, operators: bool) -> bool {
        let bytes = self.src.as_bytes();
        loop {
            let Some(mut byte) = bytes.get(at).copied() else {
                return true;
            };
            if byte == b'/' {
                let Some((decided, next)) = self.javascript_gap(at, false) else {
                    return false;
                };
                at = next;
                let following = bytes.get(at).copied();
                if decided && !operators && !matches!(following, Some(b',' | b'=')) {
                    return true;
                }
                let Some(following) = following else {
                    return false;
                };
                byte = following;
            }
            match byte {
                b'}' => return true,
                b'\n' => break,
                _ if self.scanner_space(at) => at += 1,
                _ => return false,
            }
        }
        let Some((_, at)) = self.javascript_gap(at + 1, true) else {
            return false;
        };
        let after = bytes.get(at + 1).copied();
        match bytes.get(at) {
            Some(
                b'`' | b',' | b':' | b';' | b'*' | b'%' | b'>' | b'<' | b'=' | b'[' | b'(' | b'?'
                | b'^' | b'|' | b'&' | b'/',
            ) => false,
            Some(b'.') => after.is_some_and(|digit| digit.is_ascii_digit()),
            Some(sign @ (b'+' | b'-')) => after == Some(*sign),
            Some(b'!') => after != Some(b'='),
            Some(b'i') => !["in", "instanceof"].iter().any(|operator| {
                self.src[at..]
                    .strip_prefix(operator)
                    .is_some_and(|rest| !rest.starts_with(char::is_alphabetic))
            }),
            _ => true,
        }
    }

    /// `scan_whitespace_and_comments`: where white space and comments from `at` on end, and
    /// whether they decide for a semicolon; `None` at a lone slash.
    fn javascript_gap(&self, mut at: usize, consume: bool) -> Option<(bool, usize)> {
        let bytes = self.src.as_bytes();
        let mut newline = false;
        loop {
            while self.scanner_space(at) {
                at += 1;
            }
            if bytes.get(at) != Some(&b'/') {
                return Some((true, at));
            }
            match bytes.get(at + 1) {
                Some(b'/') => {
                    at = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |line| at + line);
                }
                Some(b'*') => {
                    let length = memchr::memmem::find(&bytes[at + 2..], b"*/")?;
                    let close = at + 2 + length + 2;
                    newline |= memchr::memchr(b'\n', &bytes[at..close]).is_some();
                    at = close;
                    if bytes.get(at) != Some(&b'/') && !consume {
                        return Some((newline, at));
                    }
                }
                _ => return None,
            }
        }
    }

    /// White space for the grammar's scanner. What it makes of other Unicode spaces and line
    /// separators depends on the platform.
    fn scanner_space(&self, at: usize) -> bool {
        match self.src.as_bytes().get(at) {
            Some(b' ' | b'\t'..=b'\r') => true,
            Some(byte) if !byte.is_ascii() => {
                let foreign = self.src.get(at..).is_none_or(|rest| {
                    rest.starts_with(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
                });
                if foreign {
                    super::beyond_grammar();
                }
                foreign
            }
            _ => false,
        }
    }

    /// Comments before the automatic semicolon at `end` are children of the statement, not
    /// documentation of the next one.
    fn extend_to(&mut self, end: usize) {
        if end <= self.last_end {
            return;
        }
        for index in self.pos..self.tokens.len() {
            let token = self.tokens[index];
            if token.start as usize >= end {
                break;
            }
            if token.start as usize >= self.last_end {
                self.inner_comments.push(index);
                self.last_end_line = token.line + self.newlines(&token);
            }
        }
        self.last_end = end;
    }

    fn newlines(&self, token: &Token) -> u32 {
        memchr::memchr_iter(b'\n', self.text(token).as_bytes()).count() as u32
    }

    /// `;` or an automatic semicolon; `last_end` becomes the end of the statement node.
    fn end_statement(&mut self, ends: Ends) -> SkimResult<()> {
        if self.eat_punct(b';') {
            return Ok(());
        }
        let content_end = self.last_end;
        let end = self
            .automatic_semicolon(self.pos, content_end, ends)
            .ok_or(())?;
        self.extend_to(end);
        if !self.is_ts && end > content_end {
            self.doc_kills.push(content_end);
        }
        Ok(())
    }

    /// End of a statement that holds no expression at its end.
    fn end_bare_statement(&mut self) -> SkimResult<()> {
        // The TypeScript skim leaves a following `(` or `[` to the engine.
        self.end_statement(if self.is_ts {
            Ends::Expression
        } else {
            Ends::Type
        })
    }

    /// The optional automatic semicolon after the `}` of a statement block or class declaration.
    /// `operators`: the JavaScript grammar could read a binary operator there, because the same
    /// construct is an expression elsewhere.
    fn end_block(&mut self, operators: bool) {
        let ends = if self.is_ts || operators {
            Ends::Expression
        } else {
            Ends::Type
        };
        if self.tokens.get(self.pos).is_some_and(Self::is_comment)
            && let Some(end) = self.automatic_semicolon(self.pos, self.last_end, ends)
        {
            self.extend_to(end);
        }
    }

    /// The declaration whose keyword starts at `keyword` stands behind a plain `export`.
    fn plain_export(&self, keyword: usize) -> bool {
        !self.wrappers.is_empty()
            && self
                .token_index_at(keyword)
                .and_then(|index| {
                    self.tokens[..index]
                        .iter()
                        .rev()
                        .find(|token| !Self::is_comment(token))
                })
                .is_some_and(|before| self.text(before) != "default")
    }

    /// A class or type member ends at a separator, a line break or the closing brace. The
    /// semicolon is a sibling of the member, so trailing comments stay outside it.
    fn end_member(&mut self, ends: Ends) -> SkimResult<()> {
        if self.eat_punct(b';') || self.eat_punct(b',') || self.at_punct(b'}') {
            return Ok(());
        }
        self.automatic_semicolon(self.pos, self.last_end, ends)
            .map(|_| ())
            .ok_or(())
    }

    /// Gives up a source that nests deeper than the stack of a worker allows.
    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> SkimResult<T>) -> SkimResult<T> {
        if self.depth == MAX_DEPTH {
            return Err(());
        }
        self.depth += 1;
        let result = read(self);
        self.depth -= 1;
        result
    }

    fn parse_stmt(&mut self) -> SkimResult<()> {
        self.deeper(|skim| skim.parse_stmt_inside())
    }

    fn parse_stmt_inside(&mut self) -> SkimResult<()> {
        self.bump()?;
        let direct = std::mem::replace(&mut self.direct, false);
        if self.at_punct(b'{') {
            // `{}` could be an object literal.
            let empty = self.peek_punct2(b'}');
            return self.parse_block(empty);
        }
        if self.eat_punct(b';') {
            return Ok(());
        }
        if self.at_punct(b'@') {
            let start = self.peek_code().ok_or(())?.start as usize;
            self.parse_decorators()?;
            // On one line the engine looks for the documentation behind the decorator.
            if self.at_word("export") && !self.newline_before_next() {
                return Err(());
            }
            let mut next = self.cursor();
            for word in ["export", "default", "abstract"] {
                next = next.and_then(|index| {
                    if self.text(&self.tokens[index]) == word {
                        self.code_after(index)
                    } else {
                        Some(index)
                    }
                });
            }
            if !next.is_some_and(|index| self.text(&self.tokens[index]) == "class") {
                return Err(());
            }
            self.decorated = Some(start);
        }
        let src: &'a str = self.src;
        let word: Option<&str> = self.peek_code().and_then(|token| {
            if token.kind == Tok::Word {
                Some(&src[token.start as usize..token.end as usize])
            } else {
                None
            }
        });
        match word {
            Some("import")
                if (self.at_program() || self.at_ambient()) && self.import_stmt_ahead() =>
            {
                self.parse_import_stmt()
            }
            Some("export") if self.at_module() => self.parse_export_stmt(),
            Some("declare") if self.is_ts && self.peek2_is_word() => self.parse_declare_stmt(),
            Some(_) if self.declaration_ahead() => self.parse_declaration(false, direct),
            Some("if") => self.parse_if_stmt(),
            Some("for") => self.parse_for_stmt(),
            Some("while") => self.parse_while_stmt(),
            Some("do") => self.parse_do_stmt(),
            Some("switch") => self.parse_switch_stmt(),
            Some("try") => self.parse_try_stmt(),
            Some("return") => {
                self.next_code()?;
                if !self.at_punct(b';')
                    && self
                        .automatic_semicolon(self.pos, self.last_end, Ends::Type)
                        .is_none()
                {
                    let shape = self.parse_sequence()?;
                    self.emit_value(&shape)?;
                    if self.is_ts
                        && matches!(shape, Shape::Arrow { .. } | Shape::Function { .. })
                        && let Some(owner) = self.frames[self.current_frame()].parent
                        && let Some(returned) = self.frames[owner].returned
                        && let Some(chain) = self.returned_chain(returned)
                    {
                        self.type_callback_params(&chain, 0, &shape, None);
                    }
                    return self.end_statement(Ends::Expression);
                }
                self.end_bare_statement()
            }
            Some("throw") => {
                self.next_code()?;
                if self.newline_before_next() {
                    return Err(());
                }
                self.parse_sequence()?;
                self.end_statement(Ends::Expression)
            }
            Some("break" | "continue") => {
                let kw = self.next_code()?;
                if self
                    .peek_code()
                    .is_some_and(|t| t.kind == Tok::Word && t.line == kw.line)
                {
                    self.next_code()?;
                }
                self.end_bare_statement()
            }
            Some("debugger") => {
                self.next_code()?;
                self.end_bare_statement()
            }
            _ => {
                // Labeled statement: `name: stmt`.
                if word.is_some_and(|word| !is_reserved_word(word))
                    && self.peek_code2().is_some_and(|t| {
                        t.kind == Tok::Punct && self.src.as_bytes()[t.start as usize] == b':'
                    })
                {
                    self.next_code()?;
                    self.next_code()?;
                    return self.parse_stmt();
                }
                // Keywords at a statement start, identifiers elsewhere.
                if self.is_ts && (self.at_word("interface") || self.at_word("abstract")) {
                    return Err(());
                }
                let start = self.peek_code().ok_or(())?.start as usize;
                let saved_expr = std::mem::replace(&mut self.in_stmt_expr, direct);
                let shape = self.parse_sequence();
                self.in_stmt_expr = saved_expr;
                let shape = shape?;
                // Only a hook call that is the whole statement registers a setup callback.
                let call_end = match &shape {
                    Shape::Call { end, .. } => Some(*end),
                    _ => None,
                };
                if self
                    .hook_calls
                    .last()
                    .is_some_and(|hook| hook.hook_byte == start && Some(hook.call_end) != call_end)
                {
                    self.hook_calls.pop();
                }
                if let Shape::Parenthesized(inner) = &shape {
                    match &**inner {
                        Shape::Member {
                            object_ident: Some((byte, name)),
                            ..
                        } => self.emit_ref(RefKind::Value, name, None, *byte, NO_ARITY)?,
                        Shape::Member { .. } => {}
                        inner => self.emit_value(inner)?,
                    }
                }
                self.end_statement(Ends::Expression)
            }
        }
    }

    fn peek2_is_word(&self) -> bool {
        self.peek_code2()
            .is_some_and(|token| token.kind == Tok::Word)
    }

    fn import_stmt_ahead(&self) -> bool {
        // `import(` and `import.meta` are expressions, not import statements.
        !self.peek_punct2(b'(') && !self.peek_punct2(b'.')
    }

    /// The current word starts a declaration other than `import`, `export` and `declare`.
    /// `using row = open()`, `await using row = open()`: names of one line with a value.
    fn at_using(&self) -> bool {
        let Some(first) = self.cursor() else {
            return false;
        };
        let keyword = if self.text(&self.tokens[first]) == "await" {
            self.code_after(first)
        } else {
            Some(first)
        };
        let name = keyword
            .filter(|&at| self.text(&self.tokens[at]) == "using")
            .and_then(|at| self.code_after(at));
        name.is_some_and(|at| {
            let token = &self.tokens[at];
            token.kind == Tok::Word
                && token.line == self.tokens[first].line
                && !is_reserved_word(self.text(token))
                && self.code_after(at).is_some_and(|sign| {
                    self.punct_at(sign, b':')
                        || self.punct_at(sign, b'=')
                            && !self.tokens.get(sign + 1).is_some_and(|next| {
                                next.start == self.tokens[sign].end
                                    && matches!(self.text(next), "=" | ">")
                            })
                })
        })
    }

    fn declaration_ahead(&self) -> bool {
        let named = self.is_ts
            && self.peek2_is_word()
            && self
                .peek_code2()
                .is_some_and(|name| name.line == self.peek_code().map_or(0, |word| word.line));
        match self.peek_word().unwrap_or_default() {
            "const" | "let" | "var" | "function" | "class" => true,
            "async" => self.peek2_word("function"),
            "using" | "await" => self.at_using(),
            "abstract" => self.is_ts && self.peek2_word("class"),
            "interface" | "type" | "enum" | "namespace" | "module" => named,
            _ => false,
        }
    }

    fn parse_declaration(&mut self, ambient: bool, direct: bool) -> SkimResult<()> {
        match self.peek_word().unwrap_or_default() {
            "const" if self.is_ts && self.peek2_word("enum") => self.parse_enum_stmt(ambient),
            "const" | "let" | "var" => self.parse_var_stmt(ambient, direct),
            "using" | "await" => {
                super::beyond_grammar();
                self.eat_word("await");
                self.parse_var_stmt(ambient, direct)
            }
            "function" | "async" => {
                self.parse_function_like(true, ambient, direct)?;
                Ok(())
            }
            "class" | "abstract" => self.parse_class_common(ambient, true, true).map(|_| ()),
            "interface" => self.parse_interface_stmt(ambient),
            "type" => self.parse_type_alias_stmt(ambient),
            "enum" => self.parse_enum_stmt(ambient),
            "namespace" => self.parse_namespace_stmt(ambient),
            // The older word for a namespace, for which the query has no pattern.
            "module" => {
                super::beyond_grammar();
                self.parse_namespace_stmt(ambient)
            }
            _ => Err(()),
        }
    }

    /// Statement block; `operators` as in `end_block`.
    fn parse_block(&mut self, operators: bool) -> SkimResult<()> {
        self.parse_block_of(None, operators)
    }

    /// Statement block, of the namespace `module_name` if given.
    fn parse_block_of(&mut self, module_name: Option<String>, operators: bool) -> SkimResult<()> {
        self.parse_block_as(module_name, false, operators)
    }

    fn parse_block_as(
        &mut self,
        module_name: Option<String>,
        ambient: bool,
        operators: bool,
    ) -> SkimResult<()> {
        let start = self.expect_punct(b'{')?.start as usize;
        let frame = self.push_frame(FrameKind::StatementBlock, start);
        self.frames[frame].module_name = module_name;
        self.frames[frame].ambient = ambient;
        let brackets = std::mem::replace(&mut self.in_brackets, false);
        let for_init = std::mem::replace(&mut self.in_for_init, false);
        let nest = std::mem::replace(&mut self.nest_depth, 0);
        let expression = std::mem::replace(&mut self.in_stmt_expr, false);
        let wrappers = std::mem::take(&mut self.wrappers);
        self.parse_statements_in_block()?;
        self.in_brackets = brackets;
        self.in_for_init = for_init;
        self.nest_depth = nest;
        self.in_stmt_expr = expression;
        self.wrappers = wrappers;
        self.expect_punct(b'}')?;
        self.end_block(operators);
        self.pop_frame(self.last_end);
        Ok(())
    }

    fn parse_if_stmt(&mut self) -> SkimResult<()> {
        self.next_code()?;
        self.cond_depth += 1;
        self.parse_condition()?;
        self.parse_stmt()?;
        if self.eat_word("else") {
            self.parse_stmt()?;
        }
        self.cond_depth -= 1;
        Ok(())
    }

    fn parse_condition(&mut self) -> SkimResult<()> {
        self.expect_punct(b'(')?;
        self.bracketed(Self::parse_sequence)?;
        self.expect_punct(b')')?;
        Ok(())
    }

    fn parse_while_stmt(&mut self) -> SkimResult<()> {
        self.next_code()?;
        self.cond_depth += 1;
        self.loop_depth += 1;
        self.parse_condition()?;
        self.parse_stmt()?;
        self.cond_depth -= 1;
        self.loop_depth -= 1;
        Ok(())
    }

    fn parse_do_stmt(&mut self) -> SkimResult<()> {
        self.next_code()?;
        self.cond_depth += 1;
        self.loop_depth += 1;
        self.parse_stmt()?;
        if !self.eat_word("while") {
            return Err(());
        }
        self.parse_condition()?;
        self.cond_depth -= 1;
        self.loop_depth -= 1;
        self.end_bare_statement()
    }

    fn parse_switch_stmt(&mut self) -> SkimResult<()> {
        self.next_code()?;
        self.cond_depth += 1;
        self.parse_condition()?;
        self.expect_punct(b'{')?;
        if !self.at_word("case") && !self.at_word("default") && !self.at_punct(b'}') {
            return Err(());
        }
        while !self.eat_punct(b'}') {
            if self.eat_word("case") {
                self.nested(Self::parse_sequence)?;
                self.expect_punct(b':')?;
            } else if self.eat_word("default") {
                self.expect_punct(b':')?;
            } else {
                self.parse_stmt()?;
            }
        }
        self.cond_depth -= 1;
        Ok(())
    }

    fn parse_try_stmt(&mut self) -> SkimResult<()> {
        self.next_code()?;
        self.cond_depth += 1;
        self.parse_block(false)?;
        if self.at_word("catch") {
            let start = self.next_code()?.start as usize;
            let frame = self.push_frame(FrameKind::Catch, start);
            if self.eat_punct(b'(') {
                let parameter = self.parse_pattern()?;
                if self.is_ts && self.eat_punct(b':') {
                    self.parse_type()?;
                }
                self.expect_punct(b')')?;
                self.record_pattern_locals(&parameter, true, Some(frame), None);
            }
            self.frames[frame].body_start = self.peek_code().ok_or(())?.start as usize;
            self.parse_block(false)?;
            self.frames[frame].body_end = self.last_end;
            self.pop_frame(self.last_end);
        }
        if self.eat_word("finally") {
            self.parse_block(false)?;
        }
        self.cond_depth -= 1;
        Ok(())
    }

    fn peek_punct3(&self, byte: u8) -> bool {
        self.peek_code3().is_some_and(|token| {
            token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte
        })
    }

    fn at_ellipsis(&self) -> bool {
        self.at_punct(b'.') && self.peek_punct2(b'.') && self.peek_punct3(b'.')
    }

    fn eat_ellipsis(&mut self) -> bool {
        if self.at_ellipsis() {
            for _ in 0..3 {
                let _ = self.next_code();
            }
            true
        } else {
            false
        }
    }

    fn line_at(&self, byte: usize) -> u32 {
        // The name in `"~request"()` starts inside its token.
        let after = self
            .tokens
            .partition_point(|token| (token.start as usize) < byte);
        if let Some(around) = after.checked_sub(1).map(|index| &self.tokens[index])
            && byte < around.end as usize
        {
            return around.line;
        }
        match self.tokens.get(after) {
            Some(token) => token.line,
            None => self.tokens.last().map_or(1, |token| token.line),
        }
    }

    fn record_local(&mut self, ident: &PatIdent, catch_of: Option<usize>, forin_of: Option<usize>) {
        self.locals.push(Local {
            name: ident.name.clone(),
            byte: ident.byte,
            frame: self.current_frame(),
            catch_param_of: catch_of,
            forin_left_of: forin_of,
        });
    }

    /// Query `@local` rules for pattern identifiers: elements are always
    /// locals, the simple identifier only where the caller says so.
    fn record_pattern_locals(
        &mut self,
        pattern: &PatternOut,
        record_simple: bool,
        catch_of: Option<usize>,
        forin_of: Option<usize>,
    ) {
        for ident in &pattern.idents {
            if ident.kind == PatKind::Element || ident.kind == PatKind::Simple && record_simple {
                self.record_local(ident, catch_of, forin_of);
            }
        }
    }

    /// Names of an object pattern as members of its type or value; a parameter has no `scope`.
    fn record_parts(
        &mut self,
        pattern: &PatternOut,
        annotation: Option<&TypeInfo>,
        value: Option<(usize, usize)>,
        vis: Vis,
        scope: Option<VarScope>,
    ) {
        let annotation = annotation.map(|info| self.slice(info.start, info.end));
        let value = value.map(|(start, end)| self.slice(start, end));
        if let Some(owner) = js_parts::owner(self.path, annotation, value) {
            self.parts.push(RawPart {
                names: pattern
                    .members
                    .iter()
                    .map(|(key, name)| (*key, name.unwrap_or(*key)))
                    .collect(),
                owner,
                vis,
                local: scope.is_some(),
                function_scoped: scope.is_some_and(|scope| scope.var),
                fixed: scope.is_none_or(|scope| scope.fixed),
            });
        }
    }

    fn parse_pattern(&mut self) -> SkimResult<PatternOut> {
        self.parse_pattern_inner(0, false)
    }

    /// Binding pattern, or with `assign` a destructuring target, whose leaves may be members.
    fn parse_pattern_inner(&mut self, depth: usize, assign: bool) -> SkimResult<PatternOut> {
        self.bump()?;
        if depth > 256 {
            return Err(());
        }
        if self.at_punct(b'{') {
            return self.parse_object_pattern(depth, assign);
        }
        if self.at_punct(b'[') {
            return self.parse_array_pattern(depth, assign);
        }
        if assign && (self.at_word("this") || self.peek_punct2(b'.') || self.peek_punct2(b'[')) {
            let shape = self.parse_postfix(true, None)?;
            return match shape {
                Shape::Member { env: None, .. } | Shape::Target => Ok(PatternOut::default()),
                _ => Err(()),
            };
        }
        // `undefined` is a name of its own kind for the JavaScript grammar; only a declarator or
        // a catch clause takes it as an identifier.
        let undefined = !self.is_ts && self.at_word("undefined");
        if undefined && (depth > 0 || assign) {
            self.next_code()?;
            return Ok(PatternOut::default());
        }
        let name = if undefined {
            self.next_code()?
        } else {
            self.next_name()?
        };
        if self.is_ts && self.text(&name) == "as" {
            super::beyond_grammar();
        }
        Ok(PatternOut {
            idents: vec![PatIdent {
                byte: name.start as usize,
                name: self.text(&name).to_owned(),
                kind: PatKind::Simple,
            }],
            name: Some(name),
            members: Vec::new(),
        })
    }

    /// Element of a destructuring pattern with its default value.
    fn parse_pattern_element(
        &mut self,
        idents: &mut Vec<PatIdent>,
        depth: usize,
        assign: bool,
        rest: bool,
    ) -> SkimResult<()> {
        let mut element = self.parse_pattern_inner(depth + 1, assign)?;
        let default = !rest && self.eat_punct(b'=');
        if default {
            self.bracketed(Self::parse_assignment_expr)?;
        }
        if element.name.is_some() {
            for ident in &mut element.idents {
                ident.kind = if default || rest {
                    PatKind::Unread
                } else {
                    PatKind::Element
                };
            }
        }
        idents.append(&mut element.idents);
        Ok(())
    }

    fn parse_object_pattern(&mut self, depth: usize, assign: bool) -> SkimResult<PatternOut> {
        self.expect_punct(b'{')?;
        let mut pattern = PatternOut::default();
        while !self.eat_punct(b'}') {
            if self.eat_ellipsis() {
                self.parse_pattern_element(&mut pattern.idents, depth, assign, true)?;
            } else if self.eat_punct(b'[') {
                self.bracketed(Self::parse_sequence)?;
                self.expect_punct(b']')?;
                self.expect_punct(b':')?;
                self.parse_pattern_element(&mut pattern.idents, depth, assign, false)?;
            } else if self.peek_punct2(b':') {
                let key = self.next_code()?;
                if !matches!(key.kind, Tok::Word | Tok::Str | Tok::Rune | Tok::Number) {
                    return Err(());
                }
                self.next_code()?;
                let value = *self.peek_code().ok_or(())?;
                self.parse_pattern_element(&mut pattern.idents, depth, assign, false)?;
                if depth == 0
                    && key.kind == Tok::Word
                    && value.kind == Tok::Word
                    && self.last_end == value.end as usize
                {
                    pattern.members.push((key, Some(value)));
                }
            } else {
                let name = self.next_name()?;
                pattern.idents.push(PatIdent {
                    byte: name.start as usize,
                    name: self.text(&name).to_owned(),
                    kind: PatKind::Element,
                });
                if self.eat_punct(b'=') {
                    self.bracketed(Self::parse_assignment_expr)?;
                } else if depth == 0 {
                    pattern.members.push((name, None));
                }
            }
            if !self.eat_punct(b',') && !self.at_punct(b'}') {
                return Err(());
            }
        }
        Ok(pattern)
    }

    fn parse_array_pattern(&mut self, depth: usize, assign: bool) -> SkimResult<PatternOut> {
        self.expect_punct(b'[')?;
        let mut pattern = PatternOut::default();
        while !self.eat_punct(b']') {
            if self.eat_punct(b',') {
                continue;
            }
            let rest = self.eat_ellipsis();
            self.parse_pattern_element(&mut pattern.idents, depth, assign, rest)?;
            if !self.eat_punct(b',') && !self.at_punct(b']') {
                return Err(());
            }
        }
        Ok(pattern)
    }

    /// `const|let|var declarator, ...`: bindings, top-level defs, locals.
    fn parse_var_stmt(&mut self, ambient: bool, direct: bool) -> SkimResult<()> {
        let keyword = self.next_code()?;
        let start = keyword.start as usize;
        let scope = VarScope {
            fixed: matches!(self.text(&keyword), "const" | "using"),
            var: self.text(&keyword) == "var",
            top: direct && self.at_program(),
            ambient,
            local: direct
                && self.wrappers.is_empty()
                && self.frames[self.current_frame()].kind == FrameKind::StatementBlock,
        };
        let first_def = self.defs.len();
        let (first_start, first_end, mut valued) = self.parse_declarator(scope, None)?;
        let single = !self.at_punct(b',');
        while self.eat_punct(b',') {
            (_, _, valued) = self.parse_declarator(scope, None)?;
        }
        if valued {
            self.end_statement(Ends::Expression)?;
        } else {
            self.end_bare_statement()?;
        }
        // The documentation of a sole declarator sits above its statement.
        if single
            && self.line_at(start) == self.line_at(first_start)
            && !self.has_comment(start, first_start)
            && !self.has_comment(first_end, self.last_end)
        {
            let anchor = self.wrapper_anchor(start);
            for def in &mut self.defs[first_def..] {
                if def.node_kind == "variable_declarator" {
                    def.anchor_start = anchor;
                }
            }
        }
        Ok(())
    }

    /// A comment over several lines behind a declared name ends the declaration for the
    /// JavaScript grammar; what continues it is then a syntax error.
    fn refuse_ended_declaration(&self) -> SkimResult<()> {
        if !self.is_ts
            && self.tokens.get(self.pos).is_some_and(Self::is_comment)
            && (self.at_punct(b'=')
                || self.at_punct(b',')
                || self.at_word("of")
                || self.at_word("in"))
            && self.javascript_scanner(self.last_end, false)
        {
            return Err(());
        }
        Ok(())
    }

    /// One declarator after `const`, `let` or `var`: its span and whether it has a value. A `for`
    /// header passes its parsed pattern.
    fn parse_declarator(
        &mut self,
        scope: VarScope,
        parsed: Option<(usize, PatternOut)>,
    ) -> SkimResult<(usize, usize, bool)> {
        let (start, pattern) = match parsed {
            Some(parsed) => parsed,
            None => {
                let start = self.peek_code().ok_or(())?.start as usize;
                let pattern = self.parse_pattern();
                let pattern = pattern?;
                self.refuse_ended_declaration()?;
                (start, pattern)
            }
        };
        if self.is_ts && self.at_punct(b'!') && self.peek_punct2(b':') {
            self.next_code()?;
        }
        let type_info = if self.eat_punct(b':') {
            Some(self.parse_type()?)
        } else {
            None
        };
        let value = if self.eat_punct(b'=') {
            let value_start = self.peek_code().ok_or(())?.start as usize;
            self.declarator_value = value_start;
            let class = pattern.name.is_some() && self.at_word("class");
            self.named_class = class;
            let value = self.nested(Self::parse_assignment_expr)?;
            if class && !matches!(value, Shape::Class { .. }) {
                return Err(());
            }
            // A declarator inside the value has set its own.
            self.declarator_value = value_start;
            if !pattern.members.is_empty() {
                let from = if scope.var { self.last_end } else { start };
                let vis = Vis::Ancestor(from, self.current_frame());
                let value = Some((value_start, self.last_end));
                self.record_parts(&pattern, type_info.as_ref(), value, vis, Some(scope));
            }
            Some(value)
        } else {
            None
        };
        if value.is_none() && pattern.name.is_none() {
            return Err(());
        }
        let end = self.last_end;
        let valued = value.is_some();
        self.record_declarator(scope, &pattern, type_info, value, (start, end))?;
        Ok((start, end, valued))
    }

    fn record_declarator(
        &mut self,
        scope: VarScope,
        pattern: &PatternOut,
        type_info: Option<TypeInfo>,
        value: Option<Shape>,
        (start, end): (usize, usize),
    ) -> SkimResult<()> {
        let annotation = type_info.clone().filter(|_| value.is_some());
        // `const x = value as Name`: the cast at the end of the value declares x's type.
        let type_info = type_info.or_else(|| {
            if matches!(value.as_ref()?, Shape::Arrow { .. }) {
                return None;
            }
            match &self.last_assertion {
                Some((cast_end, info)) if *cast_end == end => Some(info.clone()),
                _ => None,
            }
        });
        if type_info.is_some() {
            self.last_assertion = None;
        }
        self.record_pattern_locals(pattern, scope.local, None, None);
        if let Some(value) = &value {
            self.emit_value(value)?;
        }
        let function = value.as_ref().and_then(callback).is_some();
        if scope.top && (!scope.var || !self.is_ts && self.wrappers.is_empty()) {
            if let Some(Shape::Object { pair_methods }) = &value {
                self.record_pairs(pair_methods);
            }
            if !scope.var
                && pattern.name.is_none()
                && (!self.wrappers.is_empty()
                    || !typescript::gives_foreign_names(self.slice(self.declarator_value, end)))
            {
                for name in &pattern.idents {
                    let range = (name.byte, name.byte + name.name.len());
                    let def = RawDef {
                        export_wrapper: !self.wrappers.is_empty(),
                        ..self.raw_def(SymKind::Const, &name.name, range, name.byte, "identifier")
                    };
                    self.defs.push(def);
                }
            }
        }
        self.record_dynamic_names(pattern, value.as_ref())?;
        self.type_annotated_value(annotation.as_ref(), value.as_ref());
        let Some(name) = pattern.name else {
            return Ok(());
        };
        if let Some(Shape::Call {
            func_start,
            func_end,
            string_arg: Some(spec),
            ..
        }) = &value
            && self.slice(*func_start, *func_end) == "require"
        {
            let spec = self.unquoted(spec)?;
            self.imports.push(Import {
                spec: spec.into(),
                alias: Some(self.text(&name).into()),
                names: Vec::new(),
                line: self.line_at(start),
                reexport: false,
                type_only: false,
            });
        }
        // `var compileETag = require('./utils').compileETag`: one member of a required module.
        // JavaScript-only query rule: the TypeScript query has no member require.
        if !self.is_ts
            && let Some(Shape::Member {
                name: member,
                require_arg: Some(spec),
                ..
            }) = &value
        {
            let spec = self.unquoted(spec)?;
            self.imports.push(Import {
                spec: spec.into(),
                alias: Some(self.text(&name).into()),
                names: vec![member.clone().into()],
                line: self.line_at(start),
                reexport: false,
                type_only: false,
            });
        }
        // The annotation is one match, a constructor or call another; the later one wins.
        let call = match &value {
            Some(Shape::Await(inner)) => Some(&**inner),
            value => value.as_ref(),
        };
        let written = match (&value, call) {
            (
                Some(Shape::New {
                    ctor_start,
                    ctor_end,
                    ..
                }),
                _,
            ) => Some((self.constructed_type(*ctor_start, *ctor_end), false)),
            (
                _,
                Some(Shape::Call {
                    func_start,
                    func_end,
                    ..
                }),
            ) => {
                let callee = self.slice(*func_start, *func_end);
                let import = callee == "require" && !matches!(value, Some(Shape::Await(_)));
                (!import).then(|| (self.called(callee, *func_end), true))
            }
            _ => None,
        };
        let written = written.filter(|(type_name, call)| {
            type_info.as_ref().is_none_or(|info| {
                !typescript_text::annotation_says_more(
                    &self.resolved_binding_type(info),
                    if *call { "" } else { type_name },
                    scope.fixed,
                )
            })
        });
        if written.is_some() || type_info.is_some() {
            self.bindings.push(RawBind {
                name: self.text(&name).to_owned(),
                declared: match &written {
                    Some((_, call)) => !call,
                    None => type_info.is_some(),
                },
                call: written.as_ref().is_some_and(|(_, call)| *call),
                type_name: written.map(|(type_name, _)| type_name),
                type_info: type_info.clone(),
                try_result: false,
                reassignment: false,
                position: start,
                line: self.line_at(start),
                // The block knows `const` and `let` in their own value as well.
                vis: Some(Vis::Ancestor(
                    if scope.var { end } else { start },
                    self.current_frame(),
                )),
                vis_local: true,
                vis_function_scoped: scope.var,
                owner: self.owner_key(),
                conditional: self.cond_depth > 0,
                in_loop: self.loop_depth > 0,
            });
        }
        if let Some(Shape::Class { body_start }) = value {
            let def = RawDef {
                export_wrapper: self.wrappers.len() > usize::from(scope.ambient),
                body_start: Some(body_start),
                ..self.raw_def(
                    SymKind::Class,
                    self.text(&name),
                    (start, end),
                    name.start as usize,
                    "variable_declarator",
                )
            };
            self.defs.push(def);
        } else if scope.top && (!scope.var || scope.ambient || !self.is_ts && function) {
            self.record_value_return(start, value.as_ref());
            let def = RawDef {
                export_wrapper: self.wrappers.len() > usize::from(scope.ambient),
                value_body: value.as_ref().and_then(function_body),
                ..self.raw_def(
                    if function {
                        SymKind::Fn
                    } else {
                        SymKind::Const
                    },
                    self.text(&name),
                    (start, end),
                    name.start as usize,
                    "variable_declarator",
                )
            };
            self.defs.push(def);
        }
        Ok(())
    }

    fn record_dynamic_names(
        &mut self,
        pattern: &PatternOut,
        value: Option<&Shape>,
    ) -> SkimResult<()> {
        let Some(Shape::Await(inner)) = value else {
            return Ok(());
        };
        let Shape::Call {
            func_start,
            func_end,
            string_arg: Some(spec),
            ..
        } = &**inner
        else {
            return Ok(());
        };
        if self.slice(*func_start, *func_end) != "import" {
            return Ok(());
        }
        let spec: Name = self.unquoted(spec)?.into();
        let line = self.line_at(*func_start);
        let namespace = pattern
            .name
            .iter()
            .map(|name| (Name::from("*"), Some(*name), name.start));
        let members = pattern
            .members
            .iter()
            .map(|(key, alias)| (self.text(key).into(), *alias, alias.unwrap_or(*key).start));
        let entries: Vec<DynamicName> = namespace
            .chain(members)
            .map(|(name, alias, byte)| DynamicName {
                spec,
                name,
                alias: alias.map(|alias| self.text(&alias).into()),
                byte: byte as usize,
                line,
            })
            .collect();
        self.dynamic_names.extend(entries);
        Ok(())
    }

    /// Content of a string literal without escapes.
    fn unquoted(&self, token: &Token) -> SkimResult<&'a str> {
        let text = self.text(token);
        if !matches!(token.kind, Tok::Str | Tok::Rune) || text.contains('\\') {
            return Err(());
        }
        Ok(engine::unquote(text))
    }
    /// Function declaration (`declaration`) or function expression: name,
    /// type parameters, parameters, return type and body. Returns the span,
    /// whether it is a generator and the body start.
    fn parse_function_like(
        &mut self,
        declaration: bool,
        ambient: bool,
        direct: bool,
    ) -> SkimResult<(usize, usize, bool, Option<usize>)> {
        // Only direct block children enter the engine's definitions map; others are rare.
        if declaration && !direct {
            return Err(());
        }
        let start = self.peek_code().ok_or(())?.start as usize;
        self.eat_word("async");
        if !self.eat_word("function") {
            return Err(());
        }
        let generator = self.eat_punct(b'*');
        let name = if declaration || self.peek_word().is_some() {
            Some(self.next_name()?)
        } else {
            None
        };
        self.push_owner();
        let frame = self.push_frame(
            match (declaration, generator) {
                (true, true) => FrameKind::GeneratorDecl,
                (true, false) => FrameKind::FunctionDecl,
                (false, true) => FrameKind::GeneratorFn,
                (false, false) => FrameKind::FunctionExpr,
            },
            start,
        );
        if !declaration && let Some(name) = name {
            self.record_name_local(name);
            self.named_functions
                .push((start, (name.start as usize, name.end as usize)));
        }
        if self.at_punct(b'<') {
            self.parse_type_params()?;
        }
        self.expect_punct(b'(')?;
        let params = self.parse_params()?;
        self.expect_punct(b')')?;
        self.returned = None;
        let return_type = if self.eat_punct(b':') {
            self.parse_return_type()?
        } else {
            None
        };
        if !generator {
            self.frames[frame].returned = self.returned.take();
        }
        if !declaration {
            let complex = params.iter().any(|param| param.complex);
            let slots = params
                .iter()
                .map(|param| (param.start, param.simple_untyped))
                .collect();
            self.arrow_params.push(ArrowParams {
                start,
                complex,
                slots,
                return_type,
            });
        }
        let body_start = self
            .at_punct(b'{')
            .then(|| self.peek_code().map(|token| token.start as usize))
            .flatten();
        if body_start.is_some() {
            self.parse_block(!declaration || !self.plain_export(start))?;
        } else if declaration && !generator && self.is_ts {
            self.end_statement(Ends::Type)?;
        } else {
            return Err(());
        }
        let end = self.last_end;
        self.frames[frame].signature = body_start.is_none();
        self.pop_frame(end);
        self.pop_owner();
        if declaration && let Some(name) = name {
            if !generator {
                self.record_return(start, return_type);
            }
            let def = RawDef {
                body_start,
                direct: self.wrappers.is_empty(),
                ..self.wrapped_def(
                    SymKind::Fn,
                    name,
                    (start, end),
                    match (generator, body_start) {
                        (true, _) => "generator_function_declaration",
                        (false, Some(_)) => "function_declaration",
                        (false, None) => "function_signature",
                    },
                    ambient,
                )
            };
            self.defs.push(def);
        }
        Ok((start, end, generator, body_start))
    }

    fn record_return(&mut self, start: usize, return_type: Option<(usize, usize)>) {
        if let Some((from, to)) = return_type {
            let result = engine::result_type(self.path, self.slice(from, to));
            self.returns.push((start, result));
        }
    }

    /// The declared result of a function held by the declaration at `position`.
    fn record_value_return(&mut self, position: usize, value: Option<&Shape>) {
        let Some((start, _, _, _)) = value.and_then(callback) else {
            return;
        };
        // An outer function follows its nested ones closely: stop before its own start.
        let return_type = self
            .arrow_params
            .iter()
            .rev()
            .take_while(|function| function.start >= start)
            .find(|function| function.start == start)
            .and_then(|function| function.return_type);
        self.record_return(position, return_type);
    }

    /// Formal parameters between `(` and `)`. Records locals and typed
    /// parameter bindings; the caller decides constructor fields.
    fn parse_params(&mut self) -> SkimResult<Vec<ParamInfo>> {
        let saved = std::mem::replace(&mut self.in_brackets, true);
        let result = self.parse_params_inner();
        self.in_brackets = saved;
        result
    }

    /// Parameters of a function type or a call signature name nothing outside the type.
    fn type_level<T>(&mut self, parse: impl FnOnce(&mut Self) -> SkimResult<T>) -> SkimResult<T> {
        let recorded = (
            self.locals.len(),
            self.bindings.len(),
            self.parts.len(),
            self.callback_candidates.len(),
        );
        let parsed = parse(self)?;
        self.locals.truncate(recorded.0);
        self.bindings.truncate(recorded.1);
        self.parts.truncate(recorded.2);
        self.callback_candidates.truncate(recorded.3);
        Ok(parsed)
    }

    fn parse_params_inner(&mut self) -> SkimResult<Vec<ParamInfo>> {
        let mut infos = Vec::new();
        while !self.at_punct(b')') {
            infos.push(self.parse_param()?);
            if !self.eat_punct(b',') && !self.at_punct(b')') {
                return Err(());
            }
        }
        Ok(infos)
    }

    fn parse_param(&mut self) -> SkimResult<ParamInfo> {
        let start = self.peek_code().ok_or(())?.start as usize;
        while self.eat_punct(b'@') {
            self.nested(|skim| skim.parse_postfix(true, None))?;
        }
        let mut is_field = false;
        while let Some("public" | "private" | "protected" | "readonly" | "override") =
            self.peek_word()
            && self.peek2_is_word()
        {
            is_field = true;
            self.next_code()?;
        }
        // `this` parameters are TypeScript syntax; in JavaScript the word is never
        // a binding identifier and the grammar reports an error.
        let this = self.is_ts && self.eat_word("this");
        let rest = !this && self.eat_ellipsis();
        let pattern = if this {
            PatternOut::default()
        } else {
            self.parse_pattern()?
        };
        let optional = self.is_ts && self.eat_punct(b'?');
        let type_info = if self.eat_punct(b':') {
            Some(self.parse_type()?)
        } else {
            None
        };
        if self.eat_punct(b'=') {
            self.nested(Self::parse_assignment_expr)?;
        }
        self.record_pattern_locals(&pattern, !rest, None, None);
        if !rest && !pattern.members.is_empty() && type_info.is_some() {
            let vis = Vis::Ancestor(self.last_end, self.current_frame());
            self.record_parts(&pattern, type_info.as_ref(), None, vis, None);
        }
        let name = pattern.name.filter(|_| !rest);
        if let Some(name) = name {
            // Untyped parameters are candidates for the callback rule of `finish_call`:
            // the encoded callee type is written there, every other one is dropped.
            let untyped = type_info.is_none();
            let binding = RawBind {
                name: self.text(&name).to_owned(),
                type_name: None,
                type_info: type_info.clone(),
                call: false,
                try_result: false,
                declared: type_info.is_some(),
                reassignment: false,
                position: start,
                line: self.line_at(start),
                vis: Some(Vis::Ancestor(self.last_end, self.current_frame())),
                vis_local: false,
                vis_function_scoped: false,
                owner: self.owner_key(),
                conditional: self.cond_depth > 0,
                in_loop: self.loop_depth > 0,
            };
            if untyped {
                self.callback_candidates.push(binding);
            } else {
                self.bindings.push(binding);
            }
        }
        let simple_untyped = name.is_some() && type_info.is_none();
        let complex = this || rest || pattern.name.is_none();
        Ok(ParamInfo {
            name: name.filter(|_| !optional),
            type_info,
            is_field,
            start,
            simple_untyped,
            complex,
        })
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            pos: self.pos,
            arrow_params: self.arrow_params.len(),
            callback_candidates: self.callback_candidates.len(),
            last_assertion: self.last_assertion.clone(),
            last_end: self.last_end,
            last_end_line: self.last_end_line,
            defs: self.defs.len(),
            refs: self.refs.len(),
            names: self.names.len(),
            bindings: self.bindings.len(),
            fields: self.fields.len(),
            imports: self.imports.len(),
            dynamic_names: self.dynamic_names.len(),
            envs: self.envs.len(),
            locals: self.locals.len(),
            parts: self.parts.len(),
            returns: self.returns.len(),
            frames: self.frames.len(),
            frame_stack: self.frame_stack.len(),
            owners: self.owners.len(),
            owner_saved: self.owner_saved.len(),
            owner_counter: self.owner_counter,
            cond_depth: self.cond_depth,
            loop_depth: self.loop_depth,
            has_module_syntax: self.has_module_syntax,
            has_complex_export: self.has_complex_export,
            in_for_init: self.in_for_init,
            nest_depth: self.nest_depth,
            in_stmt_expr: self.in_stmt_expr,
            wrappers: self.wrappers.clone(),
            in_brackets: self.in_brackets,
            inner_comments: self.inner_comments.len(),
            doc_kills: self.doc_kills.len(),
            decorators: self.decorators.len(),
            opaque: self.opaque.len(),
            suites: self.suites.len(),
            named_functions: self.named_functions.len(),
            hook_calls: self.hook_calls.len(),
            iface_members: self.iface_members.len(),
        }
    }

    fn restore(&mut self, snap: Snapshot) {
        self.pos = snap.pos;
        self.last_end = snap.last_end;
        self.last_end_line = snap.last_end_line;
        self.defs.truncate(snap.defs);
        self.refs.truncate(snap.refs);
        self.names.truncate(snap.names);
        self.bindings.truncate(snap.bindings);
        self.arrow_params.truncate(snap.arrow_params);
        self.callback_candidates.truncate(snap.callback_candidates);
        self.last_assertion = snap.last_assertion;
        self.fields.truncate(snap.fields);
        self.imports.truncate(snap.imports);
        self.dynamic_names.truncate(snap.dynamic_names);
        self.envs.truncate(snap.envs);
        self.locals.truncate(snap.locals);
        self.parts.truncate(snap.parts);
        self.returns.truncate(snap.returns);
        self.frames.truncate(snap.frames);
        self.frame_stack.truncate(snap.frame_stack);
        self.owners.truncate(snap.owners);
        self.owner_saved.truncate(snap.owner_saved);
        self.owner_counter = snap.owner_counter;
        self.cond_depth = snap.cond_depth;
        self.loop_depth = snap.loop_depth;
        self.has_module_syntax = snap.has_module_syntax;
        self.has_complex_export = snap.has_complex_export;
        self.in_for_init = snap.in_for_init;
        self.nest_depth = snap.nest_depth;
        self.in_stmt_expr = snap.in_stmt_expr;
        self.wrappers = snap.wrappers;
        self.in_brackets = snap.in_brackets;
        self.inner_comments.truncate(snap.inner_comments);
        self.doc_kills.truncate(snap.doc_kills);
        self.decorators.truncate(snap.decorators);
        self.opaque.truncate(snap.opaque);
        self.suites.truncate(snap.suites);
        self.named_functions.truncate(snap.named_functions);
        self.hook_calls.truncate(snap.hook_calls);
        self.iface_members.truncate(snap.iface_members);
    }

    fn emit_type_ref(
        &mut self,
        name: &str,
        qualifier: Option<(usize, usize)>,
        byte: usize,
    ) -> SkimResult<()> {
        self.emit_ref(RefKind::Type, name, qualifier, byte, NO_ARITY)
    }

    fn parse_type(&mut self) -> SkimResult<TypeInfo> {
        self.deeper(|skim| skim.parse_type_inside())
    }

    fn parse_type_inside(&mut self) -> SkimResult<TypeInfo> {
        self.bump()?;
        if !self.is_ts {
            return Err(());
        }
        let start = self.peek_code().ok_or(())?.start as usize;
        let info = self.parse_type_union()?;
        if !self.at_word("extends") {
            return Ok(info);
        }
        if self.newline_before_next() && (self.peek_punct2(b'?') || self.peek_punct2(b':')) {
            // `extends?: Row` on the next line is a member.
            super::beyond_grammar();
            return Ok(info);
        }
        if self.newline_before_next() {
            return Err(());
        }
        self.next_code()?;
        self.parse_type_union()?;
        self.expect_punct(b'?')?;
        self.parse_type()?;
        self.expect_punct(b':')?;
        self.parse_type()?;
        Ok(self.plain_type(start))
    }

    /// `|` or `&` as a type operator, not the first byte of `||`, `|=`, `&&` or `&=`.
    fn at_type_operator(&self, byte: u8) -> bool {
        self.at_punct(byte) && !self.op_at(&[byte, byte]) && !self.op_at(&[byte, b'='])
    }

    fn parse_type_union(&mut self) -> SkimResult<TypeInfo> {
        self.parse_combined_type(b'|', Self::parse_type_intersection)
    }

    /// Operands joined by `separator`.
    fn parse_combined_type(
        &mut self,
        separator: u8,
        operand: fn(&mut Self) -> SkimResult<TypeInfo>,
    ) -> SkimResult<TypeInfo> {
        let start = self.peek_code().ok_or(())?.start as usize;
        let leading = self.at_type_operator(separator);
        if leading {
            self.next_code()?;
        }
        let first = operand(self)?;
        if !leading && !self.at_type_operator(separator) {
            return Ok(first);
        }
        while self.at_type_operator(separator) {
            self.next_code()?;
            operand(self)?;
        }
        Ok(self.plain_type(start))
    }

    fn parse_type_intersection(&mut self) -> SkimResult<TypeInfo> {
        self.parse_combined_type(b'&', Self::parse_type_postfix)
    }

    fn parse_type_postfix(&mut self) -> SkimResult<TypeInfo> {
        self.bump()?;
        let start = self.peek_code().ok_or(())?.start as usize;
        match self.peek_word() {
            Some("keyof") => {
                self.next_code()?;
                self.parse_type_postfix()?;
                return Ok(self.plain_type(start));
            }
            Some("readonly") => {
                self.next_code()?;
                self.parse_type_postfix()?;
                return Ok(self.plain_type(start));
            }
            _ => {}
        }
        let mut info = self.parse_type_primary()?;
        while self.at_punct(b'[') && !self.newline_before_next() {
            self.next_code()?;
            if self.eat_punct(b']') {
                info = self.plain_type(start);
            } else {
                self.parse_type()?;
                self.expect_punct(b']')?;
                info = self.plain_type(start);
            }
        }
        Ok(info)
    }

    fn plain_type(&self, start: usize) -> TypeInfo {
        TypeInfo {
            start,
            end: self.last_end,
            single_ident: None,
            predefined: false,
            function: false,
        }
    }

    fn parse_type_primary(&mut self) -> SkimResult<TypeInfo> {
        let token = *self.peek_code().ok_or(())?;
        let start = token.start as usize;
        match token.kind {
            Tok::Word => match self.text(&token) {
                "typeof" => {
                    self.next_code()?;
                    self.parse_type_query()?;
                    Ok(self.plain_type(start))
                }
                "infer" => {
                    self.next_code()?;
                    let name = self.next_name()?;
                    self.emit_type_ref(self.text(&name), None, name.start as usize)?;
                    // `infer U extends X`: the grammar takes all that can follow for the bound,
                    // and leaves the `?` to the conditional around it.
                    if self.at_word("extends") {
                        if self.newline_before_next() {
                            return Err(());
                        }
                        self.next_code()?;
                        self.parse_type()?;
                    }
                    Ok(self.plain_type(start))
                }
                "new" | "abstract" => {
                    if self.eat_word("abstract") && !self.at_word("new") {
                        return Err(());
                    }
                    self.next_code()?;
                    self.parse_function_type()?;
                    // The grammar ends a constructor type before a following operator.
                    if self.at_type_operator(b'|')
                        || self.at_type_operator(b'&')
                        || self.at_punct(b'[')
                    {
                        return Err(());
                    }
                    Ok(self.plain_type(start))
                }
                "import" => {
                    self.next_code()?;
                    self.parse_import_type()?;
                    Ok(self.plain_type(start))
                }
                // One grammar leaf for two words.
                "unique" if !self.peek2_word("symbol") => Err(()),
                "unique" => {
                    self.opaque.push(start);
                    self.next_code()?;
                    self.next_code()?;
                    Ok(TypeInfo {
                        predefined: true,
                        ..self.plain_type(start)
                    })
                }
                "this" | "undefined" | "true" | "false" | "null" => {
                    self.next_code()?;
                    Ok(self.plain_type(start))
                }
                word if is_predefined_word(word) => {
                    self.next_code()?;
                    Ok(TypeInfo {
                        predefined: true,
                        ..self.plain_type(start)
                    })
                }
                _ => self.parse_named_type(),
            },
            Tok::Punct => match self.src.as_bytes()[start] {
                b'(' => {
                    // `(import("x").Y | Z)` reads as a call for the grammar.
                    if self.peek2_word("import") {
                        return Err(());
                    }
                    // The arrow after a parenthesized return type belongs to its function.
                    if self.after_parenthesis() == AfterParenthesis::Arrow {
                        let snap = self.snapshot();
                        if self.parse_function_type().is_ok() {
                            return Ok(TypeInfo {
                                function: true,
                                ..self.plain_type(start)
                            });
                        }
                        self.restore(snap);
                    }
                    self.next_code()?;
                    self.parse_type()?;
                    self.expect_punct(b')')?;
                    Ok(TypeInfo {
                        ..self.plain_type(start)
                    })
                }
                b'<' => {
                    self.parse_function_type()?;
                    Ok(TypeInfo {
                        function: true,
                        ..self.plain_type(start)
                    })
                }
                b'[' => {
                    self.parse_tuple_type()?;
                    Ok(TypeInfo {
                        ..self.plain_type(start)
                    })
                }
                b'{' => {
                    self.next_code()?;
                    self.parse_type_members(false)?;
                    Ok(self.plain_type(start))
                }
                b'-' if self.peek_code2().is_some_and(|t| t.kind == Tok::Number) => {
                    self.next_code()?;
                    self.next_code()?;
                    Ok(self.plain_type(start))
                }
                _ => Err(()),
            },
            Tok::Str | Tok::Rune | Tok::Number => {
                self.next_code()?;
                Ok(self.plain_type(start))
            }
            Tok::RawStr => {
                self.opaque.push(start);
                self.parse_template(&mut |skim| skim.parse_type().map(|_| ()))?;
                Ok(self.plain_type(start))
            }
            _ => Err(()),
        }
    }

    /// `<T>(params) => Type` after an optional `new`.
    fn parse_function_type(&mut self) -> SkimResult<()> {
        if self.at_punct(b'<') {
            self.parse_type_params()?;
        }
        self.expect_punct(b'(')?;
        self.type_level(Self::parse_params)?;
        self.expect_punct(b')')?;
        if !self.eat_arrow_op() {
            return Err(());
        }
        self.parse_return_type()?;
        Ok(())
    }

    /// Return annotation after its `:` or `=>`; predicates carry no return type fact.
    fn parse_return_type(&mut self) -> SkimResult<Option<(usize, usize)>> {
        // The engine reads the comment as the type's text.
        if self.tokens.get(self.pos).is_some_and(Self::is_comment) {
            return Err(());
        }
        let next_is_word = self.peek_code2().is_some_and(|t| t.kind == Tok::Word);
        if self.at_word("asserts") && next_is_word && !self.peek2_word("extends") {
            self.next_code()?;
            self.next_code()?;
            if self.eat_word("is") {
                self.parse_type()?;
            }
            return Ok(None);
        }
        // `void` is no parameter: `is` on the next line is a member.
        if self
            .peek_word()
            .is_some_and(|word| !is_predefined_word(word))
            && self.peek2_word("is")
        {
            if self.newline_after_next() {
                return Err(());
            }
            self.next_code()?;
            self.next_code()?;
            self.parse_type()?;
            return Ok(None);
        }
        let start = self.peek_code().ok_or(())?.start as usize;
        let info = self.parse_type()?;
        self.returned = if info.function {
            Some(ReturnedType::Function(start, self.last_end))
        } else {
            info.single_ident.map(|_| ReturnedType::Named(start))
        };
        Ok(Some((start, self.last_end)))
    }

    /// Callee chain of a function returned where the current function declares its result.
    fn returned_chain(&self, returned: ReturnedType) -> Option<String> {
        match returned {
            ReturnedType::Function(from, to) => Some(typescript::typed_chain(self.slice(from, to))),
            ReturnedType::Named(from) => self.token_at(from).map(|name| {
                format!(
                    "{}#return,{}",
                    facts::CHAIN_QUALIFIER_PREFIX,
                    self.text(name)
                )
            }),
        }
    }

    /// `import("mod").Name`: loads the module for its types, in member syntax without type names.
    /// Type arguments do not parse.
    fn parse_import_type(&mut self) -> SkimResult<()> {
        let line = self.end_line_of(self.last_end);
        self.expect_punct(b'(')?;
        let module = self.next_code()?;
        if !matches!(module.kind, Tok::Str | Tok::Rune) {
            return Err(());
        }
        let spec = self.unquoted(&module)?;
        self.imports.push(Import {
            spec: spec.into(),
            alias: None,
            names: Vec::new(),
            line,
            reexport: false,
            type_only: false,
        });
        self.expect_punct(b')')?;
        while self.eat_punct(b'.') {
            self.next_name()?;
        }
        if self.at_punct(b'<') {
            return Err(());
        }
        if self.at_punct(b'[') {
            // `import("types").Statement[]`
            super::beyond_grammar();
        }
        Ok(())
    }

    /// The operand of `typeof` in a type: value names, which are no type references.
    fn parse_type_query(&mut self) -> SkimResult<()> {
        if self.eat_word("import") {
            return self.parse_import_type();
        }
        let head = self.next_code()?;
        // `typeof process.env.X` also matches the environment pattern.
        let other = self
            .cursor()
            .and_then(|dot| Some((dot, self.code_after(dot)?)))
            .is_some_and(|(dot, name)| {
                self.punct_at(dot, b'.') && self.text(&self.tokens[name]) != "env"
            });
        if self.text(&head) == "process" && other {
            super::beyond_grammar();
        }
        let environment = self.text(&head) == "process"
            && !other
            && !self
                .cursor()
                .and_then(|dot| Some((dot, self.code_after(dot)?)))
                .is_some_and(|(dot, name)| {
                    let next = self.code_after(name);
                    self.punct_at(dot, b'.')
                        && self.text(&self.tokens[name]) == "env"
                        && next.is_some_and(|next| {
                            !b".[?!".iter().any(|&sign| self.punct_at(next, sign))
                        })
                });
        if head.kind != Tok::Word
            || environment
            || self.text(&head) != "this" && is_reserved_word(self.text(&head))
        {
            return Err(());
        }
        if self.text(&head) != "this" {
            self.record_name(&head);
        }
        loop {
            if self.op_at(b"?.") {
                return Err(());
            }
            if !self.eat_punct(b'.') {
                break;
            }
            self.next_property()?;
        }
        if self.at_punct(b'<') && !self.newline_before_next() {
            self.parse_type_arguments()?;
        }
        if self.at_punct(b'(') && !self.newline_before_next() {
            return Err(());
        }
        Ok(())
    }

    fn parse_tuple_type(&mut self) -> SkimResult<()> {
        self.expect_punct(b'[')?;
        loop {
            if self.eat_punct(b']') {
                return Ok(());
            }
            self.eat_ellipsis();
            let labeled = self.peek_word().is_some()
                && (self.peek_punct2(b':') || self.peek_punct2(b'?') && self.peek_punct3(b':'));
            if labeled {
                self.next_code()?;
                self.eat_punct(b'?');
                self.expect_punct(b':')?;
            }
            self.parse_type()?;
            self.eat_punct(b'?');
            if !self.eat_punct(b',') && !self.at_punct(b']') {
                return Err(());
            }
        }
    }

    /// An identifier that no keyword claims.
    fn next_name(&mut self) -> SkimResult<Token> {
        let token = self.next_code()?;
        if token.kind != Tok::Word || is_reserved_word(self.text(&token)) {
            return Err(());
        }
        Ok(token)
    }

    /// Property name after a dot; keywords are allowed. Returns (byte, private, name token).
    fn next_property(&mut self) -> SkimResult<(usize, bool, Token)> {
        let first = self.next_code()?;
        let byte = first.start as usize;
        let private = first.kind == Tok::Punct && self.src.as_bytes()[byte] == b'#';
        let name = if private { self.next_code()? } else { first };
        if name.kind != Tok::Word || private && name.start != first.end {
            return Err(());
        }
        Ok((byte, private, name))
    }

    fn parse_named_type(&mut self) -> SkimResult<TypeInfo> {
        let first = self.next_name()?;
        let start = first.start as usize;
        let mut last = first;
        let mut module_end = None;
        let mut dots = 0usize;
        while self.at_punct(b'.') {
            module_end = Some(self.last_end);
            dots += 1;
            self.next_code()?;
            last = self.next_code()?;
            if last.kind != Tok::Word {
                return Err(());
            }
        }
        self.emit_type_ref(
            self.text(&last),
            module_end.map(|end| (start, end)),
            last.start as usize,
        )?;
        self.long_paths += usize::from(dots > 1);
        let path_end = self.last_end;
        let single = module_end.is_none().then(|| self.text(&first));
        if !self.at_punct(b'<') || self.op_at(b"<<") || self.op_at(b"<=") {
            let path: String = self
                .slice(start, path_end)
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            if path.contains('/') {
                return Err(());
            }
            return Ok(TypeInfo {
                single_ident: single.map(str::to_owned),
                ..self.plain_type(start)
            });
        }
        self.parse_type_arguments()?;
        Ok(TypeInfo {
            single_ident: single.map(str::to_owned),
            ..self.plain_type(start)
        })
    }

    /// Consecutive punct tokens at adjacent bytes spelling `pat`.
    fn op_at(&self, pat: &[u8]) -> bool {
        let indices = self.peek_indices();
        let mut prev_end: Option<usize> = None;
        for (slot, &byte) in pat.iter().enumerate() {
            let index = indices[slot];
            if index == 0 {
                return false;
            }
            let token = &self.tokens[index - 1];
            if token.kind != Tok::Punct || self.src.as_bytes()[token.start as usize] != byte {
                return false;
            }
            if let Some(prev) = prev_end
                && token.start as usize != prev
            {
                return false;
            }
            prev_end = Some(token.end as usize);
        }
        true
    }

    fn eat_op(&mut self, count: usize) -> bool {
        for _ in 0..count {
            if self.next_code().is_err() {
                return false;
            }
        }
        true
    }

    fn eat_arrow_op(&mut self) -> bool {
        if self.op_at(b"=>") {
            self.eat_op(2)
        } else {
            false
        }
    }

    fn parse_type_params(&mut self) -> SkimResult<smallvec::SmallVec<[&'a str; 4]>> {
        let mut names = smallvec::SmallVec::new();
        if !self.is_ts {
            return Err(());
        }
        self.expect_punct(b'<')?;
        loop {
            // `<const T>`, `<in out T>`, but `<out>` and `<out extends Row>` are names.
            while matches!(self.peek_word(), Some("const" | "in" | "out"))
                && self.peek_code2().is_some_and(|t| t.kind == Tok::Word)
                && !self.peek2_word("extends")
            {
                self.next_code()?;
            }
            let name = self.next_name()?;
            names.push(self.text(&name));
            self.emit_type_ref(self.text(&name), None, name.start as usize)?;
            if self.eat_word("extends") {
                self.parse_type()?;
            }
            if self.eat_punct(b'=') {
                self.parse_type()?;
            }
            let more = self.eat_punct(b',');
            if self.eat_punct(b'>') {
                return Ok(names);
            }
            if !more {
                return Err(());
            }
        }
    }

    fn parse_type_arguments(&mut self) -> SkimResult<Vec<TypeInfo>> {
        if !self.is_ts {
            return Err(());
        }
        self.expect_punct(b'<')?;
        let mut arguments = Vec::new();
        loop {
            arguments.push(self.parse_type()?);
            let more = self.eat_punct(b',');
            if self.eat_punct(b'>') {
                return Ok(arguments);
            }
            if !more {
                return Err(());
            }
        }
    }

    /// Final typed-binding text: a container with what it holds, else `declared_type`, else the
    /// composite union/intersection identity.
    fn resolved_binding_type(&self, info: &TypeInfo) -> String {
        if let Some(container) = typescript_text::kept_type(self.slice(info.start, info.end)) {
            return container;
        }
        engine::declared_type(self.path, self.slice(info.start, info.end))
            .or_else(|| composite_identity(self.slice(info.start, info.end)))
            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
    }

    /// The function of a call that ends at `end`, in TypeScript with telling arguments.
    fn called(&self, callee: &str, end: usize) -> String {
        match self.written.get(end..).filter(|_| self.is_ts) {
            Some(rest) => typescript_text::called_with(callee, rest),
            None => typescript_text::called(callee),
        }
    }

    /// Type of `new Store()`, a standard container with its type arguments.
    fn constructed_type(&self, start: usize, end: usize) -> String {
        typescript_text::constructed_type(&self.written[start..], end - start, self.is_ts)
            .unwrap_or_else(|| engine::type_name(self.slice(start, end)))
    }

    /// Field type text: the TS identity form (union/intersection prefixes)
    /// on TS paths, `declared_type` elsewhere.
    fn field_type_text(&self, info: &TypeInfo, optional: bool) -> String {
        let text = self.slice(info.start, info.end);
        if self.is_ts {
            typescript::field_type(text, optional)
        } else {
            engine::declared_type(self.path, text).unwrap_or_default()
        }
    }

    fn parse_sequence(&mut self) -> SkimResult<Shape> {
        self.bump()?;
        let first = self.parse_assignment_expr()?;
        if !self.at_punct(b',') {
            return Ok(first);
        }
        while self.eat_punct(b',') {
            self.nested(Self::parse_assignment_expr)?;
        }
        Ok(Shape::Other)
    }

    /// The expression parsed last is the whole expression of a direct statement: an operand of a
    /// comma sequence is no child of the statement.
    fn whole_statement(&self) -> bool {
        self.in_stmt_expr && self.nest_depth == 0 && !self.at_punct(b',')
    }

    fn parse_assignment_expr(&mut self) -> SkimResult<Shape> {
        self.deeper(|skim| skim.parse_assignment_expr_inside())
    }

    fn parse_assignment_expr_inside(&mut self) -> SkimResult<Shape> {
        self.bump()?;
        if let Some(shape) = self.try_parse_arrow()? {
            return Ok(shape);
        }
        if self.at_word("yield") {
            return self.parse_yield();
        }
        if (self.at_punct(b'{') || self.at_punct(b'[')) && self.assignment_after_bracket() {
            let pattern = self.parse_pattern_inner(0, true);
            let pattern = pattern?;
            self.expect_punct(b'=')?;
            self.record_pattern_locals(&pattern, false, None, None);
            let value = self.nested(Self::parse_assignment_expr)?;
            self.emit_value(&value)?;
            return Ok(Shape::Other);
        }
        let lhs = self.parse_conditional()?;
        let (operator, length) = self.operator();
        if !matches!(operator, Operator::Assign | Operator::Compound) {
            return Ok(lhs);
        }
        if !matches!(
            lhs,
            Shape::Ident { .. }
                | Shape::Member { .. }
                | Shape::EnvSubscript { .. }
                | Shape::Target
                | Shape::Parenthesized(_)
        ) {
            return Err(());
        }
        self.eat_op(length);
        let exported = (operator == Operator::Assign && self.at_word("class"))
            .then(|| self.exported_name(&lhs))
            .flatten();
        self.named_class = exported.is_some();
        let class = self.cursor();
        let rhs = self.nested(Self::parse_assignment_expr)?;
        if let (Some(name), Some(class)) = (exported, class) {
            self.record_exported_class(&lhs, name, class, &rhs)?;
        }
        self.record_assignment(&lhs, &rhs, operator == Operator::Compound)?;
        Ok(Shape::Other)
    }

    /// `exports` or `Row` where a statement of the file assigns `module.exports`, `exports.Row` or
    /// `module.exports.Row`.
    fn exported_name(&self, target: &Shape) -> Option<(String, usize)> {
        let Shape::Member {
            name,
            name_byte,
            qualifier,
            ..
        } = target
        else {
            return None;
        };
        let object = self.slice(qualifier.0, qualifier.1);
        let exports = object == "exports" || object == "module.exports";
        (!self.is_ts
            && self.at_program()
            && self.in_stmt_expr
            && self.nest_depth == 0
            && (exports || object == "module" && name == "exports"))
            .then(|| (name.clone(), *name_byte))
    }

    /// `module.exports = class Row {}` and `exports.Row = class {}` declare a class of the file.
    fn record_exported_class(
        &mut self,
        target: &Shape,
        (name, name_byte): (String, usize),
        class: usize,
        value: &Shape,
    ) -> SkimResult<()> {
        let (Shape::Class { body_start }, Shape::Member { start, .. }) = (value, target) else {
            return Err(());
        };
        if !self.whole_statement() {
            return Err(());
        }
        let first = self.tokens[class].start as usize;
        let whole = name == "exports" && self.slice(*start, first).starts_with("module");
        // The name of the class itself, which `module.exports` does not hide.
        let own = self
            .code_after(class)
            .filter(|&own| whole && self.tokens[own].kind == Tok::Word)
            .filter(|&own| !is_heritage(self.text(&self.tokens[own])));
        let (name, name_byte) = own.map_or((name, name_byte), |own| {
            let token = &self.tokens[own];
            (self.text(token).to_owned(), token.start as usize)
        });
        let from = if whole { first } else { *start };
        self.defs.push(RawDef {
            body_start: Some(*body_start),
            module_exports_fn: whole,
            ..self.raw_def(
                SymKind::Class,
                &name,
                (from, self.last_end),
                name_byte,
                if whole {
                    "class"
                } else {
                    "assignment_expression"
                },
            )
        });
        Ok(())
    }

    /// Errors end the file or are undone by `restore`, so state needs no unwinding.
    fn nested<T>(&mut self, parse: fn(&mut Self) -> SkimResult<T>) -> SkimResult<T> {
        self.nest_depth += 1;
        let result = parse(self)?;
        self.nest_depth -= 1;
        Ok(result)
    }

    /// `parse` with automatic semicolons off: directly inside brackets.
    fn bracketed<T>(&mut self, parse: fn(&mut Self) -> SkimResult<T>) -> SkimResult<T> {
        let saved = std::mem::replace(&mut self.in_brackets, true);
        let result = self.nested(parse)?;
        self.in_brackets = saved;
        Ok(result)
    }

    /// Raw token index of the next code token.
    fn cursor(&self) -> Option<usize> {
        self.peek_indices()[0].checked_sub(1)
    }

    fn code_after(&self, index: usize) -> Option<usize> {
        (index + 1..self.tokens.len()).find(|&next| !Self::is_comment(&self.tokens[next]))
    }

    fn punct_at(&self, index: usize, byte: u8) -> bool {
        self.tokens.get(index).is_some_and(|token| {
            token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte
        })
    }

    /// The bracket at the cursor closes before a plain `=`: a destructuring target.
    fn assignment_after_bracket(&self) -> bool {
        self.cursor()
            .and_then(|open| self.code_after(self.pairs[open] as usize))
            .is_some_and(|next| {
                self.punct_at(next, b'=')
                    && !(self.tokens.get(next + 1).is_some_and(|after| {
                        after.start == self.tokens[next].end
                            && (self.punct_at(next + 1, b'=') || self.punct_at(next + 1, b'>'))
                    }))
            })
    }

    /// What follows the parenthesis at the cursor decides between parameters and an expression.
    fn after_parenthesis(&self) -> AfterParenthesis {
        let next = self
            .cursor()
            .and_then(|open| self.code_after(self.pairs[open] as usize));
        match next {
            Some(next) if self.punct_at(next, b':') => AfterParenthesis::Colon,
            Some(next)
                if self.punct_at(next, b'=')
                    && self.punct_at(next + 1, b'>')
                    && self.tokens[next].end == self.tokens[next + 1].start =>
            {
                AfterParenthesis::Arrow
            }
            _ => AfterParenthesis::Other,
        }
    }

    /// Operator class and length of the adjacent punctuation at the cursor.
    fn operator(&self) -> (Operator, usize) {
        let Some(first) = self.cursor() else {
            return (Operator::Other, 0);
        };
        // Most expressions end here, at a separator or a closing bracket.
        let token = &self.tokens[first];
        if token.kind != Tok::Punct
            || matches!(
                self.src.as_bytes()[token.start as usize],
                b')' | b',' | b';' | b']' | b'}' | b':' | b'.' | b'(' | b'[' | b'{'
            )
        {
            return (Operator::Other, 0);
        }
        let mut run = [0u8; 4];
        let mut length = 0;
        while length < run.len()
            && let Some(token) = self.tokens.get(first + length)
            && token.kind == Tok::Punct
            && (length == 0 || token.start == self.tokens[first + length - 1].end)
        {
            run[length] = self.src.as_bytes()[token.start as usize];
            length += 1;
        }
        OPERATORS
            .iter()
            .find(|(operator, _)| operator[0] == run[0] && run[..length].starts_with(operator))
            .map_or((Operator::Other, 0), |(operator, class)| {
                (*class, operator.len())
            })
    }

    fn parse_yield(&mut self) -> SkimResult<Shape> {
        self.next_code()?;
        let delegate = self.eat_punct(b'*');
        let closed = self.peek_code().is_none_or(|token| {
            token.kind == Tok::Punct
                && matches!(
                    self.src.as_bytes()[token.start as usize],
                    b')' | b']' | b'}' | b',' | b';' | b':'
                )
        });
        if !closed && (delegate || !self.newline_before_next()) {
            self.nested(Self::parse_assignment_expr)?;
        }
        Ok(Shape::Other)
    }

    fn record_assignment(&mut self, lhs: &Shape, rhs: &Shape, compound: bool) -> SkimResult<()> {
        if let Shape::Member {
            name,
            object_ident: Some((_, owner)),
            ..
        } = lhs
            && let Shape::Ident { name: value, .. } = rhs
            && !compound
            && !name.starts_with('#')
            && self.at_program()
            && self.whole_statement()
        {
            self.member_values.assign(owner, name, value);
        }
        if let Shape::Member { env: Some(env), .. } | Shape::EnvSubscript { env } = lhs {
            let mark = if compound { None } else { self.setup_mark() };
            let access = &mut self.envs[*env];
            access.read = compound;
            access.write = true;
            access.mark = mark;
        }
        // The queries read `=` only; augmented assignments have their own node kind.
        if compound {
            return Ok(());
        }
        self.emit_value(rhs)?;
        match lhs {
            Shape::Ident { start, name, .. } => {
                let written = match rhs {
                    Shape::New {
                        ctor_start,
                        ctor_end,
                        ..
                    } => Some((Some(self.constructed_type(*ctor_start, *ctor_end)), false)),
                    Shape::Call {
                        func_start,
                        func_end,
                        ..
                    } => {
                        let callee = self.slice(*func_start, *func_end);
                        (callee != "require").then(|| (Some(self.called(callee, *func_end)), true))
                    }
                    Shape::Ident { .. } => Some((None, false)),
                    _ => None,
                };
                if let Some((type_name, call)) = written {
                    self.bindings.push(RawBind {
                        name: name.clone(),
                        declared: type_name.is_some() && !call,
                        type_name,
                        type_info: None,
                        call,
                        try_result: false,
                        reassignment: true,
                        position: *start,
                        line: self.line_at(*start),
                        vis: Some(Vis::Ancestor(self.last_end, self.current_frame())),
                        vis_local: false,
                        vis_function_scoped: false,
                        owner: self.owner_key(),
                        conditional: self.cond_depth > 0,
                        in_loop: self.loop_depth > 0,
                    });
                }
            }
            Shape::Member {
                start,
                name,
                qualifier,
                ..
            } => {
                self.record_js_assignment_def(lhs, rhs);
                if self.slice(qualifier.0, qualifier.1) == "this"
                    && !name.starts_with('#')
                    && let Shape::New {
                        ctor_start,
                        ctor_end,
                        ..
                    } = rhs
                {
                    self.fields.push(RawField {
                        name: Some(FieldName::Text(name.clone())),
                        position: *start,
                        type_name: self.constructed_type(*ctor_start, *ctor_end),
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `name: function` members of an object literal as methods.
    fn record_pairs(&mut self, methods: &[PairMethod]) {
        for method in methods.iter().filter(|method| method.pair) {
            let def = self.raw_def(
                SymKind::Method,
                &method.name,
                (method.start, method.end),
                method.start,
                "pair",
            );
            self.defs.push(def);
        }
    }

    /// The members of `Type.prototype = { .. }` are methods of `Type`.
    fn record_prototype(&mut self, owner: &str, methods: &[PairMethod]) {
        self.record_pairs(methods);
        for method in methods {
            let known = self.defs.iter_mut().rev();
            for def in known.take_while(|def| def.start >= methods[0].start) {
                if def.start == method.start && def.end == method.end {
                    def.owner = Some(engine::type_name(owner));
                }
            }
        }
    }

    /// JavaScript assignment definitions (`module.exports = function name`,
    /// `exports.f = ...`, `app.m = ...`, `Type.prototype.m = ...`); all
    /// require a plain assignment as a direct top-level statement.
    fn record_js_assignment_def(&mut self, lhs: &Shape, rhs: &Shape) {
        let Shape::Member {
            start: target,
            name,
            name_byte,
            qualifier,
            object_ident,
            ..
        } = lhs
        else {
            return;
        };
        if self.is_ts {
            return;
        }
        if let Shape::Object { pair_methods } = rhs {
            match object_ident {
                Some((_, object)) if object == "module" && name == "exports" => {
                    self.record_pairs(pair_methods);
                }
                Some((_, owner)) if name == "prototype" => {
                    self.record_prototype(owner, pair_methods);
                }
                _ => {}
            }
        }
        if !self.at_program() || !self.whole_statement() {
            return;
        }
        let Some((start, end, node_kind, body_start)) = callback(rhs) else {
            return;
        };
        // White space and comments inside the qualifier are no part of its names.
        let qualifier: String = self
            .token_index_at(qualifier.0)
            .map(|first| &self.tokens[first..])
            .unwrap_or_default()
            .iter()
            .take_while(|token| (token.start as usize) < qualifier.1)
            .filter(|token| !Self::is_comment(token))
            .map(|token| self.text(token))
            .collect();
        // `module.exports = function`: the generic member assignment defines `exports` of
        // `module`; a named function expression additionally defines the function itself.
        if let Some((_, object)) = object_ident
            && object == "module"
            && name == "exports"
        {
            self.defs.push(RawDef {
                owner: Some(engine::type_name("module")),
                value_body: body_start,
                ..self.raw_def(
                    SymKind::Method,
                    name,
                    (*target, end),
                    *name_byte,
                    "assignment_expression",
                )
            });
            if let Some(&(_, (from, to))) = self
                .named_functions
                .iter()
                .rev()
                .find(|(function, _)| *function == start)
            {
                self.defs.push(RawDef {
                    body_start,
                    module_exports_fn: true,
                    ..self.raw_def(
                        SymKind::Fn,
                        self.slice(from, to),
                        (start, end),
                        from,
                        node_kind,
                    )
                });
            }
            return;
        }
        let (kind, name, name_byte, owner) = if let Some((_, object)) = object_ident {
            if object == "exports" {
                (SymKind::Fn, name.clone(), *name_byte, None)
            } else {
                let owner = engine::type_name(object);
                (SymKind::Method, name.clone(), *name_byte, Some(owner))
            }
        } else if qualifier == "module.exports" {
            (SymKind::Fn, name.clone(), *name_byte, None)
        } else if let Some(owner) = qualifier.strip_suffix(".prototype") {
            let owner = engine::type_name(owner);
            (SymKind::Method, name.clone(), *name_byte, Some(owner))
        } else {
            return;
        };
        self.defs.push(RawDef {
            owner,
            value_body: body_start,
            ..self.raw_def(
                kind,
                &name,
                (*target, end),
                name_byte,
                "assignment_expression",
            )
        });
    }

    /// Callback frame of a direct env assignment statement, if any.
    fn setup_mark(&self) -> Option<usize> {
        if !self.whole_statement() {
            return None;
        }
        let block = *self.frame_stack.last()?;
        let block_frame = &self.frames[block];
        if block_frame.kind != FrameKind::StatementBlock {
            return None;
        }
        let callback = block_frame.parent?;
        let callback_frame = &self.frames[callback];
        if !matches!(
            callback_frame.kind,
            FrameKind::FunctionExpr | FrameKind::Arrow
        ) {
            return None;
        }
        Some(callback)
    }

    fn arrow_after_word(&self) -> bool {
        if !self.peek_punct2(b'=') || !self.peek_punct3(b'>') {
            return false;
        }
        match (self.peek_code2(), self.peek_code3()) {
            (Some(eq), Some(gt)) => eq.end == gt.start,
            _ => false,
        }
    }

    fn try_parse_arrow(&mut self) -> SkimResult<Option<Shape>> {
        let first = *self.peek_code().ok_or(())?;
        let start = first.start as usize;
        let is_async = self.at_word("async")
            && self.peek_code2().is_some_and(|next| {
                next.line == first.line
                    && match next.kind {
                        Tok::Word => !matches!(self.text(next), "function" | "as" | "satisfies"),
                        Tok::Punct => {
                            matches!(self.src.as_bytes()[next.start as usize], b'(' | b'<')
                        }
                        _ => false,
                    }
            });
        if first.kind == Tok::Word && !is_async {
            if !self.arrow_after_word() {
                return Ok(None);
            }
            let name = self.next_name()?;
            return self.parse_arrow_from(start, Some(name)).map(Some);
        }
        if !is_async && !self.at_punct(b'(') && !self.at_punct(b'<') {
            return Ok(None);
        }
        let snap = self.snapshot();
        if is_async {
            self.next_code()?;
        }
        if self.peek_word().is_some() && self.arrow_after_word() {
            let name = self.next_name()?;
            return self.parse_arrow_from(start, Some(name)).map(Some);
        }
        if self.at_punct(b'<') {
            if is_async || !self.is_ts || self.generic_arrow() {
                return self.parse_arrow_from(start, None).map(Some);
            }
            self.restore(snap);
            return Ok(None);
        }
        if self.at_punct(b'(') {
            match self.after_parenthesis() {
                AfterParenthesis::Arrow => return self.parse_arrow_from(start, None).map(Some),
                // `(params): Type => body`, or the consequence of a conditional expression.
                AfterParenthesis::Colon if self.arrow_with_return_type() => {
                    return self.parse_arrow_from(start, None).map(Some);
                }
                _ => {}
            }
        }
        self.restore(snap);
        Ok(None)
    }

    /// Probe `<T>(params) =>`; any other `<T>` in front of an expression asserts its type.
    fn generic_arrow(&mut self) -> bool {
        let snap = self.snapshot();
        let found = self.parse_type_params().is_ok()
            && self.at_punct(b'(')
            && match self.after_parenthesis() {
                AfterParenthesis::Arrow => true,
                AfterParenthesis::Colon => self.arrow_with_return_type(),
                _ => false,
            };
        self.restore(snap);
        found
    }

    /// Probe `(params): Type =>` without keeping its facts.
    fn arrow_with_return_type(&mut self) -> bool {
        let snap = self.snapshot();
        let found = self.next_code().is_ok()
            && self.parse_params().is_ok()
            && self.eat_punct(b')')
            && self.eat_punct(b':')
            && self.parse_return_type().is_ok()
            && self.op_at(b"=>");
        self.restore(snap);
        found
    }

    /// Arrow function from its type parameters or parameters on, after `async`.
    fn parse_arrow_from(&mut self, start: usize, parameter: Option<Token>) -> SkimResult<Shape> {
        self.push_owner();
        let frame = self.push_frame(FrameKind::Arrow, start);
        if let Some(name) = parameter {
            self.record_name_local(name);
            let byte = name.start as usize;
            // Same candidate as `parse_param` pushes for parenthesized parameters.
            self.callback_candidates.push(RawBind {
                name: self.text(&name).to_owned(),
                type_name: None,
                type_info: None,
                call: false,
                try_result: false,
                declared: false,
                reassignment: false,
                position: byte,
                line: self.line_at(byte),
                vis: Some(Vis::Ancestor(self.last_end, self.current_frame())),
                vis_local: false,
                vis_function_scoped: false,
                owner: self.owner_key(),
                conditional: self.cond_depth > 0,
                in_loop: self.loop_depth > 0,
            });
            self.arrow_params.push(ArrowParams {
                start,
                complex: false,
                slots: vec![(byte, true)],
                return_type: None,
            });
        } else {
            if self.at_punct(b'<') {
                self.parse_type_params()?;
            }
            self.expect_punct(b'(')?;
            let params = self.parse_params()?;
            self.expect_punct(b')')?;
            self.returned = None;
            let return_type = if self.eat_punct(b':') {
                self.parse_return_type()?
            } else {
                None
            };
            self.frames[frame].returned = self.returned.take();
            let complex = params.iter().any(|param| param.complex);
            let slots = params
                .iter()
                .map(|param| (param.start, param.simple_untyped))
                .collect();
            self.arrow_params.push(ArrowParams {
                start,
                complex,
                slots,
                return_type,
            });
        }
        if !self.eat_arrow_op() {
            return Err(());
        }
        let body_start = self.peek_code().ok_or(())?.start as usize;
        if self.at_punct(b'{') {
            self.parse_block(true)?;
        } else {
            let body = self.nested(Self::parse_assignment_expr)?;
            if self.is_ts
                && callback(&body).is_some()
                && let Some(returned) = self.frames[frame].returned
                && let Some(chain) = self.returned_chain(returned)
            {
                self.type_callback_params(&chain, 0, &body, None);
            }
        }
        let end = self.last_end;
        self.pop_frame(end);
        self.pop_owner();
        Ok(Shape::Arrow {
            start,
            end,
            node_kind: "arrow_function",
            body_start: Some(body_start),
        })
    }

    /// A name bound in the current frame (`x => ...`, a function expression's own name).
    fn record_name_local(&mut self, name: Token) {
        let ident = PatIdent {
            byte: name.start as usize,
            name: self.text(&name).to_owned(),
            kind: PatKind::Simple,
        };
        self.record_local(&ident, None, None);
    }

    fn parse_conditional(&mut self) -> SkimResult<Shape> {
        let first_binding = self.bindings.len();
        let condition = self.parse_binary()?;
        if !self.at_punct(b'?') || self.op_at(b"??") {
            return Ok(condition);
        }
        // `a ?.5 : 1` is an optional chain for the TypeScript grammar.
        let question = self.next_code()?.end as usize;
        if self.is_ts && self.src.as_bytes().get(question) == Some(&b'.') {
            return Err(());
        }
        let owner = self.owner_key();
        for binding in &mut self.bindings[first_binding..] {
            binding.conditional |= binding.owner == owner;
        }
        self.cond_depth += 1;
        let absent = (self.at_word("undefined") || self.at_word("null")) && self.peek_punct2(b':');
        let consequence = self.nested(Self::parse_assignment_expr)?;
        self.expect_punct(b':')?;
        let alternative = self.nested(Self::parse_assignment_expr)?;
        self.cond_depth -= 1;
        // `ready ? load() : other as Row`: the first value can have any type.
        if !absent {
            self.last_assertion = None;
        }
        let functions = [consequence, alternative]
            .iter()
            .filter_map(|arm| match arm {
                Shape::Arrow { start, .. }
                | Shape::Function {
                    start,
                    node_kind: "function_expression",
                    ..
                } => Some(*start),
                _ => None,
            })
            .collect();
        Ok(Shape::Choice(functions))
    }

    fn parse_binary(&mut self) -> SkimResult<Shape> {
        // Start of the operands that bind at least as tightly as `<`.
        let mut group = self.peek_code().ok_or(())?.start as usize;
        let mut shape = self.parse_unary(None)?;
        self.lifted = false;
        loop {
            if self.eat_type_assertion()? {
                shape = Shape::Other;
                continue;
            }
            let (operator, length) = self.operator();
            let word = self.at_word("instanceof") || self.at_word("in");
            let length = if word {
                1
            } else if operator == Operator::Binary {
                length
            } else {
                return Ok(shape);
            };
            let first = *self.peek_code().ok_or(())?;
            let text = &self.src.as_bytes()[first.start as usize..];
            let tight = word || matches!(text[0], b'+' | b'-' | b'*' | b'/' | b'%' | b'<' | b'>');
            if length > 1 && text[0] == b'>' {
                self.opaque.push(first.start as usize);
            }
            self.eat_op(length);
            if !tight {
                group = self.peek_code().ok_or(())?.start as usize;
            }
            self.nest_depth += 1;
            let operand = self.parse_unary(tight.then_some(group))?;
            self.nest_depth -= 1;
            let relational = matches!(text[0], b'<' | b'>');
            if self.lifted && relational {
                return Err(());
            }
            shape = if std::mem::take(&mut self.lifted) {
                operand
            } else {
                Shape::Other
            };
        }
    }

    /// `as Type`, `as const` and `satisfies Type`. Where a semicolon is possible, the grammar
    /// ends the statement at the line break instead.
    fn eat_type_assertion(&mut self) -> SkimResult<bool> {
        if !self.is_ts || !(self.at_word("as") || self.at_word("satisfies")) {
            return Ok(false);
        }
        if self.newline_before_next() && !self.in_brackets {
            return Err(());
        }
        let assertion = self.next_code()?;
        if self.text(&assertion) != "as" || !self.eat_word("const") {
            let paths = self.long_paths;
            let info = self.parse_type()?;
            // `x as a.b.C` is a member `C` of `x as a.b` for the grammar.
            if self.long_paths != paths {
                super::beyond_grammar();
            }
            // A plain `as Name` (or predefined type) is the expression's declared type:
            // the engine query reads the same shapes, everything else stays untyped.
            let text = self.slice(info.start, info.end);
            let plain = !text.is_empty()
                && text
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$');
            if self.text(&assertion) == "as"
                && plain
                && (info.single_ident.is_some() || info.predefined)
            {
                self.last_assertion = Some((info.end, info));
            }
        }
        Ok(true)
    }

    /// `group` is the start of the operand group this operand ends: a call with type arguments
    /// binds looser than unary and arithmetic operators, so `await f<T>(x)` calls `await f`.
    fn parse_unary(&mut self, group: Option<usize>) -> SkimResult<Shape> {
        self.deeper(|skim| skim.parse_unary_inside(group))
    }

    fn parse_unary_inside(&mut self, group: Option<usize>) -> SkimResult<Shape> {
        self.bump()?;
        let start = self.peek_code().ok_or(())?.start as usize;
        let inner_group = Some(group.unwrap_or(start));
        if self.at_word("await") && !self.await_call() {
            // A name for the grammar, an operator for the language.
            if !self.await_ahead() {
                return Err(());
            }
            let group = !self.is_ts && self.peek_punct2(b'(');
            self.next_code()?;
            self.nest_depth += 1;
            let mut inner = self.parse_unary(inner_group)?;
            self.nest_depth -= 1;
            if self.lifted {
                return Ok(inner);
            }
            while self.eat_type_assertion()? {
                inner = Shape::Other;
            }
            // At the end of the file the JavaScript grammar reads a call of the name `await`.
            if group && self.peek_code().is_none() {
                return Err(());
            }
            return Ok(Shape::Await(Box::new(inner)));
        }
        if self.jsx && self.at_element() {
            self.nested(Self::parse_element)?;
            return Ok(Shape::Other);
        }
        // `<Row>value`
        if self.is_ts && !self.jsx && self.at_punct(b'<') {
            self.parse_type_arguments()?;
            self.nest_depth += 1;
            self.parse_unary(None)?;
            self.nest_depth -= 1;
            self.lifted = false;
            return Ok(Shape::Other);
        }
        let update = self.op_at(b"++") || self.op_at(b"--");
        let prefix = update
            || self.at_word("typeof")
            || self.at_word("void")
            || self.at_word("delete")
            || b"!~+-".iter().any(|&sign| self.at_punct(sign));
        if !prefix {
            return self.parse_postfix(true, group);
        }
        self.eat_op(if update { 2 } else { 1 });
        self.nest_depth += 1;
        let shape = self.parse_unary(inner_group)?;
        self.nest_depth -= 1;
        if self.lifted {
            return Ok(shape);
        }
        if update {
            if let Shape::Member { env: Some(env), .. } | Shape::EnvSubscript { env } = shape {
                self.envs[env].write = true;
            }
        } else {
            // `typeof`/`delete`/`void`/`!` on `module.exports`: no callable export identity.
        }
        Ok(Shape::Other)
    }

    fn at_element(&self) -> bool {
        self.peek_code()
            .is_some_and(|token| token.kind == Tok::JsxOpen)
    }

    /// `<Row key={id} {...rest}>text {value}</Row>`, `<Row />` or `<>..</>`.
    fn parse_element(&mut self) -> SkimResult<()> {
        self.deeper(|skim| skim.parse_element_inside())
    }

    fn parse_element_inside(&mut self) -> SkimResult<()> {
        self.bump()?;
        self.next_code()?;
        self.has_element = true;
        if !self.eat_punct(b'>') {
            self.parse_element_name()?;
            if self.at_punct(b'<') {
                self.parse_type_arguments()?;
            }
            loop {
                if self.eat_punct(b'/') {
                    self.stands_apart();
                    self.expect_punct(b'>')?;
                    return Ok(());
                }
                if self.eat_punct(b'>') {
                    break;
                }
                if self.at_punct(b'{') {
                    self.parse_element_braces()?;
                    continue;
                }
                self.next_word()?;
                if self.eat_punct(b':') {
                    self.next_word()?;
                }
                if self.eat_punct(b'=') {
                    if self.at_punct(b'{') {
                        self.parse_element_braces()?;
                    } else if self.at_element() {
                        self.nested(Self::parse_element)?;
                    } else if self.next_code()?.kind != Tok::Str {
                        return Err(());
                    }
                }
            }
        }
        loop {
            let token = *self.peek_code().ok_or(())?;
            match token.kind {
                Tok::JsxText => {
                    self.next_code()?;
                }
                Tok::JsxOpen if self.peek_punct2(b'/') => {
                    self.next_code()?;
                    self.stands_apart();
                    self.next_code()?;
                    if self.peek_punct2(b'.')
                        && let Some(first) = self.peek_code().copied()
                    {
                        self.record_name(&first);
                    }
                    if !self.at_punct(b'>') {
                        self.next_word()?;
                        while self.eat_punct(b'.') || self.eat_punct(b':') {
                            self.next_word()?;
                        }
                    }
                    return self.expect_punct(b'>').map(|_| ());
                }
                Tok::JsxOpen => self.nested(Self::parse_element)?,
                _ => self.parse_element_braces()?,
            }
        }
    }

    fn next_word(&mut self) -> SkimResult<Token> {
        let token = self.next_code()?;
        (token.kind == Tok::Word).then_some(token).ok_or(())
    }

    /// The use of a component; a lowercase tag is an element of HTML.
    /// `<br /` and `>` on the next line, `<` and `/b>`: the language allows it, the grammar
    /// does not.
    fn stands_apart(&self) {
        let first = self
            .pos
            .checked_sub(1)
            .and_then(|last| self.tokens.get(last));
        if let (Some(first), Some(next)) = (first, self.peek_code())
            && next.start != first.end
        {
            super::beyond_grammar();
        }
    }

    fn parse_element_name(&mut self) -> SkimResult<()> {
        let first = self.next_word()?;
        let start = first.start as usize;
        let mut last = first;
        let mut object_end = start;
        let mut parts = 1;
        if self.eat_punct(b':') {
            self.next_word()?;
            return Ok(());
        }
        while self.eat_punct(b'.') {
            object_end = last.end as usize;
            last = self.next_word()?;
            parts += 1;
        }
        let name = self.text(&last);
        if parts == 1 {
            if name.starts_with(|first: char| first.is_ascii_uppercase()) {
                self.emit_ref(RefKind::Call, name, None, start, NO_ARITY)?;
            }
            return Ok(());
        }
        self.record_name(&first);
        // `<ThemeContext.Provider>` provides the context: a use of `ThemeContext`.
        if parts == 2 && matches!(name, "Provider" | "Consumer") {
            self.emit_ref(RefKind::Value, self.text(&first), None, start, NO_ARITY)?;
        }
        let byte = last.start as usize;
        self.emit_ref(
            RefKind::Call,
            name,
            Some((start, object_end)),
            byte,
            NO_ARITY,
        )
    }

    /// `{value}`, `{...rest}`, `{}` or `{/* comment */}` in an element.
    fn parse_element_braces(&mut self) -> SkimResult<()> {
        self.expect_punct(b'{')?;
        if self.eat_punct(b'}') {
            return Ok(());
        }
        if self.eat_ellipsis() {
            self.bracketed(Self::parse_assignment_expr)?;
        } else {
            let shape = self.bracketed(Self::parse_sequence)?;
            if matches!(shape, Shape::Ident { .. }) {
                self.emit_value(&shape)?;
            }
        }
        self.expect_punct(b'}')?;
        Ok(())
    }

    /// `await (x).y`: the JavaScript grammar reads a call of the name `await` when a postfix
    /// operator follows the parenthesis; `await (x)` alone stays an `await_expression`.
    fn await_call(&self) -> bool {
        if self.is_ts || !self.peek_punct2(b'(') {
            return false;
        }
        self.cursor()
            .and_then(|keyword| self.code_after(keyword))
            .and_then(|open| self.code_after(self.pairs[open] as usize))
            .is_some_and(|next| {
                let token = &self.tokens[next];
                let rest = &self.src.as_bytes()[token.start as usize..];
                token.kind == Tok::RawStr
                    || token.kind == Tok::Punct
                        && (matches!(rest[0], b'.' | b'[' | b'(')
                            || rest.starts_with(b"?.")
                                && !rest.get(2).is_some_and(u8::is_ascii_digit))
            })
    }

    fn await_ahead(&self) -> bool {
        match self.peek_code2() {
            None => false,
            Some(token) => match token.kind {
                Tok::Word | Tok::Number | Tok::Str | Tok::Rune | Tok::RawStr | Tok::Regex => true,
                Tok::Punct => matches!(
                    self.src.as_bytes()[token.start as usize],
                    b'(' | b'[' | b'{' | b'-' | b'!' | b'~' | b'+'
                ),
                _ => false,
            },
        }
    }

    fn parse_postfix(&mut self, allow_calls: bool, mut group: Option<usize>) -> SkimResult<Shape> {
        let first = self.cursor().ok_or(())?;
        let await_call = self.at_word("await") && self.await_call();
        let mut start = self.tokens[first].start as usize;
        let mut shape = if allow_calls && self.at_word("new") && !self.peek_punct2(b'.') {
            self.parse_new_expr()?
        } else {
            self.parse_primary()?
        };
        let mut lifted = false;
        loop {
            let object_end = self.last_end;
            let optional = self.op_at(b"?.");
            if optional {
                if !allow_calls {
                    return Err(());
                }
                self.eat_op(2);
            }
            if !optional && self.at_punct(b'!') && !self.op_at(b"!=") && !self.newline_before_next()
            {
                if !self.is_ts
                    || matches!(shape, Shape::New { argc: None, .. })
                    || self
                        .peek_code()
                        .is_some_and(|bang| bang.start as usize != object_end)
                {
                    return Err(());
                }
                self.next_code()?;
                shape = Shape::Target;
                continue;
            }
            let next = if self.at_punct(b'(') && allow_calls {
                // `async(await (x))` could be the parameters of an arrow function.
                if !self.is_ts
                    && matches!(&shape, Shape::Ident { name, .. } if name == "async")
                    && let Some(open) = self.cursor()
                    && self.tokens[open..self.pairs[open] as usize]
                        .iter()
                        .any(|token| self.text(token) == "await")
                {
                    return Err(());
                }
                self.finish_call(shape, start, object_end)?
            } else if self.at_punct(b'[') {
                self.finish_subscript(shape, start, object_end, allow_calls)?
            } else if optional {
                self.finish_member(shape, start, object_end)?
            } else if self.at_punct(b'.') {
                self.next_code()?;
                self.finish_member(shape, start, object_end)?
            } else if allow_calls && self.peek_code().is_some_and(|t| t.kind == Tok::RawStr) {
                self.finish_tagged_template(shape, start, object_end)?
            } else if allow_calls
                && self.is_ts
                && self.at_punct(b'<')
                && matches!(
                    shape,
                    Shape::Ident { .. } | Shape::Member { .. } | Shape::Call { .. }
                )
            {
                // `f<T>(x)`, `styled("div")<Props>(x)`: committed only when the type arguments close before a call; a
                // comparison falls through to the binary operators.
                let snap = self.snapshot();
                let arguments = self.peek_code().ok_or(())?.start as usize;
                let parsed = self.parse_type_arguments().is_ok();
                if parsed
                    && self
                        .peek_code()
                        .is_some_and(|next| next.kind == Tok::RawStr)
                {
                    // `sql<Row>`select``: no tagged template takes types in the grammar.
                    super::beyond_grammar();
                    shape = self.finish_tagged_template(shape, start, object_end)?;
                    continue;
                }
                // The grammar reads `import(...)` among several of them as comparisons.
                if parsed
                    && (self.slice(arguments, self.last_end).contains("import")
                        && typescript::module_type_argument(&self.src.as_bytes()[arguments + 1..])
                            .is_none())
                {
                    super::beyond_grammar();
                }
                // `Page<T>` without a call is an expression of its own.
                if parsed
                    && group.is_none()
                    && (self.at_punct(b',') || self.at_punct(b')') || self.at_punct(b';'))
                {
                    shape = Shape::Other;
                    break;
                }
                if !parsed || !self.at_punct(b'(') {
                    // Type arguments without their end, as in `f<T(x)`.
                    let tight = object_end == arguments
                        && !self
                            .src
                            .as_bytes()
                            .get(arguments + 1)
                            .is_none_or(u8::is_ascii_whitespace);
                    if tight
                        && (self.at_punct(b'(')
                            || self.at_punct(b'>')
                            || self.peek_word().is_some_and(|word| word != "implements")
                            || self.slice(arguments, self.last_end).ends_with('('))
                    {
                        return Err(());
                    }
                    self.restore(snap);
                    break;
                }
                let mut operand = None;
                if let Some(group) = group.take() {
                    // With a comma, `f(await g<A, B>(x))` is two comparisons for the grammar.
                    if group != self.declarator_value
                        && !self.peek_punct2(b')')
                        && self.slice(arguments, self.last_end).contains(',')
                    {
                        super::beyond_grammar();
                    } else {
                        start = group;
                        operand = Some(std::mem::replace(&mut shape, Shape::Other));
                        lifted = true;
                    }
                }
                let call = self.finish_call(shape, start, object_end)?;
                if let (Some(callee), Shape::Call { argc, .. }) = (operand, &call) {
                    self.emit_named(RefKind::Call, &callee, *argc)?;
                }
                call
            } else {
                break;
            };
            shape = next;
        }
        // Arguments hold operands of their own, so the result is known only here.
        self.lifted = lifted;
        // Where a pattern or a parameter could stand, the grammar reads `await (x).y` as an
        // `await_expression` after all.
        if await_call && !matches!(self.src.as_bytes()[self.last_end - 1], b')' | b'`') {
            let pattern = self.tokens[..first]
                .iter()
                .rev()
                .find(|token| !Self::is_comment(token))
                .is_some_and(|before| {
                    matches!(self.text(before), "(" | "[" | "{" | "," | ":" | ".")
                });
            if pattern {
                return Err(());
            }
        }
        if !self.newline_before_next() && (self.op_at(b"++") || self.op_at(b"--")) {
            if let Shape::Member { env: Some(env), .. } | Shape::EnvSubscript { env } = shape {
                self.envs[env].write = true;
            }
            self.eat_op(2);
            return Ok(Shape::Other);
        }
        Ok(shape)
    }

    fn finish_tagged_template(
        &mut self,
        function: Shape,
        start: usize,
        function_end: usize,
    ) -> SkimResult<Shape> {
        let children = self.parse_template(&mut |skim| skim.parse_sequence().map(|_| ()))?;
        let argc = u8::try_from(children).unwrap_or(254);
        self.emit_named(RefKind::Call, &function, argc)?;
        Ok(Shape::Call {
            end: self.last_end,
            func_start: start,
            func_end: function_end,
            string_arg: None,
            argc,
            each_of_it: false,
        })
    }

    fn finish_member(
        &mut self,
        object: Shape,
        start: usize,
        object_end: usize,
    ) -> SkimResult<Shape> {
        let (name_byte, private, token) = self.next_property()?;
        let name = if private {
            format!("#{}", self.text(&token))
        } else {
            self.text(&token).to_owned()
        };
        let env = self
            .is_process_env(&object)
            .then(|| self.push_env(&name, start));
        let require_arg = match &object {
            Shape::Call {
                func_start,
                func_end,
                string_arg,
                ..
            } if self.slice(*func_start, *func_end) == "require" => *string_arg,
            _ => None,
        };
        let object_ident = match object {
            Shape::Ident { start, name, .. } => Some((start, name)),
            _ => None,
        };
        Ok(Shape::Member {
            start,
            name,
            name_byte,
            qualifier: (start, object_end),
            object_ident,
            require_arg,
            env,
        })
    }

    fn is_process_env(&self, object: &Shape) -> bool {
        matches!(object, Shape::Member {
            name,
            object_ident: Some((_, object)),
            ..
        } if name == "env" && object == "process")
    }

    /// Records a read; assignments and updates of the same expression adjust it.
    fn push_env(&mut self, name: &str, start: usize) -> usize {
        self.envs.push(RawEnv {
            name: name.to_owned(),
            byte: start,
            line: self.line_at(start),
            read: true,
            write: false,
            setup: false,
            mark: None,
        });
        self.envs.len() - 1
    }

    fn finish_subscript(
        &mut self,
        object: Shape,
        start: usize,
        object_end: usize,
        allow_calls: bool,
    ) -> SkimResult<Shape> {
        self.expect_punct(b'[')?;
        let first = *self.peek_code().ok_or(())?;
        self.bracketed(Self::parse_sequence)?;
        let index_end = self.last_end;
        self.expect_punct(b']')?;
        let literal = matches!(first.kind, Tok::Str | Tok::Rune) && first.end as usize == index_end;
        let called = allow_calls
            && (self.at_punct(b'(')
                || self
                    .peek_code()
                    .is_some_and(|next| next.kind == Tok::RawStr));
        if literal && self.is_process_env(&object) {
            // Both a variable and a method name for the grammar.
            if called {
                return Err(());
            }
            let name = engine::unquote(self.text(&first));
            return Ok(Shape::EnvSubscript {
                env: self.push_env(name, start),
            });
        }
        if literal
            && called
            && let Some(name) = quoted_member(self.text(&first))
        {
            return Ok(Shape::Member {
                start,
                name: name.to_owned(),
                name_byte: first.start as usize + 1,
                qualifier: (start, object_end),
                object_ident: None,
                require_arg: None,
                env: None,
            });
        }
        Ok(Shape::Target)
    }

    /// Access chain of a call shape for the callback rule: the tagged steps of
    /// `obj.method` or the bare name of `streamSSE`; exotic heads carry no type link.
    fn callee_chain(&self, function: &Shape, start: usize, end: usize) -> Option<String> {
        if let Shape::Ident { name, .. } = function {
            return Some(format!("{}{}", facts::CHAIN_QUALIFIER_PREFIX, name));
        }
        if !matches!(function, Shape::Member { .. }) {
            return None;
        }
        self.tagged_chain(start, end).ok().flatten()
    }

    /// An untyped parameter of an arrow or function expression passed as argument `n`
    /// learns its type from the callee's declared callback signature: the binding links
    /// the callee chain with the argument and parameter indexes (`docs/tasks` 263).
    fn type_callback_params(
        &mut self,
        chain: &str,
        argpos: usize,
        argument: &Shape,
        first: Option<(usize, usize)>,
    ) {
        let starts: smallvec::SmallVec<[usize; 2]> = match argument {
            Shape::Arrow { start, .. } | Shape::Function { start, .. } => {
                smallvec::smallvec![*start]
            }
            Shape::Choice(starts) => starts.clone(),
            _ => return,
        };
        let first = first.map(|(start, end)| self.slice(start, end).to_owned());
        for start in &starts {
            let Some(arrow) = self
                .arrow_params
                .iter()
                .rev()
                .take_while(|arrow| arrow.start >= *start)
                .find(|arrow| arrow.start == *start)
                .cloned()
            else {
                continue;
            };
            if arrow.complex {
                // A destructured or rest parameter shifts the simple indexes.
                continue;
            }
            for (index, (position, simple_untyped)) in arrow.slots.iter().enumerate() {
                if !simple_untyped {
                    continue;
                }
                if let Some(binding) = self
                    .callback_candidates
                    .iter_mut()
                    .rev()
                    .take_while(|binding| binding.position >= *start)
                    .find(|binding| binding.position == *position)
                {
                    let first = first.as_deref();
                    let encoded = typescript::callback_parameter(chain, argpos, index, first);
                    binding.type_name = Some(encoded);
                }
            }
        }
    }

    /// `const run: Handler = (context) => ...`: the annotation types the parameters of the value.
    fn type_annotated_value(&mut self, annotation: Option<&TypeInfo>, value: Option<&Shape>) {
        let (Some(annotation), Some(value)) = (annotation, value) else {
            return;
        };
        let chain = if annotation.function {
            typescript::typed_chain(self.slice(annotation.start, annotation.end))
        } else if let Some(name) = &annotation.single_ident {
            format!("{}#return,{name}", facts::CHAIN_QUALIFIER_PREFIX)
        } else {
            return;
        };
        if callback(value).is_some() || matches!(value, Shape::Choice(_)) {
            self.type_callback_params(&chain, 0, value, None);
        }
    }

    fn finish_call(
        &mut self,
        function: Shape,
        start: usize,
        function_end: usize,
    ) -> SkimResult<Shape> {
        let open = self.cursor().ok_or(())?;
        let arguments = self.parse_call_args()?;
        if let Some(chain) = self.callee_chain(&function, start, function_end) {
            let first = arguments.first().map(|argument| argument.span);
            for (argpos, argument) in arguments.iter().enumerate() {
                if !matches!(argument.shape, Shape::Choice(_)) {
                    self.type_callback_params(&chain, argpos, &argument.shape, first);
                }
            }
        }
        let argc = u8::try_from(arguments.len()).unwrap_or(254);
        // A comment is a child of the argument list, which the `require` rules count.
        if matches!(&function, Shape::Ident { name, .. } if name == "require")
            && self.tokens[open..self.pairs[open] as usize]
                .iter()
                .any(Self::is_comment)
        {
            return Err(());
        }
        if self.is_ts {
            for argument in &arguments {
                let Shape::Object { pair_methods } = &argument.shape else {
                    continue;
                };
                for method in pair_methods.iter().filter(|method| method.pair) {
                    self.defs.push(RawDef {
                        body_start: method.body_start,
                        ..self.raw_def(
                            SymKind::Option,
                            &method.name,
                            (method.start, method.end),
                            method.start,
                            "pair",
                        )
                    });
                }
            }
        }
        if !self.is_ts {
            self.record_mixin(&arguments)?;
        }
        self.emit_named(RefKind::Call, &function, argc)?;
        self.emit_arg_value_refs(&arguments)?;
        self.register_call_roles(&function, &arguments);
        Ok(Shape::Call {
            end: self.last_end,
            func_start: start,
            func_end: function_end,
            string_arg: arguments.first().and_then(|argument| argument.string),
            argc,
            each_of_it: matches!(&function, Shape::Member {
                name,
                object_ident: Some((_, object)),
                ..
            } if name == "each" && object == "it"),
        })
    }

    /// `Object.assign(Type.prototype, { run() {} })`.
    fn record_mixin(&mut self, arguments: &[ArgInfo]) -> SkimResult<()> {
        let mut owner = None;
        for argument in arguments {
            match &argument.shape {
                Shape::Member {
                    name,
                    object_ident: Some((_, object)),
                    ..
                } if name == "prototype" => {
                    if owner.replace(object).is_some() {
                        return Err(());
                    }
                }
                Shape::Object { pair_methods } => {
                    if let Some(owner) = owner {
                        self.record_prototype(owner, pair_methods);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn parse_call_args(&mut self) -> SkimResult<Vec<ArgInfo>> {
        self.expect_punct(b'(')?;
        let mut arguments = Vec::new();
        loop {
            if self.eat_punct(b')') {
                return Ok(arguments);
            }
            let first = *self.peek_code().ok_or(())?;
            let argument = if self.eat_ellipsis() {
                self.bracketed(Self::parse_assignment_expr)?;
                ArgInfo {
                    shape: Shape::Other,
                    string: None,
                    span: (first.start as usize, self.last_end),
                }
            } else {
                let shape = self.bracketed(Self::parse_assignment_expr)?;
                let string = matches!(first.kind, Tok::Str | Tok::Rune)
                    && first.end as usize == self.last_end;
                ArgInfo {
                    shape,
                    string: string.then_some(first),
                    span: (first.start as usize, self.last_end),
                }
            };
            arguments.push(argument);
            if !self.eat_punct(b',') && !self.at_punct(b')') {
                return Err(());
            }
        }
    }

    fn emit_arg_value_refs(&mut self, arguments: &[ArgInfo]) -> SkimResult<()> {
        for argument in arguments {
            self.emit_value(&argument.shape)?;
        }
        Ok(())
    }

    /// Test definitions, hooks and suites at a completed call.
    fn register_call_roles(&mut self, function: &Shape, arguments: &[ArgInfo]) {
        let statement = self.whole_statement();
        let block = self.current_frame();
        let [.., last] = arguments else {
            return;
        };
        let Some((start, end, node_kind, body_start)) = callback(&last.shape) else {
            return;
        };
        let callback_start = start;
        let title = arguments
            .len()
            .checked_sub(2)
            .and_then(|index| arguments[index].string);
        let callee = match function {
            Shape::Ident { start, name } => {
                match (name.as_str(), title) {
                    ("before" | "beforeAll" | "beforeEach", None)
                        if arguments.len() == 1
                            && statement
                            && self.frames[block].kind == FrameKind::StatementBlock =>
                    {
                        self.hook_calls.push(HookCall {
                            callback_start,
                            hook_name: name.clone(),
                            hook_byte: *start,
                            call_end: self.last_end,
                            body_block_frame: block,
                        });
                    }
                    ("describe", Some(title)) if arguments.len() == 2 => {
                        let title = self.text(&title);
                        let title = &title[1..title.len() - 1];
                        if !title.is_empty() && !title.contains('\\') {
                            self.suites.push((callback_start, title.to_owned()));
                        }
                    }
                    _ => {}
                }
                match name.as_str() {
                    "it" => Some(("it", *start)),
                    "test" => Some(("test", *start)),
                    _ => None,
                }
            }
            Shape::Call {
                func_start,
                each_of_it: true,
                ..
            } => Some(("it", *func_start)),
            _ => None,
        };
        if !self.test_role {
            return;
        }
        if let Some((test_callee_name, test_callee_byte)) = callee
            && let Some(title) = title.and_then(|title| self.decode_string_token(&title))
        {
            let def = RawDef {
                test_declaration: true,
                body_start,
                test_callee_name,
                test_callee_byte,
                suite_span: if statement {
                    self.current_suite_span()
                } else {
                    None
                },
                ..self.raw_def(SymKind::Fn, &title, (start, end), start, node_kind)
            };
            self.defs.push(def);
        }
    }

    /// Enclosing function span when the current statement sits directly in
    /// its body block (`js_test_suite`).
    fn current_suite_span(&self) -> Option<(usize, usize)> {
        let block = *self.frame_stack.last()?;
        let block_frame = &self.frames[block];
        if block_frame.kind != FrameKind::StatementBlock {
            return None;
        }
        let owner = block_frame.parent?;
        let frame = &self.frames[owner];
        if matches!(
            frame.kind,
            FrameKind::FunctionDecl
                | FrameKind::GeneratorFn
                | FrameKind::FunctionExpr
                | FrameKind::Arrow
                | FrameKind::Method
        ) {
            Some((frame.start, frame.end))
        } else {
            None
        }
    }

    fn decode_string_token(&self, token: &Token) -> Option<String> {
        let text = self.slice(token.start as usize, token.end as usize);
        let quote = text.chars().next()?;
        if !matches!(quote, '\'' | '"') {
            return None;
        }
        let content = text.strip_prefix(quote)?.strip_suffix(quote)?;
        if !content.contains('\\') {
            return Some(content.to_owned());
        }
        let units = super::super::lang::typescript::decode_string_content(content)?;
        String::from_utf16(&units).ok()
    }

    fn parse_new_expr(&mut self) -> SkimResult<Shape> {
        self.next_code()?;
        let ctor_start = self.peek_code().ok_or(())?.start as usize;
        let constructor = self.parse_postfix(false, None)?;
        // `new Types[kind](a)`
        let picked = self.src.as_bytes()[self.last_end - 1] == b']' && self.at_punct(b'(');
        if picked && self.is_ts {
            super::beyond_grammar();
        }
        if self.is_ts && matches!(constructor, Shape::Target) && !picked
            || self.tokens.get(self.pos).is_some_and(Self::is_comment)
        {
            return Err(());
        }
        let ctor_end = self.last_end;
        if self.at_punct(b'<') && self.is_ts {
            self.parse_type_arguments()?;
        }
        let mut argc = None;
        if self.at_punct(b'(') {
            let arguments = self.parse_call_args()?;
            self.emit_arg_value_refs(&arguments)?;
            argc = Some(u8::try_from(arguments.len()).unwrap_or(254));
        }
        let private = matches!(&constructor, Shape::Member { name, .. } if name.starts_with('#'));
        if !private
            && self.emit_named(RefKind::Call, &constructor, argc.unwrap_or(NO_ARITY))?
            && let Some(reference) = self.refs.last_mut()
        {
            reference.identity = Some("js:new".to_owned());
        }
        Ok(Shape::New {
            ctor_start,
            ctor_end,
            argc,
        })
    }

    /// Returns the named children of the template string (tagged-template arity).
    fn parse_template(
        &mut self,
        substitution: &mut dyn FnMut(&mut Self) -> SkimResult<()>,
    ) -> SkimResult<usize> {
        let mut children = 0usize;
        let mut first = true;
        loop {
            let segment = self.next_code()?;
            if segment.kind != Tok::RawStr {
                return Err(());
            }
            let text = self.text(&segment);
            let body = if first { &text[1..] } else { text };
            first = false;
            if let Some(fragment) = body.strip_suffix("${") {
                self.opaque.push(segment.start as usize);
                children += 1 + template_children(fragment)?;
                let saved = std::mem::replace(&mut self.in_brackets, true);
                self.nest_depth += 1;
                substitution(self)?;
                self.nest_depth -= 1;
                self.in_brackets = saved;
                self.expect_punct(b'}')?;
            } else {
                let fragment = body.strip_suffix('`').ok_or(())?;
                return Ok(children + template_children(fragment)?);
            }
        }
    }

    fn parse_primary(&mut self) -> SkimResult<Shape> {
        self.bump()?;
        let token = *self.peek_code().ok_or(())?;
        let start = token.start as usize;
        match token.kind {
            Tok::Number | Tok::Str | Tok::Rune | Tok::Regex => {
                self.next_code()?;
                Ok(Shape::Other)
            }
            Tok::RawStr => {
                self.parse_template(&mut |skim| skim.parse_sequence().map(|_| ()))?;
                Ok(Shape::Other)
            }
            Tok::Word => match self.text(&token) {
                "true" | "false" | "null" | "undefined" | "this" | "super" => {
                    self.next_code()?;
                    Ok(Shape::Other)
                }
                "await" if !self.await_call() => Err(()),
                "function" => self.parse_function_expression(),
                "async" if self.peek2_word("function") => self.parse_function_expression(),
                "class" => {
                    let named = std::mem::take(&mut self.named_class);
                    let body_start = self.parse_class_common(false, false, named)?;
                    Ok(Shape::Class { body_start })
                }
                "new" => {
                    // `new.target`; the `new` operator starts in `parse_postfix`.
                    self.next_code()?;
                    self.expect_punct(b'.')?;
                    if !self.eat_word("target") {
                        return Err(());
                    }
                    Ok(Shape::Other)
                }
                "import" => {
                    self.next_code()?;
                    let keyword_end = self.last_end;
                    if self.at_punct(b'(') {
                        let arguments = self.parse_call_args()?;
                        self.emit_arg_value_refs(&arguments)?;
                        let string_arg = arguments.first().and_then(|argument| argument.string);
                        if let Some(spec) = &string_arg {
                            let spec = self.unquoted(spec)?;
                            self.imports.push(Import {
                                spec: spec.into(),
                                alias: None,
                                names: Vec::new(),
                                line: self.line_at(start),
                                reexport: false,
                                type_only: false,
                            });
                        }
                        return Ok(Shape::Call {
                            end: self.last_end,
                            func_start: start,
                            func_end: keyword_end,
                            string_arg,
                            argc: u8::try_from(arguments.len()).unwrap_or(254),
                            each_of_it: false,
                        });
                    }
                    self.expect_punct(b'.')?;
                    let meta = self.next_code()?;
                    if self.text(&meta) != "meta" {
                        return Err(());
                    }
                    self.has_module_syntax = true;
                    // `meta_property` for the JavaScript grammar, a member for TypeScript.
                    if !self.is_ts {
                        return Ok(Shape::Other);
                    }
                    Ok(Shape::Member {
                        start,
                        name: "meta".to_owned(),
                        name_byte: meta.start as usize,
                        qualifier: (start, keyword_end),
                        object_ident: None,
                        require_arg: None,
                        env: None,
                    })
                }
                word => {
                    let name = if word == "await" {
                        self.next_code()?
                    } else {
                        self.next_name()?
                    };
                    self.record_name(&name);
                    Ok(Shape::Ident {
                        start,
                        name: self.text(&name).to_owned(),
                    })
                }
            },
            Tok::Punct => match self.src.as_bytes()[start] {
                b'(' => {
                    self.next_code()?;
                    let inner = self.bracketed(Self::parse_sequence)?;
                    self.expect_punct(b')')?;
                    Ok(Shape::Parenthesized(Box::new(inner)))
                }
                b'[' => self.parse_array_literal(),
                b'{' => self.parse_object_literal(),
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    fn parse_function_expression(&mut self) -> SkimResult<Shape> {
        let (start, end, generator, body_start) = self.parse_function_like(false, false, false)?;
        Ok(Shape::Function {
            start,
            end,
            node_kind: if generator {
                "generator_function"
            } else {
                "function_expression"
            },
            body_start,
        })
    }

    fn parse_array_literal(&mut self) -> SkimResult<Shape> {
        self.expect_punct(b'[')?;
        loop {
            if self.eat_punct(b']') {
                return Ok(Shape::Other);
            }
            if self.eat_punct(b',') {
                continue;
            }
            self.eat_ellipsis();
            self.bracketed(Self::parse_assignment_expr)?;
            if !self.eat_punct(b',') && !self.at_punct(b']') {
                return Err(());
            }
        }
    }

    /// Name of a member: its byte and, for an identifier, its normalized text.
    fn parse_member_name(&mut self) -> SkimResult<(usize, Option<String>)> {
        if self.at_punct(b'[') {
            let byte = self.next_code()?.start as usize;
            self.bracketed(Self::parse_assignment_expr)?;
            self.expect_punct(b']')?;
            return Ok((byte, None));
        }
        if matches!(
            self.peek_code().ok_or(())?.kind,
            Tok::Str | Tok::Rune | Tok::Number
        ) {
            return Ok((self.next_code()?.start as usize, None));
        }
        let (byte, private, name) = self.next_property()?;
        let name = if private {
            format!("#{}", self.text(&name))
        } else if self.is_ts {
            super::super::lang::typescript::normalize_identifier_name(self.text(&name)).ok_or(())?
        } else {
            self.text(&name).to_owned()
        };
        Ok((byte, Some(name)))
    }

    /// Position and name of a method whose name `parse_member_name` found to be a string.
    fn quoted_method(&self, literal: usize) -> Option<(usize, String)> {
        let token = &self.tokens[self.token_index_at(literal)?];
        let name = matches!(token.kind, Tok::Str | Tok::Rune)
            .then(|| quoted_member(self.text(token)))??;
        Some((literal + 1, name.to_owned()))
    }

    /// The word at the cursor modifies a following member name instead of being one.
    fn modifier_ahead(&self) -> bool {
        self.peek_code2().is_some_and(|next| match next.kind {
            Tok::Word | Tok::Str | Tok::Rune | Tok::Number => true,
            Tok::Punct => matches!(self.src.as_bytes()[next.start as usize], b'[' | b'#' | b'*'),
            _ => false,
        })
    }

    fn parse_object_literal(&mut self) -> SkimResult<Shape> {
        let opening = self.expect_punct(b'{')?.start;
        let exposed = self
            .default_object
            .as_ref()
            .is_some_and(|(byte, _)| *byte == opening as usize);
        let brackets = std::mem::replace(&mut self.in_brackets, true);
        self.nest_depth += 1;
        let mut pair_methods: Vec<PairMethod> = Vec::new();
        while !self.eat_punct(b'}') {
            let computed = self.at_punct(b'[')
                || self.at_punct(b'*') && self.peek_punct2(b'[')
                || matches!(self.peek_word(), Some("get" | "set" | "async"))
                    && (self.peek_punct2(b'[') || self.peek_punct2(b'*') && self.peek_punct3(b'['));
            if computed || self.op_at(b"...") {
                for method in &mut pair_methods {
                    method.overridable = true;
                }
            }
            let first = self.pos;
            self.parse_object_member(&mut pair_methods)?;
            if exposed {
                let mut tokens = self.tokens[first..self.pos]
                    .iter()
                    .filter(|t| !Self::is_comment(t));
                let key = tokens.next().ok_or(())?;
                let names = match (key.kind, tokens.next(), tokens.next(), tokens.next()) {
                    (Tok::Word, None, None, None) => Some((self.text(key), self.text(key))),
                    (Tok::Word, Some(colon), value, tail) if self.text(colon) == ":" => {
                        let local = value
                            .filter(|v| tail.is_none() && v.kind == Tok::Word)
                            .map_or("", |v| self.text(v));
                        Some((self.text(key), local))
                    }
                    _ => None,
                };
                self.default_object.as_mut().ok_or(())?.1.member(names);
            }
            if !self.eat_punct(b',') && !self.at_punct(b'}') {
                return Err(());
            }
        }
        self.nest_depth -= 1;
        self.in_brackets = brackets;
        Ok(Shape::Object { pair_methods })
    }

    fn parse_object_member(&mut self, pair_methods: &mut Vec<PairMethod>) -> SkimResult<()> {
        if self.eat_ellipsis() {
            self.parse_assignment_expr()?;
            return Ok(());
        }
        let start = self.peek_code().ok_or(())?.start as usize;
        let mut method = false;
        if matches!(self.peek_word(), Some("get" | "set" | "async")) && self.modifier_ahead() {
            self.next_code()?;
            method = true;
        }
        method |= self.eat_punct(b'*');
        if !method
            && self.peek_word().is_some()
            && (self.peek_punct2(b',') || self.peek_punct2(b'}'))
        {
            let name = self.next_name()?;
            return self.emit_ref(RefKind::Value, self.text(&name), None, start, NO_ARITY);
        }
        let (byte, name) = self.parse_member_name()?;
        if self.at_punct(b'(') || self.at_punct(b'<') {
            let tail = self.parse_method_tail(start, true)?;
            let quoted = self.quoted_method(byte);
            if let Some((byte, name)) = name.map(|name| (byte, name)).or(quoted) {
                self.record_return(start, tail.return_type);
                let def = RawDef {
                    body_start: tail.body_start,
                    ..self.raw_def(
                        SymKind::Method,
                        &name,
                        (start, tail.end),
                        byte,
                        "method_definition",
                    )
                };
                self.defs.push(def);
                pair_methods.push(PairMethod {
                    name,
                    start,
                    end: tail.end,
                    body_start: tail.body_start,
                    pair: false,
                    overridable: false,
                });
            }
            return Ok(());
        }
        if method || !self.eat_punct(b':') {
            return Err(());
        }
        let value = self.parse_assignment_expr()?;
        self.emit_value(&value)?;
        if let (Some(name), Some((_, _, _, body_start))) = (name, callback(&value)) {
            pair_methods.push(PairMethod {
                body_start,
                name,
                start,
                end: self.last_end,
                pair: true,
                overridable: false,
            });
        }
        Ok(())
    }

    /// Method or signature from its type parameters on; a signature keeps its end open.
    fn parse_method_tail(&mut self, start: usize, body_required: bool) -> SkimResult<MethodTail> {
        self.push_owner();
        let frame = self.push_frame(FrameKind::Method, start);
        if self.at_punct(b'<') {
            self.parse_type_params()?;
        }
        self.expect_punct(b'(')?;
        let params = self.parse_params()?;
        self.expect_punct(b')')?;
        self.returned = None;
        let return_type = if self.eat_punct(b':') {
            self.parse_return_type()?
        } else {
            None
        };
        self.frames[frame].returned = self.returned.take();
        let body_start = self
            .at_punct(b'{')
            .then(|| self.peek_code().map(|token| token.start as usize))
            .flatten();
        if body_start.is_some() {
            self.parse_block(false)?;
        } else if body_required {
            return Err(());
        }
        let end = self.last_end;
        self.frames[frame].signature = body_start.is_none();
        self.pop_frame(end);
        self.pop_owner();
        Ok(MethodTail {
            end,
            params,
            body_start,
            return_type,
        })
    }

    /// One type of an `implements` or interface `extends` clause: a plain or generic name is a
    /// `kind` reference, every other type holds ordinary type references.
    fn parse_heritage_type(&mut self, kind: RefKind) -> SkimResult<()> {
        let first = self.next_name()?;
        if self.at_punct(b'.') {
            let start = first.start as usize;
            let mut end = self.last_end;
            let mut last = first;
            while self.eat_punct(b'.') {
                end = end.max(last.end as usize);
                last = self.next_code()?;
                if last.kind != Tok::Word {
                    return Err(());
                }
            }
            self.emit_type_ref(self.text(&last), Some((start, end)), last.start as usize)?;
            if self.at_punct(b'<') {
                self.parse_type_arguments()?;
            }
            return Ok(());
        }
        let arity = if self.at_punct(b'<') {
            u8::try_from(self.parse_type_arguments()?.len()).unwrap_or(254)
        } else {
            0
        };
        self.emit_ref(kind, self.text(&first), None, first.start as usize, arity)
    }

    /// Returns where the body starts. `named`: the class is a symbol, declared by itself or as the
    /// value of a variable.
    fn parse_class_common(
        &mut self,
        ambient: bool,
        declaration: bool,
        named: bool,
    ) -> SkimResult<usize> {
        let keyword = self.peek_code().ok_or(())?.start as usize;
        let start = self.decorated.take().unwrap_or(keyword);
        let is_abstract = self.eat_word("abstract");
        if !self.eat_word("class") {
            return Err(());
        }
        let name = if declaration || self.peek_word().is_some_and(|word| !is_heritage(word)) {
            Some(self.next_name()?)
        } else {
            None
        };
        // The name of a class expression is an ordinary type name.
        if let Some(name) = name
            && !declaration
            && self.is_ts
        {
            self.emit_type_ref(self.text(&name), None, name.start as usize)?;
        }
        if self.at_punct(b'<') {
            self.parse_type_params()?;
        }
        if self.eat_word("extends") {
            let base = self.nested(|skim| skim.parse_postfix(true, None))?;
            let mut arity = 0u8;
            if self.at_punct(b'<') {
                arity = u8::try_from(self.parse_type_arguments()?.len()).unwrap_or(254);
            }
            if named {
                let member = matches!(base, Shape::Member { .. });
                if matches!(&base, Shape::Member { name, .. } if name.starts_with('#')) {
                    return Err(());
                }
                self.emit_named(RefKind::Inherit, &base, if member { 0 } else { arity })?;
            }
        }
        if self.eat_word("implements") {
            loop {
                if named {
                    self.parse_heritage_type(RefKind::Implement)?;
                } else {
                    self.parse_type()?;
                }
                if !self.eat_punct(b',') {
                    break;
                }
            }
        }
        let body_start = self.expect_punct(b'{')?.start as usize;
        self.push_owner();
        let brackets = std::mem::replace(&mut self.in_brackets, false);
        let expression = std::mem::replace(&mut self.in_stmt_expr, false);
        while !self.eat_punct(b'}') {
            if !self.eat_punct(b';') {
                self.parse_class_member()?;
            }
        }
        self.in_brackets = brackets;
        self.in_stmt_expr = expression;
        self.pop_owner();
        if let Some(name) = name
            && declaration
        {
            if !is_abstract {
                self.end_block(!self.plain_export(keyword));
            }
            let def = RawDef {
                body_start: Some(body_start),
                ..self.wrapped_def(
                    SymKind::Class,
                    name,
                    (start, self.last_end),
                    if is_abstract {
                        "abstract_class_declaration"
                    } else {
                        "class_declaration"
                    },
                    ambient,
                )
            };
            self.defs.push(def);
        }
        Ok(body_start)
    }

    fn parse_decorators(&mut self) -> SkimResult<()> {
        while self.at_punct(b'@') {
            let start = self.next_code()?.start as usize;
            if self.at_punct(b'(') {
                // `@(make())`
                super::beyond_grammar();
            } else if self.peek_word().is_none() {
                return Err(());
            }
            self.nested(|skim| skim.parse_postfix(true, None))?;
            self.decorators.push((start, self.last_end));
        }
        Ok(())
    }

    fn parse_class_member(&mut self) -> SkimResult<()> {
        let field_start = self.peek_code().ok_or(())?.start as usize;
        self.parse_decorators()?;
        if self.at_word("static") && self.peek_punct2(b'{') {
            self.next_code()?;
            return self.parse_block(false);
        }
        let start = self.peek_code().ok_or(())?.start as usize;
        let mut is_abstract = false;
        let mut fixed = false;
        let mut is_static = false;
        while let Some(
            word @ ("static" | "public" | "private" | "protected" | "readonly" | "abstract"
            | "override" | "async" | "get" | "set" | "declare" | "accessor"),
        ) = self.peek_word()
            && self.modifier_ahead()
        {
            is_abstract |= word == "abstract";
            fixed |= word == "readonly";
            is_static |= word == "static";
            self.next_code()?;
            if self.at_word(word) && self.modifier_ahead() {
                return Err(());
            }
            // Only a name follows an accessor keyword.
            if matches!(word, "get" | "set") {
                if self.peek_word().is_some() && self.modifier_ahead() {
                    return Err(());
                }
                break;
            }
        }
        self.eat_punct(b'*');
        if self.is_ts && self.at_punct(b'[') && self.peek2_is_word() && self.peek_punct3(b':') {
            self.parse_index_signature()?;
            return self.end_member(Ends::Type);
        }
        let (name_byte, name) = self.parse_member_name()?;
        let private = name.as_ref().is_some_and(|name| name.starts_with('#'));
        let optional = self.is_ts && self.eat_punct(b'?');
        // A line break ends a field here, whatever follows.
        if self.newline_before_next()
            && (self.at_punct(b'(') || self.at_punct(b'<') || self.at_punct(b'!'))
        {
            return Err(());
        }
        if self.at_punct(b'(') || self.at_punct(b'<') {
            let tail = self.parse_method_tail(start, false)?;
            for param in &tail.params {
                if let (true, Some(name), Some(info)) =
                    (param.is_field, param.name, &param.type_info)
                {
                    self.fields.push(RawField {
                        name: Some(FieldName::Text(self.text(&name).to_owned())),
                        position: param.start,
                        type_name: self.field_type_text(info, false),
                    });
                }
            }
            let node_kind = match tail.body_start {
                Some(_) => "method_definition",
                None if !self.is_ts => return Err(()),
                None if is_abstract => "abstract_method_signature",
                None => "method_signature",
            };
            let quoted = self.quoted_method(name_byte);
            if let Some((name_byte, name)) = name
                .filter(|_| tail.body_start.is_some() || !private)
                .map(|name| (name_byte, name))
                .or(quoted)
            {
                self.record_return(start, tail.return_type);
                let def = RawDef {
                    body_start: tail.body_start,
                    ..self.raw_def(
                        SymKind::Method,
                        &name,
                        (start, tail.end),
                        name_byte,
                        node_kind,
                    )
                };
                self.defs.push(def);
            }
            return if tail.body_start.is_some() {
                Ok(())
            } else {
                self.end_member(Ends::Type)
            };
        }
        if self.is_ts && !optional {
            self.eat_punct(b'!');
        }
        let type_info = if self.eat_punct(b':') {
            Some(self.parse_type()?)
        } else {
            None
        };
        let value = if self.eat_punct(b'=') {
            Some(self.nested(Self::parse_assignment_expr)?)
        } else {
            None
        };
        self.type_annotated_value(
            type_info.as_ref(),
            value.as_ref().filter(|value| callback(value).is_some()),
        );
        // A property holding a function is callable: the same method symbol the engine
        // records for `this.name(...)` (TASK 263).
        let callable_value = matches!(
            &value,
            Some(Shape::Arrow { .. })
                | Some(Shape::Function {
                    node_kind: "function_expression",
                    ..
                })
        );
        if let Some(name) = name {
            let mut type_name = type_info
                .as_ref()
                .map(|info| self.field_type_text(info, optional));
            if !private
                && let Some(Shape::New {
                    ctor_start,
                    ctor_end,
                    ..
                }) = &value
            {
                let constructed = self.constructed_type(*ctor_start, *ctor_end);
                if !type_name.as_deref().is_some_and(|declared| {
                    typescript_text::annotation_says_more(declared, &constructed, fixed)
                }) {
                    type_name = Some(constructed);
                }
            }
            if let Some(type_name) = type_name {
                self.fields.push(RawField {
                    name: Some(FieldName::Text(name.clone())),
                    position: field_start,
                    type_name,
                });
            }
            if callable_value {
                self.record_value_return(start, value.as_ref());
                let node_kind = if self.is_ts {
                    "public_field_definition"
                } else {
                    "field_definition"
                };
                let def = RawDef {
                    value_body: value.as_ref().and_then(function_body),
                    ..self.raw_def(
                        SymKind::Method,
                        &name,
                        (start, self.last_end),
                        name_byte,
                        node_kind,
                    )
                };
                self.defs.push(def);
            } else if is_static && !private {
                let (kind, node_kind) = match (self.is_ts, fixed) {
                    (true, true) => (SymKind::Const, "public_field_definition"),
                    (true, false) => (SymKind::Var, "public_field_definition"),
                    (false, _) => (SymKind::Var, "field_definition"),
                };
                let def = self.raw_def(kind, &name, (start, self.last_end), name_byte, node_kind);
                self.defs.push(def);
            }
        }
        self.end_member(if value.is_none() && type_info.is_some() {
            Ends::Type
        } else {
            Ends::Expression
        })
    }

    /// `[key: string]: Value` from its bracket; returns both type texts.
    fn parse_index_signature(&mut self) -> SkimResult<(String, String)> {
        self.expect_punct(b'[')?;
        self.next_name()?;
        self.expect_punct(b':')?;
        let index = self.parse_type()?;
        self.expect_punct(b']')?;
        self.expect_punct(b':')?;
        let value = self.parse_type()?;
        Ok((
            self.slice(index.start, index.end).to_owned(),
            self.slice(value.start, value.end).to_owned(),
        ))
    }

    /// `interface_namespace_path` over the frame stack: module frames
    /// collect dotted name parts; a plain statement block stops the walk.
    fn namespace_path(&self) -> Option<Vec<String>> {
        let mut scopes: Vec<String> = Vec::new();
        let stack = self.frame_stack.iter().rev();
        for &index in stack {
            let frame = &self.frames[index];
            if let Some(name) = &frame.module_name {
                let parts: Vec<String> = name.split('.').map(|p| p.trim().to_owned()).collect();
                if parts.iter().any(String::is_empty) {
                    return None;
                }
                scopes.extend(parts);
                continue;
            }
            if frame.kind == FrameKind::StatementBlock && frame.module_name.is_none() {
                return None;
            }
        }
        scopes.reverse();
        Some(scopes)
    }

    fn parse_interface_stmt(&mut self, ambient: bool) -> SkimResult<()> {
        let start = self.next_code()?.start as usize;
        let name = self.next_name()?;
        if self.at_punct(b'<') {
            self.parse_type_params()?;
        }
        if self.eat_word("extends") {
            loop {
                self.parse_heritage_type(RefKind::Inherit)?;
                if !self.eat_punct(b',') {
                    break;
                }
            }
        }
        let body_start = self.expect_punct(b'{')?.start as usize;
        let members = self.parse_type_members(true)?;
        let result = typescript::agreed_result(members.iter().filter_map(|member| {
            let IfaceMember::Call(result) = member else {
                return None;
            };
            let result = result.map(|(from, to)| self.slice(from, to));
            Some(result.map_or_else(String::new, |text| engine::result_type(self.path, text)))
        }));
        self.returns.extend(result.map(|result| (start, result)));
        self.iface_members.push((start, members));
        let def = RawDef {
            body_start: Some(body_start),
            namespace_path: self.namespace_path(),
            ..self.wrapped_def(
                SymKind::Iface,
                name,
                (start, self.last_end),
                "interface_declaration",
                ambient,
            )
        };
        self.defs.push(def);
        Ok(())
    }

    /// Skips a semicolon that stands before a generic call signature only for the grammar.
    fn eat_overload_separator(&mut self) -> bool {
        let ahead = !self.overloads.is_empty()
            && self.peek_code().is_some_and(|token| {
                self.overloads
                    .binary_search(&(token.start as usize))
                    .is_ok()
            });
        if ahead && self.eat_punct(b';') {
            self.separated += 1;
            return true;
        }
        false
    }

    /// Members of an interface or object type up to the closing brace.
    fn parse_type_members(&mut self, interface: bool) -> SkimResult<Vec<IfaceMember>> {
        let mut members = Vec::new();
        self.eat_overload_separator();
        while !self.eat_punct(b'}') {
            let member = self.parse_type_member(interface)?;
            members.push(member);
            if self.eat_overload_separator() {
                self.overloaded = true;
            } else {
                self.end_member(Ends::Type)?;
            }
        }
        Ok(members)
    }

    fn parse_type_member(&mut self, interface: bool) -> SkimResult<IfaceMember> {
        let start = self.peek_code().ok_or(())?.start as usize;
        let construct = self.at_word("new") && (self.peek_punct2(b'(') || self.peek_punct2(b'<'));
        if construct {
            self.next_code()?;
        }
        if self.at_punct(b'(') || self.at_punct(b'<') {
            if self.at_punct(b'<') {
                self.parse_type_params()?;
            }
            self.expect_punct(b'(')?;
            self.type_level(Self::parse_params)?;
            self.expect_punct(b')')?;
            let result = if self.eat_punct(b':') {
                self.parse_return_type()?
            } else {
                None
            };
            return Ok(if construct {
                IfaceMember::Unnamed
            } else {
                IfaceMember::Call(result)
            });
        }
        let mapped_sign = self.at_punct(b'-') || self.at_punct(b'+');
        if mapped_sign {
            self.next_code()?;
        }
        if mapped_sign && !self.at_word("readonly") {
            return Err(());
        }
        if mapped_sign || self.at_word("readonly") && self.modifier_ahead() {
            self.next_code()?;
        }
        if self.at_punct(b'[') && self.peek2_is_word() {
            if self.peek_punct3(b':') {
                let (index, value) = self.parse_index_signature()?;
                return Ok(IfaceMember::Index(index, value));
            }
            if self
                .peek_code3()
                .is_some_and(|token| token.kind == Tok::Word && self.text(token) == "in")
            {
                self.parse_mapped_type()?;
                return Ok(IfaceMember::Unnamed);
            }
        }
        // `abstract` is no member name.
        if mapped_sign || self.at_word("abstract") {
            return Err(());
        }
        // `get key(): Row`, `set key(row: Row)`: methods of that name.
        let accessor = matches!(self.peek_word(), Some("get" | "set"))
            && self.modifier_ahead()
            && !self.newline_after_next();
        if accessor {
            self.next_code()?;
        }
        let token = *self.peek_code().ok_or(())?;
        let literal = match token.kind {
            Tok::Str | Tok::Rune => simple_field_name(self.text(&token)),
            Tok::Number => number_property_key(self.text(&token)).map(FieldName::Text),
            _ => None,
        };
        let (name_byte, word) = self.parse_member_name()?;
        if word.as_ref().is_some_and(|name| name.starts_with('#')) {
            return Err(());
        }
        let name_span = (name_byte, self.last_end);
        let name = word.clone().map(FieldName::Text).or(literal);
        let optional = self.eat_punct(b'?');
        if accessor && (optional || !self.at_punct(b'(')) {
            return Err(());
        }
        if self.at_punct(b'(') || self.at_punct(b'<') {
            if self.newline_before_next() {
                return Err(());
            }
            let tail = self.parse_method_tail(start, false)?;
            if tail.body_start.is_some() {
                return Err(());
            }
            let quoted = self.quoted_method(name_byte);
            if let Some((name_byte, word)) = word.map(|word| (name_byte, word)).or(quoted) {
                self.record_return(start, tail.return_type);
                let def = self.raw_def(
                    SymKind::Method,
                    &word,
                    (start, tail.end),
                    name_byte,
                    "method_signature",
                );
                self.defs.push(def);
            }
            return Ok(match name {
                Some(name) => IfaceMember::Named {
                    tag: if optional { 'o' } else { 'm' },
                    name: name.token(),
                    name_span,
                    span: (start, tail.end),
                    value: None,
                },
                None => IfaceMember::Unnamed,
            });
        }
        let type_info = if self.eat_punct(b':') {
            Some(self.parse_type()?)
        } else {
            None
        };
        let Some(name) = name else {
            return Ok(IfaceMember::Unnamed);
        };
        let member = IfaceMember::Named {
            tag: 'p',
            name: name.token(),
            name_span,
            span: (start, self.last_end),
            value: type_info
                .as_ref()
                .filter(|info| info.predefined)
                .map(|info| (self.slice(info.start, info.end).to_owned(), optional)),
        };
        if interface {
            let type_name = type_info
                .as_ref()
                .map(|info| self.field_type_text(info, optional))
                .unwrap_or_default();
            self.fields.push(RawField {
                name: Some(name),
                position: start,
                type_name,
            });
        }
        Ok(member)
    }

    /// `[K in Keys as Name]?: Value` from its bracket. The optional markers are grammar leaves
    /// of several bytes.
    fn parse_mapped_type(&mut self) -> SkimResult<()> {
        let open = self.expect_punct(b'[')?.start as usize;
        self.opaque.push(open);
        let name = self.next_name()?;
        if is_predefined_word(self.text(&name)) || self.text(&name) == "type" {
            return Err(());
        }
        self.emit_type_ref(self.text(&name), None, name.start as usize)?;
        self.next_code()?;
        self.parse_type()?;
        if self.eat_word("as") {
            self.parse_type()?;
        }
        self.expect_punct(b']')?;
        let signed = self.eat_punct(b'-') || self.eat_punct(b'+');
        if signed && (self.newline_before_next() || !self.at_punct(b'?')) {
            return Err(());
        }
        self.eat_punct(b'?');
        if self.newline_before_next() && self.at_punct(b':') {
            return Err(());
        }
        if self.eat_punct(b':') {
            self.parse_type()?;
        }
        Ok(())
    }

    fn newline_after_next(&self) -> bool {
        match (self.peek_code(), self.peek_code2()) {
            (Some(first), Some(second)) => second.line > first.line,
            _ => true,
        }
    }

    fn parse_type_alias_stmt(&mut self, ambient: bool) -> SkimResult<()> {
        let start = self.next_code()?.start as usize;
        let name = self.next_name()?;
        let first = self.refs.len();
        let parameters = if self.at_punct(b'<') {
            self.parse_type_params()?
        } else {
            smallvec::SmallVec::new()
        };
        self.expect_punct(b'=')?;
        self.parse_type()?;
        self.end_statement(Ends::Type)?;
        if !parameters.is_empty() {
            self.refs
                .extract_if(first.., |r| {
                    r.kind == RefKind::Type
                        && r.qualifier.is_none()
                        && parameters.contains(&r.name.as_str())
                })
                .for_each(drop);
        }
        let def = self.wrapped_def(
            SymKind::Alias,
            name,
            (start, self.last_end),
            "type_alias_declaration",
            ambient,
        );
        self.defs.push(def);
        Ok(())
    }

    fn parse_enum_stmt(&mut self, ambient: bool) -> SkimResult<()> {
        let start = self.peek_code().ok_or(())?.start as usize;
        self.eat_word("const");
        if !self.eat_word("enum") {
            return Err(());
        }
        let name = self.next_name()?;
        let body_start = self.expect_punct(b'{')?.start as usize;
        while !self.eat_punct(b'}') {
            let start = self.peek_code().ok_or(())?.start as usize;
            let (name_byte, member) = self.parse_member_name()?;
            let assigned = self.eat_punct(b'=');
            if assigned {
                self.bracketed(Self::parse_assignment_expr)?;
            }
            if let Some(member) = member {
                let node_kind = if assigned {
                    "enum_assignment"
                } else {
                    "property_identifier"
                };
                let range = (start, self.last_end);
                let def = self.raw_def(SymKind::Const, &member, range, name_byte, node_kind);
                self.defs.push(def);
            }
            if !self.eat_punct(b',') && !self.at_punct(b'}') {
                return Err(());
            }
        }
        let def = RawDef {
            body_start: Some(body_start),
            ..self.wrapped_def(
                SymKind::Enum,
                name,
                (start, self.last_end),
                "enum_declaration",
                ambient,
            )
        };
        self.defs.push(def);
        Ok(())
    }

    fn parse_namespace_stmt(&mut self, ambient: bool) -> SkimResult<()> {
        let start = self.next_code()?.start as usize;
        let name = self.next_name()?;
        while self.eat_punct(b'.') {
            self.next_name()?;
        }
        let text = self.slice(name.start as usize, self.last_end);
        if text.contains(|ch: char| ch.is_whitespace() || ch == '/') {
            return Err(());
        }
        let body_start = self.peek_code().ok_or(())?.start as usize;
        self.parse_block_of(Some(text.to_owned()), true)?;
        let def = RawDef {
            name: text.to_owned(),
            body_start: Some(body_start),
            ..self.wrapped_def(
                SymKind::Mod,
                name,
                (start, self.last_end),
                "internal_module",
                ambient,
            )
        };
        self.defs.push(def);
        Ok(())
    }

    fn parse_declare_stmt(&mut self) -> SkimResult<()> {
        let start = self.next_code()?.start as usize;
        if self.at_word("global") && self.peek_punct2(b'{') {
            self.next_code()?;
            return self.parse_ambient(start, None);
        }
        if self.at_word("module")
            && self
                .peek_code2()
                .is_some_and(|name| matches!(name.kind, Tok::Str | Tok::Rune))
        {
            let start = self.next_code()?.start as usize;
            let name = self.next_code()?;
            let name = self.text(&name).to_owned();
            return self.parse_ambient(start, Some(name));
        }
        if !self.declaration_ahead() {
            return Err(());
        }
        self.wrappers.push(start);
        self.parse_declaration(true, true)?;
        self.wrappers.pop();
        Ok(())
    }

    /// The body behind `declare global` or `declare module "x"`, which a module may lack.
    fn parse_ambient(&mut self, start: usize, module: Option<String>) -> SkimResult<()> {
        if self.in_ambient {
            return Err(());
        }
        let bodiless = module.is_some() && !self.at_punct(b'{');
        let at = self.ambient.len();
        self.ambient.push(Ambient {
            start,
            end: self.last_end,
            module,
            direct: self.at_program() && self.wrappers.is_empty(),
            interfaces: Vec::new(),
            complete: !bodiless,
            lines: Vec::new(),
        });
        if bodiless {
            return self.end_bare_statement();
        }
        self.in_ambient = true;
        let read = self.parse_block_as(None, true, false);
        self.in_ambient = false;
        read?;
        self.ambient[at].end = self.last_end;
        if self.ambient[at].lines == [self.line_at(start)] {
            // The engine gives the only declaration on the line the comment above the block.
            super::beyond_grammar();
        }
        Ok(())
    }

    /// Braced import or export specifiers: (name token, alias, type only).
    fn parse_specifiers(&mut self) -> SkimResult<Vec<(Token, Option<String>, bool)>> {
        self.expect_punct(b'{')?;
        let mut specifiers = Vec::new();
        while !self.eat_punct(b'}') {
            let type_only = self.at_word("type")
                && !self.peek_punct2(b',')
                && !self.peek_punct2(b'}')
                && !self.peek2_word("as");
            if type_only {
                self.next_code()?;
            } else if self.at_word("type") && self.peek2_word("as") {
                // `type as`, `type as as X`: ambiguous in the grammar.
                return Err(());
            }
            let name = self.next_code()?;
            self.specifier_name(&name)?;
            // A string names a binding only with an alias.
            if name.kind != Tok::Word && !self.at_word("as") {
                return Err(());
            }
            let alias = if self.eat_word("as") {
                let alias = self.next_code()?;
                Some(self.specifier_name(&alias)?.to_owned())
            } else {
                None
            };
            // Keywords the grammar accepts as a name.
            let keyword = |name: &str| {
                name != "default"
                    && if self.is_ts {
                        name == "typeof"
                    } else {
                        is_reserved_word(name)
                            && !matches!(name, "await" | "enum" | "undefined" | "yield")
                    }
            };
            if keyword(self.text(&name)) || alias.as_deref().is_some_and(keyword) {
                return Err(());
            }
            specifiers.push((name, alias, type_only));
            if !self.eat_punct(b',') && !self.at_punct(b'}') {
                return Err(());
            }
        }
        Ok(specifiers)
    }

    fn specifier_name(&self, token: &Token) -> SkimResult<&'a str> {
        if token.kind == Tok::Word {
            Ok(self.text(token))
        } else {
            self.unquoted(token)
        }
    }

    /// Module specifier with optional `with {...}` attributes.
    fn parse_source(&mut self) -> SkimResult<&'a str> {
        let token = self.next_code()?;
        let spec = self.unquoted(&token)?;
        if (self.at_word("with") || self.at_word("assert")) && self.peek_punct2(b'{') {
            self.next_code()?;
            self.parse_object_literal()?;
        }
        Ok(spec)
    }

    fn parse_import_stmt(&mut self) -> SkimResult<()> {
        let keyword = self.next_code()?;
        self.has_module_syntax |= self.at_program();
        self.has_module_statement |= self.at_program();
        let type_only = self.is_ts
            && self.at_word("type")
            && !self.peek_punct2(b',')
            && (!self.peek2_word("from")
                || self
                    .peek_code3()
                    .is_some_and(|token| self.text(token) == "from"));
        if type_only {
            self.next_code()?;
        }
        let mut names: Vec<(String, Option<String>, bool)> = Vec::new();
        let bare = self
            .peek_code()
            .is_some_and(|token| matches!(token.kind, Tok::Str | Tok::Rune));
        if !bare {
            let mut more = true;
            if self.peek_word().is_some() {
                let name = self.next_name()?;
                if self.is_ts && self.eat_punct(b'=') {
                    return self.parse_import_equals(&keyword, &name, type_only);
                }
                names.push((
                    "default".to_owned(),
                    Some(self.text(&name).to_owned()),
                    false,
                ));
                more = self.eat_punct(b',');
            }
            if more && self.eat_punct(b'*') {
                if !self.eat_word("as") {
                    return Err(());
                }
                let name = self.next_name()?;
                names.push(("*".to_owned(), Some(self.text(&name).to_owned()), false));
            } else if more {
                for (name, alias, type_only) in self.parse_specifiers()? {
                    names.push((self.specifier_name(&name)?.to_owned(), alias, type_only));
                }
            }
            if !self.eat_word("from") {
                return Err(());
            }
        }
        let spec = self.parse_source()?;
        self.end_bare_statement()?;
        self.import_statements
            .push((keyword.start as usize, self.last_end));
        let import = |alias: Option<String>, names: Vec<Name>, name_type_only: bool| Import {
            spec: spec.into(),
            alias: alias.map(Name::from),
            names,
            line: keyword.line,
            reexport: false,
            type_only: type_only || name_type_only,
        };
        if names.is_empty() {
            self.imports.push(import(None, Vec::new(), false));
        }
        for (name, alias, name_type_only) in names {
            self.imports
                .push(import(alias, vec![name.into()], name_type_only));
        }
        Ok(())
    }

    /// `import fs = require("fs")` and `import Row = shop.Row` behind the sign.
    fn parse_import_equals(
        &mut self,
        keyword: &Token,
        name: &Token,
        type_only: bool,
    ) -> SkimResult<()> {
        super::beyond_grammar();
        if self.at_word("require") && self.peek_punct2(b'(') {
            self.next_code()?;
            self.next_code()?;
            let spec = self.next_code()?;
            let spec = self.unquoted(&spec)?;
            self.expect_punct(b')')?;
            self.imports.push(Import {
                spec: spec.into(),
                alias: Some(self.text(name).into()),
                names: vec!["*".into()],
                line: keyword.line,
                reexport: false,
                type_only,
            });
        } else {
            self.next_name()?;
            while self.eat_punct(b'.') {
                self.next_name()?;
            }
        }
        self.end_bare_statement()?;
        self.import_statements
            .push((keyword.start as usize, self.last_end));
        Ok(())
    }

    fn parse_export_stmt(&mut self) -> SkimResult<()> {
        let keyword = self.next_code()?;
        // Decorators before `export` belong to the export statement.
        let start = self.decorated.take().unwrap_or(keyword.start as usize);
        self.has_module_statement |= self.at_program();
        if self.declaration_ahead() || self.at_word("declare") && self.peek2_is_word() {
            self.has_module_syntax |= self.at_program();
            self.wrappers.push(start);
            if self.at_word("declare") {
                self.parse_declare_stmt()?;
            } else {
                self.parse_declaration(false, true)?;
            }
            self.wrappers.pop();
            return Ok(());
        }
        if !self.at_program() && !self.at_ambient() {
            // A namespace lists its members; other exports there are left to the engine.
            if !self.at_punct(b'{') {
                return Err(());
            }
            return self.parse_export_clause_or_star(keyword.line, false);
        }
        self.has_module_syntax |= self.at_program();
        if self.eat_word("default") {
            return self.parse_export_default(start, keyword.line);
        }
        self.has_complex_export |= self.at_program();
        let type_only = self.is_ts && self.eat_word("type");
        self.parse_export_clause_or_star(keyword.line, type_only)
    }

    fn parse_export_default(&mut self, start: usize, line: u32) -> SkimResult<()> {
        let mut next = self.cursor().ok_or(())?;
        if self.at_word("async") {
            next = self.code_after(next).ok_or(())?;
        }
        let keyword = self.text(&self.tokens[next]);
        let mut name = self.code_after(next);
        if keyword == "function"
            && let Some(star) = name.filter(|&star| self.punct_at(star, b'*'))
        {
            name = self.code_after(star);
        }
        let named = name.is_some_and(|name| {
            self.tokens[name].kind == Tok::Word && !is_heritage(self.text(&self.tokens[name]))
        });
        if named && matches!(keyword, "function" | "class" | "abstract" | "interface") {
            let name = if keyword == "abstract" {
                name.and_then(|class| self.code_after(class))
            } else {
                name
            };
            let name = name.map(|name| self.text(&self.tokens[name]));
            self.imports.push(typescript::default_import(name, line));
            self.wrappers.push(start);
            self.parse_declaration(false, true)?;
            self.wrappers.pop();
            return Ok(());
        }
        self.has_complex_export |= self.at_program();
        let object = !self.is_ts && self.at_punct(b'{');
        if object {
            if self.default_object.is_some() {
                return Err(());
            }
            self.default_object = Some((
                self.tokens[next].start as usize,
                engine::DefaultObject::default(),
            ));
        }
        let value = self.nested(Self::parse_assignment_expr)?;
        if object && !matches!(value, Shape::Object { .. }) {
            self.default_object = None;
        }
        match &value {
            Shape::Ident { name, .. } => {
                self.imports
                    .push(typescript::default_import(Some(name), line));
            }
            Shape::Arrow { .. }
            | Shape::Function { .. }
            | Shape::Object { .. }
            | Shape::Class { .. } => {
                self.imports.push(typescript::default_import(None, line));
            }
            _ => {}
        }
        self.emit_value(&value)?;
        // `export default { m() {} }`: the object's methods sit inside the export statement,
        // but not through a `satisfies`/`as` assertion or another wrapping expression.
        if let Shape::Object { pair_methods } = &value {
            self.record_pairs(pair_methods);
            for method in pair_methods.iter() {
                if let Some(def) = self
                    .defs
                    .iter_mut()
                    .rev()
                    .find(|def| def.start == method.start && def.end == method.end)
                {
                    def.export_wrapper = true;
                }
            }
        }
        self.end_statement(Ends::Expression)
    }

    fn parse_export_clause_or_star(&mut self, line: u32, type_only: bool) -> SkimResult<()> {
        if self.eat_punct(b'*') {
            let alias = if self.eat_word("as") {
                let alias = self.next_code()?;
                Some(self.specifier_name(&alias)?.into())
            } else {
                None
            };
            if !self.eat_word("from") {
                return Err(());
            }
            let spec = self.parse_source()?;
            self.imports.push(Import {
                spec: spec.into(),
                alias,
                names: vec!["*".into()],
                line,
                reexport: true,
                type_only,
            });
            return self.end_bare_statement();
        }
        let specifiers = self.parse_specifiers()?;
        let spec = if self.at_word("from") {
            // A line break ends the statement for the grammar.
            if self.newline_before_next() {
                return Err(());
            }
            self.next_code()?;
            self.parse_source()?
        } else {
            ""
        };
        // Without a source the statement keyword does not reach the aliases.
        let type_only = type_only && !spec.is_empty();
        if specifiers.is_empty() && !spec.is_empty() {
            self.imports.push(Import {
                spec: spec.into(),
                alias: None,
                names: Vec::new(),
                line,
                reexport: true,
                type_only,
            });
        }
        for (name, alias, name_type_only) in specifiers {
            let text = self.specifier_name(&name)?;
            // `default` is a keyword of the JavaScript grammar, not a name.
            if name.kind == Tok::Word && (self.is_ts || text != "default") {
                self.emit_ref(RefKind::Value, text, None, name.start as usize, NO_ARITY)?;
            }
            self.imports.push(Import {
                spec: spec.into(),
                alias: alias.map(Name::from),
                names: vec![text.into()],
                line,
                reexport: true,
                type_only: type_only || name_type_only,
            });
        }
        self.end_bare_statement()
    }

    fn parse_for_stmt(&mut self) -> SkimResult<()> {
        let start = self.next_code()?.start as usize;
        self.eat_word("await");
        self.cond_depth += 1;
        self.loop_depth += 1;
        self.parse_for_inner(start)?;
        self.cond_depth -= 1;
        self.loop_depth -= 1;
        Ok(())
    }

    fn parse_for_inner(&mut self, for_start: usize) -> SkimResult<()> {
        self.expect_punct(b'(')?;
        let brackets = std::mem::replace(&mut self.in_brackets, true);
        if !matches!(self.peek_word(), Some("const" | "let" | "var")) {
            if self.peek2_word("in") {
                self.next_name()?;
                self.next_code()?;
                self.in_brackets = brackets;
                return self.parse_for_in_body(for_start, &PatternOut::default(), false, false);
            }
            if !self.at_punct(b';') {
                let target = self.nested(Self::parse_sequence)?;
                if self.at_word("of")
                    && matches!(
                        target,
                        Shape::Ident { .. } | Shape::Member { env: None, .. } | Shape::Target
                    )
                {
                    self.next_code()?;
                    self.in_brackets = brackets;
                    return self.parse_for_in_body(for_start, &PatternOut::default(), false, false);
                }
            }
            return self.parse_for_rest(brackets);
        }
        let keyword = self.next_code()?;
        let var = self.text(&keyword) == "var";
        let fixed = self.text(&keyword) == "const";
        let start = self.peek_code().ok_or(())?.start as usize;
        let pattern = self.parse_pattern();
        let pattern = pattern?;
        self.refuse_ended_declaration()?;
        if self.at_word("of") || self.at_word("in") {
            let of = self.at_word("of");
            self.next_code()?;
            self.in_brackets = brackets;
            return self.parse_for_in_body(for_start, &pattern, !var, of);
        }
        self.push_frame(FrameKind::For, keyword.start as usize);
        let scope = VarScope {
            fixed,
            var,
            top: false,
            ambient: false,
            local: false,
        };
        self.parse_declarator(scope, Some((start, pattern)))?;
        while self.eat_punct(b',') {
            self.parse_declarator(scope, None)?;
        }
        self.parse_for_rest(brackets)?;
        self.pop_frame(self.last_end);
        Ok(())
    }

    /// `; condition; step) body`.
    fn parse_for_rest(&mut self, brackets: bool) -> SkimResult<()> {
        self.expect_punct(b';')?;
        if !self.at_punct(b';') {
            self.nested(Self::parse_sequence)?;
        }
        self.expect_punct(b';')?;
        if !self.at_punct(b')') {
            self.nested(Self::parse_sequence)?;
        }
        self.expect_punct(b')')?;
        self.in_brackets = brackets;
        self.parse_stmt()
    }

    fn parse_for_in_body(
        &mut self,
        for_start: usize,
        pattern: &PatternOut,
        lexical: bool,
        of: bool,
    ) -> SkimResult<()> {
        let frame = self.push_frame(FrameKind::ForIn, for_start);
        if let Some(name) = pattern.name {
            self.frames[frame].body_start = name.start as usize;
        }
        self.record_pattern_locals(pattern, lexical, None, Some(frame));
        let right = self.bracketed(Self::parse_sequence)?;
        let mut binding = None;
        if lexical
            && of
            && let Some(name) = pattern.name
            && let Shape::Ident { name: range, .. } = &right
        {
            binding = Some(self.bindings.len());
            self.bindings.push(RawBind {
                name: self.text(&name).to_owned(),
                type_name: Some(format!("range:{range}")),
                type_info: None,
                call: false,
                try_result: false,
                declared: false,
                reassignment: false,
                position: for_start,
                line: self.line_at(for_start),
                vis: None,
                vis_local: false,
                vis_function_scoped: false,
                owner: self.owner_key(),
                conditional: true,
                in_loop: true,
            });
        }
        self.expect_punct(b')')?;
        let body_start = self.peek_code().ok_or(())?.start as usize;
        self.parse_stmt()?;
        let end = self.last_end;
        self.pop_frame(end);
        if let Some(binding) = binding {
            self.bindings[binding].vis = Some(Vis::ForIn(body_start, end));
        }
        Ok(())
    }

    /// `engine::signature_identity` over the tokens of a span: the node kind plus
    /// `:{len}:{fragment}` per leaf.
    fn signature_identity(
        &self,
        node_kind: &str,
        start: usize,
        end: usize,
        exclude: Option<(usize, usize)>,
    ) -> String {
        // No operator starts with `>`: nested type arguments close one leaf at a time, and
        // shift operators are opaque.
        const OPERATORS: &[&str] = &[
            "...", "===", "!==", "**=", "<<=", "&&=", "||=", "??=", "=>", "?.", "++", "--", "&&",
            "||", "??", "==", "!=", "<=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**",
            "<<",
        ];
        let opaque = self.opaque.partition_point(|&byte| byte < start);
        if self.opaque.get(opaque).is_some_and(|&byte| byte < end) {
            super::beyond_grammar();
        }
        let mut identity = node_kind.to_owned();
        let mut index = self
            .tokens
            .partition_point(|token| (token.start as usize) < start);
        while let Some(token) = self.tokens.get(index)
            && (token.end as usize) <= end
        {
            index += 1;
            let from = token.start as usize;
            if Self::is_comment(token)
                || exclude.is_some_and(|(start, end)| from >= start && from < end)
            {
                continue;
            }
            let mut to = token.end as usize;
            if token.kind == Tok::Punct {
                let length = OPERATORS
                    .iter()
                    .find(|operator| self.src[from..end].starts_with(**operator))
                    .map_or(1, |operator| operator.len());
                index += length - 1;
                to = from + length;
            }
            let fragment = self.slice(from, to);
            identity.push(':');
            identity.push_str(&fragment.len().to_string());
            identity.push(':');
            identity.push_str(fragment);
        }
        identity
    }

    fn end_line_of(&self, end: usize) -> u32 {
        if end == 0 {
            return 1;
        }
        let index = self.tokens.partition_point(|t| (t.start as usize) < end);
        let Some(token) = index.checked_sub(1).and_then(|i| self.tokens.get(i)) else {
            return 1;
        };
        let up_to = end.min(token.end as usize);
        let newlines = self
            .slice(token.start as usize, up_to)
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count() as u32;
        token.line + newlines
    }

    fn trails_code(&self, comment: &Token, next: u32) -> bool {
        let (start, end) = (
            comment.start as usize,
            comment.line + self.newlines(comment),
        );
        crate::extract::engine::trails_code(self.src.as_bytes(), start, end, next)
    }

    fn doc_comment_for(&self, def: &RawDef) -> String {
        if self.doc_kills.contains(&def.end) {
            return String::new();
        }
        let mut lines: Vec<String> = Vec::new();
        let mut index = self.token_index_at(def.anchor_start).unwrap_or(0);
        index = self.brace_anchor(index, def).unwrap_or(index);
        let mut expected = self.line_at(def.anchor_start);
        while let Some(previous) = index.checked_sub(1) {
            let token = self.tokens[previous];
            if Self::is_comment(&token) {
                let text = self.text(&token);
                if token.line + self.newlines(&token) + 1 < expected
                    || self.inner_comments.binary_search(&previous).is_ok()
                    || text.starts_with("//!")
                    || text.starts_with("/*!")
                {
                    break;
                }
                if !self.trails_code(&token, expected) {
                    lines.push(super::strip_comment(text));
                }
                index = previous;
            } else if let Ok(decorator) = self
                .decorators
                .binary_search_by_key(&(token.end as usize), |&(_, end)| end)
            {
                if token.line + self.newlines(&token) + 1 < expected {
                    break;
                }
                index = self
                    .token_index_at(self.decorators[decorator].0)
                    .unwrap_or(0);
            } else {
                // A separator has no node: a comment before it is a sibling as well.
                if matches!(self.text(&token), "," | ";")
                    && let Some(before) = previous.checked_sub(1)
                    && Self::is_comment(&self.tokens[before])
                    && !self.trails_code(&self.tokens[before], expected)
                    && self.inner_comments.binary_search(&before).is_err()
                {
                    super::beyond_grammar();
                }
                break;
            }
            expected = self.tokens[index].line;
        }
        lines.reverse();
        let joined = lines.join(" ");
        if !joined.is_empty() {
            return facts::first_sentence(&joined);
        }
        def.body_start
            .filter(|_| {
                matches!(
                    def.node_kind,
                    "function_declaration"
                        | "generator_function_declaration"
                        | "method_definition"
                        | "internal_module"
                        | "arrow_function"
                        | "function_expression"
                )
            })
            .and_then(|body| self.token_index_at(body))
            .filter(|&body| self.punct_at(body, b'{'))
            .and_then(|body| self.leading_string(body + 1))
            .map(|docstring| facts::first_sentence(&docstring))
            .unwrap_or_default()
    }

    /// The construct around a brace has a part in front of it: `add({`, `run() {`, `key: {`,
    /// `x = {`, `class Row {`. Documentation above it then belongs to the whole, never to the
    /// brace.
    fn stands_behind_a_sibling(&self, open: usize) -> bool {
        // Words that leave the brace the first part of what they start.
        const OPENING: [&str; 32] = [
            "return",
            "throw",
            "await",
            "yield",
            "typeof",
            "void",
            "delete",
            "else",
            "do",
            "try",
            "finally",
            "default",
            "export",
            "import",
            "case",
            "new",
            "in",
            "of",
            "instanceof",
            "class",
            "static",
            "extends",
            "implements",
            "keyof",
            "readonly",
            "async",
            "enum",
            "declare",
            "const",
            "let",
            "var",
            "if",
        ];
        let token = |back: usize| {
            let token = self.tokens.get(open.checked_sub(back)?)?;
            (!Self::is_comment(token)).then_some(token)
        };
        let (Some(last), Some(before)) = (token(1), token(2)) else {
            return false;
        };
        let names = |token: &Token| token.kind == Tok::Word && !OPENING.contains(&self.text(token));
        match (last.kind, self.text(last)) {
            (Tok::Word, _) => names(last),
            (Tok::Punct, ")" | "=" | ">" | ",") => true,
            (Tok::Punct, ":") => self.text(before) != "default",
            // Arguments of a call, a further part of a type or a condition.
            (Tok::Punct, "(" | "&" | "|") => {
                names(before) || matches!(self.text(before), ")" | "]" | "}" | ">")
            }
            _ => false,
        }
    }

    /// The only member of a brace that opens on its line takes the documentation above the whole
    /// construct; which construct that is needs the tree. A comment in front of the brace is a part
    /// of its own beside it, so the brace is the construct.
    fn brace_anchor(&self, index: usize, def: &RawDef) -> Option<usize> {
        let open = index
            .checked_sub(1)
            .filter(|&open| self.punct_at(open, b'{'))?;
        let line = self.line_at(def.start);
        if self.tokens[open].line != line {
            return None;
        }
        let mut close = self
            .tokens
            .partition_point(|token| (token.start as usize) < def.end);
        while self.punct_at(close, b',') || self.punct_at(close, b';') {
            close += 1;
        }
        if self.pairs[open] as usize != close || self.stands_behind_a_sibling(open) {
            return None;
        }
        let element = |at: Option<usize>, signs: &[u8]| {
            at.is_some_and(|at| signs.iter().any(|&sign| self.punct_at(at, sign)))
        };
        let before = (0..open)
            .rev()
            .find(|&at| !Self::is_comment(&self.tokens[at]));
        if before.is_some_and(|before| before + 1 < open)
            && element(before, b",([")
            && element(self.code_after(close), b",)]")
        {
            return Some(open);
        }
        let commented = self.tokens[..open]
            .iter()
            .rev()
            .take_while(|token| token.line + self.newlines(token) + 1 >= line)
            .any(|token| Self::is_comment(token) && !self.trails_code(token, line));
        if commented {
            super::beyond_grammar();
        }
        None
    }

    /// String statement at raw token `index`: a docstring for the engine.
    fn leading_string(&self, index: usize) -> Option<String> {
        let token = self.tokens.get(index)?;
        if !matches!(token.kind, Tok::Str | Tok::Rune) {
            return None;
        }
        // An explicit semicolon terminates the string statement even after comments
        // or line breaks: the grammar extends the statement over the extras between.
        let explicit = self.tokens[index + 1..]
            .iter()
            .find(|next| !Self::is_comment(next))
            .is_some_and(|next| {
                next.kind == Tok::Punct && self.src.as_bytes()[next.start as usize] == b';'
            });
        let closed = explicit
            || self.punct_at(index + 1, b';')
            || self
                .automatic_semicolon(index + 1, token.end as usize, Ends::Expression)
                .is_some();
        closed.then(|| {
            self.text(token)
                .trim_matches(|ch| ch == '"' || ch == '\'')
                .to_owned()
        })
    }

    fn file_doc_text(&self) -> String {
        // The engine starts at the first node, and that is the `#!` line.
        if self.src.starts_with("#!") {
            return String::new();
        }
        let lines: Vec<String> = self
            .tokens
            .iter()
            .take_while(|token| Self::is_comment(token))
            .map(|token| {
                let text = self.text(token);
                super::strip_comment(text.trim_start_matches("//!").trim_start_matches("/*!"))
            })
            .collect();
        let text = if lines.is_empty() {
            self.leading_string(0).unwrap_or_default()
        } else {
            lines.join(" ")
        };
        facts::clip_space(&text, 400)
    }

    /// `js_bound`: a local or definition `name` whose enclosing scope
    /// contains `position`, or an import of that name anywhere.
    fn js_bound(&self, name: &str, position: usize) -> bool {
        let encloses = |skim: &Self, mut frame_idx: usize| -> bool {
            loop {
                let frame = &skim.frames[frame_idx];
                if !frame.signature
                    && matches!(
                        frame.kind,
                        FrameKind::StatementBlock
                            | FrameKind::FunctionExpr
                            | FrameKind::FunctionDecl
                            | FrameKind::Arrow
                            | FrameKind::GeneratorFn
                            | FrameKind::Method
                            | FrameKind::Catch
                            | FrameKind::ForIn
                    )
                {
                    return frame.start <= position && position < frame.end;
                }
                match frame.parent {
                    Some(parent) => frame_idx = parent,
                    None => return true,
                }
            }
        };
        self.locals
            .iter()
            .any(|local| local.name == name && encloses(self, local.frame))
            || self
                .defs
                .iter()
                .any(|def| def.name == name && encloses(self, def.frame))
            // Raw imports bind by alias only: the TS/JS queries capture no
            // `@import.name` for statements (tree expansion happens later).
            || self
                .imports
                .iter()
                .any(|import| import.names.is_empty() && import.alias.as_deref() == Some(name))
    }

    fn local_bounds(&self, local: &Local) -> Option<(usize, usize, usize)> {
        let mut frame_idx = local.frame;
        loop {
            let frame = &self.frames[frame_idx];
            if frame.kind == FrameKind::Catch && local.catch_param_of == Some(frame_idx) {
                return Some((frame.body_start, frame.body_end, frame_idx));
            }
            if frame.kind == FrameKind::ForIn
                && local.forin_left_of == Some(frame_idx)
                && local.byte == frame.body_start
            {
                return Some((frame.start, frame.end, frame_idx));
            }
            if matches!(
                frame.kind,
                FrameKind::FunctionExpr | FrameKind::Arrow | FrameKind::GeneratorFn
            ) {
                return Some((frame.start, frame.end, frame_idx));
            }
            if !frame.signature && matches!(frame.kind, FrameKind::FunctionDecl | FrameKind::Method)
            {
                return None;
            }
            {
                let parent = frame.parent?;
                frame_idx = parent
            }
        }
    }

    fn assemble(mut self, hooks: &Hooks) -> Option<Parsed> {
        self.dynamic_names.append(&mut self.modules.names);
        let modules = &self.modules;
        self.defs.retain(|def| !modules.binds(def.name_byte));
        // `const run = require("./run")` in a function imports as well.
        self.locals.retain(|local| !modules.binds(local.byte));
        // `const { kindOf } = utils` with `import utils`: the names come from the module.
        let owned = self.parts.iter().filter(|part| part.local);
        let owned: Vec<(&str, &RawPart)> = owned
            .filter_map(|part| match &part.owner {
                Owner::Named(owner) => Some((owner.as_str(), part)),
                Owner::Object(_) => None,
            })
            .collect();
        if !owned.is_empty() {
            let imported: HashSet<&str> = typescript::imported_names(&self.imports).collect();
            let foreign: HashSet<usize> = owned
                .iter()
                .filter(|(owner, _)| imported.contains(owner))
                .flat_map(|(_, part)| part.names.iter().map(|(_, name)| name.start as usize))
                .collect();
            self.defs
                .retain(|def| def.export_wrapper || !foreign.contains(&def.name_byte));
        }
        // Rewritten callback candidates join the bindings; the rest never had a type.
        let rewritten = std::mem::take(&mut self.callback_candidates);
        self.bindings.extend(
            rewritten
                .into_iter()
                .filter(|binding| binding.type_name.is_some()),
        );
        // Resolve deferred typed binding names now that the file is whole.
        let pending: Vec<(usize, TypeInfo)> = self
            .bindings
            .iter()
            .enumerate()
            .filter_map(|(index, binding)| {
                binding
                    .type_info
                    .clone()
                    .filter(|_| binding.type_name.is_none())
                    .map(|info| (index, info))
            })
            .collect();
        for (index, info) in pending {
            let resolved = self.resolved_binding_type(&info);
            self.bindings[index].type_name = Some(resolved);
        }
        // Env retain: assigned names and bound `process` reads vanish.
        let mut envs = std::mem::take(&mut self.envs);
        envs.retain(|env| !self.js_bound("process", env.byte));
        self.envs = envs;
        // Test retain pass 1: shadowed `it`/`test` callees are not tests.
        let (tests, defs) = std::mem::take(&mut self.defs)
            .into_iter()
            .partition(|def| def.test_declaration);
        self.defs = defs;
        let mut tests: Vec<RawDef> = tests;
        tests.retain(|def| !self.js_bound(def.test_callee_name, def.test_callee_byte));
        // Setup suites from retained tests.
        let test_suites: HashSet<usize> = tests
            .iter()
            .filter_map(|def| def.suite_span.map(|span| span.0))
            .collect();
        let mut setup_suites: HashMap<usize, String> = HashMap::default();
        let mut setup_envs: Vec<usize> = Vec::new();
        let mut setup_titles: Vec<(usize, String)> = Vec::new();
        for (env_index, env) in self.envs.iter().enumerate() {
            if env.write
                && !env.read
                && let Some(callback_frame) = env.mark
                && let Some(hook) = self
                    .hook_calls
                    .iter()
                    .rev()
                    .find(|hook| hook.callback_start == self.frames[callback_frame].start)
                && let Some(suite_idx) = self.frames[hook.body_block_frame].parent
                && matches!(
                    self.frames[suite_idx].kind,
                    FrameKind::FunctionExpr | FrameKind::Arrow
                )
                && let Some((_, title)) = self
                    .suites
                    .iter()
                    .find(|(start, _)| *start == self.frames[suite_idx].start)
                && test_suites.contains(&self.frames[suite_idx].start)
                && !self.js_bound(&hook.hook_name, hook.hook_byte)
                && !self.js_bound("describe", self.frames[suite_idx].start)
            {
                setup_titles.push((self.frames[suite_idx].start, title.clone()));
                setup_envs.push(env_index);
            }
        }
        for (suite_start, title) in setup_titles {
            setup_suites.entry(suite_start).or_insert(title);
        }
        for env_index in setup_envs {
            self.envs[env_index].setup = true;
        }
        let mut suites: Vec<RawDef> = Vec::new();
        for (suite_start, title) in &setup_suites {
            let Some(frame) = self.frames.iter().find(|frame| {
                frame.start == *suite_start
                    && matches!(frame.kind, FrameKind::Arrow | FrameKind::FunctionExpr)
            }) else {
                continue;
            };
            let node_kind = if frame.kind == FrameKind::Arrow {
                "arrow_function"
            } else {
                "function_expression"
            };
            suites.push(self.raw_def(
                SymKind::Mod,
                title,
                (frame.start, frame.end),
                frame.start,
                node_kind,
            ));
        }
        // Test retain pass 2: inside a setup suite or an env access.
        let mut env_positions: Vec<usize> = self.envs.iter().map(|env| env.byte).collect();
        env_positions.sort_unstable();
        tests.retain(|def| {
            if def
                .suite_span
                .is_some_and(|span| setup_suites.contains_key(&span.0))
            {
                return true;
            }
            env_positions
                .get(env_positions.partition_point(|&pos| pos < def.start))
                .is_some_and(|&pos| pos < def.end)
        });
        self.defs.append(&mut tests);
        self.defs.append(&mut suites);
        // Repeated interfaces need group identities the skim does not prove.
        {
            let mut counts: HashMap<(Vec<String>, String), usize> = HashMap::default();
            for def in &self.defs {
                if def.kind == SymKind::Iface
                    && def.node_kind == "interface_declaration"
                    && let Some(ns) = &def.namespace_path
                {
                    *counts.entry((ns.clone(), def.name.clone())).or_default() += 1;
                }
            }
            if counts.values().any(|&count| count > 1) {
                gate("repeated interface");
                return None;
            }
        }
        self.unprove_rebound_bindings();
        self.assemble_facts(hooks)
    }

    fn unprove_rebound_bindings(&mut self) {
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::default();
        for (index, binding) in self.bindings.iter().enumerate() {
            by_name
                .entry(binding.name.as_str())
                .or_default()
                .push(index);
        }
        let mut unproven: Vec<usize> = Vec::new();
        for indices in by_name.values().filter(|indices| indices.len() > 1) {
            let kind_of = |index: usize| {
                (
                    self.bindings[index].type_name.clone(),
                    self.bindings[index].call,
                )
            };
            if indices
                .iter()
                .all(|&index| kind_of(index) == kind_of(indices[0]))
            {
                continue;
            }
            for &index in indices {
                let binding = &self.bindings[index];
                let reached = indices.iter().any(|&other| {
                    other != index
                        && self.bindings[other].owner == binding.owner
                        && kind_of(other) != kind_of(index)
                        && if self.bindings[other].position < binding.position {
                            binding.conditional
                        } else {
                            self.bindings[other].in_loop
                        }
                });
                if reached {
                    unproven.push(index);
                }
            }
        }
        for index in unproven {
            self.bindings[index].declared = false;
        }
    }

    fn assemble_facts(mut self, hooks: &Hooks) -> Option<Parsed> {
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by_key(|def| (def.start, usize::MAX - def.end));
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        // Repeated interface counts for header/member identities.
        let mut iface_counts: HashMap<(Vec<String>, String), usize> = HashMap::default();
        if self.is_ts {
            for def in &defs {
                if def.kind == SymKind::Iface
                    && def.node_kind == "interface_declaration"
                    && let Some(ns) = &def.namespace_path
                {
                    *iface_counts
                        .entry((ns.clone(), def.name.clone()))
                        .or_default() += 1;
                }
            }
        }
        let context = engine::FileContext {
            path: self.path,
            package: None,
        };
        let mut symbols: Vec<crate::domain::facts::Symbol> = Vec::with_capacity(defs.len());
        let mut source_identities: Vec<SourceIdentity> = Vec::new();
        let mut ambient_interfaces: Vec<AmbientInterface> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            let (start, _) = ranges[index];
            while let Some(&top) = stack.last() {
                if ranges[top].1 <= start {
                    stack.pop();
                } else {
                    break;
                }
            }
            let parent = stack.last().copied();
            stack.push(index);
            let mut kind = def.kind;
            let parent_is_type = parent.is_some_and(|p| symbols[p].kind().is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(symbols[p].kind(), SymKind::Fn | SymKind::Method));
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            let owner = def.owner.clone().or_else(|| {
                parent
                    .filter(|&p| kind == SymKind::Method && symbols[p].kind().is_type())
                    .map(|p| symbols[p].name.to_string())
            });
            let inherited = parent.map_or(0, |p| symbols[p].flags & facts::FLAG_TEST);
            let node_text = self.slice(def.start, def.end);
            let definition = engine::Definition {
                node_kind: def.node_kind,
                kind,
                name: &def.name,
                text: node_text,
                decorations: "",
                test_declaration: def.test_declaration,
                inherited,
                parent: parent.map(|p| (symbols[p].kind(), symbols[p].exported)),
                in_trait_impl: false,
                export_wrapper: def.export_wrapper,
            };
            let exported = (hooks.exported)(&definition);
            let flags = (hooks.flags)(&definition, &context) | inherited;
            let prefix = if typescript::is_member_node(def.node_kind) {
                ""
            } else {
                (hooks.signature_prefix)(kind, node_text)
            };
            let value = def.value_body.unwrap_or(def.end);
            let written = typescript::header(
                self.slice(def.start, def.body_start.unwrap_or(value)),
                def.body_start.is_none().then(|| self.slice(value, def.end)),
                kind,
            );
            let written = typescript::compact(format!("{prefix}{written}"), &def.name, 160);
            let signature = facts::clip(&engine::compact_parameters(&written, &def.name, 160), 160);
            let line = self.line_at(if kind == SymKind::Alias {
                def.name_byte
            } else {
                def.start
            });
            let symbol_index = symbols.len();
            symbols.push(crate::domain::facts::Symbol {
                kind: Some(kind),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.unwrap_or_default().into(),
                line,
                end_line: self.end_line_of(def.end),
                signature: signature.into(),
                doc: self.doc_comment_for(def).into(),
                terms: String::new().into(),
                exported,
                flags,
            });
            if def.node_kind == "type_alias_declaration"
                && let Some(block) = def.block_frame.map(|frame| &self.frames[frame])
                && block.kind == FrameKind::StatementBlock
                && block.module_name.is_none()
                && !block.ambient
                && let Ok(index) = u32::try_from(symbol_index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Symbol,
                    index,
                    identity: format!("ts-local:{}:{}", block.start, block.end),
                });
            } else if def.node_kind == "type_alias_declaration"
                && let Some(identity) = engine::alias_identity(self.slice(def.start, def.end))
                && let Ok(index) = u32::try_from(symbol_index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Symbol,
                    index,
                    identity,
                });
            }
            if def.module_exports_fn
                && let Ok(index) = u32::try_from(symbol_index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Symbol,
                    index,
                    identity: format!("js-expression:{}:{}", def.start, def.end),
                });
            }
            if self.is_ts
                && kind == SymKind::Fn
                && parent.is_none()
                && exported
                && matches!(def.node_kind, "function_declaration" | "function_signature")
                && let Some(signature) = self
                    .signature_identity("", def.start, def.body_start.unwrap_or(def.end), None)
                    .strip_prefix(':')
            {
                let signature = if def.node_kind == "function_signature" {
                    signature.strip_suffix(":1:;").unwrap_or(signature)
                } else {
                    signature
                };
                if let Ok(index) = u32::try_from(symbol_index) {
                    source_identities.push(SourceIdentity {
                        kind: SourceIdentityKind::Symbol,
                        index,
                        identity: format!(
                            "{}{}",
                            facts::TYPESCRIPT_CALLABLE_IDENTITY_PREFIX,
                            signature
                        ),
                    });
                }
            }
            let ambient = |block: &Ambient| block.interfaces.contains(&def.start);
            if kind == SymKind::Iface
                && self.ambient.iter().any(ambient)
                && let Ok(index) = u32::try_from(symbol_index)
            {
                let members = self
                    .iface_members
                    .iter()
                    .find(|(start, _)| *start == def.start)
                    .and_then(|(_, members)| self.interface_member_identity(members));
                ambient_interfaces.push(AmbientInterface {
                    start: def.start,
                    index,
                    header: self.signature_identity(
                        def.node_kind,
                        def.start,
                        def.body_start.unwrap_or(def.end),
                        None,
                    ),
                    members,
                });
            }
            if kind == SymKind::Iface
                && self.is_ts
                && let Some(ns) = &def.namespace_path
            {
                let repeated = iface_counts
                    .get(&(ns.clone(), def.name.clone()))
                    .is_some_and(|&count| count > 1);
                let top_level = parent.is_none() && ns.is_empty();
                if (top_level || exported || repeated)
                    && let Ok(index) = u32::try_from(symbol_index)
                {
                    source_identities.push(SourceIdentity {
                        kind: SourceIdentityKind::InterfaceHeader,
                        index,
                        identity: self.signature_identity(
                            def.node_kind,
                            def.start,
                            def.body_start.unwrap_or(def.end),
                            None,
                        ),
                    });
                    if let Some(members) = self
                        .iface_members
                        .iter()
                        .find(|(start, _)| *start == def.start)
                        .map(|(_, members)| members)
                        && let Some(identity) = self.interface_member_identity(members)
                    {
                        source_identities.push(SourceIdentity {
                            kind: SourceIdentityKind::InterfaceMembers,
                            index,
                            identity,
                        });
                    }
                }
            }
        }
        // Scope lookup over the sorted ranges, mirroring the engine.
        let parents: Vec<Option<u32>> = symbols.iter().map(|symbol| symbol.parent).collect();
        let scope_of = |position: usize| -> Option<u32> {
            let after = ranges.partition_point(|&(start, _)| start <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                    return u32::try_from(candidate).ok();
                }
                candidate = parents[candidate]? as usize;
            }
        };
        let bound =
            typescript::bind_dynamic_names(&self.dynamic_names, &mut self.imports, &symbols);
        if !bound.is_empty() {
            let free = |position: usize| bound.binary_search(&position).is_err();
            self.locals.retain(|local| free(local.byte));
            self.bindings.retain(|raw| free(raw.position));
            for part in &mut self.parts {
                part.names.retain(|(_, name)| free(name.start as usize));
            }
        }
        // References: priority merge per name node, builtins, locals.
        let parts = self.bind_parts();
        let mut refs = self.assemble_refs(&defs, &symbols, &scope_of, hooks, &parts);
        refs.sort_by(|a, b| {
            (
                a.reference.line,
                &a.reference.name,
                a.reference.kind,
                &a.reference.qualifier,
                a.reference.scope,
                a.position,
            )
                .cmp(&(
                    b.reference.line,
                    &b.reference.name,
                    b.reference.kind,
                    &b.reference.qualifier,
                    b.reference.scope,
                    b.position,
                ))
        });
        let mut final_refs: Vec<Ref> = Vec::with_capacity(refs.len());
        for (index, entry) in refs.into_iter().enumerate() {
            if let (Some(identity), Ok(reference_index)) = (entry.identity, u32::try_from(index)) {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Reference,
                    index: reference_index,
                    identity,
                });
            }
            final_refs.push(entry.reference);
        }
        // Imports sort and the export-clause marking pass.
        let mut facts_imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut facts_imports);
        engine::mark_local_exports(&facts_imports, &mut symbols);
        let mut stated = super::super::js_types::read(
            self.path,
            self.written.as_bytes(),
            Some(&self.tokens),
            &symbols,
            &scope_of,
        );
        // A name of a loaded module is an import, no value to follow.
        let free = |binding: &Binding| bound.binary_search(&(binding.value_byte as usize)).is_err();
        stated.bindings.retain(free);
        source_identities.extend(stated.handed.identity());
        let fields = stated.fields.into_iter();
        self.fields
            .extend(fields.map(|(position, name, type_name)| RawField {
                name: Some(FieldName::Text(name)),
                position,
                type_name,
            }));
        let facts_bindings = self.assemble_bindings(
            &symbols,
            &scope_of,
            &facts_imports,
            &final_refs,
            stated.bindings,
        );
        final_refs.extend(stated.refs);
        if let Some((_, object)) = self.default_object.take()
            && let Some(identity) = object.identity()
        {
            source_identities.push(identity);
        }
        source_identities.extend(std::mem::take(&mut self.member_values).identity());
        let facts_fields = self.assemble_fields(&symbols, &scope_of);
        let facts_envs = self.assemble_envs(&scope_of);
        super::super::js_types::add_imports(self.path, self.src.as_bytes(), &mut facts_imports);
        std::mem::take(&mut self.modules).finish(
            &mut symbols,
            &mut facts_imports,
            &mut source_identities,
        );
        // File-level TypeScript identities.
        if self.is_ts {
            let module_syntax = if [".d.ts", ".d.mts", ".d.cts", ".d.ets"]
                .iter()
                .any(|suffix| {
                    self.path.len() >= suffix.len()
                        && self.path[self.path.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
                }) {
                "declaration"
            } else if self.has_module_syntax {
                "indicator"
            } else if self.has_element {
                "jsx"
            } else {
                "none"
            };
            source_identities.push(SourceIdentity {
                kind: SourceIdentityKind::TypeScriptModuleSyntax,
                index: 0,
                identity: module_syntax.to_owned(),
            });
            let scope = self.scope(
                &ambient_interfaces,
                &ranges,
                &mut symbols,
                &mut source_identities,
            );
            source_identities.push(SourceIdentity {
                kind: SourceIdentityKind::TypeScriptScope,
                index: 0,
                identity: scope.to_owned(),
            });
            let globals = self.ambient.iter().any(|block| block.module.is_none());
            if globals {
                let proven = module_syntax != "declaration"
                    && self.global_evidence(&ambient_interfaces, &mut source_identities);
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::TypeScriptGlobalAugmentationScope,
                    index: 0,
                    identity: if proven { "complete" } else { "unproven" }.to_owned(),
                });
            }
            if self.has_complex_export {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::TypeScriptComplexExports,
                    index: 0,
                    identity: "complex".to_owned(),
                });
            }
        }
        source_identities.sort_unstable_by_key(|identity| (identity.kind, identity.index));
        let source_identities =
            (!source_identities.is_empty()).then(|| source_identities.into_boxed_slice());
        Some(Parsed {
            facts: Facts {
                package: None,
                symbols,
                imports: facts_imports,
                refs: final_refs,
                julia_builtin_calls: Vec::new(),
                julia_call_arguments: Vec::new(),
                source_identities,
                bindings: facts_bindings,
                envs: facts_envs,
                fields: facts_fields,
                variant_fields: Vec::new(),
                doc: self.file_doc_text(),
                entry: false,
                coverage: crate::domain::facts::Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        })
    }

    /// What is known about the names that this file gives to other files.
    fn scope(
        &self,
        interfaces: &[AmbientInterface],
        ranges: &[(usize, usize)],
        symbols: &mut [facts::Symbol],
        identities: &mut Vec<SourceIdentity>,
    ) -> &'static str {
        if self.tokens.iter().any(|token| self.is_reference(token)) {
            return "incomplete";
        }
        if self.ambient.is_empty() {
            return "clear";
        }
        if let Some(evidence) = self.module_evidence(interfaces, symbols) {
            for entry in evidence {
                if entry.kind == SourceIdentityKind::TypeScriptAugmentation {
                    symbols[entry.index as usize].flags |= facts::FLAG_TYPESCRIPT_AUGMENTATION;
                }
                identities.push(entry);
            }
            return "augmentations";
        }
        for (index, (symbol, range)) in (0u32..).zip(symbols.iter().zip(ranges)) {
            let block = self
                .ambient
                .iter()
                .find(|block| block.start <= range.0 && range.1 <= block.end);
            if let Some(block) = block.filter(|_| symbol.parent.is_none()) {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::TypeScriptAmbient,
                    index,
                    identity: block.module.as_ref().map_or_else(
                        || "global".to_owned(),
                        |module| format!("module:{}", module.trim_matches(['"', '\''])),
                    ),
                });
            }
        }
        "augmentation"
    }

    /// `declare module "./other" { interface Row { .. } }`: the interfaces that extend those of
    /// other files, or `None` if one block of the file does anything else.
    fn module_evidence(
        &self,
        interfaces: &[AmbientInterface],
        symbols: &[facts::Symbol],
    ) -> Option<Vec<SourceIdentity>> {
        if !self.has_module_statement {
            return None;
        }
        let mut evidence = Vec::new();
        for block in &self.ambient {
            let written = block.module.as_ref()?;
            let quote = written.chars().next()?;
            let spec = written.strip_prefix(quote)?.strip_suffix(quote)?;
            let relative = spec.starts_with("./") || spec.starts_with("../");
            let plain = !spec.contains('\\') && !spec.chars().any(char::is_control);
            if !(block.direct && block.complete && relative && plain) {
                return None;
            }
            for &start in &block.interfaces {
                let found = interfaces.iter().find(|found| found.start == start)?;
                symbols[found.index as usize]
                    .parent
                    .is_none()
                    .then_some(())?;
                found.state(
                    SourceIdentityKind::TypeScriptAugmentation,
                    spec,
                    &mut evidence,
                )?;
            }
        }
        (!evidence.is_empty()).then_some(evidence)
    }

    /// States the interfaces of every `declare global`, if these hold nothing else.
    fn global_evidence(
        &self,
        interfaces: &[AmbientInterface],
        identities: &mut Vec<SourceIdentity>,
    ) -> bool {
        let mut evidence = Vec::new();
        for block in self.ambient.iter().filter(|block| block.module.is_none()) {
            let stated = block.complete
                && block.interfaces.iter().all(|&start| {
                    interfaces
                        .iter()
                        .find(|found| found.start == start)
                        .and_then(|found| {
                            let kind = SourceIdentityKind::TypeScriptGlobalAugmentation;
                            found.state(kind, "global", &mut evidence)
                        })
                        .is_some()
                });
            if !stated {
                return false;
            }
        }
        identities.append(&mut evidence);
        true
    }

    fn interface_member_identity(&self, members: &[IfaceMember]) -> Option<String> {
        use std::fmt::Write as _;
        let mut identity = String::from("interface_members:");
        for member in members {
            match member {
                IfaceMember::Call(_) | IfaceMember::Unnamed => return None,
                IfaceMember::Index(index, value) => {
                    if !matches!(index.as_str(), "string" | "number")
                        || !matches!(
                            value.as_str(),
                            "string" | "number" | "boolean" | "any" | "unknown"
                        )
                    {
                        return None;
                    }
                    let _ = write!(identity, "i{}:{index}{}:{value}", index.len(), value.len());
                }
                IfaceMember::Named {
                    tag,
                    name,
                    name_span,
                    span,
                    value,
                } => {
                    // Between the colon and the type a comment is the first part of the type.
                    let simple = matches!(
                        value,
                        Some((value, _)) if matches!(value.as_str(), "string" | "number" | "boolean")
                    );
                    if *tag == 'p' && simple && self.has_comment(span.0, span.1) {
                        super::beyond_grammar();
                    }
                    let (kind, value) = if *tag == 'p' {
                        let value = match value {
                            Some((value, optional))
                                if matches!(value.as_str(), "string" | "number" | "boolean") =>
                            {
                                let presence = if *optional { "optional" } else { "required" };
                                format!("{presence}:{value}")
                            }
                            _ => "unsupported".to_owned(),
                        };
                        ("property_signature", value)
                    } else {
                        ("method_signature", "function".to_owned())
                    };
                    let signature = self.signature_identity(kind, span.0, span.1, Some(*name_span));
                    let _ = write!(
                        identity,
                        "{tag}{}:{name}{}:{signature}v{}:{name}{}:{value}",
                        name.len(),
                        signature.len(),
                        name.len(),
                        value.len()
                    );
                }
            }
        }
        Some(identity)
    }

    fn assemble_refs(
        &self,
        defs: &[RawDef],
        symbols: &[crate::domain::facts::Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
        hooks: &Hooks,
        parts: &[Part],
    ) -> Vec<AssembledRef> {
        // Priority merge per name-node byte (engine keys refs by node id).
        let mut merged: HashMap<usize, RawRef> = HashMap::default();
        let mut order: Vec<usize> = Vec::new();
        for raw in &self.refs {
            use std::collections::hash_map::Entry;
            match merged.entry(raw.byte) {
                Entry::Occupied(mut entry) => {
                    if ref_priority(raw.kind) >= ref_priority(entry.get().kind) {
                        entry.insert(raw.clone());
                    }
                }
                Entry::Vacant(entry) => {
                    order.push(raw.byte);
                    entry.insert(raw.clone());
                }
            }
        }
        let owners = typescript::member_owners(&self.imports, symbols);
        let module_values = typescript::module_values(&owners, symbols);
        for &(start, end, frame) in &self.names {
            let name = self.slice(start as usize, end as usize);
            // `case Kind.FIELD`: the member is read as well.
            if owners.contains(name)
                && let Some(range) = typescript::read_member(self.src.as_bytes(), end as usize)
                && let std::collections::hash_map::Entry::Vacant(entry) = merged.entry(range.start)
            {
                order.push(range.start);
                entry.insert(RawRef {
                    kind: RefKind::Value,
                    name: self.slice(range.start, range.end).into(),
                    qualifier: Some(name.into()),
                    byte: range.start,
                    line: self.line_at(range.start),
                    arity: NO_ARITY,
                    frame: frame as usize,
                    identity: None,
                });
            }
            if module_values.contains(name)
                && let std::collections::hash_map::Entry::Vacant(entry) =
                    merged.entry(start as usize)
            {
                order.push(start as usize);
                entry.insert(RawRef {
                    kind: RefKind::Value,
                    name: name.into(),
                    qualifier: None,
                    byte: start as usize,
                    line: self.line_at(start as usize),
                    arity: NO_ARITY,
                    frame: frame as usize,
                    identity: None,
                });
            }
        }
        let def_name_bytes: HashSet<usize> = defs.iter().map(|def| def.name_byte).collect();
        let local_functions: HashSet<String> = symbols
            .iter()
            .filter(|symbol| {
                symbol.kind == Some(SymKind::Fn)
                    || (symbol.kind == Some(SymKind::Method)
                        && symbol.parent.is_some_and(|parent| {
                            symbols[parent as usize].kind == Some(SymKind::Mod)
                        }))
            })
            .map(|symbol| symbol.name.to_string())
            .collect();
        let own_names = typescript::own_names(&self.imports, symbols);
        let mut assembled: Vec<AssembledRef> = Vec::new();
        for byte in order {
            if def_name_bytes.contains(&byte) {
                continue;
            }
            let raw = &merged[&byte];
            let builtin = raw.qualifier.is_none() && (hooks.builtin)(&raw.name);
            let name = raw.name.as_str();
            if builtin && !local_functions.contains(name) && !own_names.contains(name) {
                continue;
            }
            assembled.push(AssembledRef {
                reference: Ref {
                    kind: raw.kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope: scope_of(raw.byte),
                    line: raw.line,
                    byte: u32::try_from(raw.byte).unwrap_or(facts::NO_BYTE),
                    arity: raw.arity,
                },
                identity: raw.identity.clone(),
                position: raw.byte,
            });
        }
        // RawRef needs its frame for the locals walk: carry it alongside.
        let frames: HashMap<usize, usize> = assembled
            .iter()
            .map(|entry| (entry.position, merged[&entry.position].frame))
            .collect();
        self.filter_shadowed_refs(&mut assembled, &frames, defs, scope_of, parts);
        assembled
    }

    fn filter_shadowed_refs(
        &self,
        refs: &mut Vec<AssembledRef>,
        frames: &HashMap<usize, usize>,
        defs: &[RawDef],
        scope_of: &dyn Fn(usize) -> Option<u32>,
        parts: &[Part],
    ) {
        if self.locals.is_empty() {
            return;
        }
        let bound = |name, position, symbol| js_parts::Bound {
            name,
            position,
            symbol,
        };
        let locals = self.locals.iter().map(|l| bound(&l.name, l.byte, false));
        let symbols = defs.iter().map(|def| bound(&def.name, def.start, true));
        let writes = self.bindings.iter().filter(|raw| raw.reassignment);
        let writes = writes.map(|raw| bound(&raw.name, raw.position, false));
        let calls = js_parts::Calls::new(parts, locals.chain(symbols).chain(writes));
        let bounds: Vec<Option<(usize, usize, usize)>> = self
            .locals
            .iter()
            .map(|local| self.local_bounds(local))
            .collect();
        let local_names: HashSet<(Option<u32>, &str)> = self
            .locals
            .iter()
            .zip(&bounds)
            .filter(|(_, bounds)| bounds.is_none())
            .map(|(local, _)| (scope_of(local.byte), local.name.as_str()))
            .collect();
        let mut anonymous: HashMap<&str, Vec<(usize, usize)>> = HashMap::default();
        let mut scoped_locals: HashSet<(usize, &str)> = HashSet::default();
        for (local, bounds) in self.locals.iter().zip(&bounds) {
            if let Some((start, end, scope)) = bounds {
                anonymous
                    .entry(local.name.as_str())
                    .or_default()
                    .push((*start, *end));
                scoped_locals.insert((*scope, local.name.as_str()));
            }
        }
        for spans in anonymous.values_mut() {
            spans.sort_unstable();
            let mut end = 0;
            for span in spans.iter_mut() {
                end = end.max(span.1);
                span.1 = end;
            }
        }
        // Function declarations by (block frame, name).
        let mut definitions: HashMap<(usize, &str), Option<usize>> = HashMap::default();
        let mut fn_counts: HashMap<&str, usize> = HashMap::default();
        for def in defs {
            if def.node_kind == "function_declaration" {
                *fn_counts.entry(def.name.as_str()).or_default() += 1;
            }
        }
        for (index, def) in defs.iter().enumerate() {
            if def.node_kind != "function_declaration" || !def.direct {
                continue;
            }
            let block = def.block_frame.unwrap_or(0);
            definitions
                .entry((block, def.name.as_str()))
                .and_modify(|entry| *entry = None)
                .or_insert(Some(index));
        }
        let mut lexical_names: HashSet<&str> = HashSet::default();
        for (index, def) in defs.iter().enumerate() {
            let _ = index;
            if def.node_kind != "function_declaration"
                || fn_counts.get(def.name.as_str()).copied().unwrap_or(0) <= 1
            {
                continue;
            }
            let mut frame_idx = Some(def.frame);
            while let Some(current) = frame_idx {
                let frame = &self.frames[current];
                if matches!(
                    frame.kind,
                    FrameKind::FunctionExpr | FrameKind::Arrow | FrameKind::GeneratorFn
                ) {
                    lexical_names.insert(def.name.as_str());
                    break;
                }
                if matches!(frame.kind, FrameKind::FunctionDecl | FrameKind::Method) {
                    break;
                }
                frame_idx = frame.parent;
            }
        }
        refs.retain_mut(|entry| {
            if let Some(identity) = calls.qualify(&mut entry.reference, entry.position) {
                entry.identity.get_or_insert(identity);
                return true;
            }
            let reference = &entry.reference;
            let shadowable = matches!(reference.kind, RefKind::Value | RefKind::Call);
            if !shadowable || reference.qualifier.is_some() {
                return true;
            }
            if local_names.contains(&(reference.scope, reference.name.as_str())) {
                return false;
            }
            let shadowed = anonymous.get(reference.name.as_str()).is_some_and(|spans| {
                let after = spans.partition_point(|span| span.0 <= entry.position);
                after > 0 && entry.position < spans[after - 1].1
            });
            if !shadowed && !lexical_names.contains(reference.name.as_str()) {
                return true;
            }
            let mut frame_idx = frames.get(&entry.position).copied();
            while let Some(current) = frame_idx {
                if let Some(definition) = definitions.get(&(current, reference.name.as_str())) {
                    if let Some(index) = definition.filter(|_| {
                        entry.identity.is_none() || entry.identity.as_deref() == Some("js:new")
                    }) {
                        entry.identity = Some(format!("js-local:{index}"));
                        return true;
                    }
                    return false;
                }
                if scoped_locals.contains(&(current, reference.name.as_str())) {
                    return false;
                }
                frame_idx = self.frames[current].parent;
            }
            false
        });
    }

    /// The names of all object patterns, each also as a binding.
    fn bind_parts(&mut self) -> Vec<Part> {
        let mut parts = Vec::new();
        for raw in std::mem::take(&mut self.parts) {
            let visible = self.visible(raw.vis, raw.local, raw.function_scoped);
            for (key, name) in raw.names {
                let part = Part {
                    name: self.text(&name).to_owned(),
                    key: self.text(&key).to_owned(),
                    position: name.start as usize,
                    visible: visible.clone(),
                    owner: raw.owner.clone(),
                    fixed: raw.fixed,
                };
                if let Some(type_name) = part.type_name(self.path) {
                    self.bindings.push(RawBind {
                        name: part.name.clone(),
                        type_name: Some(type_name),
                        type_info: None,
                        call: false,
                        try_result: false,
                        declared: true,
                        reassignment: false,
                        position: part.position,
                        line: self.line_at(part.position),
                        vis: Some(raw.vis),
                        vis_local: raw.local,
                        vis_function_scoped: raw.function_scoped,
                        owner: self.owner_key(),
                        conditional: false,
                        in_loop: false,
                    });
                }
                parts.push(part);
            }
        }
        parts
    }

    fn visible(
        &self,
        vis: Vis,
        local: bool,
        function_scoped: bool,
    ) -> Option<std::ops::Range<u32>> {
        let (start, end) = match vis {
            Vis::ForIn(start, end) => (start, end),
            Vis::Ancestor(start, frame) => {
                let mut idx = frame;
                let end = loop {
                    let frame = &self.frames[idx];
                    let function = !frame.signature
                        && matches!(
                            frame.kind,
                            FrameKind::FunctionDecl
                                | FrameKind::GeneratorFn
                                | FrameKind::GeneratorDecl
                                | FrameKind::FunctionExpr
                                | FrameKind::Arrow
                                | FrameKind::Method
                        );
                    let block = local
                        && !function_scoped
                        && matches!(
                            frame.kind,
                            FrameKind::StatementBlock | FrameKind::For | FrameKind::ForIn
                        );
                    if function || block || frame.kind == FrameKind::Program {
                        break frame.end;
                    }
                    match frame.parent {
                        Some(parent) => idx = parent,
                        None => break frame.end,
                    }
                };
                (start, end)
            }
        };
        (start < end && u32::try_from(end).is_ok()).then_some(start as u32..end as u32)
    }

    fn assemble_bindings(
        &self,
        symbols: &[crate::domain::facts::Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
        imports: &[Import],
        refs: &[Ref],
        mut stated: Vec<Binding>,
    ) -> Vec<Binding> {
        let mut bindings = self.bindings.clone();
        if bindings.iter().any(|raw| raw.reassignment) {
            let declared_locals: HashSet<(Option<u32>, String)> = bindings
                .iter()
                .filter(|raw| !raw.reassignment)
                .map(|raw| (scope_of(raw.position), raw.name.clone()))
                .collect();
            bindings.retain(|raw| {
                !raw.reassignment
                    || declared_locals.contains(&(scope_of(raw.position), raw.name.clone()))
            });
            if self.is_ts {
                let fixed: HashSet<(Option<u32>, String)> = bindings
                    .iter()
                    .filter(|raw| !raw.reassignment && !raw.call)
                    .filter(|raw| raw.type_name.as_deref().is_some_and(typescript::fixes_type))
                    .map(|raw| (scope_of(raw.position), raw.name.clone()))
                    .collect();
                bindings.retain(|raw| {
                    !raw.reassignment
                        || !fixed.contains(&(scope_of(raw.position), raw.name.clone()))
                });
            }
        }
        let typed: HashSet<(Option<u32>, &str)> = bindings
            .iter()
            .filter_map(|raw| {
                raw.type_name
                    .as_ref()
                    .filter(|name| !name.is_empty())
                    .map(|_| (scope_of(raw.position), raw.name.as_str()))
            })
            .collect();
        let unknown_writes: HashSet<usize> = bindings
            .iter()
            .enumerate()
            .filter_map(|(index, raw)| {
                (raw.type_name.is_none()
                    && typed.contains(&(scope_of(raw.position), raw.name.as_str())))
                .then_some(index)
            })
            .collect();
        let mut facts_bindings: Vec<Binding> = Vec::new();
        for (index, raw) in bindings.iter().enumerate() {
            let type_name = match raw.type_name.as_ref().filter(|name| !name.is_empty()) {
                Some(type_name) => type_name.clone(),
                None if unknown_writes.contains(&index) => String::new(),
                None => continue,
            };
            let visibility = raw
                .vis
                .and_then(|vis| self.visible(vis, raw.vis_local, raw.vis_function_scoped));
            facts_bindings.push(Binding {
                scope: scope_of(raw.position),
                name: raw.name.clone().into(),
                type_name: if raw.call {
                    if raw.try_result {
                        format!("{type_name}()?")
                    } else {
                        format!("{type_name}()")
                    }
                } else {
                    type_name
                }
                .into(),
                line: raw.line,
                visibility,
                value_byte: u32::try_from(raw.position).unwrap_or(facts::NO_BYTE),
                declared: raw.declared,
            });
        }
        super::super::js_types::drop_known(&mut stated, &facts_bindings);
        facts_bindings.extend(stated);
        if !self.locals.is_empty() {
            engine::js_hiding_locals(
                imports,
                &mut facts_bindings,
                refs,
                self.locals.iter().map(|local| {
                    (
                        local.name.as_str(),
                        local.byte,
                        self.line_at(local.byte),
                        self.local_bounds(local),
                    )
                }),
                scope_of,
            );
        }
        for (position, type_name) in &self.returns {
            if let Some(scope) = scope_of(*position) {
                facts_bindings.push(Binding {
                    scope: Some(scope),
                    name: String::new().into(),
                    type_name: type_name.clone().into(),
                    line: symbols[scope as usize].line,
                    visibility: None,
                    value_byte: facts::NO_BYTE,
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
        facts_bindings
    }

    fn assemble_fields(
        &self,
        symbols: &[crate::domain::facts::Symbol],
        scope_of: &dyn Fn(usize) -> Option<u32>,
    ) -> Vec<Fields> {
        let mut raw_fields: Vec<RawField> = self
            .fields
            .iter()
            .map(|field| RawField {
                name: field.name.clone(),
                position: field.position,
                type_name: field.type_name.clone(),
            })
            .collect();
        raw_fields.sort_by_key(|field| field.position);
        let mut grouped: Vec<Fields> = Vec::new();
        for field in raw_fields {
            let (Some(name), Some(mut owner)) = (field.name, scope_of(field.position)) else {
                continue;
            };
            while !symbols[owner as usize].kind().is_type() {
                match symbols[owner as usize].parent {
                    Some(parent) => owner = parent,
                    None => break,
                }
            }
            if !symbols[owner as usize].kind().is_type() {
                let function = (!self.is_ts)
                    .then(|| super::super::js_types::constructor(symbols, owner))
                    .flatten();
                let Some(function) = function else { continue };
                owner = function;
            }
            match grouped.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(name);
                    group.types.push(field.type_name);
                }
                None => grouped.push(Fields {
                    owner,
                    names: vec![name],
                    types: vec![field.type_name],
                }),
            }
        }
        grouped
    }

    fn assemble_envs(&self, scope_of: &dyn Fn(usize) -> Option<u32>) -> Vec<EnvRead> {
        let mut facts_envs = Vec::with_capacity(self.envs.len());
        for env in &self.envs {
            if env.name.is_empty() {
                continue;
            }
            let scope = scope_of(env.byte);
            if env.read && env.write {
                facts_envs.push(EnvRead {
                    name: env.name.clone(),
                    scope,
                    line: env.line,
                    access: EnvAccess::Read,
                });
            }
            facts_envs.push(EnvRead {
                name: env.name.clone(),
                scope,
                line: env.line,
                access: if env.setup {
                    EnvAccess::SetupWrite
                } else if env.write {
                    EnvAccess::Write
                } else {
                    EnvAccess::Read
                },
            });
        }
        facts_envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        facts_envs
    }
}

/// Named children of a template fragment: every escape sequence and the text between them.
fn template_children(fragment: &str) -> SkimResult<usize> {
    let mut children = 0;
    let mut parts = fragment.split('\\');
    children += usize::from(parts.next().is_some_and(|text| !text.is_empty()));
    while let Some(part) = parts.next() {
        let hex = |from: usize, length: usize| {
            part.get(from..from + length)
                .is_some_and(|digits| digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
        };
        let escape = match part.bytes().next() {
            // An escaped backslash: the next part is plain text.
            None => {
                let text = parts.next().ok_or(())?;
                children += 1 + usize::from(!text.is_empty());
                continue;
            }
            Some(b'x') if hex(1, 2) => 3,
            Some(b'u') if hex(1, 4) => 5,
            Some(b'u') if part.as_bytes().get(1) == Some(&b'{') => {
                let close = part.find('}').ok_or(())?;
                if close == 2 || !hex(2, close - 2) {
                    return Err(());
                }
                close + 1
            }
            Some(b'0'..=b'7') => part
                .bytes()
                .take(3)
                .take_while(|digit| matches!(digit, b'0'..=b'7'))
                .count(),
            Some(b'x' | b'u' | b'\r') => return Err(()),
            Some(_) => part.chars().next().map_or(0, char::len_utf8),
        };
        children += 1 + usize::from(part.len() > escape);
    }
    Ok(children)
}

fn is_heritage(word: &str) -> bool {
    matches!(word, "extends" | "implements")
}

/// Reserved words of the grammar: never an identifier.
fn is_reserved_word(text: &str) -> bool {
    matches!(
        text,
        "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "undefined"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
    )
}

/// Span, node kind and body of a function or arrow expression; generators are no callbacks.
fn callback(shape: &Shape) -> Option<(usize, usize, &'static str, Option<usize>)> {
    match shape {
        Shape::Arrow {
            start,
            end,
            node_kind,
            body_start,
        }
        | Shape::Function {
            start,
            end,
            node_kind,
            body_start,
        } if *node_kind != "generator_function" => Some((*start, *end, node_kind, *body_start)),
        _ => None,
    }
}

fn function_body(shape: &Shape) -> Option<usize> {
    callback(shape).and_then(|(.., body)| body)
}

fn is_predefined_word(text: &str) -> bool {
    matches!(
        text,
        "any"
            | "unknown"
            | "boolean"
            | "number"
            | "string"
            | "symbol"
            | "object"
            | "never"
            | "void"
    )
}

/// `simple_property_key` replica for string/number literal keys.
fn simple_field_name(text: &str) -> Option<FieldName> {
    let quote = text.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let content = text.strip_prefix(quote)?.strip_suffix(quote)?;
    if content.contains('\\') {
        let units = super::super::lang::typescript::decode_string_content(content)?;
        Some(match String::from_utf16(&units) {
            Ok(value) => FieldName::Text(value),
            Err(_) => FieldName::Utf16(units),
        })
    } else {
        Some(FieldName::Text(content.to_owned()))
    }
}

/// `typescript_number::property_key` replica.
fn number_property_key(literal: &str) -> Option<String> {
    let (radix, digits) = if let Some(digits) = literal
        .strip_prefix("0x")
        .or_else(|| literal.strip_prefix("0X"))
    {
        (16, digits)
    } else if let Some(digits) = literal
        .strip_prefix("0b")
        .or_else(|| literal.strip_prefix("0B"))
    {
        (2, digits)
    } else if let Some(digits) = literal
        .strip_prefix("0o")
        .or_else(|| literal.strip_prefix("0O"))
    {
        (8, digits)
    } else {
        (10, literal)
    };
    let clean = remove_separators(digits, radix)?;
    let value = if radix == 10 {
        decimal_value(&clean)?
    } else {
        radix_value(&clean, radix)?
    };
    format_number(value)
}

fn remove_separators(text: &str, radix: u32) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'_' {
            let valid = |byte: &u8| (*byte as char).is_digit(radix);
            if !index
                .checked_sub(1)
                .and_then(|i| bytes.get(i))
                .is_some_and(valid)
                || !bytes.get(index + 1).is_some_and(valid)
            {
                return None;
            }
        }
    }
    Some(text.chars().filter(|ch| *ch != '_').collect())
}

fn decimal_value(text: &str) -> Option<f64> {
    if !text
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        || text.starts_with(['+', '-'])
        || text.as_bytes().first() == Some(&b'0')
            && text.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
    {
        return None;
    }
    let value = text.parse::<f64>().ok()?;
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, ""));
    let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let significant = digits.trim_start_matches('0').trim_end_matches('0');
    if significant.len() <= 20 {
        return Some(value);
    }
    let prefix = significant.get(..20)?.parse::<u128>().ok()?;
    let exponent = exponent.parse::<i64>().ok()?;
    let removed = i64::try_from(digits.trim_start_matches('0').len().checked_sub(20)?).ok()?;
    let power = exponent.checked_add(removed)?;
    let low = format!("{prefix}e{power}").parse::<i64>().ok()?;
    let high = format!("{}e{power}", prefix + 1).parse::<i64>().ok()?;
    (low == high).then_some(value)
}

fn radix_value(text: &str, radix: u32) -> Option<f64> {
    let width = match radix {
        2 => 1,
        8 => 3,
        16 => 4,
        _ => return None,
    };
    let mut bits = 0usize;
    let mut prefix = 0u64;
    let mut sticky = false;
    for ch in text.chars() {
        let digit = ch.to_digit(radix)?;
        for shift in (0..width).rev() {
            let bit = (digit >> shift) & 1;
            if bits == 0 && bit == 0 {
                continue;
            }
            bits += 1;
            if bits <= 54 {
                prefix = (prefix << 1) | u64::from(bit);
            } else {
                sticky |= bit != 0;
            }
        }
    }
    if bits <= 53 {
        return Some(prefix as f64);
    }
    if bits > 1024 {
        return Some(f64::INFINITY);
    }
    let mut high = prefix >> 1;
    if prefix & 1 != 0 && (sticky || high & 1 != 0) {
        high += 1;
    }
    Some((high as f64) * 2f64.powi(i32::try_from(bits - 53).ok()?))
}

fn format_number(value: f64) -> Option<String> {
    if value == 0.0 {
        return Some("0".to_owned());
    }
    if value.is_infinite() {
        return Some("Infinity".to_owned());
    }
    let shortest = value.to_string();
    let digits: String = shortest.chars().filter(|ch| *ch != '.').collect();
    let precision = digits
        .trim_start_matches('0')
        .trim_end_matches('0')
        .len()
        .checked_sub(1)?;
    let rounded = format!("{value:.precision$e}");
    let (mantissa, exponent) = rounded.split_once('e')?;
    let exponent = exponent.parse::<i32>().ok()?;
    let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let digits = digits.trim_end_matches('0');
    if exponent >= 21 || exponent <= -7 {
        let (first, rest) = digits.split_at(1);
        let decimal = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let sign = if exponent >= 0 { "+" } else { "" };
        return Some(format!("{first}{decimal}e{sign}{exponent}"));
    }
    let decimal = exponent + 1;
    if decimal <= 0 {
        return Some(format!("0.{}{digits}", "0".repeat((-decimal) as usize)));
    }
    let decimal = decimal as usize;
    if decimal >= digits.len() {
        return Some(format!("{digits}{}", "0".repeat(decimal - digits.len())));
    }
    Some(format!("{}.{}", &digits[..decimal], &digits[decimal..]))
}

struct AssembledRef {
    reference: Ref,
    identity: Option<String>,
    position: usize,
}

/// The name in `"~request"(...)` and `this["~request"](...)`, for names that read like one.
fn quoted_member(literal: &str) -> Option<&str> {
    let name = literal.get(1..literal.len().checked_sub(1)?)?;
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_$~@-".contains(&byte);
    (!name.is_empty() && name.bytes().all(plain)).then_some(name)
}

fn ref_priority(kind: RefKind) -> u8 {
    match kind {
        RefKind::Inherit | RefKind::Implement => 3,
        RefKind::Call => 2,
        RefKind::Value => 0,
        _ => 1,
    }
}

/// `engine::type_parts` replica over a type text.
fn type_parts_local(text: &str, separator: u8) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0_i32, 0usize);
    let bytes = text.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            b'>' if index > 0 && bytes[index - 1] == b'=' => {}
            b'>' | b')' | b']' | b'}' => depth -= 1,
            _ if byte == separator && depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts
}

fn composite_identity(text: &str) -> Option<String> {
    let normalized = facts::normalize_space(text);
    let trimmed = normalized.trim();
    if let Some(function) = typescript_text::kept_function(trimmed) {
        return Some(function);
    }
    let trimmed = trimmed.trim_start_matches('|').trim_start();
    let plain = |part: &&str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'.'))
    };
    let union = type_parts_local(trimmed, b'|');
    let (prefix, parts, separator) = if union.len() > 1 {
        let values: Vec<&str> = union
            .into_iter()
            .filter(|part| !matches!(*part, "null" | "undefined" | "void" | "never"))
            .collect();
        (facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX, values, "|")
    } else {
        (
            facts::TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX,
            type_parts_local(trimmed, b'&'),
            "&",
        )
    };
    (parts.len() > 1 && parts.iter().all(plain))
        .then(|| format!("{prefix}{}", parts.join(separator)))
}
