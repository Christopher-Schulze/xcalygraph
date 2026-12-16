//! Fast Bash extractor (TASK 243): token skim producing the same `Parsed` as the
//! tree-sitter engine path (`bash.scm` plus `lang::bash::post_parse`), or bailing
//! to the engine unchanged. Fact identity is the contract, as for every skim.
//! Documented bail classes: heredocs (`<<` bodies), `getopts` and `coproc`
//! commands, command substitutions inside `${...}`, backtick or quote regions the
//! lexer cannot close, and any construct the parser cannot mirror.

use std::collections::HashSet;

use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, Ref, RefKind, SymKind, Symbol,
};
use crate::extract::engine::{self, Hooks, ImportExpansion, Parsed};

/// Extracts Bash facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let (tokens, literals, bad) = lex(source);
    if bad {
        return None;
    }
    let mut skim = Skim {
        src: text,
        toks: tokens,
        pos: 0,
        defs: Vec::new(),
        refs: Vec::new(),
        imports: Vec::new(),
        pending_imports: Vec::new(),
        assigned: Vec::new(),
        traps: Vec::new(),
        depth: 0,
    };
    skim.program().ok()?;
    let traps = std::mem::take(&mut skim.traps);
    let mut parsed = skim.assemble(path, hooks);
    crate::extract::lang::bash::recover_functions(
        &String::from_utf8_lossy(source),
        &mut parsed.facts,
    );
    for (name, line) in traps {
        if !trap_name(&name) || (hooks.builtin)(&name) {
            continue;
        }
        let scope = trap_scope(&parsed.facts.symbols, line);
        parsed.facts.refs.push(Ref {
            kind: RefKind::Call,
            name: name.into(),
            qualifier: None,
            scope,
            line,
            arity: facts::NO_ARITY,
            byte: facts::NO_BYTE,
        });
    }
    if capture_sql {
        let literals: Vec<(usize, &str)> = literals
            .iter()
            .filter_map(|&(start, end)| text.get(start..end).map(|inner| (start, inner)))
            .collect();
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

/// Whether a trap action name has the engine's function-name shape.
fn trap_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | ':' | '.')
        })
}

/// The innermost function symbol whose line span covers `line` (the trap scope rule).
fn trap_scope(symbols: &[Symbol], line: u32) -> Option<u32> {
    symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| {
            symbol.kind() == SymKind::Fn && symbol.line <= line && line <= symbol.end_line
        })
        .min_by_key(|(_, symbol)| symbol.end_line.saturating_sub(symbol.line))
        .and_then(|(index, _)| u32::try_from(index).ok())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bk {
    Word,
    RawStr,
    AnsiStr,
    Var,
    Punct(u8),
    Newline,
    Comment,
}

#[derive(Clone, Copy)]
struct Bt {
    kind: Bk,
    start: u32,
    end: u32,
    line: u32,
    /// Variable-name byte range for `Bk::Var`, else unused.
    name_start: u32,
    name_end: u32,
}

enum Frame {
    Code { subst: bool, paren: u32 },
    DQuote { inner_start: usize },
    Backtick,
}

/// A pending heredoc body that starts at the next newline of its frame.
struct Heredoc {
    delim: Vec<u8>,
    quoted: bool,
    strip_tabs: bool,
    frame_depth: usize,
}

struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    toks: Vec<Bt>,
    literals: Vec<(usize, usize)>,
    bad: bool,
    frames: Vec<Frame>,
    heredocs: Vec<Heredoc>,
    arith_depth: u32,
    in_test: bool,
}

fn lex(src: &[u8]) -> (Vec<Bt>, Vec<(usize, usize)>, bool) {
    let mut lexer = Lexer {
        src,
        pos: 0,
        line: 1,
        toks: Vec::new(),
        literals: Vec::new(),
        bad: false,
        frames: vec![Frame::Code {
            subst: false,
            paren: 0,
        }],
        heredocs: Vec::new(),
        arith_depth: 0,
        in_test: false,
    };
    lexer.run();
    (lexer.toks, lexer.literals, lexer.bad)
}

impl<'a> Lexer<'a> {
    fn emit(&mut self, kind: Bk, start: usize, line: u32) {
        self.toks.push(Bt {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            name_start: 0,
            name_end: 0,
        });
    }

    /// Advances one byte, counting newlines.
    fn bump(&mut self) {
        if self.src.get(self.pos) == Some(&b'\n') {
            self.line += 1;
        }
        self.pos += 1;
    }

    fn at(&self, offset: usize) -> Option<u8> {
        self.src.get(self.pos + offset).copied()
    }

    fn boundary(&self) -> bool {
        self.pos == 0
            || matches!(
                self.src[self.pos - 1],
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>'
            )
    }

    fn run(&mut self) {
        while self.pos < self.src.len() {
            match self.frames.last() {
                Some(Frame::DQuote { .. }) => self.dquote_step(),
                Some(Frame::Backtick) => self.code_step(true),
                _ => self.code_step(false),
            }
            if self.bad {
                return;
            }
        }
        if self.frames.len() > 1 || !self.heredocs.is_empty() {
            self.bad = true;
        }
    }

