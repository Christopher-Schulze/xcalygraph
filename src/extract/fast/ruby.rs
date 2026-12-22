//! Ruby fast skim: hand-written token scan producing the same facts as
//! the tree-sitter engine (`queries/ruby.scm`), or bail to the engine.
//! The differential oracle in this file proves parity over fixtures,
//! mutations and the rack corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind,
    SourceIdentity, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

const MAX_MATCHES: usize = 3072;

type Bail<T> = Result<T, ()>;

/// Extracts Ruby facts without a syntax tree, or returns `None` (bail) for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    _capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    if capture_identities {
        return None;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return None;
    };
    if text.starts_with('\u{feff}') {
        return None;
    }
    let toks: Vec<Token> = Lexer::new_rb(source).collect();
    if toks.iter().any(|token| token.bad) {
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|(index, _)| index)
        .collect();
    if !valid_numbers(text, &toks) {
        return None;
    }
    let mut line_starts: Vec<usize> = vec![0];
    for (index, &byte) in text.as_bytes().iter().enumerate() {
        if byte == b'\n' {
            line_starts.push(index + 1);
        }
    }
    let mut skim = Skim {
        text,
        path,
        hooks,
        toks: &toks,
        sig,
        pos: 0,
        line_starts,
        defs: Vec::new(),
        refs: crate::domain::hash::FastMap::default(),
        bindings: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        locals: Vec::new(),
        bodies: Vec::new(),
        body_stack: Vec::new(),
        stmt_meta: Vec::new(),
        bare_block: true,
    };
    if skim.parse_program().is_err() {
        return None;
    }
    if skim.defs.len() + skim.refs.len() + skim.bindings.len() + skim.imports.len() > MAX_MATCHES {
        return None;
    }
    Some(skim.assemble())
}

