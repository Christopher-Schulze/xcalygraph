//! Julia fast skim: hand-written token scan producing the same facts as
//! the tree-sitter engine (`queries/julia.scm`), or bail to the engine.
//! The differential oracle in this file proves parity over fixtures,
//! mutations and the datastructures.jl corpus.

use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, Facts, Import, JuliaCallArgument, NO_ARITY, NO_BYTE,
    Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

const MAX_MATCHES: usize = 4_000_000;
type Bail<T> = Result<T, ()>;
type BuiltRef = (Ref, bool, Vec<(u8, String)>);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum JTKind {
    Word,
    Num,
    Str,
    Cmd,
    Char,
    Sym,
    Op,
    Newline,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct JTok {
    pub(super) kind: JTKind,
    pub(super) start: usize,
    pub(super) end: usize,
}

fn char_at(src: &str, pos: usize) -> Option<char> {
    src.get(pos..)?.chars().next()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
        || c == '_'
        || c.is_alphabetic()
        || matches!(
            c,
            '′' | '″' | '‴' | '⁰' | '¹' | '²' | '³' | '⁴' | '⁵' | '⁶' | '⁷' | '⁸' | '⁹'
        )
}

fn can_end_word(word: &str) -> bool {
    !matches!(
        word,
        "return"
            | "local"
            | "global"
            | "const"
            | "if"
            | "elseif"
            | "else"
            | "for"
            | "while"
            | "let"
            | "begin"
            | "quote"
            | "try"
            | "catch"
            | "finally"
            | "do"
            | "where"
            | "in"
            | "isa"
            | "using"
            | "import"
            | "export"
            | "struct"
            | "mutable"
            | "abstract"
            | "primitive"
            | "module"
            | "baremodule"
            | "function"
            | "macro"
            | "end"
    )
}

fn can_end_token(tok: JTok, src: &str) -> bool {
    match tok.kind {
        JTKind::Word => can_end_word(src.get(tok.start..tok.end).unwrap_or("")),
        JTKind::Num | JTKind::Str | JTKind::Char | JTKind::Cmd | JTKind::Sym => true,
        JTKind::Op => matches!(
            src.get(tok.start..tok.end).unwrap_or(""),
            ")" | "]" | "}" | "'"
        ),
        JTKind::Newline => false,
    }
}

fn is_operator_value(text: &str) -> bool {
    MULTI_OPS.contains(&text)
        || matches!(
            text,
            "+" | "-"
                | "*"
                | "/"
                | "%"
                | "^"
                | "&"
                | "|"
                | "~"
                | "<"
                | ">"
                | "!"
                | "÷"
                | "×"
                | "⋅"
                | "≤"
                | "≥"
                | "≠"
                | "≈"
                | "≡"
                | "∈"
                | "∉"
                | "⊆"
                | "⊇"
                | "⊂"
                | "⊃"
                | "∪"
                | "∩"
                | "⊕"
                | "⊗"
                | "|>"
                | "<|"
                | ":"
        )
}

const MULTI_OPS: &[&str] = &[
    ".===", ".!==", "...", "===", "!==", ">>>=", "<<<=", ">>>", "<<<", "<<=", ">>=", "⊻=", "//=",
    ".==", ".!=", ".<=", ".>=", ".+=", ".-=", ".*=", "./=", ".^=", "::", "<:", ">:", "<=", ">=",
    "==", "!=", "=>", "->", "|>", "<|", "&&", "||", "..", "//", "+=", "-=", "*=", "/=", "%=", "^=",
    "&=", "|=", ".+", ".-", ".*", "./", ".^", ".=", ".<", ".>", ".&", ".|", "<<", ">>", "∈", "∉",
    "≤", "≥", "≠", "≈", "≡", "⊆", "⊇", "⊂", "⊃", "∪", "∩", "÷", "⋅", "×", "⊕", "⊗", "→", "←", "↔",
    "↦", "¬", "±", "∓", "∘", "√", "∛", "∜", "…", "⊻", "⊼", "⊽", "⊊", "⊋", "⊈", "⊉", "≉", "≢", "≪",
    "≫", "⩽", "⩾",
];

/// `==` or `+` as a name.
fn is_operator(name: &str) -> bool {
    !name.is_empty() && match_op(name, 0) == Some(name.len())
}

fn match_op(src: &str, pos: usize) -> Option<usize> {
    for op in MULTI_OPS {
        if src.get(pos..).is_some_and(|rest| rest.starts_with(op)) {
            return Some(op.len());
        }
    }
    let c = char_at(src, pos)?;
    if !c.is_whitespace()
        && !is_word_char(c)
        && !matches!(
            c,
            '"' | '\'' | '`' | '#' | ';' | ',' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    {
        return Some(c.len_utf8());
    }
    match c {
        ';' | ',' | '(' | ')' | '[' | ']' | '{' | '}' => Some(1),
        _ => None,
    }
}

/// The bracket that closes `$(…)` in a string, behind strings of its own.
fn find_interp_close(text: &str, open_index: usize, content_end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = open_index + 1;
    let mut depth = 1usize;
    while i < content_end {
        match bytes.get(i).copied()? {
            b'\\' => {
                i += 1;
                if i < content_end {
                    i += char_at(text, i).map_or(1, char::len_utf8);
                }
            }
            b'"' => {
                let triple = bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"');
                i += if triple { 3 } else { 1 };
                let mut closed = false;
                while i < content_end {
                    if bytes[i] == b'\\' {
                        i += 1;
                        if i < content_end {
                            i += char_at(text, i).map_or(1, char::len_utf8);
                        }
                        continue;
                    }
                    if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'(') {
                        i = find_interp_close(text, i + 1, content_end)? + 1;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        if triple {
                            if bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
                                i += 3;
                                closed = true;
                                break;
                            }
                            i += 1;
                        } else {
                            i += 1;
                            closed = true;
                            break;
                        }
                    } else {
                        i += char_at(text, i).map_or(1, char::len_utf8);
                    }
                }
                if !closed {
                    return None;
                }
            }
            b'`' => {
                i += 1;
                let mut closed = false;
                while i < content_end {
                    if bytes[i] == b'\\' {
                        i += 1;
                        if i < content_end {
                            i += char_at(text, i).map_or(1, char::len_utf8);
                        }
                        continue;
                    }
                    if bytes[i] == b'`' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    i += char_at(text, i).map_or(1, char::len_utf8);
                }
                if !closed {
                    return None;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => {
                i += char_at(text, i).map_or(1, char::len_utf8);
            }
        }
    }
    None
}

pub(super) fn lex(source: &str) -> Bail<Vec<JTok>> {
    use JTKind::*;
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut prev: Option<JTok> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            b'\n' => {
                out.push(JTok {
                    kind: Newline,
                    start: i,
                    end: i + 1,
                });
                prev = None;
                i += 1;
            }
            b'#' => {
                let start = i;
                if bytes.get(i + 1) == Some(&b'=') {
                    let mut depth = 1usize;
                    i += 2;
                    while i < bytes.len() && depth > 0 {
                        if bytes.get(i) == Some(&b'#') && bytes.get(i + 1) == Some(&b'=') {
                            depth += 1;
                            i += 2;
                        } else if bytes.get(i) == Some(&b'=') && bytes.get(i + 1) == Some(&b'#') {
                            depth -= 1;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    if depth != 0 {
                        return Err(());
                    }
                    if source.get(start..i).is_some_and(|s| s.contains('\n')) {
                        prev = None;
                    }
                } else {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
            }
            b'"' => {
                let start = i;
                let triple = bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"');
                i += if triple { 3 } else { 1 };
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 1;
                        if i < bytes.len() {
                            i += char_at(source, i).map_or(1, char::len_utf8);
                        }
                        continue;
                    }
                    // `"$(join(xs, ", "))"` holds strings of its own.
                    if bytes[i] == b'$'
                        && bytes.get(i + 1) == Some(&b'(')
                        && let Some(close) = find_interp_close(source, i + 1, bytes.len())
                    {
                        i = close + 1;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        if triple {
                            if bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
                                i += 3;
                                closed = true;
                                break;
                            }
                            i += 1;
                        } else {
                            i += 1;
                            closed = true;
                            break;
                        }
                    } else {
                        i += char_at(source, i).map_or(1, char::len_utf8);
                    }
                }
                if !closed {
                    return Err(());
                }
                let tok = JTok {
                    kind: Str,
                    start,
                    end: i,
                };
                out.push(tok);
                prev = Some(tok);
            }
            b'`' => {
                let start = i;
                i += 1;
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 1;
                        if i < bytes.len() {
                            i += char_at(source, i).map_or(1, char::len_utf8);
                        }
                        continue;
                    }
                    if bytes[i] == b'`' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    i += char_at(source, i).map_or(1, char::len_utf8);
                }
                if !closed {
                    return Err(());
                }
                let tok = JTok {
                    kind: Cmd,
                    start,
                    end: i,
                };
                out.push(tok);
                prev = Some(tok);
            }
            b'\'' => {
                let transpose = prev.is_some_and(|t| {
                    t.end == i
                        && match t.kind {
                            JTKind::Word => can_end_word(source.get(t.start..t.end).unwrap_or("")),
                            JTKind::Op => {
                                matches!(source.get(t.start..t.end).unwrap_or(""), ")" | "]" | "}")
                            }
                            _ => false,
                        }
                });
                if transpose {
                    let tok = JTok {
                        kind: Op,
                        start: i,
                        end: i + 1,
                    };
                    out.push(tok);
                    prev = Some(tok);
                    i += 1;
                } else {
                    let start = i;
                    i += 1;
                    let mut closed = false;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 1;
                            if i < bytes.len() {
                                i += char_at(source, i).map_or(1, char::len_utf8);
                            }
                            continue;
                        }
                        if bytes[i] == b'\'' {
                            i += 1;
                            closed = true;
                            break;
                        }
                        if bytes[i] == b'\n' {
                            break;
                        }
                        i += char_at(source, i).map_or(1, char::len_utf8);
                    }
                    if !closed {
                        return Err(());
                    }
                    let tok = JTok {
                        kind: Char,
                        start,
                        end: i,
                    };
                    out.push(tok);
                    prev = Some(tok);
                }
            }
            b'0'..=b'9' => {
                let start = i;
                i += 1;
                if bytes[start] == b'0'
                    && matches!(bytes.get(i), Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O'))
                {
                    i += 1;
                    while bytes
                        .get(i)
                        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    {
                        i += 1;
                    }
                } else {
                    while bytes
                        .get(i)
                        .is_some_and(|b| b.is_ascii_digit() || *b == b'_')
                    {
                        i += 1;
                    }
                    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1) != Some(&b'.') {
                        i += 1;
                        while bytes
                            .get(i)
                            .is_some_and(|b| b.is_ascii_digit() || *b == b'_')
                        {
                            i += 1;
                        }
                    }
                    if matches!(bytes.get(i), Some(b'e' | b'E')) {
                        let save = i;
                        i += 1;
                        if matches!(bytes.get(i), Some(b'+' | b'-')) {
                            i += 1;
                        }
                        if bytes.get(i).is_some_and(u8::is_ascii_digit) {
                            while bytes
                                .get(i)
                                .is_some_and(|b| b.is_ascii_digit() || *b == b'_')
                            {
                                i += 1;
                            }
                        } else {
                            i = save;
                        }
                    }
                    if source.get(i..).is_some_and(|rest| rest.starts_with("im")) {
                        i += 2;
                    }
                }
                let tok = JTok {
                    kind: Num,
                    start,
                    end: i,
                };
                out.push(tok);
                prev = Some(tok);
            }
            b':' => {
                let start = i;
                if bytes.get(i + 1) == Some(&b':') {
                    let tok = JTok {
                        kind: Op,
                        start,
                        end: i + 2,
                    };
                    out.push(tok);
                    prev = Some(tok);
                    i += 2;
                } else {
                    let prev_can_end = prev.is_some_and(|t| t.end == i && can_end_token(t, source));
                    if prev_can_end || bytes.get(i + 1) == Some(&b'(') || bytes.get(i + 1).is_none()
                    {
                        let tok = JTok {
                            kind: Op,
                            start,
                            end: i + 1,
                        };
                        out.push(tok);
                        prev = Some(tok);
                        i += 1;
                    } else if bytes.get(i + 1) == Some(&b'"') {
                        return Err(());
                    } else {
                        let mut j = i + 1;
                        if let Some(c) = char_at(source, j) {
                            if is_word_char(c) {
                                j += c.len_utf8();
                                while let Some(c) = char_at(source, j) {
                                    if is_word_char(c) {
                                        j += c.len_utf8();
                                    } else if c == '!' && bytes.get(j + 1) != Some(&b'=') {
                                        j += 1;
                                        break;
                                    } else {
                                        break;
                                    }
                                }
                            } else if !matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}')
                                && let Some(len) = match_op(source, j)
                            {
                                j += len;
                            }
                        }
                        if j == i + 1 {
                            let tok = JTok {
                                kind: Op,
                                start,
                                end: i + 1,
                            };
                            out.push(tok);
                            prev = Some(tok);
                            i += 1;
                        } else {
                            let tok = JTok {
                                kind: Sym,
                                start,
                                end: j,
                            };
                            out.push(tok);
                            prev = Some(tok);
                            i = j;
                        }
                    }
                }
            }
            _ => {
                let c = char_at(source, i).ok_or(())?;
                if is_word_char(c) && !(c.is_ascii_digit()) {
                    let start = i;
                    i += c.len_utf8();
                    while let Some(ch) = char_at(source, i) {
                        if is_word_char(ch) {
                            i += ch.len_utf8();
                        } else if ch == '!' && bytes.get(i + 1) != Some(&b'=') {
                            i += 1;
                            break;
                        } else {
                            break;
                        }
                    }
                    let tok = JTok {
                        kind: Word,
                        start,
                        end: i,
                    };
                    out.push(tok);
                    prev = Some(tok);
                } else if let Some(len) = match_op(source, i) {
                    let tok = JTok {
                        kind: Op,
                        start: i,
                        end: i + len,
                    };
                    out.push(tok);
                    prev = Some(tok);
                    i += len;
                } else {
                    return Err(());
                }
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
enum EKind {
    Other,
    Macro,
    Group,
    NumLiteral,
    Ident {
        byte: usize,
        name: String,
    },
    Str,
    Typed {
        name_byte: Option<usize>,
        name: String,
        type_start: usize,
        type_end: usize,
    },
    Index,
    /// `Stack{Int}`, `Structures.Stack{Int}`
    Curly {
        byte: usize,
        name: String,
        qualifier: Option<(usize, usize)>,
    },
    Field {
        value_start: usize,
        value_end: usize,
        name_byte: Option<usize>,
        name: Option<String>,
    },
    Call,
}

#[derive(Clone, Debug)]
struct CallTarget {
    byte: usize,
    name: Option<String>,
    qualifier: Option<String>,
    local: bool,
}

#[derive(Clone, Debug)]
struct Arg {
    expr: Expr,
    named: bool,
}

#[derive(Clone, Debug)]
struct CallInfo {
    target: CallTarget,
    args: Vec<Arg>,
}

#[derive(Clone, Debug)]
struct Expr {
    start: usize,
    end: usize,
    kind: EKind,
    call_info: Option<CallInfo>,
    typed: bool,
    where_: u8,
    splat: bool,
    assignment: bool,
    assigned_ident: Option<(usize, String)>,
}

impl Expr {
    fn other(start: usize, end: usize) -> Self {
        Expr {
            start,
            end,
            kind: EKind::Other,
            call_info: None,
            typed: false,
            where_: 0,
            splat: false,
            assignment: false,
            assigned_ident: None,
        }
    }
}

struct RawDef {
    start: usize,
    end: usize,
    header_end: Option<usize>,
    name: String,
    kind: SymKind,
    name_byte: usize,
    doc: String,
}

struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    arity: u8,
    julia_arguments: Vec<(u8, String)>,
}

