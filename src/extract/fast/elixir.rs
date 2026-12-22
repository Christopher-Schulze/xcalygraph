//! Elixir fast skim: hand-written token scan producing the same facts as
//! the tree-sitter engine (`queries/elixir.scm`), or bail to the engine.
//! The differential oracle in this file proves parity over fixtures,
//! mutations and the plug corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

const MAX_MATCHES: usize = 3072;
type Bail<T> = Result<T, ()>;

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
    let toks: Vec<Token> = Lexer::new_el(source).collect();
    if toks.iter().any(|token| token.bad) {
        return None;
    }
    if !valid_numbers(text, &toks) {
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| token.kind != Tok::LineComment)
        .map(|(index, _)| index)
        .collect();
    let mut line_starts = vec![0usize];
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
        refs: HashMap::default(),
        imports: Vec::new(),
        envs: Vec::new(),
        suppress_do: false,
        in_bitstring: false,
        attr_hops: 0,
        stop_bar: false,
        def_clause_bytes: crate::domain::hash::FastSet::default(),
    };
    if skim.parse_program().is_err() {
        return None;
    }
    if skim.defs.len() + skim.refs.len() + skim.imports.len() > MAX_MATCHES {
        return None;
    }
    Some(skim.assemble())
}

fn valid_numbers(text: &str, toks: &[Token]) -> bool {
    for token in toks {
        if token.kind != Tok::Number {
            continue;
        }
        let Some(s) = text.get(token.start as usize..token.end as usize) else {
            return false;
        };
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            return false;
        }
        if bytes.len() > 2 && bytes[0] == b'0' {
            match bytes[1] {
                b'x' | b'X' => {
                    if !bytes[2..]
                        .iter()
                        .all(|b| b.is_ascii_hexdigit() || *b == b'_')
                    {
                        return false;
                    }
                    continue;
                }
                b'b' | b'B' => {
                    if !bytes[2..].iter().all(|b| matches!(b, b'0' | b'1' | b'_')) {
                        return false;
                    }
                    continue;
                }
                b'o' | b'O' => {
                    if !bytes[2..].iter().all(|b| matches!(b, b'0'..=b'7' | b'_')) {
                        return false;
                    }
                    continue;
                }
                _ => {}
            }
        }
        let mut dot = false;
        let mut exp = false;
        for (i, &b) in bytes.iter().enumerate() {
            if b.is_ascii_digit() || b == b'_' {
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
            if matches!(b, b'+' | b'-') && i > 0 && matches!(bytes[i - 1], b'e' | b'E') {
                continue;
            }
            return false;
        }
    }
    true
}

#[derive(Clone)]
enum Shape {
    Ident {
        byte: usize,
        name: String,
    },
    Alias {
        byte: usize,
        name: String,
    },
    Call {
        local_target: Option<(usize, String)>,
        ref_byte: Option<usize>,
    },
    Binary {
        when_left: Option<(usize, String)>,
    },
    PlainString {
        content: String,
        safe: bool,
        empty: bool,
    },
    Other,
}

#[derive(Clone)]
struct Expr {
    start: usize,
    end: usize,
    sig: usize,
    shape: Shape,
}

struct CallArgs {
    count: u8,
    exprs: Vec<Expr>,
    has_arguments: bool,
    end: usize,
}

struct RawDef {
    start: usize,
    end: usize,
    name: String,
    kind: SymKind,
    name_byte: usize,
    param_count: u8,
    doc: String,
}

struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    arity: u8,
    attr_hop: u8,
}

struct RawEnv {
    name: String,
    position: usize,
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
    imports: Vec<Import>,
    envs: Vec<RawEnv>,
    suppress_do: bool,
    in_bitstring: bool,
    attr_hops: u8,
    stop_bar: bool,
    def_clause_bytes: crate::domain::hash::FastSet<usize>,
}