/// Numeric tokens whose text is not a Ruby numeric literal are rejected.
fn valid_numbers(text: &str, toks: &[Token]) -> bool {
    for token in toks {
        if token.kind != Tok::Number {
            continue;
        }
        let Some(s) = text.get(token.start as usize..token.end as usize) else {
            return false;
        };
        if s.is_empty() {
            return false;
        }
        let bytes = s.as_bytes();
        if bytes[0] == b'0' {
            match bytes.get(1) {
                Some(b'x' | b'X') => {
                    if bytes.len() == 2
                        || !bytes[2..]
                            .iter()
                            .all(|b| b.is_ascii_hexdigit() || *b == b'_')
                    {
                        return false;
                    }
                }
                Some(b'b' | b'B') => {
                    if bytes.len() == 2
                        || !bytes[2..].iter().all(|b| matches!(b, b'0' | b'1' | b'_'))
                    {
                        return false;
                    }
                }
                Some(b'o' | b'O') => {
                    if bytes.len() == 2
                        || !bytes[2..].iter().all(|b| matches!(b, b'0'..=b'7' | b'_'))
                    {
                        return false;
                    }
                }
                Some(b'd' | b'D') => {
                    if bytes.len() == 2
                        || !bytes[2..].iter().all(|b| b.is_ascii_digit() || *b == b'_')
                    {
                        return false;
                    }
                }
                Some(b'0'..=b'7' | b'_')
                    if !bytes[1..].iter().all(|b| matches!(b, b'0'..=b'7' | b'_')) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        let mut dot = false;
        let mut exp = false;
        let mut i = bytes.len();
        // Suffix rational/imaginary markers.
        while i > 0 && matches!(bytes[i - 1], b'r' | b'i') {
            i -= 1;
            if bytes.get(i.saturating_sub(1)) == Some(&b'r') {
                break;
            }
        }
        for (j, &b) in bytes.iter().enumerate().take(i) {
            if b.is_ascii_digit() || b == b'_' {
                continue;
            }
            if matches!(b, b'x' | b'X' | b'b' | b'B' | b'o' | b'O' | b'd' | b'D')
                && j == 1
                && bytes[0] == b'0'
            {
                continue;
            }
            if matches!(b, b'a'..=b'f' | b'A'..=b'F')
                && bytes.get(1).is_some_and(|c| matches!(c, b'x' | b'X'))
            {
                continue;
            }
            if b == b'.' && !dot && !exp {
                dot = true;
                continue;
            }
            if matches!(b, b'e' | b'E') && !exp {
                exp = true;
                continue;
            }
            if matches!(b, b'+' | b'-') && j > 0 && matches!(bytes[j - 1], b'e' | b'E') {
                continue;
            }
            return false;
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctx {
    BodyStmt,
    ThenBody,
    ElseBody,
    BlockBody,
    ArgList,
    AssignRight,
    ElementRef,
    IfCond,
    UnlessCond,
    IfModCond,
    UnlessModCond,
    Other,
}

impl Ctx {
    fn is_value(self) -> bool {
        matches!(
            self,
            Self::ThenBody
                | Self::ElseBody
                | Self::BlockBody
                | Self::ArgList
                | Self::AssignRight
                | Self::ElementRef
                | Self::IfCond
                | Self::UnlessCond
                | Self::IfModCond
                | Self::UnlessModCond
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyKind {
    Program,
    BodyStmt,
    Then,
    Else,
    BlockBody,
    Paren,
}

impl BodyKind {
    fn const_ok(self) -> bool {
        matches!(self, Self::Program | Self::BodyStmt)
    }

    fn finish_ctx(self) -> Ctx {
        match self {
            Self::Program => Ctx::Other,
            Self::BodyStmt => Ctx::BodyStmt,
            Self::Then => Ctx::ThenBody,
            Self::Else => Ctx::ElseBody,
            Self::BlockBody => Ctx::BlockBody,
            Self::Paren => Ctx::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Top,
    End,
    Brace,
    Paren,
    IfBranch,
    CaseBranch,
}

struct RawDef {
    start: usize,
    end: usize,
    name: String,
    kind: SymKind,
    name_byte: usize,
    body_start: Option<usize>,
    doc: String,
    body_id: Option<usize>,
    first_in_body: bool,
}

struct BodyMeta {
    kind: BodyKind,
    count: usize,
    first_byte: Option<usize>,
    last_end_byte: usize,
    stop_byte: usize,
}

struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    arity: u8,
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

#[derive(Clone)]
struct PendingCall {
    byte: usize,
    name: String,
    qualifier: String,
    env_start: Option<usize>,
}

#[derive(Clone)]
enum Shape {
    Ident {
        byte: usize,
        name: String,
    },
    Constant {
        byte: usize,
        name: String,
    },
    ScopeRes {
        byte: usize,
        name: String,
        qualifier: String,
    },
    Call {
        binding_ctor: Option<String>,
        pending: Option<PendingCall>,
    },
    Assign {
        const_def: Option<usize>,
    },
    ElementRef,
    Variable,
    Other,
}

#[derive(Clone)]
struct Expr {
    start: usize,
    end: usize,
    sig: usize,
    shape: Shape,
}

#[derive(Clone)]
enum ArgKind {
    PlainString {
        content: String,
        safe: bool,
        empty: bool,
    },
    UnsafeString,
    PlainConstant {
        byte: usize,
        name: String,
    },
    Other,
}

struct CallArgs {
    count: u8,
    kinds: Vec<ArgKind>,
    end: usize,
}

struct Skim<'a> {
    text: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    toks: &'a [Token],
    sig: Vec<usize>,
    pos: usize,
    line_starts: Vec<usize>,
    defs: Vec<RawDef>,
    refs: HashMap<usize, RawRef>,
    bindings: Vec<RawBinding>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    locals: Vec<(usize, String)>,
    bodies: Vec<BodyMeta>,
    body_stack: Vec<usize>,
    stmt_meta: Vec<(usize, bool)>,
    bare_block: bool,
}

fn is_word_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn is_ident_text(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first == b'_' || first >= 0x80) {
        return false;
    }
    let body = if bytes.last().is_some_and(|b| *b == b'?' || *b == b'!') {
        &s[..s.len().saturating_sub(1)]
    } else {
        s
    };
    body.bytes().skip(1).all(is_word_part)
}

fn is_const_text(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_uppercase() && bytes.all(is_word_part)
}

fn has_reserved_suffix(s: &str) -> bool {
    match s.strip_suffix(['?', '!']) {
        Some(base) => is_reserved(base),
        None => false,
    }
}

fn is_reserved(s: &str) -> bool {
    matches!(
        s,
        "BEGIN"
            | "END"
            | "alias"
            | "and"
            | "begin"
            | "break"
            | "case"
            | "class"
            | "def"
            | "defined?"
            | "do"
            | "else"
            | "elsif"
            | "end"
            | "ensure"
            | "false"
            | "for"
            | "if"
            | "in"
            | "module"
            | "next"
            | "nil"
            | "not"
            | "or"
            | "redo"
            | "rescue"
            | "retry"
            | "return"
            | "self"
            | "super"
            | "then"
            | "true"
            | "undef"
            | "unless"
            | "until"
            | "when"
            | "while"
            | "yield"
            | "__FILE__"
            | "__LINE__"
            | "__ENCODING__"
    )
}

const OP_METHODS: &[&str] = &[
    "[]=", "<=>", "===", "==", "!=", "=~", "!~", "<=", ">=", "<<", ">>", "**", "+@", "-@", "~@",
    "[]", "|", "^", "&", "<", ">", "+", "-", "*", "/", "%", "!", "~", "`",
];

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.sig.get(index).map(|&ti| &self.toks[ti])
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|token| token.kind)
    }

    fn text_at(&self, index: usize) -> &'a str {
        match self.tok(index) {
            Some(token) => self
                .text
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default(),
            None => "",
        }
    }

    fn byte_at(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn end_at(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |token| token.end as usize)
    }

    fn line_at(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    fn cur(&self) -> Option<&'a Token> {
        self.tok(self.pos)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.sig.len()
    }

    fn is_newline_at(&self, index: usize) -> bool {
        self.kind(index) == Some(Tok::Punct)
            && self
                .text
                .as_bytes()
                .get(self.byte_at(index))
                .is_some_and(|b| *b == b'\n')
    }

    fn is_newline(&self) -> bool {
        self.is_newline_at(self.pos)
    }

    fn is_sep(&self) -> bool {
        self.is_newline() || self.punct_at(self.pos, b';')
    }

    fn punct_at(&self, index: usize, byte: u8) -> bool {
        self.kind(index) == Some(Tok::Punct)
            && self.text.as_bytes().get(self.byte_at(index)) == Some(&byte)
    }

    fn punct(&self, byte: u8) -> bool {
        self.punct_at(self.pos, byte)
    }

    fn word_at(&self, index: usize) -> Option<&'a str> {
        (self.kind(index) == Some(Tok::Word)).then(|| self.text_at(index))
    }

    fn word_is_at(&self, index: usize, word: &str) -> bool {
        self.word_at(index) == Some(word)
    }

    fn word(&self) -> Option<&'a str> {
        self.word_at(self.pos)
    }

    fn word_is(&self, word: &str) -> bool {
        self.word_is_at(self.pos, word)
    }

    fn skip_newlines(&mut self) {
        while self.is_newline() {
            self.pos += 1;
        }
    }

    fn skip_separators(&mut self) {
        while self.is_newline() || self.punct(b';') {
            self.pos += 1;
        }
    }

    /// After a class/module/method header: consume one terminator, skip blank
    /// lines, and return the body start. An empty statement (`;`) as the first
    /// body token is left to the engine (it changes the body span).
    fn header_body_start(&mut self) -> Bail<Option<usize>> {
        if self.is_newline() || self.punct(b';') {
            self.pos += 1;
        } else {
            return Err(());
        }
        while self.is_newline() {
            self.pos += 1;
        }
        if self.punct(b';') {
            return Err(());
        }
        if self.at_end() || self.word_is("end") {
            Ok(None)
        } else {
            Ok(Some(self.byte_at(self.pos)))
        }
    }

    fn at_stop(&self, stop: Stop) -> bool {
        match stop {
            Stop::Top => self.at_end(),
            Stop::End => self.word_is("end"),
            Stop::Brace => self.punct(b'}'),
            Stop::Paren => self.punct(b')'),
            Stop::IfBranch => self.word_is("elsif") || self.word_is("else") || self.word_is("end"),
            Stop::CaseBranch => self.word_is("when") || self.word_is("else") || self.word_is("end"),
        }
    }

    fn match_puncts(&self, start: usize, op: &str) -> bool {
        for (index, ch) in (start..).zip(op.bytes()) {
            if self.kind(index) != Some(Tok::Punct) {
                return false;
            }
            if self.text.as_bytes().get(self.byte_at(index)) != Some(&ch) {
                return false;
            }
            if index > start && self.byte_at(index) != self.end_at(index - 1) {
                return false;
            }
        }
        true
    }

    fn consume_puncts(&mut self, op: &str) {
        self.pos += op.len();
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

    fn emit_type(&mut self, byte: usize, name: &str, qualifier: Option<String>) {
        self.set_ref(byte, RefKind::Type, name, qualifier, NO_ARITY);
    }

    fn emit_suffix(&mut self, byte: usize, name: &str) -> bool {
        let suffix = name.ends_with('?') || name.ends_with('!');
        if suffix {
            self.set_ref(byte, RefKind::Call, name, None, NO_ARITY);
        }
        suffix
    }

    fn emit_binary_operand(&mut self, expr: &Expr) {
        if let Shape::Ident { byte, name, .. } = &expr.shape {
            self.set_ref(*byte, RefKind::Value, name, None, NO_ARITY);
        }
    }

    fn finish_expr(&mut self, ctx: Ctx, expr: &Expr) {
        let Shape::Ident { byte, name, .. } = &expr.shape else {
            return;
        };
        let byte = *byte;
        let name = name.clone();
        match ctx {
            Ctx::BodyStmt => self.set_ref(byte, RefKind::Call, &name, None, NO_ARITY),
            ctx if ctx.is_value() => self.set_ref(byte, RefKind::Value, &name, None, NO_ARITY),
            _ => {}
        }
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        self.text.get(start..end).unwrap_or_default()
    }

    fn doc_for(&self, sig_index: usize) -> String {
        let orig = self.sig.get(sig_index).copied().unwrap_or(self.toks.len());
        let start_byte = self
            .toks
            .get(orig)
            .map_or(self.text.len(), |token| token.start as usize);
        let mut expected = self.line_at(start_byte);
        let mut lines: Vec<String> = Vec::new();
        for token in self.toks[..orig].iter().rev() {
            if token.kind == Tok::Punct
                && self
                    .text
                    .as_bytes()
                    .get(token.start as usize)
                    .is_some_and(|b| *b == b'\n')
            {
                continue;
            }
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let cstart = token.start as usize;
            let cend = token.end as usize;
            let end_line = self.line_at(cend.saturating_sub(1).max(cstart));
            if end_line + 1 < expected {
                break;
            }
            let text = self.text.get(cstart..cend).unwrap_or_default();
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            if token.start != 0 || !text.starts_with("#!") {
                lines.push(super::strip_comment(text));
            }
            expected = self.line_at(cstart);
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in self.toks {
            if token.kind == Tok::Punct
                && self
                    .text
                    .as_bytes()
                    .get(token.start as usize)
                    .is_some_and(|b| *b == b'\n')
            {
                continue;
            }
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                let text = self
                    .text
                    .get(token.start as usize..token.end as usize)
                    .unwrap_or_default();
                if text.starts_with("#!") {
                    continue;
                }
                lines.push(super::strip_comment(text));
            } else {
                break;
            }
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_def(
        &mut self,
        start: usize,
        end: usize,
        name: String,
        kind: SymKind,
        name_byte: usize,
        body_start: Option<usize>,
        doc: String,
    ) -> usize {
        let index = self.defs.len();
        let (body_id, first_in_body) = self
            .stmt_meta
            .last()
            .copied()
            .map_or((None, false), |(id, first)| (Some(id), first));
        self.defs.push(RawDef {
            start,
            end,
            name,
            kind,
            name_byte,
            body_start,
            doc,
            body_id,
            first_in_body,
        });
        index
    }

    fn parse_program(&mut self) -> Bail<()> {
        self.parse_statements(BodyKind::Program, Stop::Top)
    }

    fn parse_statements(&mut self, kind: BodyKind, stop: Stop) -> Bail<()> {
        let body_id = self.bodies.len();
        self.bodies.push(BodyMeta {
            kind,
            count: 0,
            first_byte: None,
            last_end_byte: 0,
            stop_byte: 0,
        });
        self.body_stack.push(body_id);
        let result = self.parse_statements_inner(kind, stop, body_id);
        self.body_stack.pop();
        let stop_byte = self.byte_at(self.pos);
        if let Some(body) = self.bodies.get_mut(body_id) {
            body.stop_byte = stop_byte;
        }
        result
    }

    fn parse_statements_inner(&mut self, kind: BodyKind, stop: Stop, body_id: usize) -> Bail<()> {
        loop {
            self.skip_separators();
            if self.at_stop(stop) {
                if stop == Stop::Top && !self.at_end() {
                    return Err(());
                }
                return Ok(());
            }
            if self.at_end() {
                return if stop == Stop::Top { Ok(()) } else { Err(()) };
            }
            if self.word_is("rescue") || self.word_is("ensure") {
                return Err(());
            }
            let first = self.bodies.get(body_id).is_some_and(|b| b.count == 0);
            let stmt_byte = self.byte_at(self.pos);
            self.stmt_meta.push((body_id, first));
            let parsed = self.parse_statement(kind);
            self.stmt_meta.pop();
            parsed?;
            let stmt_end = if self.pos > 0 {
                self.end_at(self.pos - 1)
            } else {
                stmt_byte
            };
            if let Some(body) = self.bodies.get_mut(body_id) {
                if body.count == 0 {
                    body.first_byte = Some(stmt_byte);
                }
                body.last_end_byte = stmt_end;
                body.count += 1;
            }
            if self.at_stop(stop) {
                continue;
            }
            if self.at_end() {
                return if stop == Stop::Top { Ok(()) } else { Err(()) };
            }
            if !self.is_sep() {
                return Err(());
            }
        }
    }

    fn parse_statement(&mut self, kind: BodyKind) -> Bail<()> {
        if self.word_is("class") {
            return self.parse_class();
        }
        if self.word_is("module") {
            return self.parse_module();
        }
        if self.word_is("def") {
            return self.parse_def();
        }
        if self.word_is("if") || self.word_is("unless") {
            return self.parse_conditional();
        }
        if self.word_is("case") {
            return self.parse_case();
        }
        if self.word_is("while") || self.word_is("until") {
            return self.parse_while();
        }
        if self.word_is("alias") {
            return self.parse_alias();
        }
        if self.word_is("begin")
            || self.word_is("for")
            || self.word_is("undef")
            || self.word_is("BEGIN")
            || self.word_is("END")
        {
            return Err(());
        }
        if self.word_is("return")
            || self.word_is("yield")
            || self.word_is("break")
            || self.word_is("next")
        {
            self.parse_control_command()?;
            return self.parse_modifier_if_any();
        }
        if self.word_is("redo") || self.word_is("retry") {
            self.pos += 1;
            if self.at_condition_terminator() || self.at_stop_after_expr() {
                return Ok(());
            }
            return Err(());
        }
        let start_sig = self.pos;
        let expr = self.parse_expression(true, kind.const_ok())?;
        if let Some((ctx, _)) = self.peek_modifier() {
            if let Shape::Assign {
                const_def: Some(index),
            } = &expr.shape
            {
                let index = *index;
                if index < self.defs.len() {
                    self.defs.remove(index);
                }
            }
            self.pos += 1;
            let cond = self.parse_expression(true, false)?;
            self.finish_expr(ctx, &cond);
            if self.pos <= start_sig {
                return Err(());
            }
            return Ok(());
        }
        self.finish_expr(kind.finish_ctx(), &expr);
        Ok(())
    }

    fn at_condition_terminator(&self) -> bool {
        self.at_end()
            || self.is_newline()
            || self.punct(b';')
            || self.word_is("if")
            || self.word_is("unless")
            || self.word_is("while")
            || self.word_is("until")
            || self.word_is("end")
            || self.word_is("else")
            || self.word_is("elsif")
            || self.word_is("rescue")
            || self.word_is("ensure")
    }

    fn at_stop_after_expr(&self) -> bool {
        self.at_condition_terminator() || self.punct(b'}') || self.punct(b')')
    }

    fn peek_modifier(&self) -> Option<(Ctx, usize)> {
        if self.word_is("if") {
            Some((Ctx::IfModCond, 1))
        } else if self.word_is("unless") {
            Some((Ctx::UnlessModCond, 1))
        } else if self.word_is("while") || self.word_is("until") {
            Some((Ctx::Other, 1))
        } else {
            None
        }
    }

    fn parse_modifier_if_any(&mut self) -> Bail<()> {
        if let Some((ctx, _)) = self.peek_modifier() {
            self.pos += 1;
            let cond = self.parse_expression(true, false)?;
            self.finish_expr(ctx, &cond);
            return Ok(());
        }
        Ok(())
    }

    fn parse_control_command(&mut self) -> Bail<()> {
        let word = self.word().ok_or(())?;
        self.pos += 1;
        let takes_args = matches!(word, "return" | "yield" | "break" | "next");
        if !takes_args {
            return Ok(());
        }
        if self.at_condition_terminator()
            || self.punct(b'}')
            || self.punct(b')')
            || self.punct(b']')
            || self.punct(b',')
        {
            return Ok(());
        }
        if self.punct(b'(') {
            let args = self.parse_call_args_paren()?;
            for kind in &args.kinds {
                if let ArgKind::Other = kind {
                    // Values were finalized at parse time; nothing else to do.
                }
            }
            return Ok(());
        }
        self.parse_command_args()
    }

    fn parse_modifier(&mut self) -> Bail<bool> {
        if let Some((ctx, _)) = self.peek_modifier() {
            self.pos += 1;
            let cond = self.parse_expression(true, false)?;
            self.finish_expr(ctx, &cond);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    // --- declarations -----------------------------------------------------

    fn parse_class(&mut self) -> Bail<()> {
        let sig_index = self.pos;
        let start = self.byte_at(self.pos);
        let doc = self.doc_for(sig_index);
        self.pos += 1;
        if self.match_puncts(self.pos, "<<") {
            self.consume_puncts("<<");
            let value = self.parse_expression(false, false)?;
            if value.start == value.end {
                return Err(());
            }
            if !self.is_sep() {
                return Err(());
            }
            self.skip_separators();
            self.parse_statements(BodyKind::BodyStmt, Stop::End)?;
            if !self.word_is("end") {
                return Err(());
            }
            self.pos += 1;
            return self
                .parse_modifier()
                .and_then(|had| if had { Err(()) } else { Ok(()) });
        }
        let (name, name_byte, _) = self.parse_constant_path_refs()?;
        let mut had_super = false;
        if self.punct(b'<') {
            if self.match_puncts(self.pos, "<<") {
                return Err(());
            }
            self.pos += 1;
            let super_expr = self.parse_expression(false, false)?;
            match &super_expr.shape {
                Shape::Constant { byte, name } => {
                    self.set_ref(*byte, RefKind::Inherit, name, None, 0);
                }
                Shape::ScopeRes {
                    byte,
                    name,
                    qualifier,
                } => {
                    self.set_ref(*byte, RefKind::Inherit, name, Some(qualifier.clone()), 0);
                }
                _ => {}
            }
            had_super = true;
        }
        let body_start = if had_super || self.is_sep() {
            self.header_body_start()?
        } else if self.word_is("end") {
            None
        } else {
            return Err(());
        };
        self.parse_statements(BodyKind::BodyStmt, Stop::End)?;
        if !self.word_is("end") {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        self.push_def(start, end, name, SymKind::Class, name_byte, body_start, doc);
        self.parse_modifier()
            .and_then(|had| if had { Err(()) } else { Ok(()) })
    }

    fn parse_module(&mut self) -> Bail<()> {
        let sig_index = self.pos;
        let start = self.byte_at(self.pos);
        let doc = self.doc_for(sig_index);
        self.pos += 1;
        let (name, name_byte, _) = self.parse_constant_path_refs()?;
        let body_start = if self.is_sep() {
            self.header_body_start()?
        } else if self.word_is("end") {
            None
        } else {
            return Err(());
        };
        self.parse_statements(BodyKind::BodyStmt, Stop::End)?;
        if !self.word_is("end") {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        self.push_def(start, end, name, SymKind::Trait, name_byte, body_start, doc);
        self.parse_modifier()
            .and_then(|had| if had { Err(()) } else { Ok(()) })
    }

    fn parse_constant_path_refs(&mut self) -> Bail<(String, usize, usize)> {
        let word = self.word().ok_or(())?;
        if !is_const_text(word) {
            return Err(());
        }
        let path_start = self.byte_at(self.pos);
        let first_byte = path_start;
        let first_name = word.to_owned();
        self.emit_type(first_byte, &first_name, None);
        let first_end = self.end_at(self.pos);
        self.pos += 1;
        let mut end_byte = first_end;
        let mut name = first_name;
        let mut name_byte = first_byte;
        while self.punct(b':')
            && self.match_puncts(self.pos, "::")
            && self.byte_at(self.pos) == end_byte
        {
            self.consume_puncts("::");
            let next_word = self.word().ok_or(())?;
            if !is_const_text(next_word) {
                return Err(());
            }
            let qualifier = facts::clip_space(self.slice(path_start, end_byte), 80);
            let byte = self.byte_at(self.pos);
            let next_name = next_word.to_owned();
            self.emit_type(byte, &next_name, Some(qualifier));
            end_byte = self.end_at(self.pos);
            name = next_name;
            name_byte = byte;
            self.pos += 1;
        }
        Ok((name, name_byte, end_byte))
    }

    fn parse_def(&mut self) -> Bail<()> {
        let sig_index = self.pos;
        let start = self.byte_at(self.pos);
        let doc = self.doc_for(sig_index);
        self.pos += 1;
        let (name, name_byte, singleton) = self.parse_def_head()?;
        let _ = singleton;
        let mut body_start = None;
        let end;
        let had_params = if self.punct(b'(') {
            self.parse_method_parameters()?;
            true
        } else {
            false
        };
        if self.punct(b'=')
            && !self.match_puncts(self.pos, "==")
            && !self.match_puncts(self.pos, "=>")
            && !self.match_puncts(self.pos, "=~")
        {
            self.pos += 1;
            self.skip_newlines();
            let body = self.parse_expression(false, false)?;
            body_start = Some(body.start);
            end = body.end;
        } else if had_params && !self.is_sep() {
            if self.word_is("end") {
                end = self.end_at(self.pos);
                self.pos += 1;
            } else {
                body_start = Some(self.byte_at(self.pos));
                self.parse_statements(BodyKind::BodyStmt, Stop::End)?;
                if !self.word_is("end") {
                    return Err(());
                }
                end = self.end_at(self.pos);
                self.pos += 1;
            }
        } else {
            body_start = self.header_body_start()?;
            self.parse_statements(BodyKind::BodyStmt, Stop::End)?;
            if !self.word_is("end") {
                return Err(());
            }
            end = self.end_at(self.pos);
            self.pos += 1;
        }
        self.push_def(
            start,
            end,
            name,
            SymKind::Method,
            name_byte,
            body_start,
            doc,
        );
        self.parse_modifier()
            .and_then(|had| if had { Err(()) } else { Ok(()) })
    }

    fn parse_def_head(&mut self) -> Bail<(String, usize, bool)> {
        if self.is_singleton_start() {
            let object_word = self.word().ok_or(())?;
            let object_byte = self.byte_at(self.pos);
            if is_const_text(object_word) {
                self.emit_type(object_byte, object_word, None);
            } else if is_ident_text(object_word) && !has_reserved_suffix(object_word) {
                let suffix = self.emit_suffix(object_byte, object_word);
                let _ = suffix;
            } else if !matches!(object_word, "self" | "super")
                && !object_word.starts_with('@')
                && !object_word.starts_with('$')
            {
                return Err(());
            }
            self.pos += 1;
            if self.punct(b'.') {
                self.pos += 1;
            } else if self.match_puncts(self.pos, "::") {
                self.consume_puncts("::");
            } else {
                return Err(());
            }
            let (name, byte) = self.parse_method_name()?;
            return Ok((name, byte, true));
        }
        let (name, byte) = self.parse_method_name()?;
        Ok((name, byte, false))
    }

    fn is_singleton_start(&self) -> bool {
        let Some(first) = self.word() else {
            return false;
        };
        if !(is_ident_text(first)
            || is_const_text(first)
            || matches!(first, "self" | "super")
            || first.starts_with('@')
            || first.starts_with('$'))
        {
            return false;
        }
        self.punct_at(self.pos + 1, b'.') || self.match_puncts(self.pos + 1, "::")
    }

    fn parse_method_name(&mut self) -> Bail<(String, usize)> {
        if let Some(word) = self.word() {
            let byte = self.byte_at(self.pos);
            if is_ident_text(word) && !is_reserved(word) && !has_reserved_suffix(word) {
                // Setter `name=`.
                if !word.ends_with('?')
                    && !word.ends_with('!')
                    && self.punct_at(self.pos + 1, b'=')
                    && self.byte_at(self.pos + 1) == self.end_at(self.pos)
                    && !self.match_puncts(self.pos + 1, "==")
                    && !self.match_puncts(self.pos + 1, "=>")
                    && !self.match_puncts(self.pos + 1, "=~")
                {
                    let name = format!("{word}=");
                    self.pos += 2;
                    return Ok((name, byte));
                }
                let name = word.to_owned();
                self.pos += 1;
                return Ok((name, byte));
            }
            if is_const_text(word) {
                let name = word.to_owned();
                self.pos += 1;
                return Ok((name, byte));
            }
        }
        if self.kind(self.pos) == Some(Tok::Punct) {
            let byte = self.byte_at(self.pos);
            let rest = self.slice(byte, self.text.len());
            for op in OP_METHODS {
                if rest.starts_with(op) && self.match_puncts(self.pos, op) {
                    self.pos += op.len();
                    return Ok(((*op).to_owned(), byte));
                }
            }
        }
        Err(())
    }

    fn parse_method_parameters(&mut self) -> Bail<()> {
        if !self.punct(b'(') {
            return Err(());
        }
        self.pos += 1;
        self.skip_newlines();
        if self.punct(b')') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.parse_formal_parameter()?;
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.punct(b')') {
                    return Err(());
                }
                continue;
            }
            if self.punct(b')') {
                self.pos += 1;
                return Ok(());
            }
            return Err(());
        }
    }

    fn parse_formal_parameter(&mut self) -> Bail<()> {
        if self.punct(b'(') || self.match_puncts(self.pos, "...") {
            return Err(());
        }
        if self.punct(b'*') {
            if self.match_puncts(self.pos, "**") {
                self.consume_puncts("**");
                if let Some(word) = self.word()
                    && is_ident_text(word)
                    && !word.ends_with('?')
                    && !word.ends_with('!')
                {
                    let byte = self.byte_at(self.pos);
                    self.locals.push((byte, word.to_owned()));
                    self.pos += 1;
                }
                return Ok(());
            }
            self.pos += 1;
            if let Some(word) = self.word()
                && is_ident_text(word)
                && !word.ends_with('?')
                && !word.ends_with('!')
            {
                let byte = self.byte_at(self.pos);
                self.locals.push((byte, word.to_owned()));
                self.pos += 1;
            }
            return Ok(());
        }
        if self.punct(b'&') {
            self.pos += 1;
            if let Some(word) = self.word()
                && is_ident_text(word)
                && !word.ends_with('?')
                && !word.ends_with('!')
            {
                let byte = self.byte_at(self.pos);
                self.locals.push((byte, word.to_owned()));
                self.pos += 1;
            }
            return Ok(());
        }
        let word = self.word().ok_or(())?;
        if !is_ident_text(word) {
            return Err(());
        }
        let byte = self.byte_at(self.pos);
        let suffix = self.emit_suffix(byte, word);
        if suffix {
            return Err(());
        }
        let name = word.to_owned();
        let next_idx = self.pos + 1;
        // Keyword parameter `name:` (immediate colon, not `::`).
        if self.punct_at(next_idx, b':')
            && self.byte_at(next_idx) == self.end_at(self.pos)
            && !self.match_puncts(next_idx, "::")
        {
            self.locals.push((byte, name));
            self.pos += 2;
            if !self.at_param_end() {
                let value = self.parse_expression(false, false)?;
                if value.start == value.end {
                    return Err(());
                }
            }
            return Ok(());
        }
        if self.punct_at(next_idx, b'=')
            && !self.match_puncts(next_idx, "==")
            && !self.match_puncts(next_idx, "=>")
            && !self.match_puncts(next_idx, "=~")
        {
            self.locals.push((byte, name));
            self.pos += 2;
            let value = self.parse_expression(false, false)?;
            if value.start == value.end {
                return Err(());
            }
            return Ok(());
        }
        self.locals.push((byte, name));
        self.pos += 1;
        Ok(())
    }

    fn at_param_end(&self) -> bool {
        self.at_end()
            || self.punct(b',')
            || self.punct(b')')
            || self.is_newline()
            || self.punct(b';')
    }

    // --- conditionals -----------------------------------------------------

    fn parse_case(&mut self) -> Bail<()> {
        self.pos += 1; // case
        if self.is_sep() {
            self.case_terminator()?;
        } else if !self.word_is("when") && !self.word_is("else") && !self.word_is("end") {
            let value = self.parse_expression(true, false)?;
            self.finish_expr(Ctx::Other, &value);
            if self.is_sep() {
                self.case_terminator()?;
            } else if !(self.word_is("when") || self.word_is("else") || self.word_is("end")) {
                return Err(());
            }
        } else {
            return Err(());
        }
        while self.word_is("when") {
            self.pos += 1;
            loop {
                let pattern = self.parse_expression(false, false)?;
                self.finish_expr(Ctx::Other, &pattern);
                if self.punct(b',') {
                    self.pos += 1;
                    self.skip_newlines();
                    continue;
                }
                break;
            }
            if self.word_is("then") {
                self.pos += 1;
            } else if self.is_sep() {
                self.skip_separators();
            } else if self.word_is("when") || self.word_is("else") || self.word_is("end") {
            } else {
                return Err(());
            }
            self.parse_statements(BodyKind::Then, Stop::CaseBranch)?;
        }
        if self.word_is("else") {
            self.pos += 1;
            if self.is_sep() {
                self.skip_separators();
            }
            self.parse_statements(BodyKind::Else, Stop::End)?;
        }
        if !self.word_is("end") {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    fn case_terminator(&mut self) -> Bail<()> {
        if !self.is_sep() {
            return Err(());
        }
        self.pos += 1;
        while self.is_newline() {
            self.pos += 1;
        }
        if self.punct(b';') {
            return Err(());
        }
        Ok(())
    }

    fn parse_while(&mut self) -> Bail<()> {
        self.pos += 1;
        let cond = self.parse_expression(true, false)?;
        self.finish_expr(Ctx::Other, &cond);
        if self.word_is("do") {
            self.pos += 1;
        } else if self.is_sep() {
            self.skip_separators();
        } else {
            return Err(());
        }
        self.parse_statements(BodyKind::Paren, Stop::End)?;
        if !self.word_is("end") {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    fn parse_alias(&mut self) -> Bail<()> {
        self.pos += 1;
        self.parse_alias_item()?;
        self.parse_alias_item()?;
        Ok(())
    }

    fn parse_alias_item(&mut self) -> Bail<()> {
        if self.punct(b':') {
            let sym = self.parse_symbol()?;
            let _ = sym;
            return Ok(());
        }
        if let Some(word) = self.word() {
            if is_ident_text(word) && !has_reserved_suffix(word) && !is_reserved(word) {
                let byte = self.byte_at(self.pos);
                self.emit_suffix(byte, word);
                self.pos += 1;
                return Ok(());
            }
            if is_const_text(word) {
                self.pos += 1;
                return Ok(());
            }
        }
        if self.kind(self.pos) == Some(Tok::Punct) {
            let rest = self.slice(self.byte_at(self.pos), self.text.len());
            for op in OP_METHODS {
                if rest.starts_with(op) && self.match_puncts(self.pos, op) {
                    self.pos += op.len();
                    return Ok(());
                }
            }
        }
        Err(())
    }

    fn parse_conditional(&mut self) -> Bail<()> {
        let word = self.word().ok_or(())?;
        let if_kind = word == "if";
        self.pos += 1;
        let cond = self.parse_expression(true, false)?;
        self.finish_expr(
            if if_kind {
                Ctx::IfCond
            } else {
                Ctx::UnlessCond
            },
            &cond,
        );
        if self.word_is("then") {
            self.pos += 1;
        } else if self.is_sep() {
            self.skip_separators();
        } else {
            return Err(());
        }
        self.parse_statements(BodyKind::Then, Stop::IfBranch)?;
        if self.word_is("elsif") {
            while self.word_is("elsif") {
                self.pos += 1;
                let cond = self.parse_expression(true, false)?;
                self.finish_expr(Ctx::Other, &cond);
                if self.word_is("then") {
                    self.pos += 1;
                } else if self.is_sep() {
                    self.skip_separators();
                } else {
                    return Err(());
                }
                self.parse_statements(BodyKind::Then, Stop::IfBranch)?;
            }
        }
        if self.word_is("else") {
            self.pos += 1;
            if self.is_sep() {
                self.skip_separators();
            }
            self.parse_statements(BodyKind::Else, Stop::End)?;
        }
        if !self.word_is("end") {
            return Err(());
        }
        self.pos += 1;
        self.parse_modifier()
            .and_then(|had| if had { Err(()) } else { Ok(()) })
    }

    // --- expressions ------------------------------------------------------

    fn parse_expression(&mut self, allow_command: bool, const_def_ok: bool) -> Bail<Expr> {
        let mut left = self.parse_assignment_level(allow_command, const_def_ok)?;
        while self.word_is("and") || self.word_is("or") {
            self.pos += 1;
            self.skip_newlines();
            self.emit_binary_operand(&left);
            let right = self.parse_assignment_level(false, false)?;
            self.emit_binary_operand(&right);
            left = Expr {
                start: left.start,
                end: right.end,
                sig: left.sig,
                shape: Shape::Other,
            };
        }
        Ok(left)
    }

    fn parse_rhs_item(&mut self, allow_command: bool) -> Bail<(Expr, bool)> {
        if self.punct(b'*') || self.match_puncts(self.pos, "**") {
            let start = self.byte_at(self.pos);
            let sig = self.pos;
            if self.match_puncts(self.pos, "**") {
                self.consume_puncts("**");
            } else {
                self.pos += 1;
            }
            let value = self.parse_expression(false, false)?;
            return Ok((
                Expr {
                    start,
                    end: value.end,
                    sig,
                    shape: Shape::Other,
                },
                true,
            ));
        }
        Ok((self.parse_expression(allow_command, false)?, false))
    }

    fn parse_assignment_level(&mut self, allow_command: bool, const_def_ok: bool) -> Bail<Expr> {
        let left = self.parse_binary(0, allow_command)?;
        if const_def_ok && self.punct(b',') && self.multiple_assignment_ahead() {
            let valid = |shape: &Shape| match shape {
                Shape::Ident { name, .. } => !name.ends_with('?') && !name.ends_with('!'),
                Shape::Constant { .. }
                | Shape::ScopeRes { .. }
                | Shape::ElementRef
                | Shape::Variable => true,
                _ => false,
            };
            if !valid(&left.shape) {
                return Err(());
            }
            let start = left.start;
            let sig = left.sig;
            loop {
                if !self.punct(b',') {
                    break;
                }
                self.pos += 1;
                if self.assignment_op().is_some() {
                    break;
                }
                if self.at_stop_after_expr() {
                    return Err(());
                }
                let item = self.parse_primary(false)?;
                if !valid(&item.shape) {
                    return Err(());
                }
            }
            let Some((len, compound)) = self.assignment_op() else {
                return Err(());
            };
            if compound || len != 1 {
                return Err(());
            }
            self.pos += 1;
            self.skip_newlines();
            let (first_rhs, first_splat) = self.parse_rhs_item(allow_command)?;
            let mut end = first_rhs.end;
            if self.punct(b',') {
                self.finish_expr(Ctx::Other, &first_rhs);
                while self.punct(b',') {
                    self.pos += 1;
                    if self.at_stop_after_expr() {
                        return Err(());
                    }
                    let (item, _splat) = self.parse_rhs_item(false)?;
                    self.finish_expr(Ctx::Other, &item);
                    end = item.end;
                }
            } else if !first_splat {
                self.finish_expr(Ctx::AssignRight, &first_rhs);
            }
            return Ok(Expr {
                start,
                end,
                sig,
                shape: Shape::Assign { const_def: None },
            });
        }
        if let Some((len, compound)) = self.assignment_op() {
            let valid_left = match &left.shape {
                Shape::Ident { name, .. } => !name.ends_with('?') && !name.ends_with('!'),
                Shape::Constant { .. }
                | Shape::ScopeRes { .. }
                | Shape::ElementRef
                | Shape::Variable => true,
                Shape::Call {
                    pending: Some(_), ..
                } => true,
                Shape::Assign { .. } | Shape::Other | Shape::Call { pending: None, .. } => false,
            };
            if !valid_left {
                return Err(());
            }
            self.pos += len;
            self.skip_newlines();
            let (right, right_splat) = self.parse_rhs_item(allow_command)?;
            match &left.shape {
                Shape::Ident { byte, name, .. } => {
                    let byte = *byte;
                    let name = name.clone();
                    if compound {
                        self.locals.push((byte, name));
                    } else {
                        self.locals.push((byte, name.clone()));
                        if let Shape::Call {
                            binding_ctor: Some(ctor),
                            ..
                        } = &right.shape
                        {
                            self.bindings.push(RawBinding {
                                position: left.start,
                                name,
                                type_name: ctor.clone(),
                            });
                        }
                    }
                    if !compound && !right_splat {
                        self.finish_expr(Ctx::AssignRight, &right);
                    }
                }
                Shape::Constant { byte, name } => {
                    let byte = *byte;
                    let name = name.clone();
                    let mut const_def = None;
                    if !compound && const_def_ok {
                        let doc = self.doc_for(left.sig);
                        let index = self.push_def(
                            left.start,
                            right.end,
                            name,
                            SymKind::Const,
                            byte,
                            None,
                            doc,
                        );
                        const_def = Some(index);
                    }
                    if !compound && !right_splat {
                        self.finish_expr(Ctx::AssignRight, &right);
                    }
                    return Ok(Expr {
                        start: left.start,
                        end: right.end,
                        sig: left.sig,
                        shape: Shape::Assign { const_def },
                    });
                }
                Shape::ScopeRes { .. }
                | Shape::ElementRef
                | Shape::Variable
                | Shape::Call { .. } => {
                    if !compound && !right_splat {
                        self.finish_expr(Ctx::AssignRight, &right);
                    }
                }
                Shape::Assign { .. } | Shape::Other => return Err(()),
            }
            return Ok(Expr {
                start: left.start,
                end: right.end,
                sig: left.sig,
                shape: Shape::Assign { const_def: None },
            });
        }
        Ok(left)
    }

    fn multiple_assignment_ahead(&self) -> bool {
        let mut index = self.pos;
        let mut depth = 0i32;
        while index < self.sig.len() {
            if self.is_newline_at(index) || self.punct_at(index, b';') {
                return false;
            }
            if self.punct_at(index, b'(')
                || self.punct_at(index, b'[')
                || self.punct_at(index, b'{')
            {
                depth += 1;
            } else if self.punct_at(index, b')')
                || self.punct_at(index, b']')
                || self.punct_at(index, b'}')
            {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            } else if depth == 0 && self.punct_at(index, b'=') {
                let byte = self.byte_at(index);
                if self.kind(index + 1) == Some(Tok::Punct)
                    && self.byte_at(index + 1) == byte + 1
                    && matches!(self.text.as_bytes().get(byte + 1), Some(b'=' | b'>' | b'~'))
                {
                    // Part of `==`, `=>` or `=~`; skip that byte.
                    if !self.match_puncts(index, "<=>") {
                        // Advance past the second byte by letting the loop see it;
                        // a lone second `=` is not a simple assignment either.
                        index += 1;
                        continue;
                    }
                } else {
                    return true;
                }
            }
            index += 1;
        }
        false
    }

    fn assignment_op(&self) -> Option<(usize, bool)> {
        for op in [
            "||=", "&&=", "**=", "<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "|=", "&=", "^=",
        ] {
            if self.match_puncts(self.pos, op) {
                return Some((op.len(), true));
            }
        }
        if self.punct(b'=') {
            let byte = self.byte_at(self.pos);
            let next = self.text.as_bytes().get(byte + 1).copied();
            if !matches!(next, Some(b'=' | b'>' | b'~')) {
                // A lone `=` token whose next token is not part of a longer operator.
                if self.kind(self.pos + 1) != Some(Tok::Punct)
                    || !matches!(
                        self.text.as_bytes().get(self.byte_at(self.pos + 1)),
                        Some(b'=' | b'>' | b'~')
                    )
                    || self.byte_at(self.pos + 1) != byte + 1
                {
                    return Some((1, false));
                }
            }
        }
        None
    }

    fn parse_binary(&mut self, min_bp: u8, allow_command: bool) -> Bail<Expr> {
        let mut left = self.parse_unary(allow_command)?;
        loop {
            if min_bp <= 3
                && (self.match_puncts(self.pos, "...") || self.match_puncts(self.pos, ".."))
            {
                let len = if self.match_puncts(self.pos, "...") {
                    3
                } else {
                    2
                };
                self.pos += len;
                self.skip_newlines();
                let right = self.parse_binary(4, false)?;
                left = Expr {
                    start: left.start,
                    end: right.end,
                    sig: left.sig,
                    shape: Shape::Other,
                };
                continue;
            }
            let Some((len, lbp, rbp)) = self.peek_binary_op() else {
                break;
            };
            if lbp < min_bp {
                break;
            }
            self.pos += len;
            self.skip_newlines();
            self.emit_binary_operand(&left);
            let right = self.parse_binary(rbp, false)?;
            self.emit_binary_operand(&right);
            left = Expr {
                start: left.start,
                end: right.end,
                sig: left.sig,
                shape: Shape::Other,
            };
        }
        Ok(left)
    }

    fn peek_binary_op(&self) -> Option<(usize, u8, u8)> {
        // Longest operators first; (token count, left bp, right-assoc).
        let ops: &[(&str, u8, bool)] = &[
            ("**", 12, true),
            ("<=>", 5, false),
            ("===", 5, false),
            ("<<", 8, false),
            (">>", 8, false),
            ("<=", 5, false),
            (">=", 5, false),
            ("==", 5, false),
            ("!=", 5, false),
            ("=~", 5, false),
            ("!~", 5, false),
            ("&&", 4, false),
            ("||", 3, false),
            ("*", 10, false),
            ("/", 10, false),
            ("%", 10, false),
            ("+", 9, false),
            ("-", 9, false),
            ("|", 6, false),
            ("^", 6, false),
            (">", 5, false),
            ("<", 5, false),
        ];
        for &(op, bp, right_assoc) in ops {
            if !self.match_puncts(self.pos, op) {
                continue;
            }
            // A longer operator that starts with this one (`&&`/`&`, `**`/`*`,
            // `<<`/`<`, `>>`/`>`) must not be read as the single-char op.
            if op.len() == 1
                && matches!(op, "&" | "|" | "<" | ">" | "*")
                && self.kind(self.pos + 1) == Some(Tok::Punct)
                && self.byte_at(self.pos + 1) == self.end_at(self.pos)
                && self.text.as_bytes().get(self.byte_at(self.pos + 1)) == Some(&op.as_bytes()[0])
            {
                continue;
            }
            // Compound assignment operator: leave it to parse_expression.
            if matches!(
                op,
                "**" | "*" | "/" | "%" | "+" | "-" | "<<" | ">>" | "&" | "|" | "^" | "&&" | "||"
            ) {
                let next = self.pos + op.len();
                if self.kind(next) == Some(Tok::Punct)
                    && self.byte_at(next) == self.end_at(next - 1)
                    && self.text.as_bytes().get(self.byte_at(next)) == Some(&b'=')
                {
                    continue;
                }
            }
            let rbp = if right_assoc { bp } else { bp + 1 };
            return Some((op.len(), bp, rbp));
        }
        None
    }

    fn parse_unary(&mut self, allow_command: bool) -> Bail<Expr> {
        if self.punct(b'!') || self.punct(b'~') || self.punct(b'+') || self.punct(b'-') {
            let start = self.byte_at(self.pos);
            let sig = self.pos;
            self.pos += 1;
            let operand = self.parse_unary(false)?;
            return Ok(Expr {
                start,
                end: operand.end,
                sig,
                shape: Shape::Other,
            });
        }
        if self.word_is("not") {
            return Err(());
        }
        if self.word_is("defined?") {
            let start = self.byte_at(self.pos);
            let sig = self.pos;
            self.pos += 1;
            let operand = self.parse_unary(false)?;
            return Ok(Expr {
                start,
                end: operand.end,
                sig,
                shape: Shape::Other,
            });
        }
        self.parse_primary(allow_command)
    }

    fn parse_primary(&mut self, allow_command: bool) -> Bail<Expr> {
        let mut expr = self.parse_atom()?;
        loop {
            if (self.punct(b'.')
                && !(self.punct_at(self.pos + 1, b'.')
                    && self.byte_at(self.pos + 1) == self.end_at(self.pos)))
                || self.match_puncts(self.pos, "&.")
            {
                if self.match_puncts(self.pos, "&.") {
                    self.consume_puncts("&.");
                } else if self.punct(b'.') {
                    // Distinguish `.5` number (should be tokenized as number).
                    self.pos += 1;
                } else {
                    return Err(());
                }
                expr = self.parse_dot_call(expr)?;
                continue;
            }
            if self.punct(b':') && self.match_puncts(self.pos, "::") {
                if self.byte_at(self.pos) != expr.end {
                    return Err(());
                }
                self.consume_puncts("::");
                let next_word = self.word().ok_or(())?;
                if is_const_text(next_word)
                    && !next_word.ends_with('?')
                    && !next_word.ends_with('!')
                {
                    let qualifier = facts::clip_space(self.slice(expr.start, expr.end), 80);
                    let byte = self.byte_at(self.pos);
                    let name = next_word.to_owned();
                    self.emit_type(byte, &name, Some(qualifier.clone()));
                    let end = self.end_at(self.pos);
                    self.pos += 1;
                    expr = Expr {
                        start: expr.start,
                        end,
                        sig: expr.sig,
                        shape: Shape::ScopeRes {
                            byte,
                            name,
                            qualifier,
                        },
                    };
                    continue;
                }
                // `Foo::bar` is a call node with `::` as the call operator.
                expr = self.parse_call_with_receiver(expr, true)?;
                continue;
            }
            if self.punct(b'[') && self.byte_at(self.pos) == expr.end {
                expr = self.parse_element_reference(expr)?;
                continue;
            }
            if let Shape::Ident { byte, name, .. } = &expr.shape
                && self.punct(b'(')
                && self.byte_at(self.pos) == expr.end
            {
                let byte = *byte;
                let name = name.clone();
                let args = self.parse_call_args_paren()?;
                let mut end = args.end;
                if let Some(block_end) = self.parse_optional_block()? {
                    end = block_end;
                }
                let suffix = name.ends_with('?') || name.ends_with('!');
                self.set_ref(
                    byte,
                    RefKind::Call,
                    &name,
                    None,
                    if suffix { NO_ARITY } else { args.count },
                );
                expr = Expr {
                    start: expr.start,
                    end,
                    sig: expr.sig,
                    shape: Shape::Call {
                        binding_ctor: None,
                        pending: None,
                    },
                };
                self.maybe_special_call(None, &name, Some(&args), expr.start)?;
                continue;
            }
            if let Shape::Call {
                pending: Some(pending),
                ..
            } = &expr.shape
                && allow_command
                && !self.at_stop_after_expr()
                && !self.is_binary_operator_start()
                && !self.word_is("do")
                && !matches!(
                    self.word(),
                    Some("if" | "unless" | "while" | "until" | "then" | "else" | "elsif" | "end")
                )
                && self.starts_command_argument()
            {
                let pending = pending.clone();
                let args = self.parse_command_args_as_call()?;
                if self.word_is("do") || self.punct(b'{') {
                    return Err(());
                }
                let suffix = pending.name.ends_with('?') || pending.name.ends_with('!');
                if !suffix {
                    self.set_ref(
                        pending.byte,
                        RefKind::Call,
                        &pending.name,
                        Some(pending.qualifier.clone()),
                        args.count,
                    );
                }
                let new_end = args.end;
                self.maybe_special_call(pending.env_start, &pending.name, Some(&args), expr.start)?;
                let binding_ctor = match &expr.shape {
                    Shape::Call { binding_ctor, .. } => binding_ctor.clone(),
                    _ => None,
                };
                expr = Expr {
                    start: expr.start,
                    end: new_end,
                    sig: expr.sig,
                    shape: Shape::Call {
                        binding_ctor,
                        pending: None,
                    },
                };
                continue;
            }
            if let Shape::Ident { byte, name, .. } = &expr.shape
                && self.bare_block
                && (self.word_is("do") || self.punct(b'{'))
            {
                let byte = *byte;
                let name = name.clone();
                let end = if self.word_is("do") {
                    self.parse_do_block()?
                } else {
                    self.parse_curly_block()?
                };
                self.set_ref(byte, RefKind::Call, &name, None, NO_ARITY);
                expr = Expr {
                    start: expr.start,
                    end,
                    sig: expr.sig,
                    shape: Shape::Call {
                        binding_ctor: None,
                        pending: None,
                    },
                };
                continue;
            }
            if let Shape::Ident { byte, name, .. } = &expr.shape
                && allow_command
                && !self.at_stop_after_expr()
                && !self.is_binary_operator_start()
                && !self.word_is("do")
                && !matches!(
                    self.word(),
                    Some("if" | "unless" | "while" | "until" | "then" | "else" | "elsif" | "end")
                )
                && self.starts_command_argument()
            {
                let byte = *byte;
                let name = name.clone();
                let args = self.parse_command_args_as_call()?;
                let suffix = name.ends_with('?') || name.ends_with('!');
                self.set_ref(
                    byte,
                    RefKind::Call,
                    &name,
                    None,
                    if suffix { NO_ARITY } else { args.count },
                );
                let end = args.end;
                expr = Expr {
                    start: expr.start,
                    end,
                    sig: expr.sig,
                    shape: Shape::Call {
                        binding_ctor: None,
                        pending: None,
                    },
                };
                self.maybe_special_call(None, &name, Some(&args), expr.start)?;
                if let Some(block_end) = self.parse_optional_block()? {
                    expr.end = block_end;
                }
                continue;
            }
            break;
        }
        Ok(expr)
    }

    fn starts_command_argument(&self) -> bool {
        if self.at_end() || self.is_sep() {
            return false;
        }
        if self.punct(b'}') || self.punct(b')') || self.punct(b']') || self.punct(b',') {
            return false;
        }
        if self.punct(b'=') || self.punct(b'.') {
            return false;
        }
        if let Some(word) = self.word() {
            if is_reserved(word)
                && !matches!(
                    word,
                    "self"
                        | "super"
                        | "nil"
                        | "true"
                        | "false"
                        | "__FILE__"
                        | "__LINE__"
                        | "__ENCODING__"
                )
            {
                return false;
            }
            return true;
        }
        matches!(
            self.kind(self.pos),
            Some(Tok::Number | Tok::Str | Tok::Regex | Tok::RawStr | Tok::Rune)
        ) || self.punct(b'[')
            || self.punct(b'{')
            || self.punct(b'(')
            || self.punct(b':')
            || self.punct(b'\'')
            || self.punct(b'"')
    }

    fn is_binary_operator_start(&self) -> bool {
        self.peek_binary_op().is_some() || self.assignment_op().is_some()
    }

    fn parse_atom(&mut self) -> Bail<Expr> {
        let Some(token) = self.cur() else {
            return Err(());
        };
        let start = token.start as usize;
        let sig = self.pos;
        let end = token.end as usize;
        match token.kind {
            Tok::Word => {
                let word = self.text_at(self.pos);
                if word.starts_with('@') || word.starts_with('$') {
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Variable,
                    });
                }
                if is_reserved(word) {
                    if matches!(
                        word,
                        "self"
                            | "super"
                            | "nil"
                            | "true"
                            | "false"
                            | "__FILE__"
                            | "__LINE__"
                            | "__ENCODING__"
                    ) {
                        self.pos += 1;
                        if word == "super" && self.punct(b'(') && self.byte_at(self.pos) == end {
                            let args = self.parse_call_args_paren()?;
                            let mut call_end = args.end;
                            if let Some(block_end) = self.parse_optional_block()? {
                                call_end = block_end;
                            }
                            return Ok(Expr {
                                start,
                                end: call_end,
                                sig,
                                shape: Shape::Other,
                            });
                        }
                        return Ok(Expr {
                            start,
                            end,
                            sig,
                            shape: Shape::Other,
                        });
                    }
                    return Err(());
                }
                if is_const_text(word) {
                    self.emit_type(start, word, None);
                    let name = word.to_owned();
                    let byte = start;
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Constant { byte, name },
                    });
                }
                if is_ident_text(word) && !has_reserved_suffix(word) {
                    let name = word.to_owned();
                    let byte = start;
                    self.emit_suffix(byte, &name);
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Ident { byte, name },
                    });
                }
                Err(())
            }
            Tok::Number | Tok::RawStr => {
                self.pos += 1;
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            Tok::Regex => {
                self.pos += 1;
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            Tok::Str => {
                if token_is_plain_string(self.text, token) {
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                if token_is_interpolated_start(self.text, token) {
                    let final_end = self.parse_interpolated_string()?;
                    return Ok(Expr {
                        start,
                        end: final_end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                Err(())
            }
            Tok::Punct => match self.text.as_bytes().get(start).copied() {
                Some(b'[') => self.parse_array(),
                Some(b'{') => self.parse_hash(),
                Some(b'(') => self.parse_parenthesized(),
                Some(b':') => self.parse_symbol(),
                Some(b'"' | b'\'') => Err(()),
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    fn parse_interpolated_string(&mut self) -> Bail<usize> {
        let first = self.cur().ok_or(())?;
        if first.kind != Tok::Str {
            return Err(());
        }
        let first_slice = self.slice(first.start as usize, first.end as usize);
        if !first_slice.ends_with("#{") {
            return Err(());
        }
        self.pos += 1;
        loop {
            if self.kind(self.pos) != Some(Tok::Str) {
                self.skip_newlines();
                if self.kind(self.pos) == Some(Tok::Str) {
                    // empty interpolation with leading newline
                } else {
                    let expr = self.parse_expression(false, false)?;
                    if expr.start == expr.end {
                        return Err(());
                    }
                    self.finish_expr(Ctx::Other, &expr);
                }
            }
            let token = self.cur().ok_or(())?;
            if token.kind != Tok::Str {
                return Err(());
            }
            let slice = self.slice(token.start as usize, token.end as usize);
            if !slice.starts_with('}') {
                return Err(());
            }
            let token_end = token.end as usize;
            self.pos += 1;
            if slice.ends_with('"') || slice.ends_with('`') {
                return Ok(token_end);
            }
            if slice.ends_with("#{") {
                continue;
            }
            return Err(());
        }
    }

    fn parse_array(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        self.pos += 1;
        self.skip_newlines();
        if self.punct(b']') {
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(Expr {
                start,
                end,
                sig,
                shape: Shape::Other,
            });
        }
        loop {
            if self.punct(b'*') || self.match_puncts(self.pos, "**") || self.punct(b'&') {
                if self.match_puncts(self.pos, "**") {
                    self.consume_puncts("**");
                } else {
                    self.pos += 1;
                }
                let _ = self.parse_expression(false, false)?;
            } else if self.looks_like_pair() {
                self.parse_pair()?;
            } else {
                let item = self.parse_expression(false, false)?;
                self.finish_expr(Ctx::Other, &item);
            }
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.punct(b']') {
                    let end = self.end_at(self.pos);
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                continue;
            }
            if self.punct(b']') {
                let end = self.end_at(self.pos);
                self.pos += 1;
                return Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                });
            }
            return Err(());
        }
    }

    fn parse_hash(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        self.pos += 1;
        self.skip_newlines();
        if self.punct(b'}') {
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(Expr {
                start,
                end,
                sig,
                shape: Shape::Other,
            });
        }
        loop {
            if self.punct(b'*') || self.match_puncts(self.pos, "**") {
                if self.match_puncts(self.pos, "**") {
                    self.consume_puncts("**");
                } else {
                    self.pos += 1;
                }
                let _ = self.parse_expression(false, false)?;
            } else if self.looks_like_pair() {
                self.parse_pair()?;
            } else {
                return Err(());
            }
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.punct(b'}') {
                    let end = self.end_at(self.pos);
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                continue;
            }
            if self.punct(b'}') {
                let end = self.end_at(self.pos);
                self.pos += 1;
                return Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                });
            }
            return Err(());
        }
    }

    fn parse_parenthesized(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        self.pos += 1;
        self.parse_statements(BodyKind::Paren, Stop::Paren)?;
        if !self.punct(b')') {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        Ok(Expr {
            start,
            end,
            sig,
            shape: Shape::Other,
        })
    }

    fn parse_symbol(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        if self.match_puncts(self.pos, "::") {
            return Err(());
        }
        let colon_end = self.end_at(self.pos);
        self.pos += 1;
        let Some(token) = self.cur() else {
            return Err(());
        };
        if token.start as usize != colon_end {
            return Err(());
        }
        if token.kind == Tok::Punct {
            let byte = token.start as usize;
            let rest = self.slice(byte, self.text.len());
            for op in OP_METHODS {
                if rest.starts_with(op) && self.match_puncts(self.pos, op) {
                    self.pos += op.len();
                    return Ok(Expr {
                        start,
                        end: byte + op.len(),
                        sig,
                        shape: Shape::Other,
                    });
                }
            }
            return Err(());
        }
        match token.kind {
            Tok::Word => {
                let word = self.text_at(self.pos);
                if !(is_ident_text(word) || is_const_text(word)) {
                    return Err(());
                }
                let end = token.end as usize;
                self.pos += 1;
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            Tok::Str => {
                if !token_is_plain_string(self.text, token) {
                    return Err(());
                }
                let end = token.end as usize;
                self.pos += 1;
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            _ => Err(()),
        }
    }

    fn parse_dot_call(&mut self, receiver: Expr) -> Bail<Expr> {
        self.parse_call_with_receiver(receiver, false)
    }

    fn parse_call_with_receiver(&mut self, receiver: Expr, scope_op: bool) -> Bail<Expr> {
        let _ = scope_op;
        let method_word = self.word().ok_or(())?;
        if !(is_ident_text(method_word) || is_const_text(method_word)) {
            return Err(());
        }
        if is_const_text(method_word) {
            // `obj.Constant` method is a constant node in the grammar, not an
            // identifier call; leave that shape to the engine.
            return Err(());
        }
        let method_byte = self.byte_at(self.pos);
        let method_name = method_word.to_owned();
        let method_end = self.end_at(self.pos);
        self.pos += 1;
        let env_start = match &receiver.shape {
            Shape::Constant { name, .. } if name == "ENV" => Some(receiver.start),
            _ => None,
        };
        let mut args = None;
        let mut end = method_end;
        if self.punct(b'(') && self.byte_at(self.pos) == method_end {
            let parsed = self.parse_call_args_paren()?;
            end = parsed.end;
            args = Some(parsed);
        }
        let had_block = if let Some(block_end) = self.parse_optional_block()? {
            end = block_end;
            true
        } else {
            false
        };
        let qualifier = facts::clip_space(self.slice(receiver.start, receiver.end), 80);
        let suffix = method_name.ends_with('?') || method_name.ends_with('!');
        let arity = if suffix {
            NO_ARITY
        } else {
            args.as_ref().map_or(NO_ARITY, |a| a.count)
        };
        self.set_ref(
            method_byte,
            RefKind::Call,
            &method_name,
            Some(qualifier.clone()),
            arity,
        );
        let binding_ctor = if method_name == "new" {
            match &receiver.shape {
                Shape::Constant { .. } | Shape::ScopeRes { .. } => {
                    Some(engine::type_name(self.slice(receiver.start, receiver.end)))
                }
                _ => None,
            }
        } else {
            None
        };
        self.maybe_special_call(env_start, &method_name, args.as_ref(), receiver.start)?;
        let pending = if args.is_none() && !had_block {
            Some(PendingCall {
                byte: method_byte,
                name: method_name,
                qualifier,
                env_start,
            })
        } else {
            None
        };
        Ok(Expr {
            start: receiver.start,
            end,
            sig: receiver.sig,
            shape: Shape::Call {
                binding_ctor,
                pending,
            },
        })
    }

    fn parse_call_args_paren(&mut self) -> Bail<CallArgs> {
        if !self.punct(b'(') {
            return Err(());
        }
        self.pos += 1;
        self.skip_newlines();
        let mut kinds = Vec::new();
        if self.punct(b')') {
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(CallArgs {
                count: 0,
                kinds,
                end,
            });
        }
        loop {
            self.skip_newlines();
            let kind = self.parse_argument_item(Ctx::ArgList, true)?;
            kinds.push(kind);
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.punct(b')') {
                    let end = self.end_at(self.pos);
                    self.pos += 1;
                    return Ok(CallArgs {
                        count: u8::try_from(kinds.len()).unwrap_or(NO_ARITY - 1),
                        kinds,
                        end,
                    });
                }
                continue;
            }
            if self.punct(b')') {
                let end = self.end_at(self.pos);
                self.pos += 1;
                return Ok(CallArgs {
                    count: u8::try_from(kinds.len()).unwrap_or(NO_ARITY - 1),
                    kinds,
                    end,
                });
            }
            return Err(());
        }
    }

    fn parse_arg_expr(&mut self, bare_block: bool) -> Bail<Expr> {
        let old = self.bare_block;
        self.bare_block = bare_block;
        let result = self.parse_expression(false, false);
        self.bare_block = old;
        result
    }

    fn parse_argument_item(&mut self, ctx: Ctx, bare_block: bool) -> Bail<ArgKind> {
        if self.punct(b'*') || self.match_puncts(self.pos, "**") || self.punct(b'&') {
            if self.match_puncts(self.pos, "**") {
                self.consume_puncts("**");
            } else {
                self.pos += 1;
            }
            let value = self.parse_arg_expr(bare_block)?;
            let _ = value;
            return Ok(ArgKind::Other);
        }
        if let Some(kind) = self.try_plain_string_arg()? {
            return Ok(kind);
        }
        if self.kind(self.pos) == Some(Tok::Str) {
            let expr = self.parse_arg_expr(bare_block)?;
            self.finish_expr(ctx, &expr);
            return Ok(ArgKind::UnsafeString);
        }
        if self.looks_like_pair() {
            self.parse_pair()?;
            return Ok(ArgKind::Other);
        }
        if let Shape::Constant { byte, name } = &self.peek_atom_constant() {
            let byte = *byte;
            let name = name.clone();
            let expr = self.parse_arg_expr(bare_block)?;
            self.finish_expr(ctx, &expr);
            if let Shape::Constant { .. } = expr.shape {
                return Ok(ArgKind::PlainConstant { byte, name });
            }
            return Ok(ArgKind::Other);
        }
        let expr = self.parse_arg_expr(bare_block)?;
        self.finish_expr(ctx, &expr);
        Ok(ArgKind::Other)
    }

    fn peek_atom_constant(&self) -> Shape {
        if let Some(word) = self.word()
            && is_const_text(word)
        {
            return Shape::Constant {
                byte: self.byte_at(self.pos),
                name: word.to_owned(),
            };
        }
        Shape::Other
    }

    fn try_plain_string_arg(&mut self) -> Bail<Option<ArgKind>> {
        let Some(token) = self.cur() else {
            return Ok(None);
        };
        if token.kind != Tok::Str {
            return Ok(None);
        }
        if !token_is_plain_string(self.text, token) {
            if token_is_interpolated_start(self.text, token) {
                return Ok(None);
            }
            return Err(());
        }
        let slice = self.slice(token.start as usize, token.end as usize);
        let quote = slice.as_bytes().first().copied().unwrap_or(b'"');
        if slice.len() < 2 || slice.as_bytes().last().copied() != Some(quote) {
            return Ok(None);
        }
        let inner = &slice[1..slice.len() - 1];
        let safe = !inner.contains('\\');
        let empty = inner.is_empty();
        let content = inner.to_owned();
        self.pos += 1;
        Ok(Some(ArgKind::PlainString {
            content,
            safe,
            empty,
        }))
    }

    fn parse_command_args(&mut self) -> Bail<()> {
        self.parse_command_args_inner()
    }

    fn parse_command_args_as_call(&mut self) -> Bail<CallArgs> {
        let start_byte = self.byte_at(self.pos);
        let mut kinds = Vec::new();
        loop {
            let kind = self.parse_argument_item(Ctx::ArgList, false)?;
            kinds.push(kind);
            if self.punct(b',') {
                self.pos += 1;
                if self.at_condition_terminator() || self.punct(b'}') || self.punct(b')') {
                    return Err(());
                }
                continue;
            }
            break;
        }
        let end = if self.pos > 0 {
            self.end_at(self.pos - 1)
        } else {
            start_byte
        };
        Ok(CallArgs {
            count: u8::try_from(kinds.len()).unwrap_or(NO_ARITY - 1),
            kinds,
            end,
        })
    }

    fn parse_command_args_inner(&mut self) -> Bail<()> {
        loop {
            let _ = self.parse_argument_item(Ctx::ArgList, false)?;
            if self.punct(b',') {
                self.pos += 1;
                if self.at_condition_terminator() || self.punct(b'}') || self.punct(b')') {
                    return Err(());
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn parse_pair(&mut self) -> Bail<()> {
        // Key forms: `key:` hash_key_symbol/string immediate colon, or
        // `key => value`.
        if let Some(token) = self.cur() {
            if token.kind == Tok::Word {
                let word = self.text_at(self.pos);
                if (is_ident_text(word) || is_const_text(word))
                    && self.punct_at(self.pos + 1, b':')
                    && self.byte_at(self.pos + 1) == token.end as usize
                    && !self.match_puncts(self.pos + 1, "::")
                {
                    // A word ending in ?/! has lexer suffix folded in; the
                    // grammar hash_key_symbol aliases identifier_suffix.
                    self.pos += 2;
                    if !self.punct(b',')
                        && !self.punct(b'}')
                        && !self.punct(b')')
                        && !self.is_newline()
                        && !self.punct(b']')
                    {
                        let _ = self.parse_expression(false, false)?;
                    }
                    return Ok(());
                }
            }
            if token.kind == Tok::Str
                && token_is_plain_string(self.text, token)
                && self.punct_at(self.pos + 1, b':')
                && self.byte_at(self.pos + 1) == token.end as usize
            {
                self.pos += 2;
                if self.punct(b',')
                    || self.punct(b'}')
                    || self.punct(b')')
                    || self.is_newline()
                    || self.punct(b']')
                    || self.at_end()
                {
                    return Err(());
                }
                let _ = self.parse_expression(false, false)?;
                return Ok(());
            }
        }
        let key = self.parse_expression(false, false)?;
        self.finish_expr(Ctx::Other, &key);
        if self.match_puncts(self.pos, "=>") {
            self.consume_puncts("=>");
            let value = self.parse_expression(false, false)?;
            self.finish_expr(Ctx::Other, &value);
            return Ok(());
        }
        Err(())
    }

    fn looks_like_pair(&self) -> bool {
        if let Some(token) = self.cur() {
            if token.kind == Tok::Word {
                let word = self.text_at(self.pos);
                if (is_ident_text(word) || is_const_text(word))
                    && self.punct_at(self.pos + 1, b':')
                    && self.byte_at(self.pos + 1) == token.end as usize
                    && !self.match_puncts(self.pos + 1, "::")
                {
                    return true;
                }
            }
            if token.kind == Tok::Str
                && token_is_plain_string(self.text, token)
                && self.punct_at(self.pos + 1, b':')
                && self.byte_at(self.pos + 1) == token.end as usize
            {
                return true;
            }
        }
        // Probe `key =>`.
        let mut scan = self.pos;
        let mut depth = 0i32;
        while scan < self.sig.len() && scan < self.pos + 32 {
            if self.is_newline_at(scan) {
                break;
            }
            if self.punct_at(scan, b'(') || self.punct_at(scan, b'[') || self.punct_at(scan, b'{') {
                depth += 1;
            } else if self.punct_at(scan, b')')
                || self.punct_at(scan, b']')
                || self.punct_at(scan, b'}')
            {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if depth == 0 && self.match_puncts(scan, "=>") {
                return true;
            } else if depth == 0 && self.punct_at(scan, b',') {
                break;
            }
            scan += 1;
        }
        false
    }

    fn parse_element_reference(&mut self, object: Expr) -> Bail<Expr> {
        if let Shape::Ident { byte, name, .. } = &object.shape {
            self.set_ref(*byte, RefKind::Value, name, None, NO_ARITY);
        }
        let start = object.start;
        let sig = object.sig;
        self.pos += 1; // [
        self.skip_newlines();
        let mut kinds = Vec::new();
        let mut string_args = 0usize;
        if self.punct(b']') {
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(Expr {
                start,
                end,
                sig,
                shape: Shape::ElementRef,
            });
        }
        loop {
            self.skip_newlines();
            let kind = self.parse_argument_item(Ctx::ElementRef, true)?;
            if matches!(kind, ArgKind::PlainString { .. }) {
                string_args += 1;
            }
            kinds.push(kind);
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.punct(b']') {
                    break;
                }
                continue;
            }
            if self.punct(b']') {
                break;
            }
            return Err(());
        }
        if !self.punct(b']') {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        if let Shape::Constant { name, .. } = &object.shape
            && name == "ENV"
            && string_args > 0
        {
            if kinds.len() != 1 || string_args != 1 {
                return Err(());
            }
            match kinds.first() {
                Some(ArgKind::PlainString {
                    content,
                    safe,
                    empty,
                }) => {
                    if !safe {
                        return Err(());
                    }
                    if !*empty {
                        self.envs.push(RawEnv {
                            name: engine::unquote(content).to_owned(),
                            position: start,
                        });
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(Expr {
            start,
            end,
            sig,
            shape: Shape::ElementRef,
        })
    }

    fn maybe_special_call(
        &mut self,
        receiver_env: Option<usize>,
        method: &str,
        args: Option<&CallArgs>,
        start: usize,
    ) -> Bail<()> {
        if let Some(args) = args {
            if method == "require" || method == "require_relative" || method == "load" {
                let has_string = args
                    .kinds
                    .iter()
                    .any(|k| matches!(k, ArgKind::PlainString { .. } | ArgKind::UnsafeString));
                if args.count == 1 {
                    match args.kinds.first() {
                        Some(ArgKind::PlainString {
                            content,
                            safe,
                            empty,
                        }) => {
                            if !safe {
                                return Err(());
                            }
                            if !*empty {
                                self.imports.push(Import {
                                    spec: engine::unquote(content).into(),
                                    alias: None,
                                    names: Vec::new(),
                                    line: self.line_at(start),
                                    reexport: false,
                                    type_only: false,
                                });
                            }
                        }
                        Some(ArgKind::UnsafeString) => return Err(()),
                        _ => {}
                    }
                } else if has_string {
                    return Err(());
                }
            }
            if method == "include" || method == "extend" || method == "prepend" {
                let has_constant = args
                    .kinds
                    .iter()
                    .any(|k| matches!(k, ArgKind::PlainConstant { .. }));
                if args.count == 1
                    && let Some(ArgKind::PlainConstant { byte, name }) = args.kinds.first()
                {
                    self.set_ref(*byte, RefKind::Implement, name, None, 0);
                } else if has_constant {
                    return Err(());
                }
            }
            if let Some(pos) = receiver_env
                && (method == "fetch" || method == "key?")
            {
                if let Some(ArgKind::PlainString {
                    content,
                    safe,
                    empty,
                }) = args.kinds.first()
                {
                    if !safe {
                        return Err(());
                    }
                    if !*empty {
                        self.envs.push(RawEnv {
                            name: engine::unquote(content).to_owned(),
                            position: pos,
                        });
                    }
                } else {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn parse_optional_block(&mut self) -> Bail<Option<usize>> {
        if self.word_is("do") && !self.is_newline() {
            // `do` is only a block here if no newline separates it.
            return self.parse_do_block().map(Some);
        }
        if self.punct(b'{') {
            return self.parse_curly_block().map(Some);
        }
        Ok(None)
    }

    fn parse_curly_block(&mut self) -> Bail<usize> {
        if !self.punct(b'{') {
            return Err(());
        }
        self.pos += 1;
        self.parse_block_parameters()?;
        self.parse_statements(BodyKind::BlockBody, Stop::Brace)?;
        if !self.punct(b'}') {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        Ok(end)
    }

    fn parse_do_block(&mut self) -> Bail<usize> {
        if !self.word_is("do") {
            return Err(());
        }
        self.pos += 1;
        self.skip_newlines();
        self.parse_block_parameters()?;
        self.skip_newlines();
        self.parse_statements(BodyKind::BodyStmt, Stop::End)?;
        if !self.word_is("end") {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        Ok(end)
    }

    fn parse_block_parameters(&mut self) -> Bail<()> {
        if !self.punct(b'|') || self.match_puncts(self.pos, "|=") {
            return Ok(());
        }
        // `||` empty block parameters.
        if self.punct_at(self.pos + 1, b'|') {
            self.pos += 2;
            return Ok(());
        }
        self.pos += 1;
        loop {
            let word = self.word().ok_or(())?;
            if !is_ident_text(word) {
                return Err(());
            }
            let byte = self.byte_at(self.pos);
            if self.emit_suffix(byte, word) {
                return Err(());
            }
            self.locals.push((byte, word.to_owned()));
            self.pos += 1;
            if self.punct(b',') {
                self.pos += 1;
                if self.punct(b'|') {
                    break;
                }
                continue;
            }
            if self.punct(b'|') {
                break;
            }
            return Err(());
        }
        if !self.punct(b'|') {
            return Err(());
        }
        self.pos += 1;
        Ok(())
    }

    // --- embedded calls to the engine tail ---------------------------------

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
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
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut kinds: Vec<SymKind> = Vec::with_capacity(self.defs.len());
        let def_name_bytes: HashSet<usize> = self.defs.iter().map(|d| d.name_byte).collect();
        for (index, def) in self.defs.iter().enumerate() {
            let parent = parents[index];
            let kind = def.kind;
            kinds.push(kind);
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let owner = if kind == SymKind::Method && parent_is_type {
                self.defs[parent.unwrap_or(0)].name.clone()
            } else {
                String::new()
            };
            let node_text = self.slice(def.start, def.end);
            let inherited = parent.map_or(0, |p| symbols[p].flags & facts::FLAG_TEST);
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
            let end_bound = def.body_start.unwrap_or(def.end).max(def.start);
            let raw = self.slice(def.start, end_bound);
            let raw = match def.body_start {
                Some(_) => raw,
                None => raw.split(['{', '\n']).next().unwrap_or_default(),
            };
            let tidy = engine::tidy_brackets(&facts::normalize_space(raw));
            let trimmed = tidy
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .to_owned();
            let signature = facts::clip(
                &engine::compact_parameters(&format!("{prefix}{trimmed}"), &def.name, 160),
                160,
            );
            let mut doc = def.doc.clone();
            if def.first_in_body
                && let Some(body_id) = def.body_id
                && let Some(body) = self.bodies.get(body_id)
                && body.kind != BodyKind::Program
            {
                let comments = if body.count == 1 {
                    self.toks
                        .iter()
                        .filter(|token| {
                            matches!(token.kind, Tok::LineComment | Tok::BlockComment)
                                && token.start as usize >= body.last_end_byte
                                && (token.start as usize) < body.stop_byte
                        })
                        .count()
                } else {
                    0
                };
                if body.count + comments != 1 {
                    doc.clear();
                }
            }
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: self.line_at(def.start),
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: signature.into(),
                doc: doc.into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let local_names: HashSet<(Option<u32>, &str)> = self
            .locals
            .iter()
            .map(|(byte, name)| (scope_of(*byte), name.as_str()))
            .collect();
        let mut refs: Vec<Ref> = Vec::new();
        let mut entries: Vec<(usize, RawRef)> =
            std::mem::take(&mut self.refs).into_iter().collect();
        entries.sort_by_key(|(byte, _)| *byte);
        for (byte, raw) in entries {
            if def_name_bytes.contains(&byte) {
                continue;
            }
            if raw.qualifier.is_none() && (self.hooks.builtin)(&raw.name) && !raw.name.is_empty() {
                continue;
            }
            let scope = scope_of(byte);
            let shadowable = match raw.kind {
                RefKind::Value => true,
                RefKind::Call => raw.arity == NO_ARITY,
                _ => false,
            };
            if shadowable
                && raw.qualifier.is_none()
                && local_names.contains(&(scope, raw.name.as_str()))
            {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope,
                line: self.line_at(byte),
                byte: u32::try_from(byte).unwrap_or(NO_BYTE),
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
        let mut seen_values: HashSet<(String, Option<String>, Option<u32>)> = HashSet::default();
        refs.retain(|reference| {
            reference.kind != RefKind::Value
                || seen_values.insert((
                    reference.name.to_string(),
                    reference.qualifier.as_deref().map(str::to_owned),
                    reference.scope,
                ))
        });
        let mut bindings: Vec<Binding> = Vec::new();
        for raw in &self.bindings {
            if raw.type_name.is_empty() {
                continue;
            }
            bindings.push(Binding {
                scope: scope_of(raw.position),
                name: raw.name.clone().into(),
                type_name: raw.type_name.clone().into(),
                line: self.line_at(raw.position),
                visibility: None,
                value_byte: u32::try_from(raw.position).unwrap_or(NO_BYTE),
                declared: true,
            });
        }
        bindings.sort_by(|a, b| {
            (
                a.line,
                &a.name,
                &a.type_name,
                a.scope,
                a.visibility.as_ref().map(|r| (r.start, r.end)),
                a.value_byte,
                a.declared,
            )
                .cmp(&(
                    b.line,
                    &b.name,
                    &b.type_name,
                    b.scope,
                    b.visibility.as_ref().map(|r| (r.start, r.end)),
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
                bindings,
                envs,
                coverage: Coverage::Complete,
                source_identities: None::<Box<[SourceIdentity]>>,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

fn token_is_plain_string(text: &str, token: &Token) -> bool {
    if token.kind != Tok::Str {
        return false;
    }
    let Some(slice) = text.get(token.start as usize..token.end as usize) else {
        return false;
    };
    let bytes = slice.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if first != b'"' && first != b'\'' && first != b'`' {
        return false;
    }
    let quoted = bytes.last().copied() == Some(first) && bytes.len() >= 2;
    if !quoted {
        return false;
    }
    // An interpolated string is split; plain strings have no `#{` sequence.
    if first != b'\'' && slice.contains("#{") {
        return false;
    }
    true
}

fn token_is_interpolated_start(text: &str, token: &Token) -> bool {
    if token.kind != Tok::Str {
        return false;
    }
    let Some(slice) = text.get(token.start as usize..token.end as usize) else {
        return false;
    };
    if slice.ends_with("#{") {
        return true;
    }
    slice.starts_with('}') && !(slice.ends_with('"') || slice.ends_with('`'))
}

#[cfg(all(test, feature = "lang-ruby"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::first_difference;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Ruby, path, Some(source))
                .expect("Ruby pack");
        let post_parse = Some(crate::extract::sql::post_parse as engine::PostParse);
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            post_parse,
        )
    }

    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Ruby, path, Some(source))
                .expect("Ruby pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(format!("{path}: {diff}")),
        }
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
        ("x.rb", ""),
        (
            "lib/app.rb",
            "require_relative \"store/repository\"\n\nclass App\n  def run\n    repository = Store::MemoryRepository.new\n    repository.put(Row.new(1))\n    url = ENV.fetch(\"APP_URL\")\n    report(repository.find(1), url)\n  end\n\n  def report(row, url)\n    puts \"#{row} #{url}\"\n  end\nend\n\nRow = Struct.new(:id)\n",
        ),
        (
            "lib/store/repository.rb",
            "module Store\n  # Reads rows by id.\n  module Readable\n    def find(id)\n      raise NotImplementedError\n    end\n  end\n\n  class Base\n    def check(id)\n      raise ArgumentError unless valid?(id)\n    end\n\n    def valid?(id)\n      id.positive?\n    end\n  end\n\n  class MemoryRepository < Base\n    include Readable\n\n    def initialize\n      @rows = {}\n    end\n\n    def find(id)\n      check(id)\n      @rows[id]\n    end\n\n    def put(row)\n      @rows[row.id] = row\n    end\n  end\nend\n",
        ),
        (
            "test/repository_test.rb",
            "require \"minitest/autorun\"\nrequire_relative \"../lib/store/repository\"\n\nclass RepositoryTest < Minitest::Test\n  def test_find\n    repository = Store::MemoryRepository.new\n    repository.put(1)\n    assert repository.find(1)\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f\n  foo\n  bar(1)\n  baz 2\n  x = y\n  if cond\n    yes\n  else\n    no\n  end\n  x = y + z\n  sink(a)\nend\n",
        ),
        (
            "x.rb",
            "# File comment.\n# Second line.\n\n# Doc for Thing.\nclass Thing\n  def run(x)\n    x\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f(a, b = 1, *c, d:, **e, &g)\n  a\n  b\n  c\n  d\n  e\n  g\nend\n",
        ),
        (
            "x.rb",
            "def f\n  items.each do |x|\n    x\n    work(x)\n  end\n  items.map { |y| y }\nend\n",
        ),
        (
            "x.rb",
            "def f\n  v = ENV[\"A\"]\n  w = ENV.key?(\"B\")\n  if guard\n    ok\n  end\n  return fallback unless ready\n  value if other\nend\n",
        ),
        (
            "x.rb",
            "def f\n  a = B::C::D.new\n  b = foo.bar(1, 2)\n  c = foo.bar\n  d = obj[i]\n  e = \"hi #{name} there\"\n  @x = 1\nend\n",
        ),
        (
            "x.rb",
            "def f(x)\n  return x\nend\n\nclass Version\n  VERSION = \"3.2.0\"\n  def self.release\n    VERSION\n  end\nend\n",
        ),
        (
            "x.rb",
            "module Rack\n  class Config\n    def initialize(app, &block)\n      @app = app\n      @block = block\n    end\n\n    def call(env)\n      @block.call(env)\n      @app.call(env)\n    end\n  end\nend\n",
        ),
        (
            "x.rb",
            "module Rack\n  class << self\n    attr_accessor :realm\n    def release\n      true\n    end\n  end\nend\n",
        ),
        (
            "x.rb",
            "def initialize(app, mutex)\n  @app, @mutex = app, mutex\nend\n\ndef call(env)\n  status, headers, body = response = @app.call(env)\n  super(body, &block)\nend\n",
        ),
        (
            "x.rb",
            "describe Rack::Config do\n  it \"works\" do\n    expect(1).must_equal 1\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f\n  if @cooldown and Time.now > @last + @cooldown\n    raise \"reloaded\"\n  end\n  return unless !authorization_key.nil? && valid?\n  values = %w(a b)\n  names = %i(x y)\nend\n",
        ),
        (
            "x.rb",
            "def f(app)\n  app = Rack::Lint.new(lambda { |env| [200, {}, \"ok\"] })\n  FORMAT = %{x %s}\n  label = %q(foo)\nend\n",
        ),
        (
            "x.rb",
            "def f(x)\n  case x\n  when 1 then one\n  when 2\n    two\n  else\n    three\n  end\nend\n",
        ),
        (
            "x.rb",
            "def f(app)\n  while ready\n    work\n  end\n  until done\n    wait\n  end\n  yield body.shift until body.empty?\nend\n",
        ),
        (
            "x.rb",
            "def f(tmpdir)\n  items = arr[1..-1]\n  tmpdir[1..2] = \".*\"\n  status, header, body = *response\nend\n",
        ),
        (
            "x.rb",
            "class F\n  alias :to_path :path\n  alias include? has_key?\nend\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.rb", "class Foo\n"),
        ("x.rb", "def f() { let s = \"open\n}\n"),
        ("x.rb", "x = %r(foo)\n"),
        ("x.rb", "x = %W(a b)\n"),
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
        let mut checked = 0usize;
        let mut bailed = 0usize;
        for (path, source) in MATCH_FIXTURES {
            let bytes = source.as_bytes();
            let mut variants: Vec<Vec<u8>> = Vec::new();
            for end in 0..=bytes.len() {
                variants.push(bytes[..end].to_vec());
            }
            for index in 0..bytes.len() {
                let mut deleted = bytes.to_vec();
                deleted.remove(index);
                variants.push(deleted);
            }
            for index in 0..=bytes.len() {
                for &insert in b"{}[]()'\";=<.`$@:?!#\n" {
                    let mut inserted = bytes.to_vec();
                    inserted.insert(index, insert);
                    variants.push(inserted);
                }
            }
            for variant in &variants {
                checked += 1;
                match check(path, variant) {
                    Ok(true) => {}
                    Ok(false) => bailed += 1,
                    Err(diff) => {
                        return Err(format!(
                            "mutation diff (checked {checked}, bailed {bailed}):\n{}\n---\n{}",
                            String::from_utf8_lossy(variant),
                            diff
                        ));
                    }
                }
            }
        }
        eprintln!("mutations checked={checked} bailed={bailed} diffs=0");
        Ok(())
    }

    const RACK_ROOT: &str = ".cache/corpus-snapshots/5f6a6f563bda34d05329165c1c10ed844ff00bac9cb001b277bcba0039f0dde1/source/source";

    fn corpus_ruby_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rb") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(RACK_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_ruby_files();
        if files.is_empty() {
            return Err(format!("no Ruby corpus files under {RACK_ROOT}"));
        }
        let mut identical = 0usize;
        let mut bailed = 0usize;
        for path in files.iter().take(48) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source)? {
                true => identical += 1,
                false => bailed += 1,
            }
        }
        eprintln!("corpus sample identical={identical} bailed={bailed}");
        Ok(())
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        let files = corpus_ruby_files();
        let mut identical = 0usize;
        let mut bailed = 0usize;
        for path in &files {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source) {
                Ok(true) => identical += 1,
                Ok(false) => bailed += 1,
                Err(diff) => {
                    return Err(format!(
                        "full corpus diff in {} (identical {identical}, bailed {bailed}):\n{diff}",
                        path.display()
                    ));
                }
            }
        }
        eprintln!(
            "corpus full files={} identical={identical} bailed={bailed} diffs=0",
            files.len()
        );
        Ok(())
    }
}