struct RawBinding {
    position: usize,
    name: String,
    type_name: String,
}

struct RawEnv {
    name: String,
    position: usize,
}

struct JSkim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: Vec<JTok>,
    pos: usize,
    line_starts: Vec<usize>,
    defs: Vec<RawDef>,
    refs: HashMap<usize, RawRef>,
    bindings: Vec<RawBinding>,
    imports: Vec<Import>,
    envs: Vec<RawEnv>,
    ternary_stop: u8,
    dollar_ok: usize,
    quote_depth: usize,
    suppress_call_target: bool,
}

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
    if text.starts_with('\u{feff}') {
        return None;
    }
    let toks = lex(text).ok()?;
    // Comments are no tokens here: they stand in the gaps.
    let ends = std::iter::once(0).chain(toks.iter().map(|token| token.end));
    let starts = toks.iter().map(|token| token.start);
    let comments = ends
        .zip(starts.chain([text.len()]))
        .filter_map(|(from, to)| Some(from + text.get(from..to)?.find('#')?..to))
        .collect::<Vec<_>>();
    let mut line_starts = vec![0usize];
    for (index, &byte) in source.iter().enumerate() {
        if byte == b'\n' {
            line_starts.push(index + 1);
        }
    }
    let mut skim = JSkim {
        text,
        path,
        hooks,
        toks,
        pos: 0,
        line_starts,
        defs: Vec::new(),
        refs: HashMap::default(),
        bindings: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        ternary_stop: 0,
        dollar_ok: 0,
        quote_depth: 0,
        suppress_call_target: false,
    };
    skim.parse_program().ok()?;
    if skim.defs.len() + skim.refs.len() + skim.bindings.len() + skim.imports.len() > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        crate::extract::sql::embedded_outside(text, comments, &mut parsed.facts);
    }
    Some(parsed)
}

impl<'a> JSkim<'a> {
    fn cur(&self) -> Option<JTok> {
        self.toks.get(self.pos).copied()
    }

    fn tok_at(&self, index: usize) -> Option<JTok> {
        self.toks.get(index).copied()
    }