fn is_word_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn is_alias_text(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() {
        return false;
    }
    let mut need_upper = false;
    for b in bytes {
        if need_upper {
            if !b.is_ascii_uppercase() {
                return false;
            }
            need_upper = false;
        } else if b == b'.' {
            need_upper = true;
        } else if !(b.is_ascii_alphanumeric() || b == b'_') {
            return false;
        }
    }
    !need_upper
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

fn is_reserved_end(s: &str) -> bool {
    matches!(
        s,
        "do" | "end"
            | "else"
            | "rescue"
            | "catch"
            | "after"
            | "fn"
            | "when"
            | "and"
            | "or"
            | "in"
            | "not"
    )
}

fn is_binary_word(s: &str) -> bool {
    matches!(s, "and" | "or" | "in" | "when")
}

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Option<&'a Token> {
        self.sig.get(index).map(|&ti| &self.toks[ti])
    }

    fn kind(&self, index: usize) -> Option<Tok> {
        self.tok(index).map(|t| t.kind)
    }

    fn byte_at(&self, index: usize) -> usize {
        self.tok(index)
            .map_or(self.text.len(), |t| t.start as usize)
    }

    fn end_at(&self, index: usize) -> usize {
        self.tok(index).map_or(self.text.len(), |t| t.end as usize)
    }

    fn text_at(&self, index: usize) -> &'a str {
        match self.tok(index) {
            Some(t) => self.slice(t.start as usize, t.end as usize),
            None => "",
        }
    }

    fn line_at(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&s| s <= byte) as u32
    }

    fn cur(&self) -> Option<&'a Token> {
        self.tok(self.pos)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.sig.len()
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        self.text.get(start..end).unwrap_or_default()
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
        self.is_newline() || self.punct(b';')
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

    fn word(&self) -> Option<&'a str> {
        self.word_at(self.pos)
    }

    fn word_is(&self, word: &str) -> bool {
        self.word() == Some(word)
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
        let attr_hop = if kind == RefKind::Call && self.attr_hops > 0 {
            if qualifier.is_some() {
                self.attr_hops.saturating_add(1)
            } else {
                self.attr_hops
            }
        } else {
            u8::MAX
        };
        let entry = self.refs.entry(byte).or_insert_with(|| RawRef {
            kind,
            name: name.to_owned(),
            qualifier: None,
            arity,
            attr_hop,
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
        entry.attr_hop = attr_hop;
    }

    fn bump_attr_refs(&mut self, start: usize, end: usize) {
        if self.attr_hops == 0 {
            return;
        }
        for (&byte, entry) in self.refs.iter_mut() {
            if entry.kind == RefKind::Call
                && entry.attr_hop != u8::MAX
                && byte >= start
                && byte < end
            {
                entry.attr_hop = entry.attr_hop.saturating_add(1);
            }
        }
    }

    fn emit_type(&mut self, byte: usize, name: &str) {
        self.set_ref(byte, RefKind::Type, name, None, NO_ARITY);
    }

    fn doc_for(&self, sig_index: usize) -> String {
        let orig = self.sig.get(sig_index).copied().unwrap_or(self.toks.len());
        let start_byte = self
            .toks
            .get(orig)
            .map_or(self.text.len(), |t| t.start as usize);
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
            if token.kind != Tok::LineComment {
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
        crate::domain::facts::first_sentence(&lines.join(" "))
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
            if token.kind == Tok::LineComment {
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
        crate::domain::facts::clip_space(&lines.join(" "), 400)
    }

    fn parse_program(&mut self) -> Bail<()> {
        self.parse_statements(Stop::Top)
    }

    fn parse_statements(&mut self, stop: Stop) -> Bail<()> {
        loop {
            self.skip_separators();
            if self.at_stop(stop) {
                return Ok(());
            }
            if self.at_end() {
                return if stop == Stop::Top { Ok(()) } else { Err(()) };
            }
            if matches!(self.word(), Some("else" | "rescue" | "catch" | "after"))
                && stop == Stop::End
            {
                self.pos += 1;
                continue;
            }
            self.parse_statement()?;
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

    fn at_stop(&self, stop: Stop) -> bool {
        match stop {
            Stop::Top => self.at_end(),
            Stop::End => self.word_is("end"),
            Stop::Paren => self.punct(b')'),
        }
    }

    fn parse_statement(&mut self) -> Bail<()> {
        let _ = self.parse_expression()?;
        if self.punct(b',') && self.looks_like_fn_clause() {
            while self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                let _ = self.parse_expression()?;
            }
        }
        if self.at_end()
            || self.is_sep()
            || self.punct(b')')
            || self.punct(b']')
            || self.punct(b'}')
            || self.word_is("end")
            || matches!(self.word(), Some("else" | "rescue" | "catch" | "after"))
        {
            return Ok(());
        }
        Err(())
    }

    fn parse_expression(&mut self) -> Bail<Expr> {
        self.parse_binary(0)
    }

    fn parse_binary(&mut self, min_bp: u8) -> Bail<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let saved_newlines = self.pos;
            if self.is_newline() {
                self.skip_newlines();
                if (self.match_puncts(self.pos, "<<") && !self.match_puncts(self.pos, "<<<"))
                    || self.peek_binary_op().is_none()
                {
                    self.pos = saved_newlines;
                    break;
                }
            }
            let Some((len, lbp, rbp, kind)) = self.peek_binary_op() else {
                break;
            };
            if lbp < min_bp {
                break;
            }
            self.pos += len;
            self.skip_newlines();
            let pipe = matches!(kind, BinKind::Pipe);
            if kind == BinKind::When {
                let when_left = match &left.shape {
                    Shape::Call {
                        local_target: Some(target),
                        ..
                    } => Some(target.clone()),
                    _ => None,
                };
                let saved_attr = self.attr_hops;
                self.bump_attr_refs(left.start, left.end);
                if saved_attr > 0 {
                    self.attr_hops = saved_attr.saturating_add(1);
                }
                if self.looks_like_pair() {
                    let mut parsed = self.parse_pair();
                    if parsed.is_ok() {
                        loop {
                            let saved_pair_pos = self.pos;
                            self.skip_newlines();
                            if !self.punct(b',') {
                                self.pos = saved_pair_pos;
                                break;
                            }
                            self.pos += 1;
                            self.skip_newlines();
                            if !self.looks_like_pair() {
                                parsed = Err(());
                                break;
                            }
                            parsed = self.parse_pair();
                            if parsed.is_err() {
                                break;
                            }
                        }
                    }
                    self.attr_hops = saved_attr;
                    parsed?;
                    let end = if self.pos > 0 {
                        self.end_at(self.pos - 1)
                    } else {
                        left.end
                    };
                    left = Expr {
                        start: left.start,
                        end,
                        sig: left.sig,
                        shape: Shape::Binary { when_left },
                    };
                    continue;
                }
                let right = self.parse_binary(rbp);
                self.attr_hops = saved_attr;
                let right = right?;
                left = Expr {
                    start: left.start,
                    end: right.end,
                    sig: left.sig,
                    shape: Shape::Binary { when_left },
                };
                continue;
            }
            let saved_attr = self.attr_hops;
            if saved_attr > 0 {
                self.bump_attr_refs(left.start, left.end);
                self.attr_hops = saved_attr.saturating_add(1);
            }
            let right = self.parse_binary(rbp);
            self.attr_hops = saved_attr;
            let right = right?;
            if pipe {
                if let Shape::Call {
                    ref_byte: Some(byte),
                    ..
                } = &left.shape
                    && let Some(entry) = self.refs.get_mut(byte)
                    && entry.kind == RefKind::Call
                {
                    entry.arity = NO_ARITY;
                }
                match &right.shape {
                    Shape::Ident { byte, name } => {
                        let byte = *byte;
                        let name = name.clone();
                        self.set_ref(byte, RefKind::Call, &name, None, NO_ARITY);
                    }
                    Shape::Call {
                        ref_byte: Some(byte),
                        ..
                    } => {
                        if let Some(entry) = self.refs.get_mut(byte)
                            && entry.kind == RefKind::Call
                        {
                            entry.arity = NO_ARITY;
                        }
                    }
                    _ => {}
                }
                left = Expr {
                    start: left.start,
                    end: right.end,
                    sig: left.sig,
                    shape: Shape::Other,
                };
                continue;
            }
            left = Expr {
                start: left.start,
                end: right.end,
                sig: left.sig,
                shape: Shape::Other,
            };
        }
        Ok(left)
    }

    fn peek_binary_op(&self) -> Option<(usize, u8, u8, BinKind)> {
        let ops: &[(&str, u8, bool, BinKind)] = &[
            ("<<>>", 0, false, BinKind::Other),
            ("|||", 8, false, BinKind::Other),
            ("&&&", 9, false, BinKind::Other),
            ("===", 10, false, BinKind::Other),
            ("!==", 10, false, BinKind::Other),
            ("<<<", 12, false, BinKind::Other),
            (">>>", 12, false, BinKind::Other),
            ("->", 1, true, BinKind::Other),
            ("<-", 2, true, BinKind::Other),
            ("\\\\", 2, true, BinKind::Other),
            ("||", 8, false, BinKind::Other),
            ("&&", 9, false, BinKind::Other),
            ("==", 10, false, BinKind::Other),
            ("!=", 10, false, BinKind::Other),
            ("=~", 10, false, BinKind::Other),
            ("<=", 11, false, BinKind::Other),
            (">=", 11, false, BinKind::Other),
            ("<<", 11, false, BinKind::Other),
            (">>", 11, false, BinKind::Other),
            ("|>", 12, false, BinKind::Pipe),
            ("++", 15, true, BinKind::Other),
            ("--", 15, true, BinKind::Other),
            ("<>", 15, true, BinKind::Other),
            ("..", 15, true, BinKind::Other),
            ("//", 15, true, BinKind::Other),
            ("**", 18, false, BinKind::Other),
            ("::", 4, true, BinKind::Other),
            ("=>", 6, true, BinKind::Other),
            ("=", 7, true, BinKind::Other),
            ("|", 5, true, BinKind::Other),
            ("+", 16, false, BinKind::Other),
            ("-", 16, false, BinKind::Other),
            ("*", 17, false, BinKind::Other),
            ("/", 17, false, BinKind::Other),
            ("<", 11, false, BinKind::Other),
            (">", 11, false, BinKind::Other),
        ];
        for &(op, bp, right, kind) in ops {
            if (op == ">>" && self.in_bitstring) || (op == "|" && self.stop_bar) {
                continue;
            }
            if self.match_puncts(self.pos, op) {
                if op == "::"
                    && self.punct_at(self.pos + 2, b':')
                    && self.byte_at(self.pos + 2) == self.end_at(self.pos + 1)
                {
                    continue;
                }
                if matches!(op, "+" | "-")
                    && matches!(
                        self.kind(self.pos + 1),
                        Some(Tok::Punct | Tok::Word | Tok::Number | Tok::Str)
                    )
                    && self.byte_at(self.pos + 1) == self.end_at(self.pos)
                    && self.byte_at(self.pos) > 0
                    && self.text.as_bytes()[self.byte_at(self.pos) - 1].is_ascii_whitespace()
                    && self
                        .text
                        .as_bytes()
                        .get(self.byte_at(self.pos + 1))
                        .is_some_and(|b| !b.is_ascii_whitespace())
                {
                    continue;
                }
                // `_`/`-` part of longer tokens: avoid `->` as `-` + `>` etc.
                if op.len() == 1
                    && let Some(_) = self.tok(self.pos + 1)
                    && self.kind(self.pos + 1) == Some(Tok::Punct)
                    && self.byte_at(self.pos + 1) == self.end_at(self.pos)
                {
                    let next = self
                        .text
                        .as_bytes()
                        .get(self.byte_at(self.pos + 1))
                        .copied();
                    if matches!(
                        next,
                        Some(b'>' | b'=' | b'|' | b'&' | b'.' | b'~' | b'-' | b'+')
                    ) || (op == "-" && next == Some(b'>'))
                        || (op == "<" && next == Some(b'-'))
                    {
                        continue;
                    }
                }
                if op == "/" && self.punct_at(self.pos + 1, b'/') {
                    continue;
                }
                if op == "|" && self.punct_at(self.pos + 1, b'>') {
                    continue;
                }
                let rbp = if right { bp } else { bp + 1 };
                return Some((op.len(), bp, rbp, kind));
            }
        }
        if let Some(word) = self.word() {
            if word == "when" {
                return Some((1, 3, 3, BinKind::When));
            }
            if word == "not"
                && self.kind(self.pos + 1) == Some(Tok::Word)
                && self.text_at(self.pos + 1) == "in"
            {
                return Some((2, 13, 14, BinKind::Other));
            }
            if matches!(word, "and" | "or" | "in") {
                let bp = match word {
                    "and" => 9,
                    "in" => 13,
                    _ => 8,
                };
                return Some((1, bp, bp + 1, BinKind::Other));
            }
        }
        None
    }

    fn parse_unary(&mut self) -> Bail<Expr> {
        if self.punct(b'@')
            || self.punct(b'!')
            || self.punct(b'-')
            || self.punct(b'+')
            || self.punct(b'^')
        {
            let start = self.byte_at(self.pos);
            let sig = self.pos;
            let at_op = self.punct(b'@');
            self.pos += 1;
            let saved_attr = self.attr_hops;
            if saved_attr > 0
                || (at_op
                    && matches!(
                        self.word(),
                        Some("spec" | "type" | "typep" | "opaque" | "callback" | "macrocallback")
                    ))
            {
                self.attr_hops = saved_attr.saturating_add(1);
            }
            let operand = self.parse_unary();
            self.attr_hops = saved_attr;
            let operand = operand?;
            if at_op
                && matches!(
                    operand.shape,
                    Shape::Call {
                        local_target: None,
                        ..
                    }
                )
            {
                return Err(());
            }
            return Ok(Expr {
                start,
                end: operand.end,
                sig,
                shape: Shape::Other,
            });
        }
        if self.word_is("not") || self.punct(b'&') {
            let start = self.byte_at(self.pos);
            let sig = self.pos;
            self.pos += 1;
            let saved_attr = self.attr_hops;
            if saved_attr > 0 {
                self.attr_hops = saved_attr.saturating_add(1);
            }
            let operand = self.parse_unary();
            self.attr_hops = saved_attr;
            let operand = operand?;
            return Ok(Expr {
                start,
                end: operand.end,
                sig,
                shape: Shape::Other,
            });
        }
        if self.word_is("fn") {
            return self.parse_fn();
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Bail<Expr> {
        let mut expr = self.parse_atom()?;
        loop {
            if let Shape::Ident { byte, name } = &expr.shape {
                let byte = *byte;
                let name = name.clone();
                if self.punct(b'(') && self.byte_at(self.pos) == expr.end {
                    let args = self.parse_call_args_paren()?;
                    let mut end = args.end;
                    if !self.suppress_do
                        && let Some(block_end) = self.parse_optional_do_block()?
                    {
                        end = block_end;
                    }
                    let arity = args.count;
                    self.set_ref(byte, RefKind::Call, &name, None, arity);
                    let scope_expr = Expr {
                        start: expr.start,
                        end,
                        sig: expr.sig,
                        shape: Shape::Call {
                            local_target: Some((byte, name.clone())),
                            ref_byte: Some(byte),
                        },
                    };
                    self.maybe_special_call(&scope_expr, &name, Some(&args), expr.start)?;
                    expr = scope_expr;
                    continue;
                }
                if self.word_is("do") && !self.looks_like_pair() && !self.suppress_do {
                    let end = self.parse_do_block()?;
                    let arity = NO_ARITY;
                    self.set_ref(byte, RefKind::Call, &name, None, arity);
                    let scope_expr = Expr {
                        start: expr.start,
                        end,
                        sig: expr.sig,
                        shape: Shape::Call {
                            local_target: Some((byte, name.clone())),
                            ref_byte: Some(byte),
                        },
                    };
                    self.maybe_special_call(&scope_expr, &name, None, expr.start)?;
                    expr = scope_expr;
                    continue;
                }
                if !self.at_end()
                    && !self.is_sep()
                    && (!self.is_binary_start()
                        || (self.match_puncts(self.pos, "<<")
                            && matches!(
                                name.as_str(),
                                "with" | "for" | "case" | "cond" | "if" | "unless"
                            )))
                    && !(self.punct(b'[') && self.byte_at(self.pos) == expr.end)
                    && !self.punct(b',')
                    && !self.punct(b')')
                    && !self.punct(b']')
                    && !self.punct(b'}')
                    && self.starts_argument()
                {
                    let args = self.parse_call_args_bare()?;
                    let mut end = args.end;
                    if !self.suppress_do
                        && let Some(block_end) = self.parse_optional_do_block()?
                    {
                        end = block_end;
                    }
                    let arity = args.count;
                    self.set_ref(byte, RefKind::Call, &name, None, arity);
                    let scope_expr = Expr {
                        start: expr.start,
                        end,
                        sig: expr.sig,
                        shape: Shape::Call {
                            local_target: Some((byte, name.clone())),
                            ref_byte: Some(byte),
                        },
                    };
                    self.maybe_special_call(&scope_expr, &name, Some(&args), expr.start)?;
                    expr = scope_expr;
                    continue;
                }
            }
            if self.punct(b'.') && !self.punct_at(self.pos + 1, b'.') {
                expr = self.parse_dot(expr)?;
                continue;
            }
            if self.punct(b'(')
                && self.byte_at(self.pos) == expr.end
                && self.byte_at(self.pos) > 0
                && self.text.as_bytes().get(self.byte_at(self.pos) - 1) == Some(&b')')
                && (matches!(expr.shape, Shape::Call { .. })
                    || (matches!(expr.shape, Shape::Other)
                        && self.text.as_bytes().get(expr.start) == Some(&b'(')))
            {
                let args = self.parse_call_args_paren()?;
                let mut end = args.end;
                if !self.suppress_do
                    && let Some(block_end) = self.parse_optional_do_block()?
                {
                    end = block_end;
                }
                expr = Expr {
                    start: expr.start,
                    end,
                    sig: expr.sig,
                    shape: Shape::Call {
                        local_target: None,
                        ref_byte: None,
                    },
                };
                continue;
            }
            if self.punct(b'[') && self.byte_at(self.pos) == expr.end {
                self.pos += 1;
                self.skip_newlines();
                let _ = self.parse_expression()?;
                self.skip_newlines();
                if !self.punct(b']') {
                    return Err(());
                }
                let end = self.end_at(self.pos);
                self.pos += 1;
                expr = Expr {
                    start: expr.start,
                    end,
                    sig: expr.sig,
                    shape: Shape::Other,
                };
                continue;
            }
            break;
        }
        Ok(expr)
    }

    fn is_binary_start(&self) -> bool {
        self.peek_binary_op().is_some()
    }

    fn starts_argument(&self) -> bool {
        if self.at_end() || self.is_sep() {
            return false;
        }
        if self.punct(b')')
            || self.punct(b']')
            || self.punct(b'}')
            || self.punct(b',')
            || self.punct(b'.')
        {
            return false;
        }
        if self.looks_like_pair() {
            return true;
        }
        if let Some(word) = self.word() {
            if word == "not" || word == "fn" {
                return true;
            }
            if is_reserved_end(word) || is_binary_word(word) {
                return false;
            }
            return true;
        }
        if let Some(token) = self.cur()
            && token.kind == Tok::Str
        {
            let slice = self.slice(token.start as usize, token.end as usize);
            if slice.starts_with('}') {
                return false;
            }
        }
        if self.punct(b':') {
            let byte = self.byte_at(self.pos);
            let prev = byte
                .checked_sub(1)
                .and_then(|index| self.text.as_bytes().get(index))
                .copied();
            let next = self.text.as_bytes().get(byte + 1).copied();
            if prev.is_some_and(|b| !b.is_ascii_whitespace())
                && next.is_some_and(|b| !b.is_ascii_whitespace())
            {
                return false;
            }
        }
        matches!(
            self.kind(self.pos),
            Some(Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune)
        ) || matches!(
            self.current_punct(),
            Some(b'[' | b'{' | b'(' | b'%' | b':' | b'@' | b'!' | b'-' | b'+' | b'<' | b'?' | b'&')
        )
    }

    fn current_punct(&self) -> Option<u8> {
        if self.kind(self.pos) != Some(Tok::Punct) {
            return None;
        }
        self.text.as_bytes().get(self.byte_at(self.pos)).copied()
    }

    fn parse_atom(&mut self) -> Bail<Expr> {
        let token = self.cur().ok_or(())?;
        let start = token.start as usize;
        let end = token.end as usize;
        let sig = self.pos;
        match token.kind {
            Tok::Word => {
                let word = self.text_at(self.pos);
                if is_reserved_end(word) {
                    return Err(());
                }
                if word == "true" || word == "false" || word == "nil" {
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                if is_alias_text(word) {
                    self.emit_type(start, word);
                    let name = word.to_owned();
                    self.pos += 1;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Alias { byte: start, name },
                    });
                }
                if !is_ident_text(word) {
                    return Err(());
                }
                let name = word.to_owned();
                self.pos += 1;
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Ident { byte: start, name },
                })
            }
            Tok::Number | Tok::Rune => {
                self.pos += 1;
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            Tok::RawStr => {
                let slice = self.slice(start, end);
                let lower_sigil = slice.as_bytes().first() == Some(&b'~')
                    && slice.as_bytes().get(1).is_some_and(u8::is_ascii_lowercase)
                    && slice.contains("#{");
                self.pos += 1;
                if lower_sigil {
                    self.parse_sigil_interpolations(start, end)?;
                }
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            Tok::Str => {
                let slice = self.slice(start, end);
                if slice.ends_with("#{") || token_is_el_continuation(slice) {
                    let final_end = self.parse_interpolated_string_el()?;
                    return Ok(Expr {
                        start,
                        end: final_end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                let bytes = slice.as_bytes();
                let plain = bytes.len() >= 2
                    && bytes.first() == bytes.last()
                    && matches!(bytes[0], b'"' | b'\'');
                self.pos += 1;
                if plain && bytes[0] == b'"' && !slice.starts_with("\"\"\"") {
                    let inner = &slice[1..slice.len() - 1];
                    let safe = !inner.contains('\\');
                    let empty = inner.is_empty();
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::PlainString {
                            content: inner.to_owned(),
                            safe,
                            empty,
                        },
                    });
                }
                Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                })
            }
            Tok::Punct => match self.current_punct() {
                Some(b'[') => self.parse_list(),
                Some(b'{') => self.parse_tuple(),
                Some(b'%') => self.parse_map(),
                Some(b'(') => self.parse_paren_block(),
                Some(b'<') if self.match_puncts(self.pos, "<<") => self.parse_bitstring(),
                Some(b':') => self.parse_atom_literal(),
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    fn parse_sigil_interpolations(&mut self, token_start: usize, token_end: usize) -> Bail<()> {
        let text = self.text;
        let bytes = text.as_bytes();
        let mut cursor = token_start + 2;
        while cursor < token_end {
            let Some(rel) = text.get(cursor..token_end).and_then(|part| part.find("#{")) else {
                break;
            };
            let abs = cursor + rel;
            if abs < token_start || abs + 2 > bytes.len() {
                break;
            }
            let mut backslashes = 0usize;
            let mut back = abs;
            while back > token_start && bytes.get(back - 1) == Some(&b'\\') {
                backslashes += 1;
                back -= 1;
            }
            if backslashes % 2 == 1 {
                cursor = abs + 2;
                continue;
            }
            let inner_start = abs + 2;
            let Some(rest) = bytes.get(inner_start..token_end) else {
                return Err(());
            };
            let mut depth = 0usize;
            let mut inner_toks: Vec<Token> = Vec::new();
            let mut inner_end = None;
            for mut token in Lexer::new_el(rest) {
                let byte = rest.get(token.start as usize).copied();
                if token.kind == Tok::Punct && byte == Some(b'{') {
                    depth += 1;
                }
                if token.kind == Tok::Punct && byte == Some(b'}') {
                    if depth == 0 {
                        inner_end = Some(inner_start + token.start as usize);
                        break;
                    }
                    depth -= 1;
                }
                token.start += u32::try_from(inner_start).map_err(|_| ())?;
                token.end += u32::try_from(inner_start).map_err(|_| ())?;
                inner_toks.push(token);
            }
            let Some(expr_end) = inner_end else {
                return Err(());
            };
            if !inner_toks.is_empty() {
                let sig: Vec<usize> = inner_toks
                    .iter()
                    .enumerate()
                    .filter(|(_, token)| token.kind != Tok::LineComment)
                    .map(|(index, _)| index)
                    .collect();
                let mut sub = Skim {
                    text,
                    path: self.path,
                    hooks: self.hooks,
                    toks: &inner_toks,
                    sig,
                    pos: 0,
                    line_starts: self.line_starts.clone(),
                    defs: Vec::new(),
                    refs: HashMap::default(),
                    imports: Vec::new(),
                    envs: Vec::new(),
                    suppress_do: false,
                    in_bitstring: false,
                    attr_hops: self.attr_hops,
                    stop_bar: false,
                    def_clause_bytes: crate::domain::hash::FastSet::default(),
                };
                sub.parse_expression()?;
                if !sub.at_end() {
                    return Err(());
                }
                for (byte, raw) in sub.refs {
                    self.refs.insert(byte, raw);
                }
                self.imports.extend(sub.imports);
                self.envs.extend(sub.envs);
                self.defs.extend(sub.defs);
            }
            cursor = expr_end + 1;
        }
        Ok(())
    }

    fn parse_interpolated_string_el(&mut self) -> Bail<usize> {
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
                } else {
                    let expr = self.parse_expression()?;
                    if expr.start == expr.end {
                        return Err(());
                    }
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
            if slice.ends_with("\"\"\"")
                || slice.ends_with("'''")
                || slice.ends_with('"')
                || slice.ends_with('\'')
            {
                return Ok(token_end);
            }
            if slice.ends_with("#{") {
                continue;
            }
            return Err(());
        }
    }

    fn parse_list(&mut self) -> Bail<Expr> {
        self.parse_delimited_items(b']', 1, false)
    }

    fn parse_tuple(&mut self) -> Bail<Expr> {
        self.parse_delimited_items(b'}', 1, false)
    }

    fn parse_delimited_items(
        &mut self,
        close: u8,
        container_extra: u8,
        is_map: bool,
    ) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        let open = self.current_punct();
        self.pos += 1;
        self.skip_newlines();
        if self.punct(close) {
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(Expr {
                start,
                end,
                sig,
                shape: Shape::Other,
            });
        }
        if open == Some(b'<') && !self.punct(b'<') {
            return Err(());
        }
        let mut keywords = false;
        let mut any = false;
        loop {
            let saved_attr = self.attr_hops;
            if saved_attr > 0 {
                self.attr_hops = saved_attr.saturating_add(container_extra);
            }
            if self.looks_like_pair() {
                let saved = self.suppress_do;
                self.suppress_do = true;
                let parsed = self.parse_pair();
                self.suppress_do = saved;
                self.attr_hops = saved_attr;
                parsed?;
                keywords = true;
            } else {
                if keywords {
                    self.attr_hops = saved_attr;
                    return Err(());
                }
                let saved_stop = self.stop_bar;
                self.stop_bar = is_map && !any;
                let parsed = self.parse_expression();
                self.stop_bar = saved_stop;
                self.attr_hops = saved_attr;
                let _ = parsed?;
                self.skip_newlines();
                if is_map && !any && self.punct(b'|') {
                    self.pos += 1;
                    self.skip_newlines();
                    loop {
                        self.skip_newlines();
                        let saved_attr2 = self.attr_hops;
                        if saved_attr2 > 0 {
                            self.attr_hops = saved_attr2.saturating_add(container_extra);
                        }
                        if self.looks_like_pair() {
                            let saved = self.suppress_do;
                            self.suppress_do = true;
                            let parsed = self.parse_pair();
                            self.suppress_do = saved;
                            self.attr_hops = saved_attr2;
                            parsed?;
                        } else {
                            let parsed = self.parse_expression();
                            self.attr_hops = saved_attr2;
                            let _ = parsed?;
                        }
                        self.skip_newlines();
                        if self.punct(b',') {
                            self.pos += 1;
                            self.skip_newlines();
                            if self.punct(close) {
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
                        if self.punct(close) {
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
            }
            any = true;
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.punct(close) {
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
            if self.punct(close) {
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

    fn parse_map(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        self.pos += 1; // %
        if let Some(word) = self.word() {
            if is_alias_text(word) {
                let byte = self.byte_at(self.pos);
                self.emit_type(byte, word);
                self.pos += 1;
            } else if word == "__MODULE__" || is_ident_text(word) {
                self.pos += 1;
            }
        }
        if !self.punct(b'{') {
            return Err(());
        }
        let mut expr = self.parse_delimited_items(b'}', 2, true)?;
        expr.start = start;
        expr.sig = sig;
        Ok(expr)
    }

    fn parse_bitstring(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        let saved_bs = self.in_bitstring;
        self.in_bitstring = true;
        self.pos += 2; // <<
        self.skip_newlines();
        if self.match_puncts(self.pos, ">>") {
            self.pos += 2;
            self.in_bitstring = saved_bs;
            let end = self.byte_at(self.pos - 1) + 1;
            return Ok(Expr {
                start,
                end,
                sig,
                shape: Shape::Other,
            });
        }
        loop {
            let saved_attr = self.attr_hops;
            let saved_stop = self.stop_bar;
            if saved_attr > 0 {
                self.attr_hops = saved_attr.saturating_add(1);
            }
            self.stop_bar = false;
            let parsed = self.parse_expression();
            self.attr_hops = saved_attr;
            self.stop_bar = saved_stop;
            let _ = parsed?;
            self.skip_newlines();
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                continue;
            }
            if self.match_puncts(self.pos, ">>") {
                self.pos += 2;
                self.in_bitstring = saved_bs;
                let end = self.byte_at(self.pos - 1) + 1;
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

    fn parse_paren_block(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        self.pos += 1;
        let saved_attr = self.attr_hops;
        let saved_do = self.suppress_do;
        let saved_stop = self.stop_bar;
        if saved_attr > 0 {
            self.attr_hops = saved_attr.saturating_add(1);
        }
        self.suppress_do = false;
        self.stop_bar = false;
        let parsed = self.parse_statements(Stop::Paren);
        self.attr_hops = saved_attr;
        self.suppress_do = saved_do;
        self.stop_bar = saved_stop;
        parsed?;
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

    fn parse_atom_literal(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        let colon_end = self.end_at(self.pos);
        self.pos += 1;
        let token = self.cur().ok_or(())?;
        if token.start as usize != colon_end {
            return Err(());
        }
        match token.kind {
            Tok::Word => {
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
                let slice = self.slice(token.start as usize, token.end as usize);
                if slice.ends_with("#{") {
                    let end = self.parse_interpolated_string_el()?;
                    return Ok(Expr {
                        start,
                        end,
                        sig,
                        shape: Shape::Other,
                    });
                }
                if !token_is_plain_el_string(self.text, token) {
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
            Tok::Punct => {
                // Operator atom like `:+`, `:<>`, `:..`.
                for special in ["%{}", "{}", "<<>>"] {
                    if self.match_puncts(self.pos, special) {
                        self.pos += special.len();
                        return Ok(Expr {
                            start,
                            end: token.start as usize + special.len(),
                            sig,
                            shape: Shape::Other,
                        });
                    }
                }
                let rest = self.slice(token.start as usize, self.text.len());
                for op in [
                    "...", "===", "!==", "<=>", "<<<", ">>>", "||", "&&", "++", "--", "<>", "|>",
                    "<-", "->", "::", "==", "!=", "=~", "<=", ">=", "..", "**", "//", "<", ">",
                    "+", "-", "*", "/", "!", "~", "=", "|", "&", "^", "%", ".",
                ] {
                    if rest.starts_with(op) && self.match_puncts(self.pos, op) {
                        self.pos += op.len();
                        return Ok(Expr {
                            start,
                            end: token.start as usize + op.len(),
                            sig,
                            shape: Shape::Other,
                        });
                    }
                }
                Err(())
            }
            _ => Err(()),
        }
    }

    fn looks_like_pair(&self) -> bool {
        let Some(token) = self.cur() else {
            return false;
        };
        if token.kind == Tok::Word {
            let word = self.slice(token.start as usize, token.end as usize);
            if !word
                .bytes()
                .all(|b| is_word_part(b) || matches!(b, b'?' | b'!'))
            {
                return false;
            }
        } else if token.kind != Tok::Str || !token_is_plain_el_string(self.text, token) {
            return false;
        }
        if !self.punct_at(self.pos + 1, b':')
            || self.byte_at(self.pos + 1) != token.end as usize
            || self.match_puncts(self.pos + 1, "::")
        {
            return false;
        }
        let colon_byte = self.byte_at(self.pos + 1);
        self.text
            .as_bytes()
            .get(colon_byte + 1)
            .is_some_and(|b| b.is_ascii_whitespace())
    }

    fn parse_pair(&mut self) -> Bail<()> {
        self.pos += 2;
        self.skip_newlines();
        if self.at_end()
            || self.is_sep()
            || self.punct(b',')
            || self.punct(b')')
            || self.punct(b']')
            || self.punct(b'}')
        {
            return Err(());
        }
        let saved_attr = self.attr_hops;
        if saved_attr > 0 {
            self.attr_hops = saved_attr.saturating_add(2);
        }
        let parsed = self.parse_expression();
        self.attr_hops = saved_attr;
        let _ = parsed?;
        Ok(())
    }

    fn parse_dot(&mut self, left: Expr) -> Bail<Expr> {
        let dot_end = self.end_at(self.pos);
        self.pos += 1; // .
        if self.punct(b'(') && self.byte_at(self.pos) == dot_end {
            let args = self.parse_call_args_paren()?;
            let mut end = args.end;
            if !self.suppress_do
                && let Some(block_end) = self.parse_optional_do_block()?
            {
                end = block_end;
            }
            return Ok(Expr {
                start: left.start,
                end,
                sig: left.sig,
                shape: Shape::Call {
                    local_target: None,
                    ref_byte: None,
                },
            });
        }
        let Some(word) = self.word() else {
            return Err(());
        };
        if is_alias_text(word) {
            let byte = self.byte_at(self.pos);
            self.emit_type(byte, word);
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(Expr {
                start: left.start,
                end,
                sig: left.sig,
                shape: Shape::Other,
            });
        }
        if !is_ident_text(word) {
            return Err(());
        }
        let name = word.to_owned();
        let name_byte = self.byte_at(self.pos);
        let method_end = self.end_at(self.pos);
        self.pos += 1;
        let mut args = None;
        let mut end = method_end;
        let mut has_block = false;
        if self.punct(b'(') && self.byte_at(self.pos) == method_end {
            let parsed = self.parse_call_args_paren()?;
            end = parsed.end;
            args = Some(parsed);
        } else if let Some(args_bare) = self.try_parse_bare_call_args(&left, &name)? {
            end = args_bare.end;
            args = Some(args_bare);
        }
        if !self.suppress_do
            && let Some(block_end) = self.parse_optional_do_block()?
        {
            end = block_end;
            has_block = true;
        }
        let alias_left = matches!(left.shape, Shape::Alias { .. });
        let has_arguments = args.as_ref().is_some_and(|a| a.has_arguments);
        let is_call = alias_left || has_arguments || has_block;
        if !is_call {
            return Ok(Expr {
                start: left.start,
                end,
                sig: left.sig,
                shape: Shape::Other,
            });
        }
        if alias_left || has_arguments {
            let qualifier = crate::domain::facts::clip_space(self.slice(left.start, left.end), 80);
            let arity = args.as_ref().map_or(NO_ARITY, |a| a.count);
            self.set_ref(name_byte, RefKind::Call, &name, Some(qualifier), arity);
        }
        if let Shape::Alias { name: system, .. } = &left.shape
            && system == "System"
            && matches!(name.as_str(), "get_env" | "fetch_env" | "fetch_env!")
            && let Some(parsed_args) = &args
            && parsed_args.has_arguments
            && let Some(Expr {
                shape:
                    Shape::PlainString {
                        content,
                        safe,
                        empty,
                    },
                ..
            }) = parsed_args.exprs.first()
        {
            if !safe {
                return Err(());
            }
            if !*empty {
                self.envs.push(RawEnv {
                    name: engine::unquote(content).to_owned(),
                    position: left.start,
                });
            }
        }
        let expr = Expr {
            start: left.start,
            end,
            sig: left.sig,
            shape: Shape::Call {
                local_target: None,
                ref_byte: Some(name_byte),
            },
        };
        self.maybe_special_call(&expr, &name, args.as_ref(), left.start)?;
        Ok(expr)
    }

    fn parse_call_args_paren(&mut self) -> Bail<CallArgs> {
        if !self.punct(b'(') {
            return Err(());
        }
        self.pos += 1;
        self.skip_newlines();
        let mut exprs = Vec::new();
        let mut keywords = false;
        if self.punct(b')') {
            let end = self.end_at(self.pos);
            self.pos += 1;
            return Ok(CallArgs {
                count: 0,
                exprs,
                has_arguments: true,
                end,
            });
        }
        loop {
            self.skip_newlines();
            if self.looks_like_pair() {
                let saved = self.suppress_do;
                let saved_attr = self.attr_hops;
                self.suppress_do = true;
                if saved_attr > 0 {
                    self.attr_hops = saved_attr.saturating_add(2);
                }
                let parsed = self.parse_pair();
                self.suppress_do = saved;
                self.attr_hops = saved_attr;
                parsed?;
                keywords = true;
            } else {
                if keywords {
                    return Err(());
                }
                let saved = self.suppress_do;
                let saved_attr = self.attr_hops;
                let saved_stop = self.stop_bar;
                self.suppress_do = true;
                self.stop_bar = false;
                if saved_attr > 0 {
                    self.attr_hops = saved_attr.saturating_add(2);
                }
                let parsed = self.parse_expression();
                self.stop_bar = saved_stop;
                self.suppress_do = saved;
                self.attr_hops = saved_attr;
                exprs.push(parsed?);
            }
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
                let end = self.end_at(self.pos);
                self.pos += 1;
                let count =
                    u8::try_from(exprs.len() + usize::from(keywords)).unwrap_or(NO_ARITY - 1);
                return Ok(CallArgs {
                    count,
                    exprs,
                    has_arguments: true,
                    end,
                });
            }
            return Err(());
        }
    }

    fn try_parse_bare_call_args(&mut self, _left: &Expr, _name: &str) -> Bail<Option<CallArgs>> {
        Ok(None)
    }

    fn parse_call_args_bare(&mut self) -> Bail<CallArgs> {
        let mut exprs = Vec::new();
        let mut keywords = false;
        loop {
            if self.looks_like_pair() {
                let saved = self.suppress_do;
                let saved_attr = self.attr_hops;
                self.suppress_do = true;
                if saved_attr > 0 {
                    self.attr_hops = saved_attr.saturating_add(2);
                }
                let parsed = self.parse_pair();
                self.suppress_do = saved;
                self.attr_hops = saved_attr;
                parsed?;
                keywords = true;
            } else {
                if keywords {
                    return Err(());
                }
                let saved = self.suppress_do;
                let saved_attr = self.attr_hops;
                let saved_stop = self.stop_bar;
                self.suppress_do = true;
                self.stop_bar = false;
                if saved_attr > 0 {
                    self.attr_hops = saved_attr.saturating_add(2);
                }
                let parsed = self.parse_expression();
                self.stop_bar = saved_stop;
                self.suppress_do = saved;
                self.attr_hops = saved_attr;
                exprs.push(parsed?);
            }
            if self.punct(b',') {
                self.pos += 1;
                self.skip_newlines();
                if self.at_end()
                    || self.is_sep()
                    || self.word_is("end")
                    || matches!(
                        self.word(),
                        Some(
                            "def"
                                | "defp"
                                | "defmacro"
                                | "defmacrop"
                                | "defguard"
                                | "defguardp"
                                | "defdelegate"
                                | "defmodule"
                                | "defprotocol"
                                | "defimpl"
                        )
                    )
                {
                    return Err(());
                }
                continue;
            }
            break;
        }
        let end = if self.pos > 0 {
            self.end_at(self.pos - 1)
        } else {
            self.byte_at(self.pos)
        };
        Ok(CallArgs {
            count: u8::try_from(exprs.len() + usize::from(keywords)).unwrap_or(NO_ARITY - 1),
            exprs,
            has_arguments: true,
            end,
        })
    }

    fn looks_like_fn_clause(&self) -> bool {
        let mut index = self.pos;
        let mut depth = 0usize;
        let mut kwdepth = 0usize;
        loop {
            let Some(token) = self.tok(index) else {
                return false;
            };
            if self.is_newline_at(index) || self.punct_at(index, b';') {
                return false;
            }
            if token.kind == Tok::Word {
                match self.text_at(index) {
                    "fn" => return false,
                    "do" => kwdepth += 1,
                    "end" => {
                        if kwdepth == 0 {
                            return false;
                        }
                        kwdepth -= 1;
                    }
                    _ => {}
                }
            }
            if token.kind == Tok::Punct {
                let byte = self.text.as_bytes().get(token.start as usize).copied();
                match byte {
                    Some(b'(' | b'[' | b'{') => depth += 1,
                    Some(b')' | b']' | b'}') => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            if depth == 0 && kwdepth == 0 && self.match_puncts(index, "->") {
                return true;
            }
            index += 1;
        }
    }

    fn parse_fn(&mut self) -> Bail<Expr> {
        let start = self.byte_at(self.pos);
        let sig = self.pos;
        let saved_attr = self.attr_hops;
        let saved_do = self.suppress_do;
        let saved_stop = self.stop_bar;
        if saved_attr > 0 {
            self.attr_hops = saved_attr.saturating_add(1);
        }
        self.suppress_do = false;
        self.stop_bar = false;
        let result = self.parse_fn_inner(start, sig);
        self.attr_hops = saved_attr;
        self.suppress_do = saved_do;
        self.stop_bar = saved_stop;
        result
    }

    fn parse_fn_inner(&mut self, start: usize, sig: usize) -> Bail<Expr> {
        if !self.word_is("fn") {
            return Err(());
        }
        self.pos += 1;
        self.skip_newlines();
        loop {
            self.skip_separators();
            if self.word_is("end") {
                let end = self.end_at(self.pos);
                self.pos += 1;
                return Ok(Expr {
                    start,
                    end,
                    sig,
                    shape: Shape::Other,
                });
            }
            if self.at_end() {
                return Err(());
            }
            if !self.match_puncts(self.pos, "->") {
                loop {
                    if self.match_puncts(self.pos, "->") {
                        break;
                    }
                    let _ = self.parse_binary(2)?;
                    if self.punct(b',') {
                        self.pos += 1;
                        self.skip_newlines();
                        continue;
                    }
                    break;
                }
            }
            if !self.match_puncts(self.pos, "->") {
                return Err(());
            }
            self.pos += 2;
            self.skip_newlines();
            loop {
                self.skip_separators();
                if self.word_is("end") {
                    break;
                }
                if self.at_end() {
                    return Err(());
                }
                if self.looks_like_fn_clause() {
                    break;
                }
                self.parse_statement()?;
                if self.at_end() {
                    return Err(());
                }
                if self.word_is("end") || self.looks_like_fn_clause() {
                    break;
                }
                if !self.is_sep() && !self.punct(b')') && !self.punct(b']') && !self.punct(b'}') {
                    return Err(());
                }
            }
            if self.word_is("end") {
                continue;
            }
        }
    }

    fn parse_optional_do_block(&mut self) -> Bail<Option<usize>> {
        if self.word_is("do") {
            return self.parse_do_block().map(Some);
        }
        Ok(None)
    }

    fn parse_do_block(&mut self) -> Bail<usize> {
        if !self.word_is("do") {
            return Err(());
        }
        self.pos += 1;
        let saved = self.suppress_do;
        self.suppress_do = false;
        let parsed = self.parse_statements(Stop::End);
        self.suppress_do = saved;
        parsed?;
        if !self.word_is("end") {
            return Err(());
        }
        let end = self.end_at(self.pos);
        self.pos += 1;
        Ok(end)
    }

    fn maybe_special_call(
        &mut self,
        _expr: &Expr,
        name: &str,
        args: Option<&CallArgs>,
        call_start: usize,
    ) -> Bail<()> {
        // Definitions and imports need arguments.
        let Some(args) = args else {
            return Ok(());
        };
        if args.exprs.len() > 1
            && matches!(
                name,
                "defmodule"
                    | "defprotocol"
                    | "defimpl"
                    | "def"
                    | "defp"
                    | "defmacro"
                    | "defmacrop"
                    | "defguard"
                    | "defguardp"
                    | "defdelegate"
            )
        {
            return Err(());
        }
        if name == "defmodule" || name == "defprotocol" {
            let Some(first) = args.exprs.first() else {
                return Err(());
            };
            let Shape::Alias { byte, name: sym } = &first.shape else {
                return Err(());
            };
            let byte = *byte;
            let sym = sym.clone();
            let kind = if name == "defmodule" {
                SymKind::Class
            } else {
                SymKind::Iface
            };
            let doc = self.doc_for(self.current_def_start(call_start));
            self.defs.push(RawDef {
                start: call_start,
                end: self.last_end_or(call_start),
                name: sym,
                kind,
                name_byte: byte,
                param_count: 0,
                doc,
            });
            return Ok(());
        }
        if name == "defimpl" {
            let Some(first) = args.exprs.first() else {
                return Ok(());
            };
            if let Shape::Alias { byte, name: sym } = &first.shape {
                let byte = *byte;
                let sym = sym.clone();
                self.set_ref(byte, RefKind::Implement, &sym, None, 0);
                return Ok(());
            }
            return Err(());
        }
        if matches!(
            name,
            "def" | "defp" | "defmacro" | "defmacrop" | "defguard" | "defguardp" | "defdelegate"
        ) {
            let Some(first) = args.exprs.first() else {
                return Err(());
            };
            let (byte, sym) = match &first.shape {
                Shape::Ident { byte, name } => (*byte, name.clone()),
                Shape::Call {
                    local_target: Some((byte, name)),
                    ..
                } => (*byte, name.clone()),
                Shape::Binary {
                    when_left: Some((byte, name)),
                } => (*byte, name.clone()),
                Shape::Call {
                    local_target: None, ..
                } => return Ok(()),
                _ => return Err(()),
            };
            let param_count = match &first.shape {
                Shape::Ident { .. } => 0,
                Shape::Call {
                    local_target: Some((byte, _)),
                    ..
                }
                | Shape::Binary {
                    when_left: Some((byte, _)),
                } => self.refs.get(byte).map_or(0, |r| r.arity),
                _ => return Err(()),
            };
            self.def_clause_bytes.insert(byte);
            let doc = self.doc_for(self.current_def_start(call_start));
            self.defs.push(RawDef {
                start: call_start,
                end: self.last_end_or(call_start),
                name: sym,
                kind: SymKind::Fn,
                name_byte: byte,
                param_count,
                doc,
            });
            return Ok(());
        }
        if matches!(name, "alias" | "import" | "use" | "require") {
            let Some(first) = args.exprs.first() else {
                return Ok(());
            };
            if let Shape::Alias { name: path, .. } = &first.shape {
                self.imports.push(Import {
                    spec: path.clone().into(),
                    alias: (name == "alias").then(|| path.clone().into()),
                    names: Vec::new(),
                    line: self.line_at(call_start),
                    reexport: false,
                    type_only: false,
                });
            }
            return Ok(());
        }
        Ok(())
    }

    fn current_def_start(&self, call_start: usize) -> usize {
        // Find the sig index of the call start token.
        self.sig
            .binary_search_by_key(&(call_start as u32), |&ti| self.toks[ti].start)
            .unwrap_or(0)
    }

    fn last_end_or(&self, start: usize) -> usize {
        if self.pos > 0 {
            self.end_at(self.pos - 1).max(start)
        } else {
            start
        }
    }

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|d| (d.start, std::cmp::Reverse(d.end)));
        let mut merged: Vec<RawDef> = Vec::with_capacity(self.defs.len());
        for def in std::mem::take(&mut self.defs) {
            let can_merge = merged.last().is_some_and(|previous| {
                previous.name == def.name
                    && previous.kind == def.kind
                    && previous.param_count == def.param_count
                    && previous.end <= def.start
                    && self.text[previous.end..def.start]
                        .bytes()
                        .all(|b| b.is_ascii_whitespace())
            });
            if can_merge {
                if let Some(previous) = merged.last_mut() {
                    previous.end = def.end;
                }
                continue;
            }
            merged.push(def);
        }
        self.defs = merged;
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
        let _ = &mut self.imports;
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
            let raw = node_text.split(['{', '\n']).next().unwrap_or_default();
            let tidy = engine::tidy_brackets(&crate::domain::facts::normalize_space(raw));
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
                        && s.parent
                            .is_some_and(|p| symbols[p as usize].kind() == SymKind::Class))
            })
            .map(|s| s.name.as_ref())
            .collect();
        let mut def_name_bytes: HashSet<usize> = self.defs.iter().map(|d| d.name_byte).collect();
        def_name_bytes.extend(self.def_clause_bytes.iter().copied());
        let mut refs: Vec<Ref> = Vec::new();
        let entries: Vec<(usize, RawRef)> = std::mem::take(&mut self.refs).into_iter().collect();
        for (byte, raw) in entries {
            if def_name_bytes.contains(&byte) {
                continue;
            }
            if raw.kind == RefKind::Call && raw.attr_hop < 8 {
                continue;
            }
            if raw.qualifier.is_none()
                && (self.hooks.builtin)(&raw.name)
                && !local_functions.contains(raw.name.as_str())
            {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope: scope_of(byte),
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
        refs.retain(|r| {
            r.kind != RefKind::Value
                || seen_values.insert((
                    r.name.to_string(),
                    r.qualifier.as_deref().map(str::to_owned),
                    r.scope,
                ))
        });
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .filter(|e| !e.name.is_empty())
            .map(|e| EnvRead {
                name: e.name.clone(),
                scope: scope_of(e.position),
                line: self.line_at(e.position),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Top,
    End,
    Paren,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinKind {
    Other,
    When,
    Pipe,
}

fn token_is_el_continuation(slice: &str) -> bool {
    slice.starts_with('}')
        && !(slice.ends_with('"') || slice.ends_with('\'') || slice.ends_with("#{"))
}

fn token_is_plain_el_string(text: &str, token: &Token) -> bool {
    if token.kind != Tok::Str {
        return false;
    }
    let Some(slice) = text.get(token.start as usize..token.end as usize) else {
        return false;
    };
    let bytes = slice.as_bytes();
    bytes.len() >= 2
        && matches!(bytes[0], b'"' | b'\'')
        && bytes.last() == bytes.first()
        && !slice.ends_with("#{")
        && !slice.starts_with('}')
}

#[cfg(all(test, feature = "lang-elixir"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::first_difference;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Elixir, path, Some(source))
                .expect("Elixir pack");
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
            crate::extract::lang::lookup_for_source(FileType::Elixir, path, Some(source))
                .expect("Elixir pack");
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
        ("x.ex", ""),
        (
            "lib/plug/html.ex",
            "defmodule Plug.HTML do\n  @doc ~S\"\"\"\n  Escapes.\n  \"\"\"\n  def html_escape(data) when is_binary(data) do\n    IO.iodata_to_binary(to_iodata(data, 0, data, []))\n  end\n\n  defp to_iodata(data, skip, original, acc) do\n    to_iodata(data, skip + 1, original, acc)\n  end\nend\n",
        ),
        (
            "lib/plug/m.ex",
            "defmodule M do\n  alias Plug.Conn\n  import Plug.Conn\n  use GenServer\n  require Logger\n  def foo(a, b) do\n    Mod.fun(a)\n    var.field\n    var.call(a)\n    a |> bar\n    bar |> baz |> qux(1)\n    System.get_env(\"HOME\")\n    System.fetch_env!(\"X\")\n  end\n  def no_args, do: :ok\n  def impl, do: 1\nend\n",
        ),
        (
            "x.ex",
            "defmodule P do\n  @moduledoc \"docs\"\n  defprotocol P do\n    def run(x)\n  end\n  defimpl P, for: Plug.Conn do\n    def run(x), do: x\n  end\nend\n",
        ),
        (
            "x.ex",
            "defmodule K do\n  @doc \"Doc for f\"\n  def f(1, opts) do\n    g(opts)\n  end\nend\n",
        ),
        (
            "x.ex",
            "defmodule L do\n  def f(x) do\n    list = [1, x, :ok]\n    tuple = {:a, Mod.fun(x)}\n    map = %{\"key\" => x, \"k\" => Mod.fun(x)}\n    struct = %Mod{field: x}\n    <<x::binary, 1>>\n    (Mod.fun(x))\n  end\nend\n",
        ),
        ("x.ex", "def f(x) do\n  fn y -> y end\nend\n"),
        ("x.ex", "def f do\n  ~s(#{x})\nend\n"),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.ex", "defmodule X do\n"),
        ("x.ex", "x = 'unterminated\n"),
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

    const PLUG_ROOT: &str = ".cache/corpus-snapshots/8a2c2b72e3942d139328ad548fc276323ccff1e4aba3afde4c0a138918085507/source/source";

    fn corpus_elixir_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path
                    .extension()
                    .is_some_and(|ext| ext == "ex" || ext == "exs")
                {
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

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_elixir_files();
        if files.is_empty() {
            return Err(format!("no Elixir corpus files under {PLUG_ROOT}"));
        }
        let sample: Vec<&PathBuf> = files.iter().take(48).collect();
        let mut identical = 0usize;
        for path in &sample {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source)? {
                true => identical += 1,
                false => return Err(format!("skim bailed on corpus sample {display}")),
            }
        }
        if identical != sample.len() {
            return Err(format!("corpus sample {identical}/{}", sample.len()));
        }
        eprintln!("corpus sample identical={identical} bailed=0");
        Ok(())
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        let files = corpus_elixir_files();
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
        if bailed != 0 {
            return Err(format!(
                "corpus full bailed {bailed} files (identical {identical}/{}); run the diagnostic to list them",
                files.len()
            ));
        }
        eprintln!(
            "corpus full files={} identical={identical} bailed={bailed} diffs=0",
            files.len()
        );
        Ok(())
    }
}
