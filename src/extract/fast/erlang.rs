//! Erlang fast extractor (TASK 249): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/erlang.scm` plus engine assembly and the Beam
//! Erlang pack hooks), or bails so the engine runs unchanged. Fact identity is the contract:
//! the differential oracle in `tests` proves it over fixtures here and over the cowboy corpus.

use super::lexer::{Tok, Token};
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

type Bail<T> = Result<T, ()>;

/// Extracts Erlang facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    if text.starts_with('\u{feff}') {
        return None;
    }
    super::reader_starts();
    let tokens = super::erlang_tokens::tokens(source);
    if let Some(bad) = tokens.iter().find(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig: Vec<usize> = (0..tokens.len())
        .filter(|&index| !matches!(tokens[index].kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    if text.lines().next_back().is_some() && !text.ends_with('\n') {
        // The grammar wants a line break behind the last form.
        super::beyond_grammar();
    }
    let literals: Vec<(usize, &str)> = if capture_sql {
        tokens
            .iter()
            .filter(|token| token.kind == Tok::Str)
            .filter_map(|token| {
                let start = token.start as usize + 1;
                let end = (token.end as usize).saturating_sub(1);
                text.get(start..end).map(|inner| (start, inner))
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut skim = Skim {
        src: text,
        path,
        hooks,
        tokens,
        sig,
        pos: 0,
        defs: Vec::new(),
        refs: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        package: None,
        marks: Vec::new(),
        depth: 0,
        catches: false,
    };
    if skim.scan().is_err() {
        super::given_up(skim.tok(skim.pos).start);
        return None;
    }
    if skim.defs.len() + skim.refs.len() + skim.imports.len() + skim.envs.len() > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

struct RawDef {
    name: String,
    kind: SymKind,
    start: usize,
    end: usize,
    sig_end: usize,
    name_start: usize,
    params: usize,
    doc: String,
}

struct RawRef {
    kind: RefKind,
    name: crate::domain::name::Name,
    qualifier: Option<crate::domain::name::Name>,
    byte: usize,
    line: u32,
    arity: u8,
}

struct RawEnv {
    text: String,
    byte: usize,
    line: u32,
}

struct Skim<'a> {
    src: &'a str,
    path: &'a str,
    hooks: &'a Hooks,
    tokens: Vec<Token>,
    sig: Vec<usize>,
    pos: usize,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    imports: Vec<Import>,
    envs: Vec<RawEnv>,
    package: Option<String>,
    /// The forms so far that can stand between a comment and its function: first and last token.
    marks: Vec<(usize, usize)>,
    depth: usize,
    /// The pattern of a `catch` is read, where `:` parts class, reason and stack.
    catches: bool,
}

const MAX_DEPTH: usize = 200;

/// Reserved words that are never atoms. Quoted forms arrive as `Rune` tokens and stay eligible.
const KEYWORDS: &[&str] = &[
    "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor", "case",
    "catch", "cond", "div", "end", "fun", "if", "let", "not", "of", "or", "orelse", "receive",
    "rem", "try", "when", "xor",
];

/// Signs between two operands, longest first; in types `|`, `..` and `::` stand there, too.
const SIGNS: [&str; 20] = [
    "=:=", "=/=", "++", "--", "==", "/=", "=<", ">=", "?=", "::", ":>", "..", "+", "-", "*", "/",
    "<", ">", "=", "!",
];

const WORDS: [&str; 12] = [
    "div", "rem", "band", "and", "bor", "bxor", "bsl", "bsr", "or", "xor", "orelse", "andalso",
];

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> Token {
        match self.sig.get(index) {
            Some(&full) => self.tokens[full],
            None => Token {
                kind: Tok::Punct,
                start: u32::MAX,
                end: u32::MAX,
                line: 0,
                bad: true,
            },
        }
    }

    fn txt(&self, index: usize) -> &'a str {
        let token = self.tok(index);
        self.src
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.tok(index).kind == Tok::Word && self.txt(index) == word
    }

    fn punct(&self, index: usize, byte: u8) -> bool {
        let token = self.tok(index);
        token.kind == Tok::Punct && self.src.as_bytes().get(token.start as usize) == Some(&byte)
    }

    fn at(&self, byte: u8) -> bool {
        self.punct(self.pos, byte)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.at(byte);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Bail<()> {
        self.eat(byte).then_some(()).ok_or(())
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    fn adjacent(&self, index: usize) -> bool {
        index > 0 && index < self.sig.len() && self.tok(index - 1).end == self.tok(index).start
    }

    /// The operator of these bytes stands at `index` without a gap.
    fn glued(&self, index: usize, operator: &str) -> bool {
        operator.bytes().enumerate().all(|(offset, byte)| {
            self.punct(index + offset, byte) && (offset == 0 || self.adjacent(index + offset))
        })
    }

    fn eat_glued(&mut self, operator: &str) -> bool {
        let found = self.glued(self.pos, operator);
        self.pos += if found { operator.len() } else { 0 };
        found
    }

    /// An atom: a lower-case word that is no keyword, or a quoted one.
    fn is_atom(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Rune => true,
            Tok::Word => {
                let word = self.txt(index);
                !self.is_variable(index) && !KEYWORDS.contains(&word)
            }
            _ => false,
        }
    }

    fn is_variable(&self, index: usize) -> bool {
        self.tok(index).kind == Tok::Word
            && self
                .txt(index)
                .starts_with(|ch: char| ch == '_' || ch.is_uppercase())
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

    /// Index just past the bracket matching the opener at `index`.
    fn balance_end(&self, index: usize) -> Option<usize> {
        let mut depth = 0usize;
        for at in index..self.sig.len() {
            if b"([{".iter().any(|&byte| self.punct(at, byte)) {
                depth += 1;
            } else if b")]}".iter().any(|&byte| self.punct(at, byte)) {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
        }
        None
    }

    // ---- forms ----

    fn scan(&mut self) -> Bail<()> {
        // The function whose clauses can go on.
        let mut open = false;
        while self.pos < self.sig.len() {
            if self.at(b'-') {
                open = false;
                self.attribute()?;
            } else if self.at(b'?') {
                open = false;
                self.macro_call()?;
                if !self.eat(b'.') {
                    self.eat(b';');
                }
            } else {
                self.clause(open)?;
                open = true;
            }
        }
        Ok(())
    }

    /// The dot behind a form; a blank or the end of the file follows it.
    fn end_form(&mut self) -> Bail<()> {
        self.expect(b'.')?;
        (!self.adjacent(self.pos)).then_some(()).ok_or(())
    }

    fn clause(&mut self, open: bool) -> Bail<()> {
        let name = self.pos;
        self.is_atom(name).then_some(()).ok_or(())?;
        self.pos += 1;
        self.expect(b'(')?;
        let params = self.expressions(b')')?;
        if self.eat_word("when") {
            self.guard()?;
        }
        self.body()?;
        if self.at(b';') {
            self.pos += 1;
            // Another clause follows; a macro can stand for one.
            (self.is_atom(self.pos) || self.at(b'?'))
                .then_some(())
                .ok_or(())?;
        } else {
            self.end_form()?;
        }
        let end = self.tok(self.pos - 1).end as usize;
        let written = self.txt(name);
        if open
            && let Some(last) = self.defs.last_mut()
            && last.kind == SymKind::Fn
            && last.name == written
            && last.params == params
        {
            last.end = end;
            return Ok(());
        }
        let start = self.tok(name).start as usize;
        self.defs.push(RawDef {
            name: self.txt(name).to_owned(),
            kind: SymKind::Fn,
            start,
            end,
            sig_end: end,
            name_start: start,
            params,
            doc: self.doc_for(name),
        });
        Ok(())
    }

    /// `-module(shop).`, `-spec load(integer()) -> row().`
    fn attribute(&mut self) -> Bail<()> {
        let first = self.pos;
        self.pos += 1;
        if self.at(b'?') {
            // `-?TYPE(row()).`
            super::beyond_grammar();
            self.macro_call()?;
            return self.end_form();
        }
        // `-if(..)` and `-else.` are words of the language elsewhere.
        let named = matches!(self.tok(self.pos).kind, Tok::Word | Tok::Rune);
        (named && !self.is_variable(self.pos))
            .then_some(())
            .ok_or(())?;
        let name = engine::unquote(self.txt(self.pos)).to_owned();
        self.pos += 1;
        // A comment above `-spec` belongs to the function below it.
        let mut marks = false;
        match name.as_str() {
            "module" | "behaviour" | "behavior" => {
                self.expect(b'(')?;
                let named = self.pos;
                self.name()?;
                self.expect(b')')?;
                if !self.is_atom(named) {
                    // `-behaviour(?SERVER).`
                } else if name == "module" {
                    self.package = Some(engine::unquote(self.txt(named)).to_owned());
                } else {
                    self.call(RefKind::Implement, named, None, 0);
                }
                marks = true;
            }
            "include" => {
                self.expect(b'(')?;
                if self.tok(self.pos).kind == Tok::Str {
                    let token = self.tok(self.pos);
                    self.import(self.txt(self.pos), token.line);
                }
                self.expressions(b')')?;
            }
            "import" => {
                self.expect(b'(')?;
                let module = self.pos;
                self.is_atom(module).then_some(()).ok_or(())?;
                self.import(self.txt(module), self.tok(module).line);
                self.pos += 1;
                self.expect(b',')?;
                self.functions()?;
                self.expect(b')')?;
                marks = true;
            }
            "export" | "export_type" | "optional_callbacks" => {
                self.expect(b'(')?;
                self.functions()?;
                self.expect(b')')?;
                marks = true;
            }
            "record" => return self.record(first),
            "define" => self.define()?,
            "spec" | "callback" => {
                self.specification()?;
                marks = name == "spec";
            }
            "type" | "opaque" | "nominal" => {
                let group = self.eat(b'(');
                self.name()?;
                self.expect(b'(')?;
                self.expressions(b')')?;
                self.eat_glued("::").then_some(()).ok_or(())?;
                self.expression()?;
                if group {
                    self.expect(b')')?;
                }
            }
            "ifdef" | "ifndef" | "undef" => {
                self.expect(b'(')?;
                (!self.at(b'?')).then_some(()).ok_or(())?;
                self.name()?;
                self.expect(b')')?;
            }
            "include_lib" => {
                self.expect(b'(')?;
                self.expressions(b')')?;
            }
            "else" | "endif" => {}
            "if" | "elif" => self.expression()?,
            _ => {
                // `-export([load/1]).`, `-file("a.hrl", 1).`, `-compile export_all.`
                if self.eat(b'(') {
                    let count = self.expressions(b')')?;
                    if count != 1 && !matches!(name.as_str(), "file" | "feature" | "import_record")
                    {
                        // Any other attribute has one value.
                        super::beyond_grammar();
                    }
                } else {
                    let start = self.pos;
                    self.expression()?;
                    if (start..self.pos).any(|index| self.glued(index, "::")) {
                        // A type belongs to `-type` and `-spec`.
                        super::beyond_grammar();
                    }
                }
                marks = self.punct(self.pos - 1, b')');
            }
        }
        if marks {
            self.marks.push((first, self.pos));
        }
        self.end_form()
    }

    /// `[load/1, store/2]`; a macro can stand for an entry.
    fn functions(&mut self) -> Bail<()> {
        if self.at(b'?') {
            super::beyond_grammar();
            return self.macro_call();
        }
        self.expect(b'[')?;
        while !self.eat(b']') {
            if self.at(b'?') {
                self.macro_call()?;
            } else {
                self.name()?;
            }
            if self.eat(b'/') {
                self.arity()?;
            } else {
                super::beyond_grammar();
                (self.at(b',') || self.at(b']')).then_some(()).ok_or(())?;
                (self.punct(self.pos - 2, b'?') || self.punct(self.pos - 1, b')'))
                    .then_some(())
                    .ok_or(())?;
            }
            if !self.eat(b',') {
                return self.expect(b']');
            }
            (!self.at(b']')).then_some(()).ok_or(())?;
        }
        Ok(())
    }

    fn arity(&mut self) -> Bail<()> {
        let wanted = if self.eat(b'?') {
            Tok::Word
        } else {
            self.tok(self.pos).kind
        };
        (self.tok(self.pos).kind == wanted && matches!(wanted, Tok::Number | Tok::Word))
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        Ok(())
    }

    /// `id = 0 :: integer(), name :: string(), _ = '_'}`
    fn record_fields(&mut self) -> Bail<()> {
        if self.eat(b'}') {
            return Ok(());
        }
        loop {
            if self.at(b'?') {
                self.macro_call()?;
            } else {
                self.name()?;
            }
            let compares = ["==", "=<", "=:=", "=/="]
                .iter()
                .any(|sign| self.glued(self.pos, sign));
            if !compares && self.eat(b'=') {
                self.expression()?;
            }
            if self.eat_glued("::") {
                self.expression()?;
            }
            if !self.eat(b',') {
                return self.expect(b'}');
            }
        }
    }

    fn import(&mut self, text: &str, line: u32) {
        if let engine::ImportExpansion::Text(expand) = self.hooks.expand_import {
            self.imports.extend(expand(text, line, false));
        }
    }

    /// `-record(row, {id = 0 :: integer(), name}).`
    fn record(&mut self, first: usize) -> Bail<()> {
        let group = self.eat(b'(');
        let native = self.eat(b'#');
        let name = self.pos;
        self.name()?;
        if !native {
            self.eat(b',');
        }
        self.expect(b'{')?;
        self.record_fields()?;
        if group {
            self.expect(b')')?;
        }
        self.end_form()?;
        if !self.is_atom(name) {
            return Ok(());
        }
        let end = self.tok(self.pos - 1).end as usize;
        self.defs.push(RawDef {
            name: self.txt(name).to_owned(),
            kind: SymKind::Struct,
            start: self.tok(first).start as usize,
            end,
            sig_end: end,
            name_start: self.tok(name).start as usize,
            params: 0,
            doc: self.doc_for(first),
        });
        Ok(())
    }

    /// `-define(LOG(X), io:format(X)).`; the replacement can be any piece of code.
    fn define(&mut self) -> Bail<()> {
        let open = self.pos;
        let close = self.balance_end(open).ok_or(())? - 1;
        self.expect(b'(')?;
        matches!(self.tok(self.pos).kind, Tok::Word | Tok::Rune)
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        if self.eat(b'(') && !self.eat(b')') {
            loop {
                self.is_variable(self.pos).then_some(()).ok_or(())?;
                self.pos += 1;
                if !self.eat(b',') {
                    break;
                }
            }
            self.expect(b')')?;
        }
        self.expect(b',')?;
        let kept = (self.pos, self.refs.len(), self.envs.len());
        if self.guard().is_err() || self.pos != close {
            // Clauses, half an expression or nothing.
            super::beyond_grammar();
            self.pos = kept.0;
            self.refs.truncate(kept.1);
            self.envs.truncate(kept.2);
            while self.pos < close {
                self.loose_call()?;
            }
        }
        self.expect(b')')
    }

    /// A call in code that is no expression of its own.
    fn loose_call(&mut self) -> Bail<()> {
        let name = self.pos;
        self.pos += 1;
        let opens = self.is_atom(name) && self.punct(self.pos, b'(');
        let named = name > 0 && (self.punct(name - 1, b'#') || self.punct(name - 1, b'?'));
        if !opens || named {
            return Ok(());
        }
        let end = self.balance_end(self.pos).ok_or(())?;
        if self.glued(end, "->") || self.word_is(end, "when") {
            // The head of a clause.
            return Ok(());
        }
        let arity = self.count_items(self.pos).ok_or(())?;
        let module =
            (name > 1 && self.punct(name - 1, b':')).then(|| self.txt(name - 2).to_owned());
        self.call(RefKind::Call, name, module, arity);
        Ok(())
    }

    /// How many items the bracket at `open` holds.
    fn count_items(&self, open: usize) -> Option<u8> {
        let end = self.balance_end(open)?;
        let mut count = u8::from(end > open + 2);
        let mut at = open + 1;
        while at + 1 < end {
            if b"([{".iter().any(|&byte| self.punct(at, byte)) {
                at = self.balance_end(at)?;
                continue;
            }
            count = count.saturating_add(u8::from(self.punct(at, b',')));
            at += 1;
        }
        Some(count)
    }

    /// `load(Id) -> row() when Id :: integer(); (atom()) -> ok`
    fn specification(&mut self) -> Bail<()> {
        let group = self.punct(self.pos, b'(');
        self.pos += usize::from(group);
        if self.punct(self.pos + 1, b':') {
            self.pos += 2;
        }
        let named = self.is_atom(self.pos) || self.is_variable(self.pos);
        if self.at(b'?') {
            self.pos += 1;
        } else {
            named.then_some(()).ok_or(())?;
        }
        self.pos += 1;
        loop {
            self.expect(b'(')?;
            self.expressions(b')')?;
            self.eat_glued("->").then_some(()).ok_or(())?;
            self.expression()?;
            if self.eat_word("when") {
                loop {
                    if !(self.is_variable(self.pos) && self.glued(self.pos + 1, "::")) {
                        // `is_subtype(Id, integer())` of older sources
                        self.is_atom(self.pos).then_some(()).ok_or(())?;
                        self.punct(self.pos + 1, b'(').then_some(()).ok_or(())?;
                        super::beyond_grammar();
                    }
                    self.expression()?;
                    if !self.eat(b',') {
                        break;
                    }
                }
            }
            if !self.eat(b';') {
                break;
            }
        }
        if group {
            self.expect(b')')?;
        }
        Ok(())
    }

    // ---- expressions ----

    fn call(&mut self, kind: RefKind, index: usize, qualifier: Option<String>, arity: u8) {
        let token = self.tok(index);
        self.refs.push(RawRef {
            kind,
            name: self.txt(index).into(),
            qualifier: qualifier.map(Into::into),
            byte: token.start as usize,
            line: token.line,
            arity,
        });
    }

    /// `a, b`; returns how many.
    fn sequence(&mut self) -> Bail<usize> {
        let mut count = 0;
        loop {
            self.expression()?;
            count += 1;
            if !self.eat(b',') {
                return Ok(count);
            }
        }
    }

    /// Items up to the bracket, which is taken.
    fn expressions(&mut self, close: u8) -> Bail<usize> {
        if self.eat(close) {
            return Ok(0);
        }
        let count = self.sequence()?;
        self.expect(close)?;
        Ok(count)
    }

    /// `is_list(X), X > 1; true`
    fn guard(&mut self) -> Bail<()> {
        loop {
            self.sequence()?;
            if !self.eat(b';') {
                return Ok(());
            }
        }
    }

    /// `-> a, b`
    fn body(&mut self) -> Bail<()> {
        self.eat_glued("->").then_some(()).ok_or(())?;
        self.sequence().map(|_| ())
    }

    /// The tokens of the operator here; which one binds first changes no fact.
    fn operator(&self) -> usize {
        if self.tok(self.pos).kind == Tok::Word {
            return usize::from(WORDS.contains(&self.txt(self.pos)));
        }
        let other = ["->", "=>", ":=", "||", "<-", "<=", "<:", ">>", "<<"];
        if other.iter().any(|sign| self.glued(self.pos, sign)) {
            return 0;
        }
        if self.catches && (self.at(b'|') || self.at(b':')) {
            return 0;
        }
        if self.at(b'|') {
            return 1;
        }
        SIGNS
            .iter()
            .find(|sign| self.glued(self.pos, sign))
            .map_or(0, |sign| sign.len())
    }

    fn expression(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            let mut start = skim.pos;
            skim.operand()?;
            loop {
                let length = skim.operator();
                let types = skim.glued(skim.pos, "::") || skim.glued(skim.pos, ":>");
                if types && !(skim.pos == start + 1 && skim.is_variable(start)) {
                    // `id = 0 :: integer()`: the type of a field.
                    return Ok(());
                }
                if length == 0 && skim.at(b'?') {
                    // `start(Row ?AND_MORE)`: the macro brings its own operator.
                    super::beyond_grammar();
                } else if length == 0 {
                    return Ok(());
                }
                skim.pos += length;
                start = skim.pos;
                skim.operand()?;
            }
        })
    }

    fn operand(&mut self) -> Bail<()> {
        while self.at(b'-') && !self.glued(self.pos, "->")
            || self.at(b'+')
            || self.at_word("not")
            || self.at_word("bnot")
            || self.at_word("catch")
        {
            self.pos += 1;
        }
        self.primary()?;
        self.suffixes()
    }

    /// `:load(1)`, `#row{..}`, `#row.id`, `#{..}` and `(..)` behind a value.
    fn suffixes(&mut self) -> Bail<()> {
        let mut remote = false;
        loop {
            let sign = ["::", ":=", ":>"]
                .iter()
                .any(|sign| self.glued(self.pos, sign));
            if self.at(b':') && !sign && !self.catches {
                if std::mem::replace(&mut remote, true) {
                    return Err(());
                }
                self.pos += 1;
                self.primary()?;
            } else if self.at(b'#') {
                self.record_or_map()?;
            } else if self.at(b'(') {
                let (open, name) = (self.pos, self.pos - 1);
                self.pos += 1;
                let count = self.expressions(b')')?;
                let named = self.is_atom(name)
                    && !(name > 0 && (self.punct(name - 1, b'#') || self.punct(name - 1, b'?')))
                    && !(name > 1 && self.punct(name - 1, b'.') && self.adjacent(name));
                if named {
                    self.called(name, open, u8::try_from(count).unwrap_or(u8::MAX - 1));
                }
            } else {
                return Ok(());
            }
        }
    }

    fn called(&mut self, name: usize, open: usize, arity: u8) {
        let mut module = None;
        if name > 1 && self.punct(name - 1, b':') && !self.glued(name - 2, "::") {
            let last = name - 2;
            let mut first = last;
            if self.punct(last, b')') {
                // `(module()):load()`: the bracket in front.
                while first > 0 && self.balance_end(first) != Some(name - 1) {
                    first -= 1;
                }
            }
            while first > 0 && self.punct(first - 1, b'?') {
                first -= 1;
            }
            let from = self.tok(first).start as usize;
            module = self.src.get(from..self.tok(last).end as usize);
        }
        if module == Some("os")
            && self.txt(name) == "getenv"
            && self.tok(open + 1).kind == Tok::Str
            && (self.punct(open + 2, b')') || self.punct(open + 2, b','))
        {
            let token = self.tok(name - 2);
            self.envs.push(RawEnv {
                text: engine::unquote(self.txt(open + 1)).to_owned(),
                byte: token.start as usize,
                line: token.line,
            });
        }
        let module = module.map(|text| facts::clip_space(text, facts::QUALIFIER_TEXT_BUDGET));
        self.call(RefKind::Call, name, module, arity);
    }

    /// `#row{id = 1}`, `#row.id`, `#shop:row{}`, `#{a => 1}`
    fn record_or_map(&mut self) -> Bail<()> {
        self.expect(b'#')?;
        if self.eat(b'{') {
            return self.fields();
        }
        self.name()?;
        if self.eat(b':') {
            self.name()?;
        }
        if self.at(b'.') && self.adjacent(self.pos + 1) {
            self.pos += 1;
            return self.name();
        }
        self.expect(b'{')?;
        self.record_fields()
    }

    /// `row`, `?ROW` or `Row`
    fn name(&mut self) -> Bail<()> {
        self.eat(b'?');
        matches!(self.tok(self.pos).kind, Tok::Word | Tok::Rune)
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        Ok(())
    }

    /// `a => 1, b := 2}` or `K => V || K := V <- Map}`
    fn fields(&mut self) -> Bail<()> {
        if self.eat(b'}') {
            return Ok(());
        }
        loop {
            self.expression()?;
            if self.eat_glued("=>") || self.eat_glued(":=") {
                self.expression()?;
            } else {
                // A macro stands for a field.
                super::beyond_grammar();
            }
            if !self.eat(b',') {
                break;
            }
        }
        self.generators()?;
        self.expect(b'}')
    }

    /// `|| X <- List, X > 1`
    fn generators(&mut self) -> Bail<()> {
        if !self.eat_glued("||") {
            return Ok(());
        }
        loop {
            self.expression()?;
            if self.eat_glued(":=") {
                self.expression()?;
            }
            if ["<:-", "<:=", "<-", "<="]
                .iter()
                .any(|sign| self.eat_glued(sign))
            {
                self.expression()?;
            }
            if !self.eat(b',') && !self.eat_glued("&&") {
                return Ok(());
            }
        }
    }

    /// A value; what stands in its brackets is no part of a `catch` pattern itself.
    fn primary(&mut self) -> Bail<()> {
        let outer = std::mem::replace(&mut self.catches, false);
        let read = self.one_primary();
        self.catches = outer;
        read
    }

    fn one_primary(&mut self) -> Bail<()> {
        let index = self.pos;
        match self.tok(index).kind {
            Tok::Number | Tok::RawStr | Tok::Rune => self.pos += 1,
            Tok::Str => self.texts()?,
            Tok::Word => {
                let word = self.txt(index);
                self.pos += 1;
                match word {
                    "begin" => {
                        self.sequence()?;
                        self.end_word()?;
                    }
                    "case" => {
                        self.expression()?;
                        self.eat_word("of").then_some(()).ok_or(())?;
                        self.clauses(false)?;
                        self.end_word()?;
                    }
                    "if" => {
                        loop {
                            self.guard()?;
                            self.body()?;
                            if !self.eat(b';') {
                                break;
                            }
                        }
                        self.end_word()?;
                    }
                    "receive" => {
                        self.clauses(false)?;
                        if self.eat_word("after") {
                            self.expression()?;
                            self.body()?;
                        }
                        self.end_word()?;
                    }
                    "try" => self.attempt()?,
                    "maybe"
                        if !(self.at(b'(') && self.adjacent(self.pos)) && !self.ends_value() =>
                    {
                        self.sequence()?;
                        if self.eat_word("else") {
                            self.clauses(false)?;
                        }
                        self.end_word()?;
                    }
                    "fun" => self.function()?,
                    _ if KEYWORDS.contains(&word) => return Err(()),
                    _ => {}
                }
            }
            Tok::Punct => match self
                .src
                .as_bytes()
                .get(self.tok(index).start as usize)
                .ok_or(())?
            {
                b'?' => {
                    self.macro_call()?;
                    if self.tok(self.pos).kind == Tok::Str {
                        self.texts()?;
                    }
                }
                b'(' => {
                    self.pos += 1;
                    self.expression()?;
                    self.expect(b')')?;
                }
                b'{' => {
                    self.pos += 1;
                    self.expressions(b'}')?;
                }
                b'[' => {
                    self.pos += 1;
                    if !self.eat(b']') {
                        self.sequence()?;
                        self.generators()?;
                        self.expect(b']')?;
                    }
                }
                b'#' => self.record_or_map()?,
                b'<' if self.glued(index, "<<") => self.binary()?,
                b'.' if self.glued(index, "...") => self.pos += 3,
                _ => return Err(()),
            },
            _ => return Err(()),
        }
        Ok(())
    }

    /// Nothing of an expression follows.
    fn ends_value(&self) -> bool {
        self.pos >= self.sig.len()
            || self.operator() > 0
            || b",;.)]}|:=".iter().any(|&byte| self.at(byte))
            || self.glued(self.pos, "->")
            || ["of", "end", "when", "after"]
                .iter()
                .any(|word| self.at_word(word))
    }

    fn end_word(&mut self) -> Bail<()> {
        self.eat_word("end").then_some(()).ok_or(())
    }

    /// `"a" ?B "c"` is one text.
    fn texts(&mut self) -> Bail<()> {
        loop {
            if self.tok(self.pos).kind == Tok::Str {
                self.pos += 1;
            } else if self.at(b'?') && !self.glued(self.pos, "?=") {
                self.macro_call()?;
            } else if self.is_variable(self.pos) {
                self.pos += 1;
            } else {
                return Ok(());
            }
        }
    }

    /// `?LOG("a", X)`, `??X`
    fn macro_call(&mut self) -> Bail<()> {
        self.expect(b'?')?;
        self.eat(b'?');
        matches!(self.tok(self.pos).kind, Tok::Word | Tok::Rune)
            .then_some(())
            .ok_or(())?;
        self.pos += 1;
        if !self.at(b'(') {
            return Ok(());
        }
        let open = self.pos;
        let kept = (self.refs.len(), self.envs.len());
        self.pos += 1;
        if self.macro_arguments().is_err() {
            // An argument can be any piece of code.
            super::beyond_grammar();
            self.refs.truncate(kept.0);
            self.envs.truncate(kept.1);
            let end = self.balance_end(open).ok_or(())?;
            self.pos = open + 1;
            while self.pos < end {
                self.loose_call()?;
            }
        }
        Ok(())
    }

    fn macro_arguments(&mut self) -> Bail<()> {
        if self.eat(b')') {
            return Ok(());
        }
        loop {
            self.expression()?;
            if self.eat_word("when") {
                self.expression()?;
            }
            if !self.eat(b',') {
                return self.expect(b')');
            }
        }
    }

    /// `Pattern when Guard -> Body; ...`; in `catch` a pattern can be `error:Reason:Stack`.
    fn clauses(&mut self, catches: bool) -> Bail<()> {
        if self.at_word("end") || self.at_word("after") {
            return Ok(());
        }
        loop {
            let macros = self.at(b'?');
            if catches {
                self.caught()?;
            } else {
                self.expression()?;
            }
            // `?CLAUSES;` stands for whole clauses.
            let whole = macros && (self.at(b';') || self.at_word("end") || self.at_word("after"));
            if !whole {
                if self.eat_word("when") {
                    self.guard()?;
                }
                if macros && !self.glued(self.pos, "->") {
                    // `?WITH_STACKTRACE(Class, Reason, Stack) log(Stack)`: the arrow is in it.
                    super::beyond_grammar();
                    self.eat(b',');
                    self.sequence()?;
                } else {
                    self.body()?;
                }
            }
            if !self.eat(b';') {
                return Ok(());
            }
        }
    }

    /// `Reason`, `error:Reason` or `error:Reason:Stack`
    fn caught(&mut self) -> Bail<()> {
        let name = self.pos + usize::from(self.at(b'?'));
        let classed = self.is_atom(name) || self.is_variable(name);
        let classed = classed && self.punct(name + 1, b':') && !self.glued(name + 1, "::");
        if classed {
            self.pos = name + 2;
        }
        let outer = std::mem::replace(&mut self.catches, true);
        let read = self.expression();
        self.catches = outer;
        read?;
        if classed && self.at(b':') && !self.glued(self.pos, "::") {
            self.pos += 1;
            self.is_variable(self.pos).then_some(()).ok_or(())?;
            self.pos += 1;
        }
        Ok(())
    }

    fn attempt(&mut self) -> Bail<()> {
        self.sequence()?;
        if self.eat_word("of") {
            self.clauses(false)?;
        }
        let mut handled = false;
        if self.eat_word("catch") {
            handled = true;
            self.clauses(true)?;
        }
        if self.eat_word("after") {
            handled = true;
            self.sequence()?;
        }
        handled.then_some(()).ok_or(())?;
        self.end_word()
    }

    /// `fun load/1`, `fun shop:load/1`, `fun(X) -> X end`, or the type `fun((row()) -> ok)`
    fn function(&mut self) -> Bail<()> {
        let named = self.is_variable(self.pos) && self.punct(self.pos + 1, b'(');
        if !self.at(b'(') && !named {
            self.name()?;
            if self.eat(b':') {
                self.name()?;
            }
            self.expect(b'/')?;
            return self.arity();
        }
        let open = self.pos + usize::from(named);
        let end = self.balance_end(open).ok_or(())?;
        if !self.glued(end, "->") && !self.word_is(end, "when") {
            // A type.
            self.pos = open + 1;
            if self.eat(b')') {
                return Ok(());
            }
            self.expect(b'(')?;
            self.expressions(b')')?;
            self.eat_glued("->").then_some(()).ok_or(())?;
            self.expression()?;
            return self.expect(b')');
        }
        loop {
            self.pos += usize::from(self.is_variable(self.pos));
            self.expect(b'(')?;
            self.expressions(b')')?;
            if self.eat_word("when") {
                self.guard()?;
            }
            self.body()?;
            if !self.eat(b';') {
                return self.end_word();
            }
        }
    }

    /// `<<Size:8, Rest/binary>>` or `<< <<X>> || X <- List >>`
    fn binary(&mut self) -> Bail<()> {
        self.pos += 2;
        if self.eat_glued(">>") {
            return Ok(());
        }
        self.deeper(|skim| {
            loop {
                skim.piece()?;
                if skim.eat(b':') {
                    skim.piece()?;
                }
                if skim.eat(b'/') {
                    skim.unit()?;
                    while skim.eat(b'-') {
                        skim.unit()?;
                    }
                }
                if !skim.eat(b',') {
                    break;
                }
            }
            skim.generators()?;
            skim.eat_glued(">>").then_some(()).ok_or(())
        })
    }

    fn piece(&mut self) -> Bail<()> {
        while self.at(b'-') || self.at(b'+') || self.at_word("bnot") {
            self.pos += 1;
        }
        self.primary()?;
        while self.at(b'*') {
            self.pos += 1;
            self.primary()?;
        }
        Ok(())
    }

    /// `binary`, `unit:8`, `?TYPE`
    fn unit(&mut self) -> Bail<()> {
        let unit = self.at_word("unit");
        self.name()?;
        if unit {
            self.expect(b':')?;
            self.arity()?;
        }
        Ok(())
    }

    fn doc_for(&self, start: usize) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut expected = self.tok(start).line;
        let mut full = self.sig[start];
        while full > 0 {
            full -= 1;
            let token = &self.tokens[full];
            let text = self
                .src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                let end_line = token.line + text.bytes().filter(|&b| b == b'\n').count() as u32;
                if end_line + 1 < expected {
                    break;
                }
                let start = token.start as usize;
                if !crate::extract::engine::trails_code(
                    self.src.as_bytes(),
                    start,
                    end_line,
                    expected,
                ) {
                    lines.push(super::strip_comment(text));
                }
                expected = token.line;
                continue;
            }
            // `-spec load(integer()) -> row().` between the comment and its function
            if let Some(&(first, dot)) = self
                .marks
                .iter()
                .rev()
                .find(|&&(_, dot)| self.sig[dot] == full)
                && self.tok(dot).line + 1 >= expected
            {
                expected = self.tok(first).line;
                full = self.sig[first];
                continue;
            }
            break;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" ")).to_owned()
    }

    fn file_doc(&self) -> String {
        // Mirror of the engine: the leading comment children of the root.
        let mut lines: Vec<String> = Vec::new();
        for token in &self.tokens {
            let text = self
                .src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            match token.kind {
                Tok::LineComment | Tok::BlockComment => {
                    if text.starts_with("#!") {
                        continue;
                    }
                    let text = text.trim_start_matches("//!").trim_start_matches("/*!");
                    lines.push(super::strip_comment(text));
                }
                Tok::Punct if text == "." || text == ";" => continue,
                _ => break,
            }
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    fn assemble(mut self) -> Parsed {
        self.defs.sort_by_key(|def| def.start);
        let ranges: Vec<(usize, usize)> =
            self.defs.iter().map(|def| (def.start, def.end)).collect();
        let scope_of = |byte: usize| -> Option<usize> {
            let candidate = ranges.partition_point(|&(start, _)| start <= byte);
            if candidate == 0 {
                return None;
            }
            let index = candidate - 1;
            (byte < ranges[index].1).then_some(index)
        };
        let context = FileContext {
            path: self.path,
            package: self.package.as_deref(),
        };
        let bytes = self.src.as_bytes();
        let mut line_starts: Vec<usize> = vec![0];
        for (index, &byte) in bytes.iter().enumerate() {
            if byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        let line_at =
            |position: usize| line_starts.partition_point(|&start| start <= position) as u32;
        let mut def_name_starts: Vec<usize> = self.defs.iter().map(|def| def.name_start).collect();
        def_name_starts.sort_unstable();
        def_name_starts.dedup();
        let hooks = self.hooks;
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        for def in &self.defs {
            let node_text = self.src.get(def.start..def.end).unwrap_or_default();
            let definition = Definition {
                node_kind: "",
                kind: def.kind,
                name: &def.name,
                text: node_text,
                decorations: "",
                test_declaration: false,
                inherited: 0,
                parent: None,
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (hooks.exported)(&definition);
            let flags = (hooks.flags)(&definition, &context);
            let prefix = (hooks.signature_prefix)(def.kind, node_text);
            let trimmed = if def.kind == SymKind::Fn {
                engine::clause_head(node_text, false)
            } else {
                let header_text = self.src.get(def.start..def.sig_end).unwrap_or_default();
                let raw = header_text.split(['{', '\n']).next().unwrap_or_default();
                engine::tidy_brackets(&facts::normalize_space(raw))
                    .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                    .trim_end_matches(" =")
                    .trim_end()
                    .to_owned()
            };
            let signature = facts::clip(
                &engine::compact_patterns(&format!("{prefix}{trimmed}"), &def.name, 160, false),
                160,
            );
            symbols.push(Symbol {
                kind: Some(def.kind),
                name: def.name.clone().into(),
                parent: None,
                owner: String::new().into(),
                line: line_at(def.start),
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: signature.into(),
                doc: def.doc.clone().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        let local_functions: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut rows: Vec<(Ref, usize)> = Vec::with_capacity(self.refs.len());
        for raw in &self.refs {
            if def_name_starts.binary_search(&raw.byte).is_ok() {
                continue;
            }
            if raw.qualifier.is_none()
                && (hooks.builtin)(&raw.name)
                && !local_functions.contains(raw.name.as_str())
            {
                continue;
            }
            let scope = scope_of(raw.byte).and_then(|s| u32::try_from(s).ok());
            rows.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope,
                    line: raw.line,
                    byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                },
                raw.byte,
            ));
        }
        rows.sort_by(|a, b| {
            (
                a.0.line,
                &a.0.name,
                a.0.kind,
                &a.0.qualifier,
                a.0.scope,
                a.1,
            )
                .cmp(&(
                    b.0.line,
                    &b.0.name,
                    b.0.kind,
                    &b.0.qualifier,
                    b.0.scope,
                    b.1,
                ))
        });
        let facts_refs: Vec<Ref> = rows.into_iter().map(|(reference, _)| reference).collect();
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
        let mut facts_envs: Vec<EnvRead> = Vec::new();
        for env in &self.envs {
            if env.text.is_empty() {
                continue;
            }
            facts_envs.push(EnvRead {
                name: env.text.clone(),
                scope: scope_of(env.byte).and_then(|s| u32::try_from(s).ok()),
                line: env.line,
                access: EnvAccess::Read,
            });
        }
        facts_envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let doc = self.file_doc();
        let mut spans = ranges;
        spans.sort_unstable();
        Parsed {
            facts: Facts {
                doc,
                package: self.package,
                symbols,
                imports,
                refs: facts_refs,
                bindings: Vec::new(),
                fields: Vec::new(),
                envs: facts_envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-erlang"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for an Erlang file:
    /// grammar pack plus the SQL post-parse, before the shared tails both
    /// paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Erlang, path, Some(source))
                .expect("Erlang pack");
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

    /// Ok(true) when the fast path produced identical facts, Ok(false) on bail.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Erlang, path, Some(source))
                .expect("Erlang pack");
        let Some(fast) = super::extract(path, source, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    const MATCH_FIXTURES: &[(&str, &str)] = &[
        (
            "forms.erl",
            "-module(forms).\n-export([load/2, store/1]).\n-export_type([row/0]).\n-compile({inline, [store/1]}).\n-ifdef(TEST).\n-include_lib(\"eunit/include/eunit.hrl\").\n-else.\n-define(LIMIT, 16#ff).\n-endif.\n-record(row, {id = 0 :: integer(), name :: string() | undefined, next}).\n-type row() :: #row{} | {atom(), [pos_integer(), ...]}.\n-callback run(term()) -> ok | {error, Reason :: term()}.\n",
        ),
        (
            "forms.erl",
            "%% Loads one row.\n-spec load(Id, fun((row()) -> ok)) -> row() when Id :: integer().\nload(Id, Done) when is_integer(Id), Id > 0; Id =:= any ->\n    Row = store:get(Id),\n    Done(Row#row.name),\n    Row#row{id = Id, next = fun store/1};\nload(_, _) ->\n    erlang:error(badarg).\n",
        ),
        (
            "forms.erl",
            "f(Mod, Rows) ->\n    Mod:load(1),\n    ?MODULE:g(2),\n    try open(\"a\" ?NAME \"b\") of\n        {ok, File} -> File\n    catch\n        error:[{enoent, _} | _]:Stack -> log(Stack);\n        _:_ -> none\n    after\n        close()\n    end,\n    [Id || #row{id = Id} <- Rows, Id rem 2 == 0] ++ [H | T].\n",
        ),
        (
            "forms.erl",
            "g(Bin) ->\n    <<Size:8, Rest:Size/binary-unit:8, _/bits>> = Bin,\n    Map = #{a => 1, \"b\" => $\"},\n    New = Map#{a := 2},\n    All = << <<X:16>> || <<X:16>> <= Rest >>,\n    Fun = fun Loop(0) -> ok; Loop(N) -> Loop(N - 1) end,\n    receive {msg, M} when M > 1 -> Fun(M) after 5000 -> New end,\n    if All == <<>> -> -1; true -> not false end.\n",
        ),
        (
            "forms.erl",
            "h(X) ->\n    maybe\n        {ok, Y} ?= k(X),\n        begin catch l(Y) end\n    else\n        _ -> m\n    end.\n",
        ),
        (
            "x.erl",
            "-module(counter).\n-export([inc/1, get/0]).\ninc(N) when N > 0 -> N + 1;\ninc(0) -> 1.\nget() -> 0.\n",
        ),
        (
            "x.erl",
            "-module(srv).\n-behaviour(gen_server).\n-record(state, {count = 0, name}).\nstart_link() -> gen_server:start_link(?MODULE, [], []).\nhandle_call({inc, By}, _From, S) -> {reply, ok, S#state{count = S#state.count + By}}.\n",
        ),
        (
            "x.erl",
            "-module(m).\n-include(\"m.hrl\").\n-import(lists, [map/2]).\nf(X) -> {os:getenv(\"HOME\"), 'quoted atom', fun lists:reverse/1, $a, X + 1}.\n",
        ),
        ("x.erl", "%% Adds one.\n%% Second line.\ninc(N) -> N + 1.\n"),
        (
            "x.erl",
            "-module(m).\nmain() -> spawn(fun() -> ok end), case x of ok -> 1 end.\n",
        ),
        (
            "x.erl",
            "-module(m).\n-export([f/1]).\n-type state() :: #{count := pos_integer()}.\n-spec f(integer()) -> integer().\nf(N) -> N * 2.\n",
        ),
        ("x.erl", "f(0) -> a;\n%% note\nf(1) -> b.\n"),
        ("x.erl", "%% Doc.\n-spec f() -> ok.\nf() -> ok.\n"),
        ("x.erl", "-define(M, foo(1)).\nf() -> ?M.\n"),
        ("x.erl", "-define(M(X), bar(X)).\nf() -> ?M(1).\n"),
        ("x.erl", "'my func'() -> ok.\n"),
        ("x.erl", "f(M) -> M:apply_it(1).\n"),
        ("x.erl", "f() -> {$a, $\\n, $(}.\n"),
        ("x.erl", "f(X) -> <<X:8, 1/binary>>.\n"),
        ("x.erl", "f(X) when is_integer(X) -> g(X).\n"),
        ("x.erl", "f() -> receive A -> A after 0 -> timeout end.\n"),
        ("x.erl", "-module('my mod').\nf() -> ok.\n"),
        ("x.erl", "f(S) -> S#state.count + 1.5.\n"),
        ("x.erl", "-spec f() -> lists:proplist().\nf() -> [].\n"),
        ("x.erl", "f() -> catch g().\n"),
        ("x.erl", "f({ok, X}) -> X; f(error) -> none.\n"),
        ("x.erl", "g() -> ok.\n-behaviour(gen_server).\n"),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.erl", "f() -> 1"),
        ("x.erl", "f() -> \"abc.\n"),
        ("x.erl", "f() -> [1.\n"),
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
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        crate::extract::fast::support::probe("erl", check);
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.#?:$|", check)
    }

    const COWBOY_ROOT: &str = ".cache/corpus-snapshots/76d04501919fb8781030b698e9efdb82bdc313c29e04746575b42b9259fcab3c/source/source";

    fn corpus_erlang_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "erl") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(COWBOY_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        let files = corpus_erlang_files();
        if files.is_empty() {
            return Err(format!("no Erlang corpus files under {COWBOY_ROOT}"));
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
        let files = corpus_erlang_files();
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