    /// Registers a heredoc when the `<<` at `pos` opens one (peeked, not consumed):
    /// a dynamic delimiter containing `$` is a bail class.
    fn register_heredoc(&mut self) {
        let mut index = self.pos + 2;
        let strip_tabs = self.src.get(index) == Some(&b'-');
        if strip_tabs {
            index += 1;
        }
        while matches!(self.src.get(index), Some(b' ' | b'\t')) {
            index += 1;
        }
        let mut delim: Vec<u8> = Vec::new();
        let mut quoted = false;
        while let Some(&byte) = self.src.get(index) {
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' => {
                    break;
                }
                b'$' => {
                    self.bad = true;
                    return;
                }
                b'\'' => {
                    quoted = true;
                    index += 1;
                    while let Some(&inner) = self.src.get(index) {
                        if inner == b'\'' {
                            break;
                        }
                        delim.push(inner);
                        index += 1;
                    }
                    index += 1;
                }
                b'"' => {
                    quoted = true;
                    index += 1;
                    while let Some(&inner) = self.src.get(index) {
                        if inner == b'"' {
                            break;
                        }
                        if inner == b'\\' {
                            index += 1;
                        }
                        if let Some(&escaped) = self.src.get(index) {
                            delim.push(escaped);
                            index += 1;
                        }
                    }
                    index += 1;
                }
                b'\\' => {
                    quoted = true;
                    index += 1;
                    if let Some(&escaped) = self.src.get(index) {
                        delim.push(escaped);
                        index += 1;
                    }
                }
                _ => {
                    delim.push(byte);
                    index += 1;
                }
            }
        }
        if !delim.is_empty() {
            self.heredocs.push(Heredoc {
                delim,
                quoted,
                strip_tabs,
                frame_depth: self.frames.len(),
            });
        }
    }

    /// At a code newline: consumes the bodies of heredocs registered in this frame,
    /// then emits one synthetic separator newline for the parser.
    fn heredoc_newline(&mut self) {
        let depth = self.frames.len();
        if !self.heredocs.iter().any(|h| h.frame_depth == depth) {
            return;
        }
        let mut queue: Vec<Heredoc> = Vec::new();
        let mut rest: Vec<Heredoc> = Vec::new();
        for heredoc in std::mem::take(&mut self.heredocs) {
            if heredoc.frame_depth == depth {
                queue.push(heredoc);
            } else {
                rest.push(heredoc);
            }
        }
        self.heredocs = rest;
        for heredoc in &queue {
            self.heredoc_body(heredoc);
            if self.bad {
                return;
            }
        }
        self.toks.push(Bt {
            kind: Bk::Newline,
            start: self.pos as u32,
            end: self.pos as u32,
            line: self.line,
            name_start: 0,
            name_end: 0,
        });
    }

    /// Consumes one heredoc body: lines to the delimiter line. Unquoted bodies
    /// contribute variable reads; substitutions inside are a bail class.
    fn heredoc_body(&mut self, heredoc: &Heredoc) {
        loop {
            if self.pos >= self.src.len() {
                self.bad = true;
                return;
            }
            let line_start = self.pos;
            let mut line_end = line_start;
            while line_end < self.src.len() && self.src[line_end] != b'\n' {
                line_end += 1;
            }
            let mut cmp = line_start;
            if heredoc.strip_tabs {
                while cmp < line_end && self.src[cmp] == b'\t' {
                    cmp += 1;
                }
            }
            if self.src[cmp..line_end] == heredoc.delim[..] {
                while self.pos < line_end {
                    self.bump();
                }
                if self.pos < self.src.len() {
                    self.bump();
                }
                return;
            }
            if heredoc.quoted {
                while self.pos < line_end {
                    self.bump();
                }
            } else {
                self.heredoc_scan(line_end);
                if self.bad {
                    return;
                }
            }
            if self.pos < self.src.len() {
                self.bump();
            }
        }
    }

    /// Scans one unquoted heredoc body line for variable reads.
    fn heredoc_scan(&mut self, line_end: usize) {
        while self.pos < line_end {
            match self.src[self.pos] {
                b'\\' => {
                    self.bump();
                    if self.pos < line_end {
                        self.bump();
                    }
                }
                b'`' => {
                    self.bad = true;
                    return;
                }
                b'$' => {
                    if self.at(1) == Some(b'(') {
                        self.bad = true;
                        return;
                    }
                    if self.at(1) == Some(b'{') {
                        let at = self.pos;
                        let line = self.line;
                        self.braced(at, line);
                        continue;
                    }
                    if matches!(self.at(1), Some(b) if b.is_ascii_alphabetic() || b == b'_' || b.is_ascii_digit())
                    {
                        let at = self.pos;
                        let line = self.line;
                        self.bump();
                        let name_start = self.pos;
                        while matches!(self.at(0), Some(b) if b.is_ascii_alphanumeric() || b == b'_')
                        {
                            self.pos += 1;
                        }
                        self.emit_var(at, line, name_start, self.pos);
                    } else {
                        self.bump();
                    }
                }
                _ => self.bump(),
            }
        }
    }

    /// One step inside a double-quoted region: literal runs become Word tokens.
    fn dquote_step(&mut self) {
        let start = self.pos;
        let line = self.line;
        while self.pos < self.src.len() {
            match self.src[self.pos] {
                b'"' => {
                    if self.pos > start {
                        self.emit(Bk::Word, start, line);
                    }
                    let inner_start = match self.frames.last() {
                        Some(Frame::DQuote { inner_start }) => *inner_start,
                        _ => start,
                    };
                    let quote_at = self.pos;
                    self.bump();
                    self.toks.push(Bt {
                        kind: Bk::Punct(b'"'),
                        start: quote_at as u32,
                        end: self.pos as u32,
                        line: self.line,
                        name_start: 0,
                        name_end: 0,
                    });
                    // The closing quote token spans only the quote; fix the literal.
                    self.literals.push((inner_start, self.pos - 1));
                    self.frames.pop();
                    return;
                }
                b'`' => {
                    if self.pos > start {
                        self.emit(Bk::Word, start, line);
                    }
                    let at = self.pos;
                    self.bump();
                    self.emit(Bk::Punct(b'`'), at, line);
                    self.frames.push(Frame::Backtick);
                    return;
                }
                b'\\' => {
                    self.bump();
                    if self.pos < self.src.len() {
                        self.bump();
                    }
                }
                b'$' if self.dollar_trigger() => {
                    if self.pos > start {
                        self.emit(Bk::Word, start, line);
                    }
                    self.lex_dollar(true);
                    return;
                }
                _ => self.bump(),
            }
        }
        if self.pos > start {
            self.emit(Bk::Word, start, line);
        }
        self.bad = true;
    }

    /// Whether the `$` at `pos` opens an expansion, substitution, or locale string.
    fn dollar_trigger(&self) -> bool {
        match self.at(1) {
            Some(b'(' | b'{' | b'"') => true,
            Some(b) => {
                b.is_ascii_alphabetic()
                    || b == b'_'
                    || b.is_ascii_digit()
                    || matches!(b, b'@' | b'*' | b'#' | b'?' | b'-' | b'!' | b'$')
            }
            None => false,
        }
    }

    /// One step in code context (`backtick` inside a backtick region).
    fn code_step(&mut self, backtick: bool) {
        let byte = self.src[self.pos];
        let line = self.line;
        // Whitespace between tokens.
        if matches!(byte, b' ' | b'\t' | b'\r') {
            self.pos += 1;
            return;
        }
        if byte == b'\\' && self.at(1) == Some(b'\n') {
            self.bump();
            self.bump();
            return;
        }
        if byte == b'\n' {
            let at = self.pos;
            self.bump();
            self.emit(Bk::Newline, at, line);
            self.heredoc_newline();
            return;
        }
        if byte == b'#' && self.boundary() {
            let at = self.pos;
            while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                self.pos += 1;
            }
            self.emit(Bk::Comment, at, line);
            return;
        }
        if backtick && byte == b'`' {
            let at = self.pos;
            self.bump();
            self.emit(Bk::Punct(b'`'), at, line);
            self.frames.pop();
            return;
        }
        match byte {
            b'<' => {
                if self.at(1) == Some(b'<')
                    && self.at(2) != Some(b'<')
                    && self.arith_depth == 0
                    && !self.in_test
                {
                    self.register_heredoc();
                }
                let at = self.pos;
                self.bump();
                self.emit(Bk::Punct(b'<'), at, line);
            }
            b';' | b'|' | b'&' | b'>' => {
                let at = self.pos;
                self.bump();
                self.emit(Bk::Punct(byte), at, line);
            }
            b'(' => {
                let at = self.pos;
                if matches!(self.toks.last(), Some(t) if t.kind == Bk::Punct(b'(') && t.end as usize == at)
                {
                    self.arith_depth += 1;
                }
                self.bump();
                self.emit(Bk::Punct(b'('), at, line);
                if let Some(Frame::Code { subst: true, paren }) = self.frames.last_mut() {
                    *paren += 1;
                }
            }
            b')' => {
                let at = self.pos;
                if self.arith_depth > 0
                    && matches!(self.toks.last(), Some(t) if t.kind == Bk::Punct(b')') && t.end as usize == at)
                {
                    self.arith_depth -= 1;
                }
                let pop = matches!(
                    self.frames.last(),
                    Some(Frame::Code {
                        subst: true,
                        paren: 0
                    })
                );
                self.bump();
                self.emit(Bk::Punct(b')'), at, line);
                if pop {
                    self.frames.pop();
                } else if let Some(Frame::Code { subst: true, paren }) = self.frames.last_mut() {
                    *paren = paren.saturating_sub(1);
                }
            }
            b'"' => {
                let at = self.pos;
                self.bump();
                self.emit(Bk::Punct(b'"'), at, line);
                self.frames.push(Frame::DQuote {
                    inner_start: at + 1,
                });
            }
            b'\'' => self.raw_string(),
            b'`' => {
                let at = self.pos;
                self.bump();
                self.emit(Bk::Punct(b'`'), at, line);
                self.frames.push(Frame::Backtick);
            }
            b'$' if self.dollar_trigger() || self.at(1) == Some(b'\'') => self.lex_dollar(false),
            b'{' | b'}'
                if self.boundary()
                    && matches!(
                        self.at(1),
                        None | Some(
                            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b')' | b'>' | b'<'
                        )
                    ) =>
            {
                let at = self.pos;
                self.bump();
                self.emit(Bk::Punct(byte), at, line);
            }
            _ => self.word(),
        }
    }

    /// A single-quoted run at `pos` (no expansions inside).
    fn raw_string(&mut self) {
        let at = self.pos;
        let line = self.line;
        self.bump();
        loop {
            match self.src.get(self.pos) {
                None => {
                    self.bad = true;
                    return;
                }
                Some(b'\'') => {
                    self.bump();
                    self.emit(Bk::RawStr, at, line);
                    return;
                }
                Some(_) => self.bump(),
            }
        }
    }

    /// An ANSI-C quoted run starting at `$'` (no expansions inside).
    fn ansi_string(&mut self) {
        let at = self.pos;
        let line = self.line;
        self.bump();
        self.bump();
        loop {
            match self.src.get(self.pos) {
                None => {
                    self.bad = true;
                    return;
                }
                Some(b'\\') => {
                    self.bump();
                    if self.pos < self.src.len() {
                        self.bump();
                    }
                }
                Some(b'\'') => {
                    self.bump();
                    self.emit(Bk::AnsiStr, at, line);
                    return;
                }
                Some(_) => self.bump(),
            }
        }
    }

    /// A bare word at `pos`: everything up to whitespace, a metacharacter, a quote,
    /// a backtick, or an expansion.
    fn word(&mut self) {
        let at = self.pos;
        let line = self.line;
        while self.pos < self.src.len() {
            match self.src[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>'
                | b'"' | b'\'' | b'`' => break,
                b'$' if self.dollar_trigger() || self.at(1) == Some(b'\'') => break,
                b'\\' => {
                    self.bump();
                    if self.pos < self.src.len() {
                        self.bump();
                    }
                }
                _ => self.bump(),
            }
        }
        if self.pos == at {
            // A lone trigger byte the arms above declined (for example a bare `$`):
            // consume it as word text so the scan always progresses.
            self.bump();
        }
        self.emit(Bk::Word, at, line);
        match &self.src[at..self.pos] {
            b"[[" => self.in_test = true,
            b"]]" => self.in_test = false,
            _ => {}
        }
    }

    /// An expansion or substitution at `$` (`pos` is the dollar). In a double-quoted
    /// region, specials stay literal run text handled by the caller.
    fn lex_dollar(&mut self, in_dquote: bool) {
        let at = self.pos;
        let line = self.line;
        match self.at(1) {
            Some(b'(') => {
                self.bump();
                self.emit(Bk::Punct(b'$'), at, line);
                let open = self.pos;
                self.bump();
                self.emit(Bk::Punct(b'('), open, line);
                self.frames.push(Frame::Code {
                    subst: true,
                    paren: 0,
                });
            }
            Some(b'{') => self.braced(at, line),
            Some(b'"') if !in_dquote => {
                self.bump();
                self.bump();
                self.toks.push(Bt {
                    kind: Bk::Punct(b'"'),
                    start: at as u32,
                    end: self.pos as u32,
                    line,
                    name_start: 0,
                    name_end: 0,
                });
                self.frames.push(Frame::DQuote {
                    inner_start: at + 2,
                });
            }
            Some(b'\'') if !in_dquote => self.ansi_string(),
            Some(b) if b.is_ascii_alphabetic() || b == b'_' => {
                self.bump();
                let name_start = self.pos;
                while matches!(self.at(0), Some(b) if b.is_ascii_alphanumeric() || b == b'_') {
                    self.pos += 1;
                }
                self.emit_var(at, line, name_start, self.pos);
            }
            Some(b) if b.is_ascii_digit() => {
                self.bump();
                let name_start = self.pos;
                while matches!(self.at(0), Some(b) if b.is_ascii_alphanumeric() || b == b'_') {
                    self.pos += 1;
                }
                self.emit_var(at, line, name_start, self.pos);
            }
            _ => {
                // A special parameter or a lone dollar: literal text.
                self.bump();
                if in_dquote {
                    self.emit(Bk::Word, at, line);
                } else {
                    self.emit(Bk::Punct(b'$'), at, line);
                }
            }
        }
    }

    fn emit_var(&mut self, at: usize, line: u32, name_start: usize, name_end: usize) {
        self.toks.push(Bt {
            kind: Bk::Var,
            start: at as u32,
            end: self.pos as u32,
            line,
            name_start: name_start as u32,
            name_end: name_end as u32,
        });
    }

    /// A `${...}` expansion at `at`: balanced braces; the variable name is the first
    /// name inside (a leading `#` is the length form and carries no read).
    fn braced(&mut self, at: usize, line: u32) {
        self.bump();
        self.bump();
        let content_start = self.pos;
        let mut depth = 1u32;
        let mut inner: Vec<(usize, usize, usize)> = Vec::new();
        let mut inner_lines: Vec<u32> = Vec::new();
        while self.pos < self.src.len() && depth > 0 {
            match self.src[self.pos] {
                b'\\' => {
                    self.bump();
                    if self.pos < self.src.len() {
                        self.bump();
                    }
                }
                b'$' if self.at(1) == Some(b'(') => {
                    // A substitution inside braces is a documented bail class.
                    self.bad = true;
                    return;
                }
                b'$' if self.at(1) == Some(b'{') => {
                    // A nested expansion reads its own variable under the same rules.
                    let name_at = self.pos;
                    let name_line = self.line;
                    depth += 1;
                    self.bump();
                    self.bump();
                    if let Some((name_start, name_end)) =
                        braced_name(&self.src[self.pos..], self.pos)
                    {
                        inner.push((name_start, name_end, name_at));
                        inner_lines.push(name_line);
                    }
                }
                b'$' if matches!(self.at(1), Some(b) if b.is_ascii_alphabetic() || b == b'_' || b.is_ascii_digit()) =>
                {
                    let name_at = self.pos;
                    let name_line = self.line;
                    self.bump();
                    let name_start = self.pos;
                    while matches!(self.at(0), Some(b) if b.is_ascii_alphanumeric() || b == b'_') {
                        self.pos += 1;
                    }
                    inner.push((name_start, self.pos, name_at));
                    inner_lines.push(name_line);
                }
                b'}' => {
                    depth -= 1;
                    self.bump();
                }
                b'{' => {
                    depth += 1;
                    self.bump();
                }
                _ => self.bump(),
            }
        }
        if depth > 0 {
            self.bad = true;
            return;
        }
        let content = &self.src[content_start..self.pos.saturating_sub(1)];
        let name = braced_name(content, content_start);
        if let Some((name_start, name_end)) = name {
            self.emit_var(at, line, name_start, name_end);
        }
        for ((name_start, name_end, name_at), inner_line) in inner.into_iter().zip(inner_lines) {
            self.emit_var(name_at, inner_line, name_start, name_end);
        }
    }
}