    fn text_of(&self, tok: JTok) -> &'a str {
        self.text.get(tok.start..tok.end).unwrap_or("")
    }

    fn at_end(&self) -> bool {
        self.pos >= self.toks.len()
    }

    fn is_op(&self, op: &str) -> bool {
        self.cur()
            .is_some_and(|t| t.kind == JTKind::Op && self.text_of(t) == op)
    }

    fn op_at(&self, index: usize, op: &str) -> bool {
        self.tok_at(index)
            .is_some_and(|t| t.kind == JTKind::Op && self.text_of(t) == op)
    }

    fn is_word(&self, word: &str) -> bool {
        self.cur()
            .is_some_and(|t| t.kind == JTKind::Word && self.text_of(t) == word)
    }

    fn is_newline(&self) -> bool {
        self.cur().is_some_and(|t| t.kind == JTKind::Newline)
    }

    fn is_sep(&self) -> bool {
        self.is_newline() || self.is_op(";")
    }

    fn skip_newlines(&mut self) {
        while self.is_newline() {
            self.pos += 1;
        }
    }

    fn line_at(&self, byte: usize) -> u32 {
        let line = self.line_starts.partition_point(|&start| start <= byte);
        u32::try_from(line).unwrap_or(u32::MAX)
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        self.text.get(start..end).unwrap_or("")
    }

    fn set_ref(
        &mut self,
        byte: usize,
        kind: RefKind,
        name: &str,
        qualifier: Option<String>,
        arity: u8,
    ) {
        let entry = self.refs.entry(byte).or_insert_with(|| RawRef {
            kind,
            name: name.to_owned(),
            qualifier: None,
            arity,
            julia_arguments: Vec::new(),
        });
        if Self::priority(kind) < Self::priority(entry.kind) {
            return;
        }
        entry.kind = kind;
        entry.name = name.to_owned();
        if qualifier.is_some() {
            entry.qualifier = qualifier;
        }
        entry.arity = arity;
    }

    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Type => 1,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    fn emit_type(&mut self, byte: usize, name: &str) {
        self.set_ref(byte, RefKind::Type, name, None, NO_ARITY);
    }

    fn parse_program(&mut self) -> Bail<()> {
        loop {
            self.skip_newlines();
            if self.at_end() {
                return Ok(());
            }
            if self.is_op(";") {
                return Err(());
            }
            if self.is_word("end")
                || self.is_word("else")
                || self.is_word("elseif")
                || self.is_word("catch")
                || self.is_word("finally")
            {
                return Err(());
            }
            self.parse_statement()?;
            if self.at_end() {
                return Ok(());
            }
            if self.is_op(";") {
                self.pos += 1;
                continue;
            }
            if self.is_newline() {
                self.skip_newlines();
                continue;
            }
            return Err(());
        }
    }

    fn parse_statement(&mut self) -> Bail<()> {
        if self.is_word("using") || self.is_word("import") {
            return self.parse_import();
        }
        if self.is_word("export") {
            self.pos += 1;
            while !self.at_end() && !self.is_sep() && !self.is_word("end") {
                self.pos += 1;
            }
            return Ok(());
        }
        let _ = self.parse_expression(false)?;
        while self.is_op(",") {
            self.pos += 1;
            self.skip_newlines();
            let _ = self.parse_expression(false)?;
        }
        if self.at_end()
            || self.is_sep()
            || self.is_word("end")
            || self.is_word("else")
            || self.is_word("elseif")
            || self.is_word("catch")
            || self.is_word("finally")
            || (self.quote_depth > 0 && (self.is_op(")") || self.is_op("]") || self.is_op("}")))
        {
            return Ok(());
        }
        Err(())
    }

    fn parse_block_until(&mut self, stops: &[&str]) -> Bail<usize> {
        loop {
            self.skip_newlines();
            if self.at_end() {
                return Err(());
            }
            if let Some(index) = stops.iter().position(|stop| self.is_word(stop)) {
                return Ok(index);
            }
            if self.is_op(";") {
                return Err(());
            }
            self.parse_statement()?;
            if self.at_end() {
                return Err(());
            }
            if let Some(index) = stops.iter().position(|stop| self.is_word(stop)) {
                return Ok(index);
            }
            if self.is_op(";") {
                self.pos += 1;
                continue;
            }
            if self.is_newline() {
                self.skip_newlines();
                continue;
            }
            return Err(());
        }
    }

    fn take_header_separator(&mut self) {
        if self.is_op(";") {
            self.pos += 1;
        }
        self.skip_newlines();
    }

    fn parse_import(&mut self) -> Bail<()> {
        let is_using = self.is_word("using");
        self.pos += 1;
        self.skip_newlines();
        loop {
            if self.at_end() || self.is_sep() || self.is_word("end") {
                return Err(());
            }
            let path_start = self.cur().map_or(0, |t| t.start);
            let path_line = self.line_at(path_start);
            while self.is_op(".") {
                self.pos += 1;
            }
            let Some(tok) = self.cur() else {
                return Err(());
            };
            if tok.kind != JTKind::Word {
                return Err(());
            }
            let mut path_end = tok.end;
            self.pos += 1;
            while self.is_op(".") {
                if self
                    .tok_at(self.pos + 1)
                    .is_some_and(|t| t.kind == JTKind::Word)
                {
                    self.pos += 1;
                    let next = self.cur().ok_or(())?;
                    path_end = next.end;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let spec = self.slice(path_start, path_end).trim();
            if spec.is_empty() {
                return Err(());
            }
            if self.is_op(":") {
                if is_using || spec.starts_with('.') {
                    self.imports.push(Import {
                        spec: Name::new(spec),
                        alias: None,
                        names: Vec::new(),
                        line: path_line,
                        reexport: false,
                        type_only: false,
                    });
                }
                self.pos += 1;
                let Some(first_name) = self.cur() else {
                    return Err(());
                };
                if first_name.kind != JTKind::Word {
                    return Err(());
                }
                loop {
                    let Some(name) = self.cur() else {
                        return Err(());
                    };
                    if name.kind != JTKind::Word {
                        return Err(());
                    }
                    if matches!(self.text_of(name), "as" | "end") {
                        return Err(());
                    }
                    self.pos += 1;
                    if self.is_word("as") {
                        self.pos += 1;
                        let Some(alias) = self.cur() else {
                            return Err(());
                        };
                        if alias.kind != JTKind::Word {
                            return Err(());
                        }
                        self.pos += 1;
                    }
                    if self.is_op(",") {
                        self.pos += 1;
                        self.skip_newlines();
                        continue;
                    }
                    break;
                }
                if !self.at_end()
                    && !self.is_sep()
                    && !self.is_word("end")
                    && !(self.quote_depth > 0
                        && (self.is_op(")") || self.is_op("]") || self.is_op("}")))
                {
                    return Err(());
                }
                return Ok(());
            }
            if self.is_op("<:") || self.is_op(">") {
                // Not an import syntax; bail.
                return Err(());
            }
            if !spec.starts_with('.') {
                self.imports.push(Import {
                    spec: Name::new(spec),
                    alias: None,
                    names: Vec::new(),
                    line: path_line,
                    reexport: false,
                    type_only: false,
                });
            }
            if self.is_op(",") {
                self.pos += 1;
                self.skip_newlines();
                continue;
            }
            if self.is_word("as") {
                self.pos += 1;
                if self.cur().is_some_and(|t| t.kind == JTKind::Word) {
                    self.pos += 1;
                }
                while !self.at_end() && !self.is_sep() && !self.is_word("end") {
                    self.pos += 1;
                }
            }
            if !self.at_end()
                && !self.is_sep()
                && !self.is_word("end")
                && !(self.quote_depth > 0
                    && (self.is_op(")") || self.is_op("]") || self.is_op("}")))
            {
                return Err(());
            }
            return Ok(());
        }
    }

    fn peek_binop(&self) -> Option<(&'a str, u8, bool)> {
        let tok = self.cur()?;
        let text = self.text_of(tok);
        if tok.kind == JTKind::Word {
            return match text {
                "where" => Some(("where", 2, true)),
                "in" | "isa" => Some((text, 6, false)),
                _ => None,
            };
        }
        if tok.kind != JTKind::Op {
            return None;
        }
        let prec = match text {
            "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=" | "&=" | "|=" | "⊻=" | "//=" | ".+="
            | ".-=" | ".*=" | "./=" | ".^=" | ".=" | "<<=" | ">>=" | ">>>=" | "<<<=" => (1u8, true),
            "->" => (2, true),
            "=>" => (3, true),
            "|>" | "<|" => (7, false),
            "||" => (4, false),
            "&&" => (5, false),
            "==" | "!=" | "===" | "!==" | "<" | ">" | "<=" | ">=" | "<:" | ">:" | "∈" | "∉"
            | "≤" | "≥" | "≠" | "≈" | "≡" | "⊆" | "⊇" | "⊂" | "⊃" | ".<" | ".>" | ".<=" | ".>="
            | ".==" | ".!=" | ".===" | ".!==" => (6, false),
            "|" | "&" | "⊻" | "⊼" | "⊽" | "∪" | "∩" | "⊕" | "⊗" | "::" if text == "::" => {
                (13, true)
            }
            "|" | "&" | "⊻" | "⊼" | "⊽" | "∪" | "∩" | "⊕" | "⊗" | "<<" | ">>" => {
                (8, false)
            }
            ":" | ".." => (8, false),
            "+" | "-" | ".+" | ".-" | "±" | "∓" | "×" | "⋅" | "∘" | "\\" => (10, false),
            "*" | "/" | "%" | ".*" | "./" | "÷" => (11, false),
            "^" | ".^" => (12, true),
            "?" | "!" | "~" | "." | "'" | "..." | "@" | "$" | "," | ";" | "(" | ")" | "[" | "]"
            | "{" | "}" => return None,
            _ => (6, false),
        };
        if text == "::" {
            return Some((text, 13, true));
        }
        Some((text, prec.0, prec.1))
    }

    fn parse_expression(&mut self, nested: bool) -> Bail<Expr> {
        let saved = self.ternary_stop;
        self.ternary_stop = 0;
        let result = self.parse_binary(0, nested);
        self.ternary_stop = saved;
        result
    }

    fn parse_binary(&mut self, min_bp: u8, nested: bool) -> Bail<Expr> {
        let mut left = self.parse_unary(nested)?;
        loop {
            if nested {
                self.skip_newlines();
            } else if self.is_newline() {
                break;
            }
            if self.is_op("?") {
                if min_bp > 4 {
                    break;
                }
                self.pos += 1;
                self.skip_newlines();
                self.ternary_stop = self.ternary_stop.saturating_add(1);
                let mid = self.parse_binary(0, nested);
                self.ternary_stop = self.ternary_stop.saturating_sub(1);
                let _ = mid?;
                if !self.is_op(":") {
                    return Err(());
                }
                self.pos += 1;
                self.skip_newlines();
                let rhs = self.parse_binary(4, nested)?;
                left = Expr::other(left.start, rhs.end);
                continue;
            }
            if self.is_op(":") && self.ternary_stop > 0 {
                break;
            }
            let Some((op, bp, right_assoc)) = self.peek_binop() else {
                break;
            };
            if bp < min_bp {
                break;
            }
            let op_token = self.cur();
            self.pos += 1;
            let had_newline = self.is_newline();
            self.skip_newlines();
            if op == "where" && had_newline && !self.is_op("{") && !self.is_op("(") {
                return Err(());
            }
            if op == "::" && had_newline {
                return Err(());
            }
            if op == "::" {
                let Some(rhs_tok) = self.cur() else {
                    return Err(());
                };
                let rhs_text = self.text_of(rhs_tok);
                if !(rhs_tok.kind == JTKind::Word
                    || (rhs_tok.kind == JTKind::Op && rhs_text == "(")
                    || (rhs_tok.kind == JTKind::Op && rhs_text == "$" && self.dollar_ok > 0))
                {
                    return Err(());
                }
            }
            let _ = op_token;
            let rbp = if right_assoc { bp } else { bp + 1 };
            let quote_call = op == ":" && op_token.is_some_and(|t| t.start > left.end);
            if quote_call {
                self.suppress_call_target = true;
            }
            let right_result = self.parse_binary(rbp, nested);
            self.suppress_call_target = false;
            let right = right_result?;
            if op == ":" && op_token.is_some_and(|tok| tok.start > left.end) && self.is_op(":") {
                return Err(());
            }
            let op = op.to_owned();
            if right.assignment && op != "=" {
                return Err(());
            }
            if op == "\\" {
                return Err(());
            }
            if op == ".="
                && (left.call_info.is_some()
                    || matches!(left.kind, EKind::Call | EKind::Typed { .. }))
            {
                return Err(());
            }
            let start = left.start;
            let end = right.end;
            match op.as_str() {
                "=" => {
                    if !matches!(
                        left.kind,
                        EKind::Ident { .. }
                            | EKind::Field { .. }
                            | EKind::Call
                            | EKind::Typed { .. }
                            | EKind::Index
                            | EKind::Curly { .. }
                            | EKind::Group
                    ) && left.call_info.is_none()
                    {
                        return Err(());
                    }
                    if let Some(info) = &left.call_info
                        && left.where_ <= 2
                        && let Some(name) = info.target.name.clone()
                    {
                        self.defs.push(RawDef {
                            start: left.start,
                            end: right.end,
                            header_end: self.line_end(left.end, right.end),
                            name,
                            kind: SymKind::Fn,
                            name_byte: info.target.byte,
                            doc: self.doc_for(left.start),
                        });
                    }
                    if let Some(info) = &left.call_info
                        && left.where_ <= 2
                    {
                        self.emit_bindings(info);
                    }
                    let assigned_ident = if let EKind::Ident { byte, name } = &left.kind {
                        Some((*byte, name.clone()))
                    } else {
                        None
                    };
                    left = Expr {
                        start,
                        end,
                        kind: EKind::Other,
                        call_info: None,
                        typed: false,
                        where_: 0,
                        splat: false,
                        assignment: true,
                        assigned_ident,
                    };
                }
                "::" => {
                    if matches!(right.kind, EKind::Macro) {
                        return Err(());
                    }
                    if let EKind::Ident { byte, name } = &right.kind {
                        self.emit_type(*byte, name);
                    }
                    let (name_byte, name) = if let EKind::Ident { byte, name } = &left.kind {
                        (Some(*byte), name.clone())
                    } else {
                        (None, String::new())
                    };
                    if let EKind::Ident { byte, name } = &right.kind {
                        let _ = (byte, name);
                    }
                    let call_info = left.call_info.clone();
                    let typed = true;
                    let where_ = left.where_;
                    left = Expr {
                        start,
                        end,
                        kind: EKind::Typed {
                            name_byte,
                            name,
                            type_start: right.start,
                            type_end: right.end,
                        },
                        call_info,
                        typed,
                        where_,
                        splat: right.splat,
                        assignment: false,
                        assigned_ident: None,
                    };
                }
                "where" => {
                    let call_info = left.call_info.clone();
                    let typed = left.typed;
                    let count = left.where_.max(right.where_).saturating_add(1);
                    left = Expr {
                        start,
                        end,
                        kind: EKind::Other,
                        call_info,
                        typed,
                        where_: count,
                        splat: false,
                        assignment: false,
                        assigned_ident: None,
                    };
                }
                "|>" => {
                    if let EKind::Ident { byte, name } = &right.kind {
                        let (byte, name) = (*byte, name.clone());
                        self.set_ref(byte, RefKind::Call, &name, None, NO_ARITY);
                    }
                    left = Expr::other(start, end);
                }
                "->" => {
                    left = Expr::other(start, end);
                }
                _ => {
                    left = Expr::other(start, end);
                }
            }
        }
        Ok(left)
    }

    /// `xs...` and `1:n...`
    fn passes_any_number(&self, arg: &Arg) -> bool {
        self.slice(arg.expr.start, arg.expr.end).ends_with("...")
    }

    fn emit_bindings(&mut self, info: &CallInfo) {
        for arg in &info.args {
            if arg.expr.splat {
                continue;
            }
            if let EKind::Typed {
                name_byte: Some(_),
                name,
                type_start,
                type_end,
            } = &arg.expr.kind
            {
                let type_name =
                    crate::domain::facts::normalize_space(self.slice(*type_start, *type_end));
                self.bindings.push(RawBinding {
                    position: arg.expr.start,
                    name: name.clone(),
                    type_name,
                });
            }
        }
    }

    fn parse_unary(&mut self, nested: bool) -> Bail<Expr> {
        let Some(tok) = self.cur() else {
            return Err(());
        };
        let text = self.text_of(tok);
        if tok.kind == JTKind::Op
            && text == ":"
            && self.tok_at(self.pos + 1).is_some_and(|next| {
                next.kind == JTKind::Op && self.text_of(next) == "(" && next.start == tok.end
            })
        {
            let start = tok.start;
            self.pos += 1;
            return self.parse_quote_parens(start);
        }
        if tok.kind == JTKind::Op && text == "$" && self.dollar_ok > 0 {
            let start = tok.start;
            self.pos += 1;
            let operand = self.parse_unary(nested)?;
            let mut expr = Expr::other(start, operand.end);
            expr.call_info = operand.call_info;
            if let Some(info) = expr.call_info.as_mut() {
                info.target.name = None;
                info.target.local = false;
            }
            return Ok(expr);
        }
        if tok.kind == JTKind::Op && text == "::" {
            let start = tok.start;
            self.pos += 1;
            let operand = self.parse_unary(nested)?;
            return Ok(Expr {
                start,
                end: operand.end,
                kind: EKind::Typed {
                    name_byte: None,
                    name: String::new(),
                    type_start: operand.start,
                    type_end: operand.end,
                },
                call_info: None,
                typed: true,
                where_: 0,
                splat: false,
                assignment: false,
                assigned_ident: None,
            });
        }
        if tok.kind == JTKind::Op && matches!(text, "!" | "~" | "+" | "-" | "&" | "<:") {
            let boundary = self.tok_at(self.pos + 1).is_none_or(|next| {
                next.kind == JTKind::Newline
                    || (next.kind == JTKind::Op
                        && matches!(self.text_of(next), "," | ")" | "]" | "}" | ";"))
            });
            if !boundary {
                let start = tok.start;
                self.pos += 1;
                let operand = self.parse_unary(nested)?;
                return Ok(Expr::other(start, operand.end));
            }
        }
        if tok.kind == JTKind::Op && text == "@" {
            return self.parse_macro(nested);
        }
        if tok.kind == JTKind::Word {
            match text {
                "if" => return self.parse_if(),
                "while" => return self.parse_while(),
                "for" => return self.parse_for(),
                "let" => return self.parse_let(),
                "begin" => return self.parse_simple_block("begin"),
                "quote" => return self.parse_simple_block("quote"),
                "try" => return self.parse_try(),
                "function" => return self.parse_function(false),
                "macro" => return self.parse_function(true),
                "module" => return self.parse_module(false),
                "baremodule" => return self.parse_module(true),
                "mutable" => return self.parse_struct(true),
                "struct" => return self.parse_struct(false),
                "abstract" => return self.parse_abstract(),
                "primitive" => return self.parse_primitive(),
                "const" => return self.parse_const(),
                "local" | "global" | "return" => {
                    let start = tok.start;
                    self.pos += 1;
                    if !self.at_end()
                        && !self.is_sep()
                        && !self.is_word("end")
                        && !self.is_word("else")
                        && !self.is_word("elseif")
                        && !self.is_word("catch")
                        && !self.is_word("finally")
                        && !self.is_op(")")
                        && !self.is_op("]")
                        && !self.is_op("}")
                        && !self.is_op(",")
                    {
                        let suppress = self.is_word("in") || self.is_word("isa");
                        if suppress {
                            self.suppress_call_target = true;
                        }
                        let result = self.parse_expression(nested);
                        self.suppress_call_target = false;
                        let expr = result?;
                        return Ok(Expr::other(start, expr.end));
                    }
                    return Ok(Expr::other(start, tok.end));
                }
                "break" | "continue" => {
                    self.pos += 1;
                    return Ok(Expr::other(tok.start, tok.end));
                }
                _ => {}
            }
        }
        self.parse_postfix(nested)
    }

    fn parse_primary(&mut self, _nested: bool) -> Bail<Expr> {
        let tok = self.cur().ok_or(())?;
        match tok.kind {
            JTKind::Word => {
                let name = self.text_of(tok).to_owned();
                if matches!(
                    name.as_str(),
                    "else" | "elseif" | "catch" | "finally" | "do" | "using" | "import" | "export"
                ) {
                    return Err(());
                }
                self.pos += 1;
                Ok(Expr {
                    start: tok.start,
                    end: tok.end,
                    kind: EKind::Ident {
                        byte: tok.start,
                        name,
                    },
                    call_info: None,
                    typed: false,
                    where_: 0,
                    splat: false,
                    assignment: false,
                    assigned_ident: None,
                })
            }
            JTKind::Num => {
                self.pos += 1;
                let mut expr = Expr::other(tok.start, tok.end);
                expr.kind = EKind::NumLiteral;
                Ok(expr)
            }
            JTKind::Char | JTKind::Sym => {
                self.pos += 1;
                Ok(Expr::other(tok.start, tok.end))
            }
            JTKind::Str => {
                self.pos += 1;
                self.parse_string_interpolations(tok.start, tok.end)?;
                Ok(Expr {
                    start: tok.start,
                    end: tok.end,
                    kind: EKind::Str,
                    call_info: None,
                    typed: false,
                    where_: 0,
                    splat: false,
                    assignment: false,
                    assigned_ident: None,
                })
            }
            JTKind::Cmd => {
                self.pos += 1;
                Ok(Expr::other(tok.start, tok.end))
            }
            JTKind::Op => match self.text_of(tok) {
                "(" => self.parse_paren_group(),
                "[" => self.parse_bracket_group(),
                "{" => self.parse_brace_group(),
                other if is_operator_value(other) => {
                    self.pos += 1;
                    Ok(Expr::other(tok.start, tok.end))
                }
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    fn parse_postfix(&mut self, nested: bool) -> Bail<Expr> {
        let mut expr = self.parse_primary(nested)?;
        while let Some(tok) = self.cur() {
            let text = self.text_of(tok);
            if matches!(expr.kind, EKind::NumLiteral)
                && tok.kind == JTKind::Word
                && tok.start == expr.end
            {
                let start = expr.start;
                let rhs = self.parse_postfix(nested)?;
                expr = Expr::other(start, rhs.end);
                continue;
            }
            if matches!(expr.kind, EKind::Ident { .. })
                && matches!(tok.kind, JTKind::Str | JTKind::Cmd)
                && tok.start == expr.end
            {
                let start = expr.start;
                self.pos += 1;
                expr = Expr::other(start, tok.end);
                continue;
            }
            if tok.kind == JTKind::Op && text == "(" && tok.start == expr.end {
                let suppress_call = self.suppress_call_target;
                if suppress_call {
                    self.suppress_call_target = false;
                }
                let (args, arity, end) = self.parse_call_args()?;
                let target = match &expr.kind {
                    EKind::Ident { byte, name } => CallTarget {
                        byte: *byte,
                        name: Some(name.clone()),
                        qualifier: None,
                        local: true,
                    },
                    EKind::Curly {
                        byte,
                        name,
                        qualifier,
                    } => CallTarget {
                        byte: *byte,
                        name: Some(name.clone()),
                        qualifier: qualifier.map(|value| self.qualifier(value)),
                        local: qualifier.is_none(),
                    },
                    EKind::Field {
                        value_start,
                        value_end,
                        name_byte,
                        name,
                    } => CallTarget {
                        byte: name_byte.unwrap_or(*value_start),
                        name: name.clone(),
                        qualifier: Some(self.qualifier((*value_start, *value_end))),
                        local: false,
                    },
                    _ => CallTarget {
                        byte: expr.start,
                        name: None,
                        qualifier: None,
                        local: false,
                    },
                };
                if let Some(name) = target.name.clone().filter(|name| !is_operator(name)) {
                    let prev_byte = target
                        .byte
                        .checked_sub(1)
                        .and_then(|i| self.text.as_bytes().get(i).copied());
                    let bang_prefixed = prev_byte == Some(b'!');
                    let suppressed_keyword = matches!(name.as_str(), "in" | "isa") && bang_prefixed;
                    let suppressed_interpolated = prev_byte == Some(b'$');
                    if suppress_call || suppressed_keyword || suppressed_interpolated {
                    } else if target.local {
                        self.set_ref(target.byte, RefKind::Call, &name, None, arity);
                    } else if expr.call_info.is_none() {
                        self.set_ref(
                            target.byte,
                            RefKind::Call,
                            &name,
                            target.qualifier.clone(),
                            arity,
                        );
                    }
                    if target.qualifier.is_none()
                        && let Some(entry) = self.refs.get_mut(&target.byte)
                        && entry.kind == RefKind::Call
                        && entry.name == name
                    {
                        let mut position = 0usize;
                        for arg in &args {
                            if arg.named {
                                continue;
                            }
                            if position < usize::from(NO_ARITY)
                                && !arg.expr.splat
                                && let EKind::Ident {
                                    name: argument_name,
                                    ..
                                } = &arg.expr.kind
                            {
                                entry
                                    .julia_arguments
                                    .push((position as u8, argument_name.clone()));
                            }
                            position += 1;
                        }
                    }
                }
                if target.local
                    && target.name.as_deref() == Some("include")
                    && let Some(first) = args.first()
                    && matches!(first.expr.kind, EKind::Str)
                {
                    if self.slice(first.expr.start, first.expr.end).contains('\\') {
                        return Err(());
                    }
                    let content = self.string_content(first.expr.start, first.expr.end);
                    if let Some(content) = content
                        && !content.is_empty()
                    {
                        self.imports.push(Import {
                            spec: Name::new(engine::unquote(&content)),
                            alias: None,
                            names: Vec::new(),
                            line: self.line_at(expr.start),
                            reexport: false,
                            type_only: false,
                        });
                    }
                }
                if target.local
                    && target.qualifier.is_none()
                    && target.name.as_deref() == Some("get")
                    && args.len() >= 2
                {
                    let is_env = matches!(
                        &args[0].expr.kind,
                        EKind::Ident { name, .. } if name == "ENV"
                    );
                    if is_env && let EKind::Str = args[1].expr.kind {
                        if self
                            .slice(args[1].expr.start, args[1].expr.end)
                            .contains('\\')
                        {
                            return Err(());
                        }
                        if let Some(content) =
                            self.string_content(args[1].expr.start, args[1].expr.end)
                        {
                            self.envs.push(RawEnv {
                                name: engine::unquote(&content).to_owned(),
                                position: expr.start,
                            });
                        }
                    }
                }
                let info = CallInfo { target, args };
                expr = Expr {
                    start: expr.start,
                    end,
                    kind: EKind::Call,
                    call_info: Some(info),
                    typed: false,
                    where_: 0,
                    splat: false,
                    assignment: false,
                    assigned_ident: None,
                };
                continue;
            }
            if tok.kind == JTKind::Op && text == "[" && tok.start == expr.end {
                let (args, end, saw_semicolon) = self.parse_bracket_items(true)?;
                if let EKind::Ident { byte, name } = &expr.kind
                    && name == "ENV"
                    && !saw_semicolon
                    && args.len() == 1
                    && let Some(first) = args.first()
                    && matches!(first.kind, EKind::Str)
                {
                    if self.slice(first.start, first.end).contains('\\')
                        || self.slice(first.end, end).contains('\n')
                    {
                        return Err(());
                    }
                    if let Some(content) = self.string_content(first.start, first.end) {
                        self.envs.push(RawEnv {
                            name: engine::unquote(&content).to_owned(),
                            position: *byte,
                        });
                    }
                }
                let start = expr.start;
                let _ = nested;
                let mut indexed = Expr::other(start, end);
                indexed.kind = EKind::Index;
                expr = indexed;
                continue;
            }
            if tok.kind == JTKind::Op && text == "{" && tok.start == expr.end {
                if let EKind::Ident { byte, name } = &expr.kind {
                    let dollar_prefixed =
                        *byte > 0 && self.text.as_bytes().get(*byte - 1) == Some(&b'$');
                    if !dollar_prefixed {
                        self.emit_type(*byte, name);
                    }
                }
                let (_, end) = self.parse_brace_items()?;
                let start = expr.start;
                let mut braced = Expr::other(start, end);
                braced.kind = match expr.kind {
                    EKind::Ident { byte, name } => EKind::Curly {
                        byte,
                        name,
                        qualifier: None,
                    },
                    EKind::Field {
                        value_start,
                        value_end,
                        name_byte: Some(byte),
                        name: Some(name),
                    } => EKind::Curly {
                        byte,
                        name,
                        qualifier: Some((value_start, value_end)),
                    },
                    _ => EKind::Index,
                };
                expr = braced;
                continue;
            }
            if tok.kind == JTKind::Op && text == "." {
                if self.op_at(self.pos + 1, "(") {
                    self.pos += 1;
                    let (_, _, end) = self.parse_call_args()?;
                    let start = expr.start;
                    expr = Expr::other(start, end);
                    continue;
                }
                let value_start = expr.start;
                let value_end = expr.end;
                self.pos += 1;
                let Some(name_tok) = self.cur() else {
                    return Err(());
                };
                let field_end;
                let field_name;
                let name_byte;
                let is_macro_field = name_tok.kind == JTKind::Op && self.text_of(name_tok) == "@";
                match name_tok.kind {
                    JTKind::Word => {
                        let name = self.text_of(name_tok).to_owned();
                        field_name = Some(name);
                        name_byte = Some(name_tok.start);
                        field_end = name_tok.end;
                        self.pos += 1;
                    }
                    JTKind::Sym => {
                        // `Base.:+(a, b)`
                        let named = self.text_of(name_tok);
                        let operator = named.strip_prefix(':').filter(|name| is_operator(name));
                        field_name = operator.map(str::to_owned);
                        name_byte = operator.map(|_| name_tok.start + 1);
                        field_end = name_tok.end;
                        self.pos += 1;
                    }
                    JTKind::Op if self.text_of(name_tok) == "@" => {
                        self.pos += 1;
                        let Some(word) = self.cur() else {
                            return Err(());
                        };
                        if word.kind != JTKind::Word {
                            return Err(());
                        }
                        field_name = Some(format!("@{}", self.text_of(word)));
                        name_byte = Some(word.start);
                        field_end = word.end;
                        self.pos += 1;
                    }
                    JTKind::Op if self.text_of(name_tok) == ":" => {
                        self.pos += 1;
                        if !self.op_at(self.pos, "(") {
                            return Err(());
                        }
                        let group = self.parse_paren_group()?;
                        // `Base.:(==)(a, b)`
                        let inside = self.slice(group.start + 1, group.end - 1);
                        let operator = Some(inside.trim()).filter(|name| is_operator(name));
                        field_name = operator.map(str::to_owned);
                        name_byte = operator
                            .map(|_| group.start + 1 + (inside.len() - inside.trim_start().len()));
                        field_end = group.end;
                    }
                    JTKind::Op if self.text_of(name_tok) == "$" => {
                        self.pos += 1;
                        let Some(next) = self.cur() else {
                            return Err(());
                        };
                        if next.kind == JTKind::Word {
                            field_name = None;
                            name_byte = None;
                            field_end = next.end;
                            self.pos += 1;
                        } else if next.kind == JTKind::Op && self.text_of(next) == "(" {
                            let group = self.parse_paren_group()?;
                            field_name = None;
                            name_byte = None;
                            field_end = group.end;
                        } else {
                            return Err(());
                        }
                    }
                    _ => return Err(()),
                }
                expr = Expr {
                    start: value_start,
                    end: field_end,
                    kind: EKind::Field {
                        value_start,
                        value_end,
                        name_byte,
                        name: field_name,
                    },
                    call_info: None,
                    typed: false,
                    where_: 0,
                    splat: false,
                    assignment: false,
                    assigned_ident: None,
                };
                if is_macro_field {
                    let mut mac_end = expr.end;
                    self.parse_macro_tail(&mut mac_end, nested, false)?;
                    let mut mac = Expr::other(value_start, mac_end);
                    mac.kind = EKind::Macro;
                    expr = mac;
                }
                continue;
            }
            if tok.kind == JTKind::Op && text == "'" && tok.start == expr.end {
                self.pos += 1;
                let start = expr.start;
                expr = Expr::other(start, tok.end);
                continue;
            }
            if tok.kind == JTKind::Op && text == "..." {
                self.pos += 1;
                expr.end = tok.end;
                expr.splat = true;
                continue;
            }
            if tok.kind == JTKind::Word && text == "do" {
                if !matches!(
                    expr.kind,
                    EKind::Call | EKind::Ident { .. } | EKind::Field { .. }
                ) {
                    return Err(());
                }
                self.pos += 1;
                // Optional do-block parameters until a statement separator.
                if !self.at_end() && !self.is_sep() && !self.is_word("end") {
                    loop {
                        let Some(param) = self.cur() else {
                            return Err(());
                        };
                        if param.kind == JTKind::Word {
                            if !can_end_word(self.text_of(param)) {
                                return Err(());
                            }
                            self.pos += 1;
                        } else if self.op_at(self.pos, "(") {
                            let _ = self.parse_paren_group()?;
                        } else {
                            return Err(());
                        }
                        if self.is_op(",") {
                            self.pos += 1;
                            self.skip_newlines();
                            continue;
                        }
                        break;
                    }
                }
                if !self.is_sep() && !self.is_word("end") {
                    return Err(());
                }
                self.take_header_separator();
                let stop = self.parse_block_until(&["end"])?;
                if stop != 0 {
                    return Err(());
                }
                let end_tok = self.cur().ok_or(())?;
                self.pos += 1;
                expr.end = end_tok.end;
                // The block is the first argument.
                if let Some(info) = &expr.call_info
                    && let Some(entry) = self.refs.get_mut(&info.target.byte)
                    && entry.kind == RefKind::Call
                {
                    if entry.arity < NO_ARITY - 1 {
                        entry.arity += 1;
                    }
                    for argument in &mut entry.julia_arguments {
                        argument.0 += 1;
                    }
                }
                continue;
            }
            break;
        }
        Ok(expr)
    }

    fn parse_string_content_start(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        if self.slice(start, end).starts_with("\"\"\"") && end >= start + 6 {
            Some((start + 3, end - 3))
        } else if end >= start + 2 {
            Some((start + 1, end - 1))
        } else {
            None
        }
    }

    fn string_content(&self, start: usize, end: usize) -> Option<String> {
        let (a, b) = self.parse_string_content_start(start, end)?;
        let raw = self.text.get(a..b)?;
        let mut out = String::with_capacity(raw.len());
        let bytes = raw.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 1;
                let escape = char_at(raw, i)?;
                if escape == 'u' && bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'}' {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                } else {
                    i += escape.len_utf8();
                }
                continue;
            }
            if bytes[i] == b'$' && i + 1 < bytes.len() {
                let next = char_at(raw, i + 1)?;
                if next == '(' {
                    let mut depth = 1usize;
                    i += 2;
                    while i < bytes.len() && depth > 0 {
                        match bytes[i] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            b'\\' => {
                                i += 1;
                                if i < bytes.len() {
                                    i += char_at(raw, i).map_or(1, char::len_utf8);
                                }
                                continue;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    continue;
                }
                if is_word_char(next) {
                    i += 1;
                    while i < bytes.len() {
                        let ch = char_at(raw, i)?;
                        if is_word_char(ch) {
                            i += ch.len_utf8();
                        } else if ch == '!' {
                            i += 1;
                            break;
                        } else {
                            break;
                        }
                    }
                    continue;
                }
            }
            let ch = char_at(raw, i)?;
            out.push(ch);
            i += ch.len_utf8();
        }
        Some(out)
    }

    fn parse_string_interpolations(&mut self, start: usize, end: usize) -> Bail<()> {
        let (content_start, content_end) = self.parse_string_content_start(start, end).ok_or(())?;
        let mut cursor = content_start;
        while cursor < content_end {
            let bytes = self.text.as_bytes();
            if bytes[cursor] == b'\\' {
                cursor += 1;
                if cursor < content_end {
                    cursor += char_at(self.text, cursor).map_or(1, char::len_utf8);
                }
                continue;
            }
            if bytes[cursor] != b'$' {
                cursor += char_at(self.text, cursor).map_or(1, char::len_utf8);
                continue;
            }
            let next_index = cursor + 1;
            let next = char_at(self.text, next_index).ok_or(())?;
            if next == '(' {
                let close = find_interp_close(self.text, next_index, content_end).ok_or(())?;
                let inner_slice = self.text.get(next_index + 1..close).ok_or(())?;
                if inner_slice.contains('#') {
                    return Err(());
                }
                let mut inner = lex(inner_slice)?;
                for tok in &mut inner {
                    tok.start += next_index + 1;
                    tok.end += next_index + 1;
                }
                if inner.is_empty() {
                    return Err(());
                }
                {
                    let mut sub = JSkim {
                        text: self.text,
                        path: self.path,
                        hooks: self.hooks,
                        toks: inner,
                        pos: 0,
                        line_starts: self.line_starts.clone(),
                        defs: Vec::new(),
                        refs: HashMap::default(),
                        bindings: Vec::new(),
                        imports: Vec::new(),
                        envs: Vec::new(),
                        ternary_stop: 0,
                        dollar_ok: self.dollar_ok,
                        quote_depth: 0,
                        suppress_call_target: false,
                    };
                    sub.parse_expression(false)?;
                    if !sub.at_end() {
                        return Err(());
                    }
                    for (byte, raw) in sub.refs {
                        self.refs.insert(byte, raw);
                    }
                    self.imports.extend(sub.imports);
                    self.envs.extend(sub.envs);
                    self.bindings.extend(sub.bindings);
                    self.defs.extend(sub.defs);
                }
                cursor = close + 1;
                continue;
            }
            if next.is_ascii_digit() || !is_word_char(next) {
                return Err(());
            }
            cursor = next_index + next.len_utf8();
            while cursor < content_end {
                let ch = char_at(self.text, cursor).ok_or(())?;
                if is_word_char(ch) {
                    cursor += ch.len_utf8();
                } else if ch == '!' {
                    cursor += 1;
                    break;
                } else {
                    break;
                }
            }
        }
        Ok(())
    }

    fn parse_macro_tail(&mut self, end: &mut usize, nested: bool, greedy: bool) -> Bail<()> {
        self.dollar_ok += 1;
        let result: Bail<()> = (|| {
            loop {
                if self.at_end()
                    || self.is_sep()
                    || self.is_word("end")
                    || self.is_op(")")
                    || self.is_op("]")
                    || self.is_op("}")
                    || (!greedy && self.is_op(","))
                {
                    break;
                }
                if self.is_op(",") {
                    self.pos += 1;
                    continue;
                }
                let keyword_operand = self.is_word("in") || self.is_word("isa");
                if keyword_operand {
                    self.suppress_call_target = true;
                }
                let before = self.pos;
                let arg_result = self.parse_expression(nested);
                self.suppress_call_target = false;
                let arg = arg_result?;
                if keyword_operand
                    && !(self.at_end()
                        || self.is_sep()
                        || self.is_word("end")
                        || self.is_op(")")
                        || self.is_op("]")
                        || self.is_op("}"))
                {
                    return Err(());
                }
                *end = arg.end;
                if self.pos == before {
                    return Err(());
                }
            }
            Ok(())
        })();
        self.dollar_ok -= 1;
        result
    }

    fn parse_macro(&mut self, nested: bool) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1; // @
        let Some(name) = self.cur() else {
            return Err(());
        };
        if !matches!(name.kind, JTKind::Word | JTKind::Op) {
            return Err(());
        }
        let mut end = name.end;
        self.pos += 1;
        let greedy = self.is_op("::");
        self.parse_macro_tail(&mut end, nested, greedy)?;
        let mut expr = Expr::other(start, end);
        expr.kind = EKind::Macro;
        Ok(expr)
    }

    fn parse_quote_parens(&mut self, start: usize) -> Bail<Expr> {
        if !self.is_op("(") {
            return Err(());
        }
        self.pos += 1;
        self.quote_depth += 1;
        self.dollar_ok += 1;
        let result: Bail<usize> = (|| {
            loop {
                self.skip_newlines();
                if self.at_end() {
                    return Err(());
                }
                if self.is_op(")") {
                    let end = self.cur().ok_or(())?.end;
                    self.pos += 1;
                    return Ok(end);
                }
                if self.is_op(";") {
                    self.pos += 1;
                    continue;
                }
                self.parse_statement()?;
                if self.is_op(")") {
                    continue;
                }
                if self.is_op(";") {
                    self.pos += 1;
                    continue;
                }
                if self.is_newline() {
                    self.skip_newlines();
                    continue;
                }
                return Err(());
            }
        })();
        self.quote_depth -= 1;
        self.dollar_ok -= 1;
        let end = result?;
        Ok(Expr::other(start, end))
    }

    fn parse_paren_group(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        self.skip_newlines();
        if self.is_op(")") {
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            return Ok({
                let mut e = Expr::other(start, end);
                e.kind = EKind::Group;
                e
            });
        }
        loop {
            self.skip_newlines();
            if self.is_op(")") {
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                return Ok({
                    let mut e = Expr::other(start, end);
                    e.kind = EKind::Group;
                    e
                });
            }
            if self.is_op(",") || self.is_op(";") {
                self.pos += 1;
                self.skip_newlines();
                continue;
            }
            let before = self.pos;
            let _ = self.parse_expression(true)?;
            if self.pos == before {
                return Err(());
            }
            self.skip_newlines();
            if self.is_word("for") {
                self.pos += 1;
                loop {
                    self.skip_newlines();
                    if self.is_op(")") || self.is_op(";") {
                        break;
                    }
                    if self.is_word("if") || self.is_word("for") {
                        self.pos += 1;
                        continue;
                    }
                    let before = self.pos;
                    let _ = self.parse_expression(true)?;
                    if self.pos == before {
                        return Err(());
                    }
                    self.skip_newlines();
                    if self.is_op(",") {
                        self.pos += 1;
                        continue;
                    }
                    if self.is_word("if") || self.is_word("for") {
                        self.pos += 1;
                        continue;
                    }
                    if self.is_op(")") || self.is_op(";") {
                        break;
                    }
                    return Err(());
                }
                continue;
            }
            if self.is_op(",") || self.is_op(";") {
                self.pos += 1;
                continue;
            }
            if self.is_op(")") {
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                return Ok({
                    let mut e = Expr::other(start, end);
                    e.kind = EKind::Group;
                    e
                });
            }
            return Err(());
        }
    }

    fn parse_bracket_group(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        let (_, end, _) = self.parse_bracket_items(true)?;
        Ok(Expr::other(start, end))
    }

    fn parse_bracket_items(&mut self, from_open: bool) -> Bail<(Vec<Expr>, usize, bool)> {
        if from_open {
            if !self.is_op("[") {
                return Err(());
            }
            self.pos += 1;
        }
        let mut items = Vec::new();
        let mut had_item = false;
        let mut last_was_sep = false;
        let mut saw_semicolon = false;
        loop {
            self.skip_newlines();
            if self.at_end() {
                return Err(());
            }
            if self.is_op("]") {
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                return Ok((items, end, saw_semicolon));
            }
            if self.is_op(",") || self.is_op(";") {
                if !had_item || last_was_sep {
                    return Err(());
                }
                if self.is_op(";") {
                    saw_semicolon = true;
                }
                last_was_sep = true;
                self.pos += 1;
                continue;
            }
            if self.is_word("for") || self.is_word("if") {
                if !had_item || last_was_sep {
                    return Err(());
                }
                self.pos += 1;
                last_was_sep = false;
                continue;
            }
            let before = self.pos;
            let expr = self.parse_expression(true)?;
            if self.pos == before {
                return Err(());
            }
            items.push(expr);
            had_item = true;
            last_was_sep = false;
        }
    }

    fn parse_brace_group(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        let (_, end) = self.parse_brace_items()?;
        Ok(Expr::other(start, end))
    }

    fn parse_brace_items(&mut self) -> Bail<(Vec<Expr>, usize)> {
        if !self.is_op("{") {
            return Err(());
        }
        self.pos += 1;
        let mut items = Vec::new();
        let mut last_was_comma = false;
        loop {
            self.skip_newlines();
            if self.at_end() {
                return Err(());
            }
            if self.is_op("}") {
                if last_was_comma {
                    return Err(());
                }
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                return Ok((items, end));
            }
            if self.is_op(";") {
                return Err(());
            }
            if self.is_op(",") {
                if items.is_empty() || last_was_comma {
                    return Err(());
                }
                last_was_comma = true;
                self.pos += 1;
                continue;
            }
            let before = self.pos;
            let expr = self.parse_expression(true)?;
            if self.pos == before {
                return Err(());
            }
            items.push(expr);
            self.skip_newlines();
            if self.is_op(",") {
                last_was_comma = true;
                self.pos += 1;
                continue;
            }
            if self.is_op(";") {
                return Err(());
            }
            if self.is_op("}") {
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                return Ok((items, end));
            }
            return Err(());
        }
    }

    fn parse_call_args(&mut self) -> Bail<(Vec<Arg>, u8, usize)> {
        if !self.is_op("(") {
            return Err(());
        }
        self.pos += 1;
        let mut args: Vec<Arg> = Vec::new();
        let mut after_semicolon = false;
        let mut semicolon_awaits_arg = false;
        let mut last_was_comma = false;
        let mut had_item = false;
        let mut generator_extra = 0usize;
        loop {
            self.skip_newlines();
            if self.at_end() {
                return Err(());
            }
            if self.is_op(")") {
                if semicolon_awaits_arg {
                    return Err(());
                }
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                let count = args.iter().filter(|arg| !arg.named).count() + generator_extra;
                let arity = if args.iter().any(|arg| self.passes_any_number(arg)) {
                    NO_ARITY
                } else {
                    u8::try_from(count).unwrap_or(NO_ARITY - 1)
                };
                return Ok((args, arity, end));
            }
            if self.is_op(";") {
                if semicolon_awaits_arg || last_was_comma {
                    return Err(());
                }
                after_semicolon = true;
                semicolon_awaits_arg = true;
                last_was_comma = false;
                had_item = true;
                self.pos += 1;
                continue;
            }
            if self.is_op(",") {
                if semicolon_awaits_arg || last_was_comma || !had_item {
                    return Err(());
                }
                last_was_comma = true;
                self.pos += 1;
                continue;
            }
            let before = self.pos;
            let expr = self.parse_expression(true)?;
            if self.pos == before {
                return Err(());
            }
            let _ = after_semicolon;
            semicolon_awaits_arg = false;
            last_was_comma = false;
            had_item = true;
            let named = expr.assignment;
            args.push(Arg { expr, named });
            self.skip_newlines();
            if self.is_word("for") {
                self.pos += 1;
                generator_extra += 1;
                loop {
                    self.skip_newlines();
                    if self.is_op(")") || self.is_op(",") || self.is_op(";") {
                        break;
                    }
                    if self.is_word("if") {
                        self.pos += 1;
                        continue;
                    }
                    let before = self.pos;
                    let _ = self.parse_expression(true)?;
                    if self.pos == before {
                        return Err(());
                    }
                    self.skip_newlines();
                    if self.is_op(",") {
                        self.pos += 1;
                        continue;
                    }
                    if self.is_word("for") {
                        self.pos += 1;
                        continue;
                    }
                    if self.is_word("if") {
                        self.pos += 1;
                        continue;
                    }
                    break;
                }
            }
            if self.is_op(",") {
                if semicolon_awaits_arg || last_was_comma {
                    return Err(());
                }
                last_was_comma = true;
                self.pos += 1;
                continue;
            }
            if self.is_op(";") {
                if semicolon_awaits_arg || last_was_comma {
                    return Err(());
                }
                after_semicolon = true;
                semicolon_awaits_arg = true;
                last_was_comma = false;
                self.pos += 1;
                continue;
            }
            if self.is_op(")") {
                if semicolon_awaits_arg {
                    return Err(());
                }
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                let count = args.iter().filter(|arg| !arg.named).count() + generator_extra;
                let arity = if args.iter().any(|arg| self.passes_any_number(arg)) {
                    NO_ARITY
                } else {
                    u8::try_from(count).unwrap_or(NO_ARITY - 1)
                };
                return Ok((args, arity, end));
            }
            return Err(());
        }
    }

    fn parse_if(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        let _ = self.parse_expression(false)?;
        if !self.is_sep() && !self.is_word("end") {
            return Err(());
        }
        self.take_header_separator();
        loop {
            let stop = self.parse_block_until(&["elseif", "else", "end"])?;
            if stop == 0 {
                self.pos += 1;
                let _ = self.parse_expression(false)?;
                if !self.is_sep() && !self.is_word("end") {
                    return Err(());
                }
                self.take_header_separator();
                continue;
            }
            if stop == 1 {
                self.pos += 1;
                self.take_header_separator();
                let stop2 = self.parse_block_until(&["end"])?;
                if stop2 != 0 {
                    return Err(());
                }
                let end = self.cur().ok_or(())?.end;
                self.pos += 1;
                return Ok(Expr::other(start, end));
            }
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            return Ok(Expr::other(start, end));
        }
    }

    fn parse_while(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        let _ = self.parse_expression(false)?;
        if !self.is_sep() && !self.is_word("end") {
            return Err(());
        }
        self.take_header_separator();
        let stop = self.parse_block_until(&["end"])?;
        if stop != 0 {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        Ok(Expr::other(start, end))
    }

    fn parse_for(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        loop {
            if self.at_end() || self.is_sep() || self.is_word("end") {
                break;
            }
            let before = self.pos;
            let _ = self.parse_expression(false)?;
            if self.pos == before {
                return Err(());
            }
            if self.is_op(",") {
                self.pos += 1;
                continue;
            }
            if self.is_word("in") || self.is_word("=") {
                continue;
            }
            break;
        }
        self.take_header_separator();
        let stop = self.parse_block_until(&["end"])?;
        if stop != 0 {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        Ok(Expr::other(start, end))
    }

    fn parse_let(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        loop {
            if self.at_end() || self.is_sep() || self.is_word("end") {
                break;
            }
            let before = self.pos;
            let _ = self.parse_expression(false)?;
            if self.pos == before {
                return Err(());
            }
            if self.is_op(",") {
                self.pos += 1;
                continue;
            }
            break;
        }
        if !self.is_sep() && !self.is_word("end") {
            return Err(());
        }
        self.take_header_separator();
        let stop = self.parse_block_until(&["end"])?;
        if stop != 0 {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        Ok(Expr::other(start, end))
    }

    fn parse_simple_block(&mut self, keyword: &str) -> Bail<Expr> {
        if !self.is_word(keyword) {
            return Err(());
        }
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        let quote = keyword == "quote";
        if quote {
            self.dollar_ok += 1;
        }
        self.take_header_separator();
        let stop_result = self.parse_block_until(&["end"]);
        if quote {
            self.dollar_ok -= 1;
        }
        let stop = stop_result?;
        if stop != 0 {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        Ok(Expr::other(start, end))
    }

    fn parse_try(&mut self) -> Bail<Expr> {
        let start = self.cur().ok_or(())?.start;
        self.pos += 1;
        self.take_header_separator();
        let stop = self.parse_block_until(&["catch", "finally", "end"])?;
        match stop {
            0 => {
                self.pos += 1;
                if !self.at_end()
                    && !self.is_sep()
                    && !self.is_word("finally")
                    && !self.is_word("end")
                {
                    let _ = self.parse_expression(false)?;
                }
                if !self.is_sep() && !self.is_word("end") && !self.is_word("finally") {
                    return Err(());
                }
                self.take_header_separator();
                let after_catch = self.parse_block_until(&["finally", "end"])?;
                if after_catch == 0 {
                    self.pos += 1;
                    self.take_header_separator();
                    let finally_stop = self.parse_block_until(&["end"])?;
                    if finally_stop != 0 {
                        return Err(());
                    }
                }
            }
            1 => {
                self.pos += 1;
                self.take_header_separator();
                let finally_stop = self.parse_block_until(&["end"])?;
                if finally_stop != 0 {
                    return Err(());
                }
            }
            2 => {}
            _ => return Err(()),
        }
        if !self.is_word("end") {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        Ok(Expr::other(start, end))
    }

    fn parse_module(&mut self, bare: bool) -> Bail<Expr> {
        let token = self.cur().ok_or(())?;
        if !(bare && self.text_of(token) == "baremodule")
            && !(!bare && self.text_of(token) == "module")
        {
            return Err(());
        }
        let start = token.start;
        self.pos += 1;
        let name_tok = self.cur().ok_or(())?;
        if name_tok.kind != JTKind::Word {
            return Err(());
        }
        let name = self.text_of(name_tok).to_owned();
        let name_byte = name_tok.start;
        self.pos += 1;
        if !self.is_sep() && !self.is_word("end") {
            return Err(());
        }
        let end = if self.is_word("end") {
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            end
        } else {
            self.take_header_separator();
            let stop = self.parse_block_until(&["end"])?;
            if stop != 0 {
                return Err(());
            }
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            end
        };
        let doc = self.doc_for(start);
        self.defs.push(RawDef {
            start,
            end,
            header_end: None,
            name,
            kind: SymKind::Mod,
            name_byte,
            doc,
        });
        Ok(Expr::other(start, end))
    }

    fn parse_struct(&mut self, mutable: bool) -> Bail<Expr> {
        let first = self.cur().ok_or(())?;
        let start = first.start;
        if mutable {
            if self.text_of(first) != "mutable" {
                return Err(());
            }
            self.pos += 1;
            if !self.is_word("struct") {
                return Err(());
            }
            self.pos += 1;
        } else {
            if self.text_of(first) != "struct" {
                return Err(());
            }
            self.pos += 1;
        }
        let mut interpolated_name = false;
        if self.is_op("$") {
            let dollar = self.cur().ok_or(())?;
            let adjacent_name = self
                .tok_at(self.pos + 1)
                .is_some_and(|next| next.kind == JTKind::Word && next.start == dollar.end);
            if !adjacent_name {
                return Err(());
            }
            interpolated_name = true;
            self.pos += 1;
        }
        let name_tok = self.cur().ok_or(())?;
        if name_tok.kind != JTKind::Word {
            return Err(());
        }
        let name = self.text_of(name_tok).to_owned();
        let name_byte = name_tok.start;
        self.pos += 1;
        let mut head_end = name_tok.end;
        if self.is_op("{") {
            if !interpolated_name {
                self.emit_type(name_byte, &name);
            }
            (_, head_end) = self.parse_brace_items()?;
        }
        if self.is_op("<:") {
            head_end = self.parse_supertype()?;
        }
        if !self.is_sep() && !self.is_word("end") {
            return Err(());
        }
        let end = if self.is_word("end") {
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            end
        } else {
            self.take_header_separator();
            let stop = self.parse_block_until(&["end"])?;
            if stop != 0 {
                return Err(());
            }
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            end
        };
        if !interpolated_name {
            let doc = self.doc_for(start);
            self.defs.push(RawDef {
                start,
                end,
                header_end: self.line_end(head_end, end),
                name,
                kind: SymKind::Struct,
                name_byte,
                doc,
            });
        }
        Ok(Expr::other(start, end))
    }

    /// `<: AbstractDict{K, V}` of a type; gives its end.
    fn parse_supertype(&mut self) -> Bail<usize> {
        self.pos += 1;
        self.skip_newlines();
        let parent = self.parse_expression(false)?;
        let named = match &parent.kind {
            EKind::Ident { byte, name } => Some((*byte, name, None)),
            EKind::Curly {
                byte,
                name,
                qualifier,
            } => Some((*byte, name, *qualifier)),
            EKind::Field {
                value_start,
                value_end,
                name_byte: Some(byte),
                name: Some(name),
            } => Some((*byte, name, Some((*value_start, *value_end)))),
            _ => None,
        };
        if let Some((byte, name, qualifier)) = named {
            let qualifier = qualifier.map(|value| self.qualifier(value));
            self.set_ref(byte, RefKind::Inherit, name, qualifier, 0);
        }
        Ok(parent.end)
    }

    fn qualifier(&self, (start, end): (usize, usize)) -> String {
        crate::domain::facts::clip_space(self.slice(start, end), 80).to_owned()
    }

    /// The end of the line that holds `from`, at most `end`.
    fn line_end(&self, from: usize, end: usize) -> Option<usize> {
        let rest = self.text.get(from..end)?;
        Some(rest.find('\n').map_or(end, |at| from + at))
    }

    fn parse_abstract(&mut self) -> Bail<Expr> {
        let token = self.cur().ok_or(())?;
        if self.text_of(token) != "abstract" {
            return Err(());
        }
        let start = token.start;
        self.pos += 1;
        if !self.is_word("type") {
            return Err(());
        }
        self.pos += 1;
        let name_tok = self.cur().ok_or(())?;
        if name_tok.kind != JTKind::Word {
            return Err(());
        }
        let name = self.text_of(name_tok).to_owned();
        let name_byte = name_tok.start;
        self.pos += 1;
        let mut head_end = name_tok.end;
        if self.is_op("{") {
            self.emit_type(name_byte, &name);
            (_, head_end) = self.parse_brace_items()?;
        }
        if self.is_op("<:") {
            head_end = self.parse_supertype()?;
        }
        self.skip_newlines();
        if !self.is_word("end") {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        let doc = self.doc_for(start);
        self.defs.push(RawDef {
            start,
            end,
            header_end: self.line_end(head_end, end),
            name,
            kind: SymKind::Iface,
            name_byte,
            doc,
        });
        Ok(Expr::other(start, end))
    }

    fn parse_primitive(&mut self) -> Bail<Expr> {
        let token = self.cur().ok_or(())?;
        if self.text_of(token) != "primitive" {
            return Err(());
        }
        let start = token.start;
        self.pos += 1;
        if !self.is_word("type") {
            return Err(());
        }
        self.pos += 1;
        while !self.at_end() && !self.is_word("end") {
            self.pos += 1;
        }
        if !self.is_word("end") {
            return Err(());
        }
        let end = self.cur().ok_or(())?.end;
        self.pos += 1;
        Ok(Expr::other(start, end))
    }

    fn parse_const(&mut self) -> Bail<Expr> {
        let token = self.cur().ok_or(())?;
        if self.text_of(token) != "const" {
            return Err(());
        }
        let start = token.start;
        self.pos += 1;
        let first = self.parse_expression(false)?;
        // `const (a, b) = ..` is left to the grammar.
        if !first.assignment || self.text[first.start..].starts_with('(') {
            return Err(());
        }
        let mut end = first.end;
        let first_ident = first.assigned_ident.clone();
        while self.is_op(",") {
            self.pos += 1;
            self.skip_newlines();
            let next = self.parse_expression(false)?;
            end = next.end;
        }
        if let Some((name_byte, name)) = first_ident {
            let doc = self.doc_for(start);
            self.defs.push(RawDef {
                start,
                end,
                header_end: self.line_end(start, end),
                name,
                kind: SymKind::Const,
                name_byte,
                doc,
            });
        }
        Ok(Expr::other(start, end))
    }

    fn parse_function(&mut self, is_macro: bool) -> Bail<Expr> {
        let token = self.cur().ok_or(())?;
        let keyword = if is_macro { "macro" } else { "function" };
        if self.text_of(token) != keyword {
            return Err(());
        }
        let start = token.start;
        self.pos += 1;
        let sig_tok = self.cur().ok_or(())?;
        if is_macro && sig_tok.kind != JTKind::Word {
            return Err(());
        }
        if !is_macro && sig_tok.kind == JTKind::Op && self.text_of(sig_tok) != "(" {
            return Err(());
        }
        let signature = self.parse_expression(false)?;
        if !signature.typed
            && signature.where_ == 0
            && signature.call_info.is_none()
            && !(sig_tok.kind == JTKind::Op && self.text_of(sig_tok) == "(")
        {
            return Err(());
        }
        let mut def_name: Option<(usize, String)> = None;
        if !is_macro {
            if let Some(info) = &signature.call_info {
                def_name = info
                    .target
                    .name
                    .clone()
                    .map(|name| (info.target.byte, name));
                if signature.where_ <= 2 {
                    self.emit_bindings(info);
                }
            }
        } else if matches!(signature.kind, EKind::Call)
            && !signature.typed
            && signature.where_ == 0
            && let Some(info) = &signature.call_info
            && info.target.local
        {
            def_name = info
                .target
                .name
                .clone()
                .map(|name| (info.target.byte, name));
        }
        if !self.is_sep() && !self.is_word("end") {
            return Err(());
        }
        let end = if self.is_word("end") {
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            end
        } else {
            self.take_header_separator();
            let stop = self.parse_block_until(&["end"])?;
            if stop != 0 {
                return Err(());
            }
            let end = self.cur().ok_or(())?.end;
            self.pos += 1;
            end
        };
        if let Some((name_byte, name)) = def_name
            && signature.where_ <= 2
        {
            let doc = self.doc_for(start);
            self.defs.push(RawDef {
                start,
                end,
                header_end: Some(signature.end),
                name,
                kind: if is_macro {
                    SymKind::Macro
                } else {
                    SymKind::Fn
                },
                name_byte,
                doc,
            });
        }
        Ok(Expr::other(start, end))
    }

    fn strip_comment(text: &str) -> String {
        text.lines()
            .map(|line| line.trim().trim_start_matches('#').trim())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn comment_on_line(&self, line_no: u32) -> Option<(bool, String)> {
        let index = usize::try_from(line_no).ok()?.checked_sub(1)?;
        let start = *self.line_starts.get(index)?;
        let end = self
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.text.len());
        let line = self.slice(start, end).trim_end_matches(['\r', '\n']);
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        let mut hash = None;
        while pos < bytes.len() {
            if bytes[pos] == b'#' {
                let absolute = start + pos;
                let inside = self
                    .toks
                    .iter()
                    .rev()
                    .find(|tok| tok.start <= absolute)
                    .is_some_and(|tok| {
                        matches!(tok.kind, JTKind::Str | JTKind::Char | JTKind::Cmd)
                            && absolute < tok.end
                    });
                if !inside {
                    hash = Some(pos);
                    break;
                }
            }
            pos += 1;
        }
        let hash = hash?;
        let before = line.get(..hash).unwrap_or("").trim();
        let rest = line.get(hash..).unwrap_or("");
        if start == 0 && rest.starts_with("#!") {
            return Some((true, String::new()));
        }
        Some((!before.is_empty(), Self::strip_comment(rest)))
    }

    fn doc_for(&self, def_start: usize) -> String {
        let line = self.line_at(def_start);
        if line <= 1 {
            return String::new();
        }
        let line_start = self
            .line_starts
            .get((line as usize).saturating_sub(1))
            .copied()
            .unwrap_or(0);
        if !self.slice(line_start, def_start).trim().is_empty() {
            return String::new();
        }
        let mut lines = Vec::new();
        let mut current_line = line - 1;
        while let Some((code_before, text)) = self.comment_on_line(current_line) {
            if code_before {
                break;
            }
            if !text.is_empty() {
                lines.push(text);
            }
            if current_line <= 1 {
                break;
            }
            current_line -= 1;
        }
        lines.reverse();
        if lines.is_empty() {
            return String::new();
        }
        crate::domain::facts::first_sentence(&lines.join(" "))
    }

    fn file_doc(&self) -> String {
        let mut lines = Vec::new();
        let mut line = 1usize;
        while let Some(&start) = self.line_starts.get(line - 1) {
            let end = self
                .line_starts
                .get(line)
                .copied()
                .unwrap_or(self.text.len());
            let text = self.slice(start, end).trim_end_matches(['\r', '\n']);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                line += 1;
                continue;
            }
            if trimmed.starts_with("#!") {
                line += 1;
                continue;
            }
            if trimmed.starts_with('#') {
                lines.push(Self::strip_comment(trimmed));
                line += 1;
                continue;
            }
            break;
        }
        crate::domain::facts::clip_space(&lines.join(" "), 400)
    }

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|d| (d.start, std::cmp::Reverse(d.end)));
        let ranges: Vec<(usize, usize)> = self.defs.iter().map(|d| (d.start, d.end)).collect();
        let mut parents: Vec<Option<usize>> = vec![None; self.defs.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if ranges[top].1 <= def.start {
                    stack.pop();
                } else {
                    break;
                }
            }
            parents[index] = stack.last().copied();
            stack.push(index);
        }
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
        let context = FileContext {
            path: self.path,
            package: None,
        };
        let mut kinds: Vec<SymKind> = Vec::with_capacity(self.defs.len());
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        for (index, def) in self.defs.iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            kinds.push(kind);
            let owner = if kind == SymKind::Method && parent_is_type {
                self.defs[parent.unwrap_or(0)].name.clone()
            } else {
                String::new()
            };
            let node_text = self.slice(def.start, def.end);
            let inherited =
                parent.map_or(0, |p| symbols[p].flags & crate::domain::facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name: &def.name,
                text: node_text,
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|p| (kinds[p], symbols[p].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context) | inherited;
            let prefix = (self.hooks.signature_prefix)(kind, node_text);
            let tidy = if let Some(header_end) = def.header_end {
                engine::tidy_brackets(&crate::domain::facts::normalize_space(
                    self.slice(def.start, header_end),
                ))
            } else {
                let raw = node_text.split(['{', '\n']).next().unwrap_or_default();
                engine::tidy_brackets(&crate::domain::facts::normalize_space(raw))
            };
            let trimmed = tidy
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .to_owned();
            let signature = crate::domain::facts::clip(
                &engine::compact_parameters(&format!("{prefix}{trimmed}"), &def.name, 160),
                160,
            );
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: self.line_at(def.start),
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: signature.into(),
                doc: def.doc.clone().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let local_functions: HashSet<&str> = symbols
            .iter()
            .filter(|s| {
                s.kind == Some(SymKind::Fn)
                    || (s.kind == Some(SymKind::Method)
                        && s.parent.is_some_and(|p| {
                            matches!(symbols[p as usize].kind(), SymKind::Mod | SymKind::Class)
                        }))
            })
            .map(|s| s.name.as_ref())
            .collect();
        let def_name_bytes: HashSet<usize> = self.defs.iter().map(|d| d.name_byte).collect();
        let mut built_refs: Vec<BuiltRef> = Vec::new();
        let entries: Vec<(usize, RawRef)> = std::mem::take(&mut self.refs).into_iter().collect();
        for (byte, raw) in entries {
            if def_name_bytes.contains(&byte) {
                continue;
            }
            let builtin = raw.qualifier.is_none() && (self.hooks.builtin)(&raw.name);
            let local_function = local_functions.contains(raw.name.as_str());
            let julia_builtin = builtin && !local_function && raw.kind == RefKind::Call;
            if builtin && !local_function && !julia_builtin {
                continue;
            }
            let arguments = if julia_builtin {
                raw.julia_arguments
            } else {
                Vec::new()
            };
            built_refs.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name.into(),
                    qualifier: raw.qualifier.map(Name::from),
                    scope: scope_of(byte),
                    line: self.line_at(byte),
                    byte: u32::try_from(byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                },
                julia_builtin,
                arguments,
            ));
        }
        built_refs.sort_by(|a, b| {
            (
                a.0.line,
                &a.0.name,
                a.0.kind,
                &a.0.qualifier,
                a.0.scope,
                a.0.byte,
            )
                .cmp(&(
                    b.0.line,
                    &b.0.name,
                    b.0.kind,
                    &b.0.qualifier,
                    b.0.scope,
                    b.0.byte,
                ))
        });
        let mut refs: Vec<Ref> = Vec::with_capacity(built_refs.len());
        let mut julia_builtin_calls: Vec<u32> = Vec::new();
        let mut julia_call_arguments: Vec<JuliaCallArgument> = Vec::new();
        for (index, (reference, julia_builtin, arguments)) in built_refs.into_iter().enumerate() {
            if let Ok(reference_index) = u32::try_from(index) {
                if julia_builtin {
                    julia_builtin_calls.push(reference_index);
                }
                for (position, binding) in arguments {
                    julia_call_arguments.push(JuliaCallArgument {
                        reference: reference_index,
                        position,
                        binding,
                    });
                }
            }
            refs.push(reference);
        }
        let mut bindings: Vec<Binding> = self
            .bindings
            .iter()
            .map(|raw| Binding {
                scope: scope_of(raw.position),
                name: Name::new(&raw.name),
                type_name: Name::new(&raw.type_name),
                line: self.line_at(raw.position),
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: true,
            })
            .collect();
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
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .filter(|env| !env.name.is_empty())
            .map(|env| EnvRead {
                name: env.name.clone(),
                scope: scope_of(env.position),
                line: self.line_at(env.position),
                access: EnvAccess::Read,
            })
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let mut imports = std::mem::take(&mut self.imports);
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
        Parsed {
            facts: Facts {
                doc: self.file_doc(),
                package: None,
                symbols,
                imports,
                refs,
                julia_builtin_calls,
                julia_call_arguments,
                bindings,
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

#[cfg(all(test, feature = "lang-julia"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use super::*;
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

    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Julia, path, Some(source))
                .expect("Julia pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(format!("{path}: {diff}")),
        }
    }

    const PLUG_ROOT: &str = ".cache/corpus-snapshots/e31beb20ee8c45f14e067126e8a138add943e1659b772a81a00d3e0911eb6122/source/source";

    fn corpus_julia_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "jl") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(PLUG_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("x.jl", ""),
        ("x.jl", "module M\nfunction f(x::Int)\n  g(x)\nend\nend\n"),
        (
            "x.jl",
            "module M\n  Base.show(io::IO, x) = 1\n  f(x::T) where T = x\n  g(x::T)::R = x\n  macro m(x)\n    f(x)\n  end\n  struct S\n    x::T\n  end\n  abstract type A end\n  const C = 1\nend\n",
        ),
        (
            "x.jl",
            "using A, B\nimport C.D\ninclude(\"a.jl\")\nmap(xs) do x\n  g(x)\nend\na |> f(x)\n",
        ),
        (
            "x.jl",
            "# doc comment\nfunction f(x::Vector{Int}, y::T) where T\n  z = ENV[\"HOME\"]\n  get(ENV, \"X\")\n  f(\"$(h(x))\")\nend\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.jl", "function f(x)\n"),
        ("x.jl", "x = \"unterminated\n"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes())? {
                true => {}
                false => return Err(format!("skim bailed on matching fixture:\n{source}")),
            }
        }
        for (path, source) in BAIL_FIXTURES {
            if check(path, source.as_bytes())? {
                return Err(format!("skim completed on bail fixture:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\\\";=<.`$@:?!#\n", check)
    }

    #[test]
    fn julia_dispatch_and_cleanup_match_the_engine() -> std::io::Result<()> {
        let mut errors = Vec::new();
        for source in [
            r#"module Pipeline
using .Storage: load, save
import Base: show, iterate
function process(source)
    resource = load(source)
    try
        save(resource)
    catch err
        report(err)
    finally
        close(resource)
    end
end
end
"#,
            r#"function dispatch(rows)
    let pending = collect(rows)
        while !isempty(pending)
            for item in pop!(pending)
                if valid(item)
                    send(item)
                elseif retryable(item)
                    retry(item)
                else
                    reject(item)
                end
            end
        end
    end
end
"#,
            r#"function build(x)
    expr = :(process($x))
    record = (key = load(x), value = compute(x))
    return (expr, record, render(record; verbose = true))
end
"#,
            r#"baremodule Wire
abstract type Packet end
mutable struct Frame <: Packet
    id::Int
end
primitive type Code 8 end
const INITIAL = 0xff
end
"#,
            r#"function run(job)
    try
        @time execute(job)
    finally
        unlock(job)
    end
end
"#,
            r#"function render(x)
    #= literals with different interpolation boundaries =#
    command = `echo $x`
    values = [1.25e-3, 0x10, 0b11, 0o17]
    return "msg: $(format(x, "ok"))", 'λ', command, values
end
"#,
        ] {
            match check("pipeline.jl", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => errors.push(format!("unexpected fallback for {source}")),
                Err(diff) => errors.push(format!("{source}{diff}")),
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("\n"));
        Ok(())
    }

    fn corpus_check(path: &std::path::Path) -> Result<bool, String> {
        let display = path.to_string_lossy().replace('\\', "/");
        let source = std::fs::read(path).map_err(|err| err.to_string())?;
        let engine = engine_parsed(&display, &source);
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Julia, &display, Some(&source))
                .expect("Julia pack");
        let fast = super::extract(&display, &source, false, true, &pack.hooks);
        if engine.facts.coverage != Coverage::Complete {
            if fast.is_some() {
                return Err(format!(
                    "skim completed on engine parse-error corpus file {display}"
                ));
            }
            return Ok(false);
        }
        let Some(fast) = fast else {
            return Err(format!("skim bailed on complete corpus file {display}"));
        };
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(format!("{display}: {diff}")),
        }
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_julia_files();
        if files.is_empty() {
            return Err(format!("no Julia corpus files under {PLUG_ROOT}"));
        }
        let mut identical = 0usize;
        let mut engine_error_bails = 0usize;
        for path in files.iter().take(48) {
            if corpus_check(path)? {
                identical += 1;
            } else {
                engine_error_bails += 1;
            }
        }
        eprintln!("corpus sample identical={identical} engine_error_bails={engine_error_bails}");
        Ok(())
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        let files = corpus_julia_files();
        let mut identical = 0usize;
        let mut engine_error_bails = 0usize;
        for path in &files {
            if corpus_check(path)? {
                identical += 1;
            } else {
                engine_error_bails += 1;
            }
        }
        eprintln!(
            "corpus full files={} identical={identical} engine_error_bails={engine_error_bails} diffs=0",
            files.len()
        );
        Ok(())
    }
}