/// The read variable of a `${...}` body: the first name (skipping a leading `!`),
/// or `None` for the length form `${#...}` and special parameters (`${@}` and kin).
fn braced_name(content: &[u8], base: usize) -> Option<(usize, usize)> {
    let mut index = 0;
    if matches!(content.first(), Some(b'#' | b'!')) {
        index = 1;
    }
    let start = index;
    match content.get(index) {
        Some(b) if b.is_ascii_alphabetic() || *b == b'_' => {
            while matches!(content.get(index), Some(b) if b.is_ascii_alphanumeric() || *b == b'_') {
                index += 1;
            }
        }
        Some(b) if b.is_ascii_digit() => {
            while matches!(content.get(index), Some(b) if b.is_ascii_alphanumeric() || *b == b'_') {
                index += 1;
            }
        }
        _ => return None,
    }
    // A subscripted read (`${arr[0]}`, `${arr[@]}`) carries no env capture.
    if content.get(index) == Some(&b'[') {
        return None;
    }
    Some((base + start, base + index))
}

struct RawDef {
    name: String,
    start: usize,
    end: usize,
    body_start: usize,
    doc: String,
}

struct RawRef {
    name: String,
    byte: usize,
    line: u32,
}

struct Skim<'a> {
    src: &'a str,
    toks: Vec<Bt>,
    pos: usize,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    imports: Vec<Import>,
    pending_imports: Vec<(String, u32)>,
    assigned: Vec<String>,
    /// Trap actions resolved to literal function names: (name, line of the action).
    traps: Vec<(String, u32)>,
    depth: usize,
}

type ParseResult<T> = Result<T, ()>;

impl<'a> Skim<'a> {
    fn text(&self, index: usize) -> &'a str {
        let token = &self.toks[index];
        self.src
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    /// Next significant token index at or after `index` (comments skipped, newlines kept).
    fn sig(&self, index: usize) -> usize {
        let mut at = index;
        while at < self.toks.len() && self.toks[at].kind == Bk::Comment {
            at += 1;
        }
        at
    }

    fn peek(&self) -> usize {
        self.sig(self.pos)
    }

    fn at_end(&self, index: usize) -> bool {
        index >= self.toks.len()
    }

    fn is_word(&self, index: usize, word: &str) -> bool {
        !self.at_end(index) && self.toks[index].kind == Bk::Word && self.text(index) == word
    }

    fn is_punct(&self, index: usize, byte: u8) -> bool {
        !self.at_end(index) && self.toks[index].kind == Bk::Punct(byte)
    }

    fn token_line(&self, index: usize) -> u32 {
        self.toks[index].line
    }

    fn token_end(&self, index: usize) -> usize {
        self.toks[index].end as usize
    }

    fn enter(&mut self) -> ParseResult<()> {
        self.depth += 1;
        if self.depth > 200 {
            return Err(());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Consumes command separators. In a case body, stops before a `;;`/`;&` terminator.
    fn separators(&mut self, case_body: bool) {
        loop {
            let index = self.peek();
            if self.at_end(index) {
                self.pos = index;
                return;
            }
            match self.toks[index].kind {
                Bk::Newline => self.pos = index + 1,
                Bk::Punct(b';') => {
                    if case_body {
                        let next = self.sig(index + 1);
                        if self.is_punct(next, b';') || self.is_punct(next, b'&') {
                            self.pos = index;
                            return;
                        }
                    }
                    self.pos = index + 1;
                }
                Bk::Punct(b'&') | Bk::Punct(b'|') => self.pos = index + 1,
                _ => {
                    self.pos = index;
                    return;
                }
            }
        }
    }

    fn skip_newlines(&mut self) {
        loop {
            let index = self.peek();
            if !self.at_end(index) && self.toks[index].kind == Bk::Newline {
                self.pos = index + 1;
            } else {
                self.pos = index;
                return;
            }
        }
    }

    fn program(&mut self) -> ParseResult<()> {
        self.list(&[], &[], false)?;
        self.separators(false);
        if self.peek() < self.toks.len() {
            return Err(());
        }
        Ok(())
    }

    /// A command list until a stop word or stop punct (left unconsumed) or the end.
    fn list(
        &mut self,
        stop_words: &[&str],
        stop_puncts: &[u8],
        case_body: bool,
    ) -> ParseResult<()> {
        loop {
            self.separators(case_body);
            let index = self.peek();
            if self.at_end(index) {
                self.pos = index;
                return Ok(());
            }
            if case_body && self.is_punct(index, b';') {
                return Ok(());
            }
            if self.toks[index].kind == Bk::Word && stop_words.contains(&self.text(index)) {
                self.pos = index;
                return Ok(());
            }
            if matches!(self.toks[index].kind, Bk::Punct(byte) if stop_puncts.contains(&byte)) {
                self.pos = index;
                return Ok(());
            }
            self.pos = index;
            self.command()?;
        }
    }

    fn expect_word(&mut self, word: &str) -> ParseResult<usize> {
        let index = self.peek();
        if self.is_word(index, word) {
            self.pos = index + 1;
            return Ok(index);
        }
        Err(())
    }

    fn expect_punct(&mut self, byte: u8) -> ParseResult<usize> {
        let index = self.peek();
        if self.is_punct(index, byte) {
            self.pos = index + 1;
            return Ok(index);
        }
        Err(())
    }

    /// One command at the cursor (a compound construct or a simple command).
    fn command(&mut self) -> ParseResult<()> {
        self.command_inner()
    }

    fn command_inner(&mut self) -> ParseResult<()> {
        let index = self.peek();
        if self.at_end(index) {
            return Err(());
        }
        self.pos = index;
        match self.toks[index].kind {
            Bk::Punct(b'{') => {
                self.pos = index + 1;
                self.enter()?;
                self.list(&[], b"}", false)?;
                self.expect_punct(b'}')?;
                self.leave();
                self.redirects()?;
                Ok(())
            }
            Bk::Punct(b'(') => {
                let next = self.sig(index + 1);
                if self.is_punct(next, b'(') && self.toks[next].start == self.toks[index].end {
                    self.pos = index;
                    self.arithmetic()?;
                } else {
                    self.pos = index + 1;
                    self.enter()?;
                    self.list(&[], b")", false)?;
                    self.expect_punct(b')')?;
                    self.leave();
                    self.redirects()?;
                }
                Ok(())
            }
            Bk::Punct(b'"' | b'$' | b'`' | b'<' | b'>') => self.simple_command(),
            Bk::Punct(_) | Bk::Newline => Err(()),
            Bk::Word => {
                let word = self.text(index);
                match word {
                    "if" => self.if_command(),
                    "while" | "until" => self.loop_command(),
                    "for" | "select" => self.for_command(),
                    "case" => self.case_command(),
                    "function" => self.function_def(index, true),
                    "[[" => {
                        self.pos = index + 1;
                        self.test_skip()?;
                        self.redirects()?;
                        Ok(())
                    }
                    "!" => {
                        self.pos = index + 1;
                        self.command()
                    }
                    "coproc" => Err(()),
                    "then" | "else" | "elif" | "fi" | "do" | "done" | "esac" | "}" => Err(()),
                    _ => {
                        if self.function_header(index) {
                            self.function_def(index, false)
                        } else {
                            self.simple_command()
                        }
                    }
                }
            }
            _ => self.simple_command(),
        }
    }

    fn if_command(&mut self) -> ParseResult<()> {
        self.pos = self.peek() + 1;
        self.enter()?;
        self.list(&["then"], &[], false)?;
        self.expect_word("then")?;
        self.list(&["elif", "else", "fi"], &[], false)?;
        loop {
            let index = self.peek();
            if self.is_word(index, "elif") {
                self.pos = index + 1;
                self.list(&["then"], &[], false)?;
                self.expect_word("then")?;
                self.list(&["elif", "else", "fi"], &[], false)?;
            } else if self.is_word(index, "else") {
                self.pos = index + 1;
                self.list(&["fi"], &[], false)?;
                break;
            } else {
                break;
            }
        }
        self.expect_word("fi")?;
        self.leave();
        self.redirects()?;
        Ok(())
    }

    fn loop_command(&mut self) -> ParseResult<()> {
        self.pos = self.peek() + 1;
        self.enter()?;
        self.list(&["do"], &[], false)?;
        self.expect_word("do")?;
        self.list(&["done"], &[], false)?;
        self.expect_word("done")?;
        self.leave();
        self.redirects()?;
        Ok(())
    }

    fn for_command(&mut self) -> ParseResult<()> {
        let keyword = self.peek();
        self.pos = keyword + 1;
        self.enter()?;
        let open = self.peek();
        let second = self.sig(open + 1);
        if self.is_punct(open, b'(')
            && self.is_punct(second, b'(')
            && self.toks[second].start == self.toks[open].end
        {
            // C-style loop: the init segment names the loop variable.
            self.pos = open;
            self.arithmetic_for()?;
        } else {
            let var = self.peek();
            if var >= self.toks.len() || self.toks[var].kind != Bk::Word {
                return Err(());
            }
            let name = self.text(var).to_owned();
            if !shell_variable(&name) {
                return Err(());
            }
            self.assigned.push(name);
            self.pos = var + 1;
            if self.is_word(self.peek(), "in") {
                self.pos = self.peek() + 1;
                // The word list runs to the first separator.
                loop {
                    let index = self.peek();
                    if self.at_end(index)
                        || self.toks[index].kind == Bk::Newline
                        || self.is_punct(index, b';')
                    {
                        break;
                    }
                    self.word_chain(false)?;
                }
            }
            self.separators(false);
            self.expect_word("do")?;
        }
        if self.is_punct(open, b'(') {
            // The `for ((...))` path consumed its header in arithmetic_for.
            self.separators(false);
            self.expect_word("do")?;
        }
        self.list(&["done"], &[], false)?;
        self.expect_word("done")?;
        self.leave();
        self.redirects()?;
        Ok(())
    }

    fn case_command(&mut self) -> ParseResult<()> {
        self.pos = self.peek() + 1;
        self.enter()?;
        // Subject words until `in` (newlines may intervene).
        loop {
            self.skip_newlines();
            let index = self.peek();
            if self.at_end(index) || self.toks[index].kind == Bk::Newline {
                return Err(());
            }
            if self.is_word(index, "in") {
                self.pos = index + 1;
                break;
            }
            if self.is_punct(index, b';') {
                return Err(());
            }
            self.word_chain(false)?;
        }
        loop {
            self.separators(false);
            let index = self.peek();
            if self.at_end(index) {
                return Err(());
            }
            if self.is_word(index, "esac") {
                self.pos = index + 1;
                break;
            }
            // Patterns until the `)` at depth zero. Segments of one alternative are
            // byte-adjacent; a gap inside an alternative, or a quoted segment holding
            // a space right after a `*`-ending word segment, is a grammar error
            // region in the engine (`--*' '*`), so the skim bails on both.
            let mut depth = 0u32;
            let mut prev_end: Option<usize> = None;
            let mut prev_word: Option<String> = None;
            loop {
                let at = self.peek();
                if self.at_end(at) {
                    return Err(());
                }
                let tok_start = self.toks[at].start as usize;
                if self.is_punct(at, b'|') && depth == 0 {
                    prev_end = None;
                    prev_word = None;
                    self.pos = at + 1;
                    continue;
                }
                if self.is_punct(at, b'(') {
                    depth += 1;
                    self.pos = at + 1;
                    prev_end = Some(self.token_end(at));
                    prev_word = None;
                    continue;
                }
                if self.is_punct(at, b')') {
                    if depth == 0 {
                        self.pos = at + 1;
                        break;
                    }
                    depth -= 1;
                    self.pos = at + 1;
                    prev_end = Some(self.token_end(at));
                    prev_word = None;
                    continue;
                }
                if let Some(prev) = prev_end
                    && tok_start != prev
                {
                    return Err(());
                }
                if self.toks[at].kind == Bk::Word {
                    prev_word = Some(self.text(at).to_owned());
                    prev_end = Some(self.token_end(at));
                    self.pos = at + 1;
                } else if matches!(self.toks[at].kind, Bk::RawStr | Bk::AnsiStr) {
                    let text = self.text(at);
                    let inner = if self.toks[at].kind == Bk::AnsiStr {
                        &text[2..text.len() - 1]
                    } else {
                        &text[1..text.len() - 1]
                    };
                    if inner.contains(' ')
                        && prev_word
                            .as_deref()
                            .is_some_and(|word| word.len() >= 2 && word.ends_with('*'))
                    {
                        return Err(());
                    }
                    prev_word = None;
                    prev_end = Some(self.token_end(at));
                    self.pos = at + 1;
                } else if self.is_punct(at, b'"') {
                    let mut close = at + 1;
                    while close < self.toks.len() && !self.is_punct(close, b'"') {
                        close += 1;
                    }
                    if close >= self.toks.len() {
                        return Err(());
                    }
                    let inner = &self.src[tok_start + 1..self.toks[close].start as usize];
                    if inner.contains(' ')
                        && prev_word
                            .as_deref()
                            .is_some_and(|word| word.len() >= 2 && word.ends_with('*'))
                    {
                        return Err(());
                    }
                    prev_word = None;
                    prev_end = Some(self.token_end(close));
                    self.pos = close + 1;
                } else if self.subst_ahead(at) {
                    self.subst()?;
                    prev_word = None;
                    prev_end = Some(self.token_end(self.pos - 1));
                } else if self.is_punct(at, b'`') {
                    self.backtick()?;
                    prev_word = None;
                    prev_end = Some(self.token_end(self.pos - 1));
                } else {
                    prev_word = None;
                    prev_end = Some(self.token_end(at));
                    self.pos = at + 1;
                }
            }
            self.list(&["esac"], &[], true)?;
            // Consume a `;;` / `;&` / `;;&` terminator when present.
            let at = self.peek();
            if self.is_punct(at, b';') {
                self.pos = at + 1;
                let mut extra = self.peek();
                if self.is_punct(extra, b';') {
                    self.pos = extra + 1;
                    extra = self.peek();
                }
                if self.is_punct(extra, b'&') {
                    self.pos = extra + 1;
                }
            }
        }
        self.leave();
        self.redirects()?;
        Ok(())
    }
}

impl<'a> Skim<'a> {
    /// Whether token `index` (a word) starts a `name()` function header with a body.
    fn function_header(&self, index: usize) -> bool {
        let open = self.sig(index + 1);
        if !self.is_punct(open, b'(') {
            return false;
        }
        let close = self.sig(open + 1);
        if !self.is_punct(close, b')') {
            return false;
        }
        let mut at = close + 1;
        loop {
            at = self.sig(at);
            if !self.at_end(at) && self.toks[at].kind == Bk::Newline {
                at += 1;
            } else {
                break;
            }
        }
        !self.at_end(at) && (self.is_punct(at, b'{') || self.is_punct(at, b'('))
    }

    fn function_def(&mut self, start_tok: usize, has_keyword: bool) -> ParseResult<()> {
        let name_tok = if has_keyword {
            self.sig(start_tok + 1)
        } else {
            start_tok
        };
        if name_tok >= self.toks.len() || self.toks[name_tok].kind != Bk::Word {
            return Err(());
        }
        let name = self.text(name_tok).to_owned();
        self.pos = name_tok + 1;
        let open = self.peek();
        if self.is_punct(open, b'(') {
            self.pos = open + 1;
            self.expect_punct(b')')?;
        } else if !has_keyword {
            return Err(());
        }
        self.skip_newlines();
        let body = self.peek();
        if self.at_end(body) {
            return Err(());
        }
        let body_start = self.toks[body].start as usize;
        self.enter()?;
        self.pos = body + 1;
        let close_byte = if self.is_punct(body, b'{') {
            self.list(&[], b"}", false)?;
            let close = self.expect_punct(b'}')?;
            self.token_end(close)
        } else if self.is_punct(body, b'(') {
            self.list(&[], b")", false)?;
            let close = self.expect_punct(b')')?;
            self.token_end(close)
        } else {
            return Err(());
        };
        self.leave();
        let end = match self.redirects()? {
            Some(last) => last,
            None => close_byte,
        };
        let doc = self.def_doc(start_tok);
        self.defs.push(RawDef {
            name,
            start: self.toks[start_tok].start as usize,
            end,
            body_start,
            doc,
        });
        Ok(())
    }

    /// A comment chain directly above token `start_tok` (the engine doc rule).
    fn def_doc(&self, start_tok: usize) -> String {
        let mut expected = self.token_line(start_tok);
        let mut lines: Vec<String> = Vec::new();
        let mut index = start_tok;
        while index > 0 {
            index -= 1;
            let token = &self.toks[index];
            match token.kind {
                Bk::Newline => continue,
                Bk::Comment => {
                    if token.line + 1 < expected {
                        break;
                    }
                    let text = self.text(index);
                    if !(token.start == 0 && text.starts_with("#!")) {
                        lines.push(super::strip_comment(text));
                    }
                    expected = token.line;
                }
                _ => break,
            }
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// Whether token `tok` starts its line (the previous significant token is a newline).
    /// If the first token after the run of newlines starting at `nl` is the
    /// word `\.`, return its index and `nl`. The grammar glues such a word
    /// onto the preceding command instead of starting a new one; a comment in
    /// between breaks the glue.
    fn dot_glue(&self, nl: usize) -> Option<(usize, usize)> {
        let mut index = nl + 1;
        while index < self.toks.len() && self.toks[index].kind == Bk::Newline {
            index += 1;
        }
        if index < self.toks.len() && self.toks[index].kind == Bk::Word && self.text(index) == "\\."
        {
            Some((index, nl))
        } else {
            None
        }
    }

    /// Whether token `index` opens a `$(` substitution (adjacent puncts).
    fn subst_ahead(&self, index: usize) -> bool {
        if !self.is_punct(index, b'$') {
            return false;
        }
        let open = self.sig(index + 1);
        self.is_punct(open, b'(') && self.toks[open].start == self.toks[index].end
    }

    /// A `$(...)` command substitution at the cursor (or a `$((...))` arithmetic
    /// expansion when the second paren is adjacent).
    fn subst(&mut self) -> ParseResult<()> {
        let dollar = self.peek();
        self.pos = dollar + 1;
        let open = self.expect_punct(b'(')?;
        let second = self.peek();
        if self.is_punct(second, b'(') && self.toks[second].start == self.toks[open].end {
            self.pos = second + 1;
            return self.arithmetic_tail();
        }
        self.enter()?;
        self.list(&[], b")", false)?;
        self.expect_punct(b')')?;
        self.leave();
        Ok(())
    }

    /// A backtick substitution at the cursor.
    fn backtick(&mut self) -> ParseResult<()> {
        let open = self.peek();
        self.pos = open + 1;
        self.enter()?;
        self.list(&[], b"`", false)?;
        self.expect_punct(b'`')?;
        self.leave();
        Ok(())
    }

    /// A double-quoted string at the cursor (the opening-quote punct is current).
    fn string_consume(&mut self) -> ParseResult<()> {
        let open = self.peek();
        self.pos = open + 1;
        loop {
            let index = self.peek();
            if self.at_end(index) {
                return Err(());
            }
            if self.is_punct(index, b'"') {
                self.pos = index + 1;
                return Ok(());
            }
            if self.subst_ahead(index) {
                self.subst()?;
            } else if self.is_punct(index, b'`') {
                self.backtick()?;
            } else {
                self.pos = index + 1;
            }
        }
    }

    /// Skips a `((...))` arithmetic command at the cursor (its first `(` is current).
    fn arithmetic(&mut self) -> ParseResult<()> {
        self.pos = self.peek() + 1;
        self.expect_punct(b'(')?;
        self.arithmetic_tail()
    }

    /// The `for ((init; cond; step))` header at the cursor (its first `(` is current):
    /// records the init segment's variable, then skips to the closing `))`.
    fn arithmetic_for(&mut self) -> ParseResult<()> {
        self.pos = self.peek() + 1;
        self.expect_punct(b'(')?;
        let mut first = true;
        loop {
            let index = self.peek();
            if self.at_end(index) {
                return Err(());
            }
            if self.is_punct(index, b';') {
                break;
            }
            if first && self.toks[index].kind == Bk::Word {
                if let Some(name) = assignment_name(self.text(index)) {
                    self.assigned.push(name.to_owned());
                } else if let Some(name) = leading_name(self.text(index)) {
                    self.assigned.push(name.to_owned());
                }
                first = false;
            }
            if self.subst_ahead(index) {
                self.subst()?;
            } else {
                self.pos = index + 1;
            }
        }
        self.arithmetic_tail()
    }

    /// Skips the rest of an arithmetic region after `((`, through the closing `))`.
    fn arithmetic_tail(&mut self) -> ParseResult<()> {
        self.enter()?;
        let mut depth = 1u32;
        loop {
            let index = self.peek();
            if self.at_end(index) {
                return Err(());
            }
            if self.is_punct(index, b'(') {
                depth += 1;
                self.pos = index + 1;
            } else if self.is_punct(index, b')') {
                if depth == 1 {
                    let close = self.sig(index + 1);
                    if self.is_punct(close, b')') && self.toks[close].start == self.toks[index].end
                    {
                        self.pos = close + 1;
                        self.leave();
                        return Ok(());
                    }
                    return Err(());
                }
                depth -= 1;
                self.pos = index + 1;
            } else if self.subst_ahead(index) {
                self.subst()?;
            } else if self.is_punct(index, b'`') {
                self.backtick()?;
            } else {
                self.pos = index + 1;
            }
        }
    }

    /// Skips a `[[ ... ]]` test body (the `[[` word is already consumed).
    fn test_skip(&mut self) -> ParseResult<()> {
        loop {
            let index = self.peek();
            if self.at_end(index) {
                return Err(());
            }
            if self.is_word(index, "]]") {
                self.pos = index + 1;
                return Ok(());
            }
            if self.subst_ahead(index) {
                self.subst()?;
            } else if self.is_punct(index, b'`') {
                self.backtick()?;
            } else {
                self.pos = index + 1;
            }
        }
    }

    /// Whether a redirect `<file`/`>file` or a digit-fd redirect starts at `index`.
    fn redirect_start(&self, index: usize) -> bool {
        if self.at_end(index) {
            return false;
        }
        if matches!(self.toks[index].kind, Bk::Punct(b'<') | Bk::Punct(b'>')) {
            return true;
        }
        if self.toks[index].kind == Bk::Word
            && self.text(index).bytes().all(|b| b.is_ascii_digit())
            && !self.text(index).is_empty()
        {
            let next = self.sig(index + 1);
            return (self.is_punct(next, b'<') || self.is_punct(next, b'>'))
                && self.toks[next].start == self.toks[index].end;
        }
        false
    }

    /// Consumes trailing redirects; returns the last target end byte when any were taken.
    fn redirects(&mut self) -> ParseResult<Option<usize>> {
        let mut last = None;
        loop {
            let index = self.peek();
            if self.redirect_start(index) {
                last = Some(self.consume_redirect()?);
            } else {
                break;
            }
        }
        Ok(last)
    }

    /// One redirect at the cursor: optional fd, operator puncts, one target word
    /// chain. Heredocs (`<<`, `<<-`) bail.
    fn consume_redirect(&mut self) -> ParseResult<usize> {
        let mut index = self.peek();
        if !self.at_end(index)
            && self.toks[index].kind == Bk::Word
            && self.text(index).bytes().all(|b| b.is_ascii_digit())
        {
            self.pos = index + 1;
            index = self.peek();
        }
        // Process substitution target (`cmd <(other)`): the operator is `<` or `>`
        // directly before `(`.
        if (self.is_punct(index, b'<') || self.is_punct(index, b'>'))
            && self.is_punct(self.sig(index + 1), b'(')
            && self.toks[self.sig(index + 1)].start == self.toks[index].end
        {
            let open = self.sig(index + 1);
            self.pos = open + 1;
            self.enter()?;
            self.list(&[], b")", false)?;
            self.expect_punct(b')')?;
            self.leave();
            return Ok(self.token_end(self.pos - 1));
        }
        let mut ops: Vec<u8> = Vec::new();
        loop {
            let at = self.peek();
            // A process substitution as the target (`< <(cmd)`) is not more operators.
            if !ops.is_empty()
                && (self.is_punct(at, b'<') || self.is_punct(at, b'>'))
                && self.is_punct(self.sig(at + 1), b'(')
                && self.toks[self.sig(at + 1)].start == self.toks[at].end
            {
                break;
            }
            if matches!(self.toks.get(at).map(|t| t.kind), Some(Bk::Punct(b)) if matches!(b, b'<' | b'>' | b'&'))
            {
                if let Bk::Punct(byte) = self.toks[at].kind {
                    ops.push(byte);
                }
                self.pos = at + 1;
            } else {
                break;
            }
        }
        if ops.is_empty() {
            return Err(());
        }
        if ops.len() >= 2 && ops[0] == b'<' && ops[1] == b'<' && ops.get(2) != Some(&b'<') {
            // Heredoc: an adjacent `-` is the strip-tabs operator, then the delimiter.
            let dash = self.peek();
            if self.toks.get(dash).map(|t| t.kind) == Some(Bk::Word)
                && self.text(dash) == "-"
                && self.toks[dash].start == self.toks[dash - 1].end
            {
                self.pos = dash + 1;
            }
        }
        let target = self.peek();
        if (self.is_punct(target, b'<') || self.is_punct(target, b'>'))
            && self.is_punct(self.sig(target + 1), b'(')
            && self.toks[self.sig(target + 1)].start == self.toks[target].end
        {
            let open = self.sig(target + 1);
            self.pos = open + 1;
            self.enter()?;
            self.list(&[], b")", false)?;
            self.expect_punct(b')')?;
            self.leave();
            return Ok(self.token_end(self.pos - 1));
        }
        if self.at_end(target)
            || self.toks[target].kind == Bk::Newline
            || matches!(
                self.toks[target].kind,
                Bk::Punct(b';' | b'|' | b'&' | b')' | b'(')
            )
        {
            return Err(());
        }
        let (_, end_tok) = self.word_chain(false)?;
        Ok(self.token_end(end_tok - 1))
    }

    /// One argument group at the cursor: adjacent word-ish tokens (words, quoted
    /// strings, expansions, substitutions). Returns the group's token range.
    fn word_chain(&mut self, allow_array: bool) -> ParseResult<(usize, usize)> {
        let first = self.peek();
        self.pos = first;
        self.chain_token(allow_array)?;
        loop {
            let next = self.pos;
            if next >= self.toks.len() {
                break;
            }
            let token = &self.toks[next];
            let prev_end = self.toks[self.pos - 1].end;
            if token.start != prev_end {
                break;
            }
            match token.kind {
                Bk::Word | Bk::RawStr | Bk::AnsiStr | Bk::Var | Bk::Punct(b'"') => {
                    self.chain_token(false)?;
                }
                Bk::Punct(b'$') if self.subst_ahead(next) => self.subst()?,
                Bk::Punct(b'`') => self.backtick()?,
                _ => break,
            }
        }
        Ok((first, self.pos))
    }

    /// Consumes one chain token at the cursor.
    fn chain_token(&mut self, allow_array: bool) -> ParseResult<()> {
        let index = self.peek();
        if self.at_end(index) {
            return Err(());
        }
        match self.toks[index].kind {
            Bk::Word | Bk::RawStr | Bk::AnsiStr | Bk::Var => {
                self.pos = index + 1;
                Ok(())
            }
            Bk::Punct(b'"') => self.string_consume(),
            Bk::Punct(b'$') if self.subst_ahead(index) => self.subst(),
            Bk::Punct(b'`') => self.backtick(),
            Bk::Punct(b'(') if allow_array => {
                self.pos = index + 1;
                self.enter()?;
                self.array_body()?;
                self.leave();
                Ok(())
            }
            _ => Err(()),
        }
    }

    /// The inside of an array assignment after `(`: elements to the matching `)`.
    fn array_body(&mut self) -> ParseResult<()> {
        loop {
            let index = self.peek();
            if self.at_end(index) {
                return Err(());
            }
            if self.is_punct(index, b')') {
                self.pos = index + 1;
                return Ok(());
            }
            if self.subst_ahead(index) {
                self.subst()?;
            } else if self.is_punct(index, b'`') {
                self.backtick()?;
            } else if self.is_punct(index, b'(') {
                return Err(());
            } else {
                self.pos = index + 1;
            }
        }
    }

    /// Consumes the value after an assignment word at `eq_tok` (adjacent chains,
    /// an array literal right after `=`/`+=`).
    fn assignment_value(&mut self, eq_tok: usize) -> ParseResult<()> {
        self.pos = eq_tok + 1;
        let next = self.pos;
        if next < self.toks.len()
            && self.toks[next].kind == Bk::Punct(b'(')
            && self.toks[next].start == self.toks[eq_tok].end
        {
            self.pos = next + 1;
            self.enter()?;
            self.array_body()?;
            self.leave();
            return Ok(());
        }
        // Adjacent continuation tokens belong to the value.
        loop {
            let at = self.pos;
            if at >= self.toks.len() {
                return Ok(());
            }
            let token = &self.toks[at];
            if token.start != self.toks[at - 1].end {
                return Ok(());
            }
            match token.kind {
                Bk::Word | Bk::RawStr | Bk::AnsiStr | Bk::Var | Bk::Punct(b'"') => {
                    self.chain_token(false)?;
                }
                Bk::Punct(b'$') if self.subst_ahead(at) => self.subst()?,
                Bk::Punct(b'`') => self.backtick()?,
                _ => return Ok(()),
            }
        }
    }

    /// A simple command: assignment prefixes, an optional name word, arguments and
    /// redirects to the next separator.
    fn simple_command(&mut self) -> ParseResult<()> {
        let mut cmd_name: Option<(String, usize, u32)> = None;
        // Assignment prefixes (the command may consist of assignments alone).
        'assign: loop {
            let index = self.peek();
            if self.at_end(index) || self.toks[index].kind != Bk::Word {
                break;
            }
            let Some(name) = assignment_name(self.text(index)) else {
                break;
            };
            let owned = name.to_owned();
            self.assigned.push(owned);
            self.assignment_value(index)?;
            let next = self.peek();
            if self.at_end(next)
                || self.toks[next].kind == Bk::Newline
                || matches!(
                    self.toks[next].kind,
                    Bk::Punct(b';' | b'&' | b'|' | b')' | b'}')
                )
            {
                // After an assignment-only command a `\.` word opening the
                // next line becomes this command's name, newline included.
                if self.toks[next].kind == Bk::Newline
                    && let Some((dot, nl)) = self.dot_glue(next)
                {
                    cmd_name = Some((
                        self.src[self.toks[nl].start as usize..self.toks[dot].end as usize]
                            .to_owned(),
                        nl,
                        self.token_line(nl),
                    ));
                    self.pos = dot + 1;
                    break 'assign;
                }
                self.redirects()?;
                return Ok(());
            }
            if self.redirect_start(next) {
                self.consume_redirect()?;
                return Ok(());
            }
        }
        let mut trap_pending = false;
        if cmd_name.is_none() {
            // Redirects may precede the name.
            while self.redirect_start(self.peek()) {
                self.consume_redirect()?;
            }
            let name_tok = self.peek();
            if self.at_end(name_tok) {
                return Err(());
            }
            match self.toks[name_tok].kind {
                Bk::Word => {
                    let word = self.text(name_tok);
                    if word == "getopts" || word == "coproc" {
                        return Err(());
                    }
                    if matches!(
                        word,
                        "then" | "else" | "elif" | "fi" | "do" | "done" | "esac"
                    ) {
                        return Err(());
                    }
                    cmd_name = Some((word.to_owned(), name_tok, self.token_line(name_tok)));
                    trap_pending = word == "trap";
                    self.pos = name_tok + 1;
                    if DECLARATION_COMMANDS.contains(&word) {
                        return self.declaration_args();
                    }
                }
                Bk::Punct(b'"') => {
                    self.string_consume()?;
                }
                Bk::Var | Bk::RawStr | Bk::AnsiStr => {
                    self.pos = name_tok + 1;
                }
                Bk::Punct(b'$') if self.subst_ahead(name_tok) => {
                    self.subst()?;
                }
                Bk::Punct(b'$') => {
                    self.pos = name_tok + 1;
                }
                Bk::Punct(b'`') => {
                    self.backtick()?;
                }
                _ => return Err(()),
            }
        }
        let mut last_candidate: Option<(usize, usize)> = None;
        let mut first_group: Option<(usize, usize)> = None;
        loop {
            let index = self.peek();
            if self.at_end(index) {
                break;
            }
            match self.toks[index].kind {
                Bk::Comment => {
                    self.pos = index + 1;
                }
                Bk::Newline => {
                    // A `\.` word opening the next line glues onto this named
                    // command as a plain argument in the grammar.
                    if cmd_name.is_some()
                        && let Some((dot, _)) = self.dot_glue(index)
                    {
                        self.pos = dot + 1;
                        continue;
                    }
                    break;
                }
                Bk::Punct(b';' | b'&' | b'|') => break,
                Bk::Punct(b')' | b'}' | b'`') => break,
                Bk::Punct(b'<') | Bk::Punct(b'>') => {
                    self.consume_redirect()?;
                }
                Bk::Punct(b'$') if self.subst_ahead(index) => {
                    let start_tok = index;
                    self.subst()?;
                    if first_group.is_none() {
                        first_group = Some((start_tok, self.pos));
                    }
                }
                Bk::Punct(b'(') | Bk::Punct(b'{') => return Err(()),
                Bk::Word | Bk::RawStr | Bk::AnsiStr | Bk::Var | Bk::Punct(b'"') => {
                    if self.redirect_start(index) {
                        self.consume_redirect()?;
                        continue;
                    }
                    let (g0, g1) = self.word_chain(false)?;
                    if first_group.is_none() {
                        first_group = Some((g0, g1));
                    }
                    if group_candidate(self, g0, g1) {
                        last_candidate =
                            Some((self.toks[g0].start as usize, self.toks[g1 - 1].end as usize));
                    }
                }
                Bk::Punct(_) => {
                    self.pos = index + 1;
                }
            }
        }
        if let Some((word, tok, line)) = &cmd_name {
            self.refs.push(RawRef {
                name: word.clone(),
                byte: self.toks[*tok].start as usize,
                line: *line,
            });
        }
        if let Some((word, _, line)) = &cmd_name
            && matches!(word.as_str(), "source" | "." | "\\.")
            && let Some((start, end)) = last_candidate
        {
            let text = &self.src[start..end];
            self.pending_imports.push((text.to_owned(), *line));
        }
        if trap_pending
            && let Some((g0, _)) = first_group
            && let Some(action) = self.literal_action(g0)
        {
            self.traps.push((action, self.token_line(g0)));
        }
        Ok(())
    }

    /// Arguments of a declaration command (`local`, `export`, `mapfile`, ...):
    /// option words are skipped, every name word or assignment names a variable.
    fn declaration_args(&mut self) -> ParseResult<()> {
        loop {
            let index = self.peek();
            if self.at_end(index) {
                return Ok(());
            }
            match self.toks[index].kind {
                Bk::Comment => {
                    self.pos = index + 1;
                }
                Bk::Newline => return Ok(()),
                Bk::Punct(b';' | b'&' | b'|' | b')' | b'}' | b'`') => return Ok(()),
                Bk::Punct(b'<') | Bk::Punct(b'>') => {
                    self.consume_redirect()?;
                }
                Bk::Punct(b'$') if self.subst_ahead(index) => {
                    self.subst()?;
                }
                Bk::Word => {
                    if self.redirect_start(index) {
                        self.consume_redirect()?;
                        continue;
                    }
                    let word = self.text(index);
                    if let Some(name) = assignment_name(word) {
                        let owned = name.to_owned();
                        self.assigned.push(owned);
                        self.assignment_value(index)?;
                    } else if word.starts_with('-') || word.starts_with('+') {
                        self.pos = index + 1;
                    } else {
                        if shell_variable(word) {
                            self.assigned.push(word.to_owned());
                        }
                        self.pos = index + 1;
                        // A following adjacent value chain (`x="v"` already handled
                        // as an assignment word; a bare name may still carry one).
                        let next = self.pos;
                        if next < self.toks.len()
                            && self.toks[next].start == self.toks[index].end
                            && matches!(
                                self.toks[next].kind,
                                Bk::Word | Bk::RawStr | Bk::AnsiStr | Bk::Var | Bk::Punct(b'"')
                            )
                        {
                            self.word_chain(false)?;
                        }
                    }
                }
                Bk::RawStr | Bk::AnsiStr | Bk::Var | Bk::Punct(b'"') => {
                    self.word_chain(false)?;
                }
                Bk::Punct(_) => {
                    self.pos = index + 1;
                }
            }
        }
    }

    /// The literal trap action of the argument group starting at token `g0`, under
    /// the engine's `literal_value` rules for words and quoted strings.
    fn literal_action(&self, g0: usize) -> Option<String> {
        match self.toks[g0].kind {
            Bk::Word => {
                let text = self.text(g0);
                if text
                    .bytes()
                    .any(|b| matches!(b, b'$' | b'`' | b'\\' | b'"' | b'\''))
                {
                    None
                } else {
                    Some(text.to_owned())
                }
            }
            Bk::RawStr => {
                let text = self.text(g0);
                text.strip_prefix('\'')
                    .and_then(|rest| rest.strip_suffix('\''))
                    .filter(|inner| !inner.contains('\''))
                    .map(ToOwned::to_owned)
            }
            Bk::Punct(b'"') => {
                let start = self.toks[g0].start as usize;
                // Find this string's closing quote token.
                let mut index = g0 + 1;
                while index < self.toks.len() && !self.is_punct(index, b'"') {
                    index += 1;
                }
                if index >= self.toks.len() {
                    return None;
                }
                let end = self.toks[index].end as usize;
                let slice = self.src.get(start..end)?;
                let inner = slice.strip_prefix('"')?.strip_suffix('"')?;
                if inner.bytes().any(|b| matches!(b, b'$' | b'`' | b'\\')) {
                    None
                } else {
                    Some(inner.to_owned())
                }
            }
            _ => None,
        }
    }

    /// File doc: the leading comment block (a shebang line never contributes).
    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in &self.toks {
            match token.kind {
                Bk::Newline => continue,
                Bk::Comment => {
                    let text = &self.src[token.start as usize..token.end as usize];
                    if !text.starts_with("#!") {
                        lines.push(super::strip_comment(text));
                    }
                }
                _ => break,
            }
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    fn assemble(mut self, _path: &str, hooks: &Hooks) -> Parsed {
        let src = self.src;
        let hooks_expand = &hooks.expand_import;
        for (text, line) in std::mem::take(&mut self.pending_imports) {
            match hooks_expand {
                ImportExpansion::Text(expand) => {
                    self.imports.extend(expand(&text, line, false));
                }
                #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
                ImportExpansion::Tree(_) => {}
            }
        }
        let mut defs = std::mem::take(&mut self.defs);
        defs.sort_by(|a, b| {
            (a.start, std::cmp::Reverse(a.end)).cmp(&(b.start, std::cmp::Reverse(b.end)))
        });
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let mut line_starts: Vec<usize> = vec![0];
        for (index, byte) in src.as_bytes().iter().enumerate() {
            if *byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        let line_at = |byte: usize| -> u32 {
            line_starts.partition_point(|&start| start <= byte.min(src.len())) as u32
        };
        let scope_of = |position: usize| -> Option<usize> {
            let mut best: Option<usize> = None;
            for (index, &(start, end)) in ranges
                [..ranges.partition_point(|&(start, _)| start <= position)]
                .iter()
                .enumerate()
            {
                if start <= position && position < end {
                    let better = match best {
                        None => true,
                        Some(current) => {
                            let (cs, ce) = ranges[current];
                            (end - start) < (ce - cs)
                                || ((end - start) == (ce - cs) && index > current)
                        }
                    };
                    if better {
                        best = Some(index);
                    }
                }
            }
            best
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if ranges[top].0 <= def.start && def.end <= ranges[top].1 && top != index {
                    break;
                }
                stack.pop();
            }
            let parent = stack.last().copied();
            stack.push(index);
            let raw = &src[def.start..def.body_start.min(src.len())];
            let header = engine::tidy_brackets(&facts::normalize_space(raw));
            let header = header
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .to_owned();
            let signature = facts::clip(&engine::compact_parameters(&header, &def.name, 160), 160);
            symbols.push(Symbol {
                kind: Some(SymKind::Fn),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: "".into(),
                line: line_at(def.start),
                end_line: line_at(
                    if def.end > def.start && src.as_bytes().get(def.end - 1) == Some(&b'\n') {
                        def.end
                    } else {
                        def.end.saturating_sub(1).max(def.start)
                    },
                ),
                signature: signature.into(),
                doc: def.doc.clone().into(),
                terms: String::new().into(),
                exported: true,
                flags: 0,
            });
        }
        let local_functions: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind() == SymKind::Fn)
            .map(|symbol| &*symbol.name)
            .collect();
        let mut refs: Vec<Ref> = Vec::new();
        for raw in &self.refs {
            if (hooks.builtin)(&raw.name) && !local_functions.contains(raw.name.as_str()) {
                continue;
            }
            refs.push(Ref {
                kind: RefKind::Call,
                name: raw.name.clone().into(),
                qualifier: None,
                scope: scope_of(raw.byte).and_then(|s| u32::try_from(s).ok()),
                line: raw.line,
                arity: facts::NO_ARITY,
                byte: u32::try_from(raw.byte).unwrap_or(facts::NO_BYTE),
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
        let assigned: HashSet<&str> = self.assigned.iter().map(String::as_str).collect();
        let mut envs: Vec<EnvRead> = Vec::new();
        for token in &self.toks {
            if token.kind != Bk::Var {
                continue;
            }
            let name = &src[token.name_start as usize..token.name_end as usize];
            if name.is_empty() || assigned.contains(name) {
                continue;
            }
            envs.push(EnvRead {
                name: name.into(),
                scope: scope_of(token.start as usize).and_then(|s| u32::try_from(s).ok()),
                line: token.line,
                access: EnvAccess::Read,
            });
        }
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let doc = self.file_doc();
        Parsed {
            facts: Facts {
                doc,
                coverage: Coverage::Complete,
                symbols,
                imports,
                refs,
                envs,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

/// Declaration-command names whose name arguments are variable assignments.
const DECLARATION_COMMANDS: &[&str] = &["declare", "export", "local", "readonly", "typeset"];

/// Whether `text` is a plain shell variable name.
fn shell_variable(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The variable name of an assignment word (`name=...` / `name+=...`), if any.
fn assignment_name(text: &str) -> Option<&str> {
    let eq = text.find('=')?;
    let name = text[..eq].strip_suffix('+').unwrap_or(&text[..eq]);
    if shell_variable(name) {
        Some(name)
    } else {
        None
    }
}

/// The leading name of an arithmetic word (`i++`, `i` before an operator).
fn leading_name(text: &str) -> Option<&str> {
    let end = text
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .unwrap_or(text.len());
    let name = &text[..end];
    if shell_variable(name) {
        Some(name)
    } else {
        None
    }
}

/// Whether an argument group is a word/string/raw-string node for the import rule:
/// everything except a lone expansion, an ANSI-C string, or a substitution.
fn group_candidate(skim: &Skim<'_>, g0: usize, g1: usize) -> bool {
    if g1 <= g0 || g1 > skim.toks.len() {
        return false;
    }
    if g1 == g0 + 1 {
        return matches!(skim.toks[g0].kind, Bk::Word | Bk::RawStr);
    }
    !skim.subst_ahead(g0) && !skim.is_punct(g0, b'`')
}

#[cfg(test)]
mod tests {
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};

    fn engine_parsed_bash(path: &str, source: &[u8]) -> Result<Parsed, String> {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Bash, path, Some(source))
                .ok_or_else(|| "Bash pack".to_owned())?;
        let post: engine::PostParse = crate::extract::lang::bash::post_parse;
        Ok(engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            Some(post),
        ))
    }

    const BASH_MATCH_FIXTURES: &[&str] = &[
        "f() { g; }\n",
        "function f { g; }\n",
        "function f() { g; }\n",
        "# Doc line.\n# Second.\nf() { g; }\n",
        "f() {\n  g() { h; }\n  g;\n}\n",
        "f() ( g; )\n",
        "my.func-1() { x; }\n",
        "echo hi; ls\n",
        "echo hi; mycmd arg\n",
        "mycmd a b\nothercmd\n",
        "FOO=bar mycmd x\n",
        "x=1\ny+=2\nz=\n",
        "local x=1\nexport y\ndeclare -r z=3\nreadonly w\n",
        "for i in a b; do run $i; done\n",
        "source foo.sh\n. bar.sh\nsource \"baz.sh\"\nsource 'qux.sh'\n",
        "source $file.sh\nsource\n",
        "source foo.sh arg1\n",
        "echo $HOME ${USER} $1 $@ $? $$ $0 $# $- $! $*\n",
        "echo ${arr[@]} ${#arr} ${x:-def} ${!pre*}\n",
        "x=1\necho $x $y\n",
        "echo \"$HOME\" '$HOME' pre${A}post\n",
        "out=$(mycmd a); echo `othercmd`\n",
        "mycmd | othercmd && third; fourth &\n",
        "if mycmd; then runner; elif other; then third; else fourth; fi\n",
        "while mycmd; do runner; done\nwhile read -r line; do echo \"$line\"; done < file\n",
        "case $x in a) run1;; b|c) run2;; *) run3;; esac\n",
        "[[ -n $x ]] && mycmd\n[[ $a == b* ]] || other\n",
        "(( x = 1 + $(mycmd) ))\n",
        "arr=(1 2 $(mycmd))\necho ${arr[0]}\n",
        "mycmd >out.txt 2>&1 <in.txt\n",
        "trap cleanup EXIT\ntrap 'on_err' ERR\ntrap - EXIT\n",
        "cleanup() { echo done; }\ntrap cleanup EXIT\n",
        "! mycmd\ntime other\nsudo mine\ncommand foo\n",
        "\\echo hi\n'echo' hi\n\"echo\" hi\n",
        "{ mycmd; other; }\n(mycmd; other)\n",
        "f() { local x=1; mycmd \"$x\"; }\n",
        "select opt in a b; do run $opt; done\n",
        "mycmd $(othercmd $(thirdcmd))\n",
        "case $x in --*) run;; esac\n",
        "local x\ny=$x\ndeclare a=1\ntypeset b\nreadonly c\n",
        "x=$y\necho $x\n",
        "for i; do echo $i; done\n",
        "echo ${#x} ${x#p} ${x/p/r} ${!x} ${x@Q} ${10} ${x:1:2} ${x-default}\n",
        "echo $((x + y))\n",
        "let x=1\nlet 'y = 2'\n",
        "for ((i=0; i<3; i++)); do echo $i; done\n",
        "printf -v out '%s' hi\necho $out\n",
        "read a b\necho $a $b\n",
        "mapfile -t arr < file\necho ${arr[0]}\n",
        "cat <<EOF\nhello $name\nEOF\n",
        "cat <<'EOF'\nhello $name\nEOF\n",
        "f() { g; } >out.txt\n",
        "f() { g; } 2>/dev/null\n",
        "source a b c\n",
        "source \"\"\n",
        "$cmd arg\n${other} arg2\n",
        "f() { trap cleanup EXIT; }\n",
        "trap \"on_err\" ERR\ntrap 'echo hi' EXIT\ntrap -- cleanup EXIT\n",
        "arr+=(x y)\necho $arr\n",
        "f() {\n case $1 in\n --*) g;;\n esac\n}\ng() { h; }\n",
        "echo $'ansi $x' \"loc $y\"\n",
        "#! /bin/bash\n# File doc.\n# More.\n\nf() { g; }\n",
        "\n\n# detached\n\nf() { g; }\n",
        "f() { g; }; f\n",
        "export -f f\n",
        "echo {a,b} ~user *.txt\n",
        "cmd <(other) >(third)\n",
        "x=$(cmd) y=$((z + 1))\n",
        "echo ${#x}\n",
        "echo ${#arr}\n",
        "echo ${#xy} ${#a1}\n",
        "echo $10 $2x\n",
        "mapfile arr\necho $arr\n",
        "readarray -t arr <f\necho $arr\n",
        "declare -A m\necho $m\n",
        "echo $((x)) $(( $y + 1 ))\n",
        "echo ${arr[0]} ${arr} ${arr[@]}\n",
        "echo ${arr[@]} ${#arr}\n",
        "echo ${x} ${#x}\n",
        "echo ${arr[0]}\n",
        "\\. foo.sh --no-use\n",
        ". foo.sh --no-use\n",
        "source foo.sh --flag\n",
        "\\. \"$x.sh\" --no-use\n",
        "source \"$x.sh\"\n",
        "\\. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "echo hi\n\\. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "true\n\\. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "x=1\n\\. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "# comment\n\\. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "\n\\. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "\\. \"$NVM_DIR/nvm.sh\" --no-use\nsource zzz.sh\n",
        "true\nsource a.sh b.sh\n",
        "source a.sh b.sh\n",
        "true\n. \"$NVM_DIR/nvm.sh\" --no-use\n",
        "true\nsource \"$NVM_DIR/nvm.sh\" --no-use\n",
        "true\nsource a.sh\n",
        "true\n\\. foo.sh --no-use\n",
        "true; \\. \"$x.sh\" --no-use\n",
        "\\. --no-use\n",
        "true\n\\. --no-use\n",
        "case $x in 'a b') g;; esac\n",
        "case $x in \"run\") g;; esac\n",
        "case $x in 'a') g;; esac\n",
        "case $x in a*) g;; esac\n",
        "case $x in --*) g;; esac\n",
        "case $x in --*'x'*) g;; esac\n",
        "case $x in *' '*) g;; esac\n",
        "case $x in '\"'*'\"') g;; esac\n",
        "case $x in *'a b'*) g;; esac\n",
        "\\. foo.sh --no-use",
        "true\n\\. foo.sh --no-use",
        "x=1\n\\. foo.sh --no-use",
        "true\nsource foo.sh --no-use",
        "source a.sh\nsource foo.sh --no-use",
        "true;\n\\. foo.sh --no-use",
        "true; \\. foo.sh --no-use",
        "x=1; \\. foo.sh --no-use",
        "x=1\nfoo bar",
        "\n\\. foo.sh --no-use",
        "#c\n\\. foo.sh --no-use",
        "true\n\\. a\n\\. b",
        "f() { true; }\n\\. foo.sh --no-use",
        "true\n\n\\. foo.sh --no-use",
        "x=1\n\n\\. foo.sh --no-use",
        "true\n# c\n\\. foo.sh --no-use",
        "mkdir -p \"$MOCKS_DIR\"\n\\. \"$NVM_DIR/nvm.sh\" --no-use",
        "true x\n\\. foo.sh --no-use",
        "echo hi\n\\. foo.sh --no-use",
    ];

    const BASH_BAIL_FIXTURES: &[&str] = &[
        "mycmd <<<\"herestring $x\"\n",
        "while getopts \"ab:\" opt; do case $opt in a) run_a;; b) run_b $OPTARG;; esac; done\n",
        "if getopts \"ab\" opt; then run; fi\n",
        "case $x in --*' '*) g;; esac\n",
        "case $x in --*'a b'*) g;; esac\n",
        "case $x in x*' '*) g;; esac\n",
        "case $x in ab*' '*) g;; esac\n",
        "case $x in -*' '*) g;; esac\n",
        "cat <<EOF\n$(cat)\nEOF\n",
    ];

    #[test]
    fn differential_oracle_bash_fixtures_match() {
        let mut diffs = Vec::new();
        for (index, source) in BASH_MATCH_FIXTURES.iter().enumerate() {
            match check_bash("x.sh", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => diffs.push(format!("fixture {index}: unexpected bail")),
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn differential_oracle_bash_fixtures_bail() {
        let mut diffs = Vec::new();
        for (index, source) in BASH_BAIL_FIXTURES.iter().enumerate() {
            match check_bash("x.sh", source.as_bytes()) {
                Ok(true) => diffs.push(format!("fixture {index}: skim matched, expected bail")),
                Ok(false) => {}
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    fn check_bash(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Bash, path, Some(source))
                .ok_or_else(|| "Bash pack".to_owned())?;
        match super::extract(path, source, false, false, &pack.hooks) {
            None => Ok(false),
            Some(skim) => {
                let engine = engine_parsed_bash(path, source)?;
                match super::super::support::first_difference(&skim, &engine) {
                    None => Ok(true),
                    Some(diff) => Err(format!("{path}: {diff}")),
                }
            }
        }
    }
}
