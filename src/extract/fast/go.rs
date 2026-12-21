//! Go fast extractor (TASK 227): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/go.scm` plus engine assembly), or bails so
//! the engine runs unchanged. Bail is the only correct answer for anything the skim does not
//! understand with certainty: a syntax error, an unusual construct, an unterminated literal,
//! a match-limit risk (the engine cursor stops at 4096 matches; the skim bails well before),
//! a SQL-bearing string literal when `capture_sql` asks the engine's SQL post-parse to run
//! (that pass needs the syntax tree), an `embed` import (the tree-based `go:embed` scan), or
//! `capture_identities` (signature identities follow tree-sitter leaf boundaries).
//!
//! The skim mirrors the engine contract measured by the differential oracle in
//! `super::tests`: multi-name declarations bind and define only their last name, grouped
//! parameter names bind once, only the first short-var pair can bind, conversions are calls,
//! instantiations are type references, and builtin names drop out at assembly.

use std::collections::HashSet;

use super::lexer::{Lexer, Tok, Token};
use super::strip_comment;
use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, Ref, RefKind, SymKind,
};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

/// Extracts Go facts without a syntax tree, or returns `None` (bail) for the engine path.
/// `capture_sql` mirrors the dispatch: role Src/Test/Gen code files also scan string
/// literals for embedded SQL through a tree-walking post-parse.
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
    let tokens: Vec<Token> = Lexer::new(source).collect();
    if tokens.iter().any(|token| token.bad) {
        return None;
    }
    let literals: Vec<(usize, &str)> = if capture_sql {
        tokens
            .iter()
            .filter(|token| matches!(token.kind, Tok::Str | Tok::RawStr))
            .filter_map(|token| {
                let start = token.start as usize + 1;
                let end = (token.end as usize).saturating_sub(1);
                text.get(start..end).map(|inner| (start, inner))
            })
            .collect()
    } else {
        Vec::new()
    };
    if words_invalid(text, &tokens) {
        return None;
    }
    // The grammar errors on a file that ends right after a token with no newline
    // terminator (truncations); bail rather than complete.
    let last_code_end = tokens
        .iter()
        .rev()
        .find(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))
        .map(|t| t.end as usize);
    if let Some(end) = last_code_end
        && !text[end..].contains('\n')
    {
        return None;
    }
    let token_count = tokens.len();
    let mut skim = Skim {
        path,
        src: text,
        tokens,
        pos: 0,
        last_end: 0,
        last_line: 1,
        last_end_line: 1,
        in_clause: false,
        stop_compound: false,
        header_assign: false,
        package: None,
        defs: Vec::with_capacity(token_count / 12),
        refs: Vec::with_capacity(token_count / 3),
        bindings: Vec::with_capacity(token_count / 12),
        fields: Vec::with_capacity(token_count / 24),
        envs: Vec::new(),
        imports: Vec::new(),
        locals: Vec::with_capacity(token_count / 12),
        returns: Vec::with_capacity(token_count / 24),
        matches: 0,
        embed: false,
        peek_pos: std::cell::Cell::new(usize::MAX),
        peek_idx: std::cell::Cell::new([0; 3]),
    };
    skim.file().ok()?;
    if skim.embed {
        return None;
    }
    let mut parsed = skim.assemble(path, hooks);
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

fn token_text<'a>(src: &'a str, token: &Token) -> &'a str {
    src.get(token.start as usize..token.end as usize)
        .unwrap_or_default()
}

/// Go identifiers are unicode letters or `_`, then letters, digits, or `_`. Words the lexer
/// accepted through non-ASCII bytes must satisfy that here, or the file bails.
fn words_invalid(text: &str, tokens: &[Token]) -> bool {
    tokens.iter().any(|token| {
        token.kind == Tok::Word
            && !token_text(text, token).is_ascii()
            && !token_text(text, token)
                .chars()
                .enumerate()
                .all(|(index, ch)| {
                    ch == '_' || ch.is_alphanumeric() && (index > 0 || ch.is_alphabetic())
                })
    })
}

type SkimResult<T> = Result<T, ()>;

struct Def {
    kind: SymKind,
    name: String,
    name_start: usize,
    start: usize,
    end: usize,
    end_line: u32,
    owner: Option<String>,
    body_brace: Option<usize>,
    doc: String,
}

#[derive(Clone)]
struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    byte: usize,
    line: u32,
    arity: u8,
}

struct RawBind {
    scope_byte: usize,
    name: String,
    type_name: String,
    call: bool,
    declared: bool,
    line: u32,
    visibility: Option<(usize, usize)>,
}

struct RawField {
    byte: usize,
    name: String,
    type_name: String,
}

struct RawEnv {
    name: String,
    byte: usize,
    line: u32,
}

/// Root expression form, for the value-position patterns of `queries/go.scm`.
#[derive(Clone)]
enum Shape {
    Ident { byte: usize },
    Selector { start: usize, name_byte: usize },
    Call { start: usize, end: usize },
    Composite { type_start: usize, type_end: usize },
    UnaryComposite { type_start: usize, type_end: usize },
    Other,
}

#[derive(Clone)]
enum PostfixHead {
    Ident {
        byte: usize,
        end: usize,
    },
    Selector {
        start: usize,
        name_byte: usize,
        name_end: usize,
        simple: bool,
    },
    Generic {
        start: usize,
    },
    Paren {
        start: usize,
        end: usize,
    },
    TypeExpr {
        info: TypeInfo,
    },
    Other {
        start: usize,
    },
}

impl PostfixHead {
    fn start(&self) -> usize {
        match self {
            PostfixHead::Ident { byte, .. } => *byte,
            PostfixHead::Selector { start, .. } => *start,
            PostfixHead::Generic { start, .. } => *start,
            PostfixHead::Paren { start, .. } => *start,
            PostfixHead::TypeExpr { info } => info.start,
            PostfixHead::Other { start } => *start,
        }
    }
}

#[derive(Clone)]
struct TypeInfo {
    start: usize,
    end: usize,
    is_map: bool,
    body_brace: Option<usize>,
    first_ref: Option<usize>,
    /// The whole type is one type name (bare or qualified), type arguments included.
    plain: bool,
    /// The whole type is `*` plus one such name.
    pointer_plain: bool,
    generic_argc: u8,
}

#[derive(Clone, Copy)]
struct Snapshot {
    pos: usize,
    refs: usize,
    bindings: usize,
    locals: usize,
    matches: usize,
    last_end: usize,
    last_line: u32,
    last_end_line: u32,
    in_clause: bool,
    header_assign: bool,
    defs: usize,
    fields: usize,
    envs: usize,
}

struct ParamElem {
    type_range: Option<(usize, usize)>,
}

struct Skim<'a> {
    path: &'a str,
    src: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    last_end: usize,
    last_line: u32,
    last_end_line: u32,
    in_clause: bool,
    stop_compound: bool,
    header_assign: bool,
    package: Option<String>,
    defs: Vec<Def>,
    refs: Vec<RawRef>,
    bindings: Vec<RawBind>,
    fields: Vec<RawField>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    locals: Vec<(usize, String)>,
    returns: Vec<(usize, String)>,
    matches: usize,
    embed: bool,
    peek_pos: std::cell::Cell<usize>,
    peek_idx: std::cell::Cell<[usize; 3]>,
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
        self.src.get(start..end).unwrap_or_default()
    }

    fn at_eof(&self) -> bool {
        self.peek_code().is_none()
    }

    /// The next three code-token indices at the cursor (stored plus one, zero
    /// for none), cached per cursor position: statement dispatch peeks the
    /// same tokens many times before consuming any.
    fn peek_indices(&self) -> [usize; 3] {
        if self.peek_pos.get() == self.pos {
            return self.peek_idx.get();
        }
        let mut found = [0usize; 3];
        let mut slot = 0;
        let mut index = self.pos;
        while slot < 3 && index < self.tokens.len() {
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

    fn next_code(&mut self) -> SkimResult<Token> {
        while let Some(token) = self.tokens.get(self.pos) {
            self.pos += 1;
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            self.last_end = token.end as usize;
            self.last_line = token.line;
            // Only a raw string can span lines among code tokens.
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

    fn at_word(&self, word: &str) -> bool {
        self.peek_code()
            .is_some_and(|token| token.kind == Tok::Word && self.text(token) == word)
    }

    fn eat_punct(&mut self, byte: u8) -> bool {
        if self.at_punct(byte) {
            let _ = self.next_code();
            true
        } else {
            false
        }
    }

    fn eat_word(&mut self, word: &str) -> bool {
        if self.at_word(word) {
            let _ = self.next_code();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, byte: u8) -> SkimResult<Token> {
        if self.at_punct(byte) {
            self.next_code()
        } else {
            Err(())
        }
    }

    fn expect_word(&mut self) -> SkimResult<Token> {
        match self.peek_code() {
            // Keywords are never names in the grammar; accepting one here would
            // misread a bare type (a `map` result, say) as a named element.
            Some(token)
                if token.kind == Tok::Word
                    && !matches!(
                        self.text(token),
                        "break"
                            | "case"
                            | "chan"
                            | "const"
                            | "continue"
                            | "default"
                            | "defer"
                            | "else"
                            | "fallthrough"
                            | "for"
                            | "func"
                            | "go"
                            | "goto"
                            | "if"
                            | "import"
                            | "interface"
                            | "map"
                            | "package"
                            | "range"
                            | "return"
                            | "select"
                            | "struct"
                            | "switch"
                            | "type"
                            | "var"
                    ) =>
            {
                self.next_code()
            }
            _ => Err(()),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            pos: self.pos,
            refs: self.refs.len(),
            bindings: self.bindings.len(),
            locals: self.locals.len(),
            matches: self.matches,
            last_end: self.last_end,
            last_line: self.last_line,
            last_end_line: self.last_end_line,
            in_clause: self.in_clause,
            header_assign: self.header_assign,
            defs: self.defs.len(),
            fields: self.fields.len(),
            envs: self.envs.len(),
        }
    }

    fn rollback(&mut self, snap: Snapshot) {
        self.pos = snap.pos;
        self.refs.truncate(snap.refs);
        self.bindings.truncate(snap.bindings);
        self.locals.truncate(snap.locals);
        self.matches = snap.matches;
        self.last_end = snap.last_end;
        self.last_line = snap.last_line;
        self.last_end_line = snap.last_end_line;
        self.in_clause = snap.in_clause;
        self.header_assign = snap.header_assign;
        self.defs.truncate(snap.defs);
        self.fields.truncate(snap.fields);
        self.envs.truncate(snap.envs);
    }

    /// Whole file: package clause, then top-level declarations to EOF.
    fn file(&mut self) -> SkimResult<()> {
        while self
            .tokens
            .get(self.pos)
            .is_some_and(|token| matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        {
            self.pos += 1;
        }
        if !self.eat_word("package") {
            return Err(());
        }
        let name = self.expect_word()?;
        self.package = Some(self.text(&name).to_owned());
        self.bump()?;
        let mut terminated = true;
        while !self.at_eof() {
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }
            if self.at_word("import") {
                self.import_decl()?;
            } else if self.at_word("func") {
                self.func_decl()?;
            } else if self.at_word("type") {
                let kw = self.next_code()?;
                self.type_decl(kw.start as usize)?;
            } else if self.at_word("var") || self.at_word("const") {
                let top = self.at_word("var");
                let kw = self.next_code()?;
                self.var_const_decl(top, true, kw.start as usize)?;
            } else {
                return Err(());
            }
            terminated = false;
        }
        Ok(())
    }

    fn import_decl(&mut self) -> SkimResult<()> {
        self.next_code()?; // `import`
        let grouped = self.eat_punct(b'(');
        let mut terminated = true;
        loop {
            if grouped && self.eat_punct(b')') {
                break;
            }
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }
            let start = self.peek_code().copied().ok_or(())?;
            let alias = if start.kind == Tok::Word {
                let token = self.next_code()?;
                Some(self.text(&token).to_owned())
            } else if self.at_punct(b'.') {
                self.next_code()?;
                Some(".".to_owned())
            } else {
                None
            };
            let path_token = self.peek_code().copied().ok_or(())?;
            if !matches!(path_token.kind, Tok::Str | Tok::RawStr) {
                return Err(());
            }
            self.next_code()?;
            let spec = engine::unquote(self.text(&path_token)).to_owned();
            // The embed check compares the unescaped path, as the engine's
            // `go:embed` scan does (`"em\x62ed"` imports embed too).
            if super::super::go_embed::literal(self.text(&path_token)).as_deref()
                == Some(b"embed".as_slice())
            {
                self.embed = true;
            }
            self.imports.push(Import {
                spec: spec.into(),
                alias: alias.map(crate::domain::name::Name::from),
                names: Vec::new(),
                line: start.line,
                reexport: false,
                type_only: false,
            });
            self.bump()?;
            terminated = false;
            if !grouped {
                break;
            }
        }
        Ok(())
    }

    fn emit_ref(&mut self, raw: RawRef) -> SkimResult<()> {
        self.bump()?;
        self.refs.push(raw);
        Ok(())
    }

    /// The qualifier text of a selector reference over operand tokens `[start, end)`: the
    /// operand's source text, with a Go composite-literal receiver reduced to its nominal
    /// type (mirrors `composite_receiver_type` plus the engine's clip). Parenthesized and
    /// `&`-prefixed operands unwrap first; only a plain, qualified, or generic type head
    /// before the literal's `{` reduces, anything else keeps the whole operand text.
    fn qualifier_text(&self, start: usize, end: usize) -> String {
        let fallback = |tokens: &[&Token]| -> String {
            let raw = self.slice(start, end);
            if raw.len() > 80
                && raw.chars().nth(80).is_some()
                && let Some(tagged) = self.chain_tag(tokens)
            {
                return tagged;
            }
            crate::domain::facts::clip_space(&crate::domain::facts::normalize_space(raw), 80)
        };
        // The operand's tokens are a contiguous slice; jump straight to it
        // instead of scanning the whole file's tokens per call.
        let begin = self
            .tokens
            .partition_point(|token| (token.start as usize) < start);
        let mut code: Vec<&Token> = Vec::new();
        for token in &self.tokens[begin..] {
            if (token.end as usize) > end {
                break;
            }
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                code.push(token);
            }
        }
        let mut from = 0usize;
        // Unwrap whole-operand parentheses and a leading `&`.
        loop {
            if code.len().saturating_sub(from) >= 2 {
                let first = code[from];
                let last = code[code.len() - 1];
                if first.kind == Tok::Punct
                    && self.slice(first.start as usize, first.end as usize) == "("
                    && last.kind == Tok::Punct
                    && self.slice(last.start as usize, last.end as usize) == ")"
                {
                    from += 1;
                    continue;
                }
                if first.kind == Tok::Punct
                    && self.slice(first.start as usize, first.end as usize) == "&"
                {
                    from += 1;
                    continue;
                }
            }
            break;
        }
        let rest = &code[from..];
        // The literal head must be the whole remaining operand up to its `{`.
        let brace = rest.iter().position(|token| {
            token.kind == Tok::Punct && self.slice(token.start as usize, token.end as usize) == "{"
        });
        let Some(brace) = brace else {
            return fallback(rest);
        };
        let head = &rest[..brace];
        let nominal_end = |tokens: &[&Token]| -> Option<usize> {
            // Plain, qualified, or generic type head; returns the nominal name end byte.
            let is_word = |token: &Token| token.kind == Tok::Word;
            let is_punct = |token: &Token, byte: u8| {
                token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == byte
            };
            if tokens.len() == 1 && is_word(tokens[0]) {
                return Some(tokens[0].end as usize);
            }
            if tokens.len() == 3
                && is_word(tokens[0])
                && is_punct(tokens[1], b'.')
                && is_word(tokens[2])
            {
                return Some(tokens[2].end as usize);
            }
            if tokens.len() >= 3 && is_word(tokens[0]) && is_punct(tokens[1], b'[') {
                // Generic instantiation: the nominal type is the head word alone.
                let mut depth = 0i32;
                for token in &tokens[1..] {
                    if is_punct(token, b'[') {
                        depth += 1;
                    } else if is_punct(token, b']') {
                        depth -= 1;
                        if depth == 0 {
                            return Some(tokens[0].end as usize);
                        }
                    }
                }
            }
            None
        };
        match nominal_end(head) {
            Some(end) => crate::domain::facts::clip_space(
                &crate::domain::facts::normalize_space(self.slice(head[0].start as usize, end)),
                80,
            ),
            None => fallback(rest),
        }
    }

    /// The engine's tagged-chain qualifier for an over-budget operand: head-first
    /// `silphscope:chain:` steps when the operand is a pure member/call chain of
    /// chain-step names (mirrors `tagged_chain` in the engine).
    fn chain_tag(&self, tokens: &[&Token]) -> Option<String> {
        fn is_step(text: &str) -> bool {
            !text.is_empty()
                && text.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(byte, b'_' | b'#' | b'$' | b':')
                        || byte >= 0x80
                })
        }
        fn punct(token: &Token, text: &str, src: &[u8]) -> bool {
            token.kind == Tok::Punct
                && src[token.start as usize..token.end as usize] == *text.as_bytes()
        }
        fn skip_balanced(
            tokens: &[&Token],
            mut index: usize,
            open: &str,
            close: &str,
            src: &[u8],
        ) -> Option<usize> {
            if tokens.get(index).is_none_or(|t| !punct(t, open, src)) {
                return None;
            }
            let mut depth = 0usize;
            while let Some(token) = tokens.get(index) {
                if punct(token, open, src) {
                    depth += 1;
                } else if punct(token, close, src) {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                index += 1;
            }
            None
        }
        let src = self.src.as_bytes();
        let first = tokens.first()?;
        if first.kind != Tok::Word {
            return None;
        }
        let mut steps: Vec<(String, bool)> = Vec::new();
        let mut index = 1usize;
        let mut head_call = false;
        if tokens.get(index).is_some_and(|t| punct(t, "[", src)) {
            index = skip_balanced(tokens, index, "[", "]", src)?;
            if tokens.get(index).is_some_and(|t| punct(t, "(", src)) {
                index = skip_balanced(tokens, index, "(", ")", src)?;
                head_call = true;
            }
            // Otherwise the head is indexed (`stmts[i].Pos()`): containers already collapse to
            // their element type, so the chain continues unchanged.
        } else if tokens.get(index).is_some_and(|t| punct(t, "(", src)) {
            index = skip_balanced(tokens, index, "(", ")", src)?;
            head_call = true;
        }
        steps.push((self.text(first).to_owned(), head_call));
        while let Some(token) = tokens.get(index) {
            if !punct(token, ".", src) {
                break;
            }
            let name = tokens.get(index + 1)?;
            if name.kind != Tok::Word {
                return None;
            }
            index += 2;
            let mut call = false;
            if tokens.get(index).is_some_and(|t| punct(t, "[", src)) {
                index = skip_balanced(tokens, index, "[", "]", src)?;
            }
            if tokens.get(index).is_some_and(|t| punct(t, "(", src)) {
                index = skip_balanced(tokens, index, "(", ")", src)?;
                call = true;
            }
            steps.push((self.text(name).to_owned(), call));
        }
        if index != tokens.len() || steps.len() < 2 || steps.len() > 32 {
            return None;
        }
        if !steps.iter().all(|(name, _)| is_step(name)) {
            return None;
        }
        let mut tagged = String::from(crate::domain::facts::CHAIN_QUALIFIER_PREFIX);
        for (position, (name, call)) in steps.iter().enumerate() {
            if position > 0 {
                tagged.push(',');
            }
            tagged.push_str(name);
            if *call {
                tagged.push_str("()");
            }
        }
        Some(tagged)
    }

    /// Byte range of a selector operand: from its first token to the token before the
    /// field name (the `.` excluded).
    fn operand_range(&self, start: usize, name_byte: usize) -> (usize, usize) {
        let Some(index) = self.token_index_at(name_byte) else {
            return (start, name_byte);
        };
        let mut cursor = index;
        while cursor > 0 {
            cursor -= 1;
            let token = &self.tokens[cursor];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            if token.kind == Tok::Punct && self.src.as_bytes()[token.start as usize] == b'.' {
                continue;
            }
            return (start, token.end as usize);
        }
        (start, name_byte)
    }

    /// Emits the value reference a direct-child identifier or selector earns in the
    /// argument, return, assignment, and literal-element positions of `queries/go.scm`.
    /// Returns whether a reference was emitted.
    fn emit_value(&mut self, shape: &Shape, allow_selector: bool) -> SkimResult<bool> {
        match shape {
            Shape::Ident { byte } => {
                let token = self.token_at(*byte);
                let name = token.map_or_else(String::new, |t| self.text(t).to_owned());
                let line = token.map_or(1, |t| t.line);
                self.emit_ref(RawRef {
                    kind: RefKind::Value,
                    name,
                    qualifier: None,
                    byte: *byte,
                    line,
                    arity: crate::domain::facts::NO_ARITY,
                })?;
                Ok(true)
            }
            Shape::Selector { start, name_byte } if allow_selector => {
                let (op_start, op_end) = self.operand_range(*start, *name_byte);
                let qualifier = self.qualifier_text(op_start, op_end);
                let token = self.token_at(*name_byte);
                let name = token.map_or_else(String::new, |t| self.text(t).to_owned());
                let line = token.map_or(1, |t| t.line);
                self.emit_ref(RawRef {
                    kind: RefKind::Value,
                    name,
                    qualifier: Some(qualifier),
                    byte: *name_byte,
                    line,
                    arity: crate::domain::facts::NO_ARITY,
                })?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn token_at(&self, byte: usize) -> Option<&Token> {
        self.token_index_at(byte).map(|index| &self.tokens[index])
    }

    fn token_index_at(&self, byte: usize) -> Option<usize> {
        // Token starts are unique and increasing, so a binary search replaces
        // the per-reference linear scan that made large files quadratic.
        let index = self
            .tokens
            .partition_point(|token| (token.start as usize) < byte);
        match self.tokens.get(index) {
            Some(token) if token.start as usize == byte => Some(index),
            _ => None,
        }
    }

    /// Whether the next code token can start a type in result position.
    fn type_start_ahead(&self) -> bool {
        match self.peek_code() {
            Some(token) if token.kind == Tok::Word => true,
            Some(token) if token.kind == Tok::Punct => {
                matches!(
                    self.src.as_bytes()[token.start as usize],
                    b'*' | b'[' | b'<' | b'~' | b'-'
                )
            }
            _ => false,
        }
    }

    fn emit_type_ref(
        &mut self,
        name: String,
        qualifier: Option<String>,
        token: &Token,
    ) -> SkimResult<usize> {
        self.bump()?;
        let index = self.refs.len();
        self.refs.push(RawRef {
            kind: RefKind::Type,
            name,
            qualifier,
            byte: token.start as usize,
            line: token.line,
            arity: crate::domain::facts::NO_ARITY,
        });
        Ok(index)
    }

    /// Parses a type expression, emitting a type reference for every type identifier in it.
    fn parse_type(&mut self) -> SkimResult<TypeInfo> {
        let start_tok = self.peek_code().copied().ok_or(())?;
        let start = start_tok.start as usize;
        let plain = |end: usize, first_ref: Option<usize>| TypeInfo {
            start,
            end,
            is_map: false,
            body_brace: None,
            first_ref,
            plain: false,
            pointer_plain: false,
            generic_argc: 0,
        };
        if self.eat_punct(b'~') {
            let inner = self.parse_type()?;
            return Ok(TypeInfo {
                start,
                end: inner.end,
                first_ref: inner.first_ref,
                ..plain(inner.end, inner.first_ref)
            });
        }
        if self.eat_punct(b'*') {
            let inner = self.parse_type()?;
            return Ok(TypeInfo {
                pointer_plain: inner.plain,
                generic_argc: inner.generic_argc,
                start,
                end: inner.end,
                first_ref: inner.first_ref,
                ..plain(inner.end, inner.first_ref)
            });
        }
        if self.at_punct(b'<')
            && self.peek_code2().is_some_and(|t| self.text(t) == "-")
            && self
                .peek_code3()
                .is_some_and(|t| t.kind == Tok::Word && self.text(t) == "chan")
        {
            self.next_code()?;
            self.next_code()?;
            self.next_code()?;
            let inner = self.parse_type()?;
            return Ok(TypeInfo {
                start,
                end: inner.end,
                first_ref: inner.first_ref,
                ..plain(inner.end, inner.first_ref)
            });
        }
        if self.eat_word("chan") {
            if self.at_punct(b'<') {
                self.next_code()?;
                self.expect_punct(b'-')?;
            }
            let inner = self.parse_type()?;
            return Ok(TypeInfo {
                start,
                end: inner.end,
                first_ref: inner.first_ref,
                ..plain(inner.end, inner.first_ref)
            });
        }
        if self.eat_word("map") {
            self.expect_punct(b'[')?;
            let _key = self.parse_type()?;
            self.expect_punct(b']')?;
            let value = self.parse_type()?;
            return Ok(TypeInfo {
                is_map: true,
                start,
                end: value.end,
                first_ref: value.first_ref,
                ..plain(value.end, value.first_ref)
            });
        }
        if self.eat_word("func") {
            if self.at_punct(b'[') {
                self.parse_type_params()?;
            }
            self.parse_params()?;
            let end = match self.parse_result_list()? {
                Some((_, end)) => end,
                None => self.last_end,
            };
            return Ok(TypeInfo {
                start,
                end,
                ..plain(end, None)
            });
        }
        if self.at_word("struct") {
            self.next_code()?;
            let brace = self.expect_punct(b'{')?;
            self.parse_struct_fields()?;
            self.expect_punct(b'}')?;
            return Ok(TypeInfo {
                body_brace: Some(brace.start as usize),
                start,
                end: self.last_end,
                ..plain(self.last_end, None)
            });
        }
        if self.at_word("interface") {
            self.next_code()?;
            let brace = self.expect_punct(b'{')?;
            self.parse_interface_body()?;
            self.expect_punct(b'}')?;
            return Ok(TypeInfo {
                body_brace: Some(brace.start as usize),
                start,
                end: self.last_end,
                ..plain(self.last_end, None)
            });
        }
        if self.at_punct(b'[') {
            self.next_code()?;
            if !self.eat_punct(b']') {
                if self.at_punct(b'.')
                    && self.peek_code2().is_some_and(|t| self.text(t) == ".")
                    && self.peek_code3().is_some_and(|t| self.text(t) == ".")
                {
                    self.next_code()?;
                    self.next_code()?;
                    self.next_code()?;
                } else {
                    self.parse_expr(false)?;
                }
                self.expect_punct(b']')?;
            }
            let elem = self.parse_type()?;
            return Ok(TypeInfo {
                start,
                end: elem.end,
                first_ref: elem.first_ref,
                ..plain(elem.end, elem.first_ref)
            });
        }
        if self.eat_punct(b'(') {
            let inner = self.parse_type()?;
            self.expect_punct(b')')?;
            return Ok(TypeInfo {
                start,
                end: self.last_end,
                first_ref: inner.first_ref,
                ..plain(self.last_end, inner.first_ref)
            });
        }
        if start_tok.kind == Tok::Word {
            let head = self.next_code()?;
            let (first_ref, mut info_end) = if self.at_punct(b'.')
                && self.same_line_cont()
                && self.peek_code2().is_some_and(|t| t.kind == Tok::Word)
            {
                self.next_code()?;
                let name_tok = self.next_code()?;
                let qualifier = crate::domain::facts::clip_space(self.text(&head), 80);
                let index = self.emit_type_ref(
                    self.text(&name_tok).to_owned(),
                    Some(qualifier),
                    &name_tok,
                )?;
                (Some(index), name_tok.end as usize)
            } else {
                let index = self.emit_type_ref(self.text(&head).to_owned(), None, &head)?;
                (Some(index), head.end as usize)
            };
            let plain_flag = first_ref.is_some();
            let mut argc = 0u8;
            if self.at_punct(b'[') && self.same_line_cont() {
                argc = self.parse_type_args()?;
                info_end = self.last_end;
            }
            return Ok(TypeInfo {
                start,
                end: info_end,
                body_brace: None,
                first_ref,
                plain: plain_flag,
                pointer_plain: false,
                generic_argc: argc,
                is_map: false,
            });
        }
        Err(())
    }

    fn parse_type_or_union(&mut self) -> SkimResult<TypeInfo> {
        let first = self.parse_type()?;
        let mut last = first.clone();
        while self.eat_punct(b'|') {
            last = self.parse_type()?;
        }
        Ok(TypeInfo {
            end: last.end,
            plain: false,
            pointer_plain: false,
            ..first
        })
    }

    fn parse_type_args(&mut self) -> SkimResult<u8> {
        self.expect_punct(b'[')?;
        let mut count = 0u8;
        loop {
            if self.eat_punct(b']') {
                if count == 0 {
                    return Err(());
                }
                break;
            }
            self.parse_type_or_union()?;
            count = count.saturating_add(1);
            if self.eat_punct(b',') {
                continue;
            }
            self.expect_punct(b']')?;
            break;
        }
        Ok(count)
    }

    /// Result list of a function type or declaration: a parenthesized parameter list
    /// (named results bind) or one bare type. Returns the (start, end) byte range.
    fn parse_result_list(&mut self) -> SkimResult<Option<(usize, usize)>> {
        // Go inserts a semicolon at a line break after `)`, so a result must start on the
        // parameter list's closing line.
        let same_line = self
            .peek_code()
            .is_some_and(|token| token.line == self.last_line);
        if same_line && self.at_punct(b'(') {
            let start_tok = self.peek_code().copied().ok_or(())?;
            self.parse_params()?;
            return Ok(Some((start_tok.start as usize, self.last_end)));
        }
        if same_line && self.type_start_ahead() {
            let info = self.parse_type()?;
            return Ok(Some((info.start, info.end)));
        }
        Ok(None)
    }

    /// One parenthesized parameter list: named elements bind once under their last name
    /// (later names win by primary-node merge) and every name is a local; unnamed elements
    /// are bare types. Returns the elements for receiver and result handling.
    fn parse_params(&mut self) -> SkimResult<Vec<ParamElem>> {
        self.expect_punct(b'(')?;
        let mut elems = Vec::new();
        loop {
            if self.eat_punct(b')') {
                break;
            }
            let elem_start_tok = self.peek_code().copied().ok_or(())?;
            let elem_start = elem_start_tok.start as usize;
            // Variadic with no name: `...T`.
            if self.at_punct(b'.')
                && self.peek_code2().is_some_and(|t| self.text(t) == ".")
                && self.peek_code3().is_some_and(|t| self.text(t) == ".")
            {
                self.next_code()?;
                self.next_code()?;
                self.next_code()?;
                let info = self.parse_type()?;
                elems.push(ParamElem {
                    type_range: Some((info.start, info.end)),
                });
            } else {
                // Scan a candidate name group: Word (',' Word)*.
                let snap = self.snapshot();
                let mut names: Vec<(usize, String)> = Vec::new();
                let scan_ok = (|| -> SkimResult<bool> {
                    loop {
                        let word = self.expect_word()?;
                        names.push((word.start as usize, self.text(&word).to_owned()));
                        if self.at_punct(b',')
                            && self.peek_code2().is_some_and(|t| t.kind == Tok::Word)
                        {
                            self.next_code()?;
                            continue;
                        }
                        break;
                    }
                    Ok(true)
                })();
                let mut named = scan_ok.is_ok()
                    && !self.at_punct(b')')
                    && !self.at_punct(b',')
                    && !(self.at_punct(b'.')
                        && !(self.peek_code2().is_some_and(|t| self.text(t) == ".")
                            && self.peek_code3().is_some_and(|t| self.text(t) == ".")));
                if named && self.at_punct(b'[') {
                    // An unnamed generic instantiation as the element type
                    // (`NodeTag[T]` receiver or result): the bracket list plus a
                    // following comma or close ends the element, so the scanned
                    // word is the type head, not a name.
                    let snap_generic = self.snapshot();
                    let generic_ok = self.spec_type_args().is_ok()
                        && (self.at_punct(b',') || self.at_punct(b')'));
                    self.rollback(snap_generic);
                    if generic_ok {
                        named = false;
                    }
                }
                if named {
                    let variadic = self.at_punct(b'.')
                        && self.peek_code2().is_some_and(|t| self.text(t) == ".")
                        && self.peek_code3().is_some_and(|t| self.text(t) == ".");
                    if variadic {
                        self.next_code()?;
                        self.next_code()?;
                        self.next_code()?;
                    }
                    // The type starts on the last name's line; a newline there is a
                    // grammar error (semicolon insertion), so bail to the engine.
                    if self.peek_code().is_some_and(|t| t.line != self.last_line) {
                        return Err(());
                    }
                    let info = self.parse_type()?;
                    let type_range = Some((info.start, info.end));
                    if !variadic {
                        for (byte, name) in &names {
                            self.locals.push((*byte, name.clone()));
                        }
                    }
                    let (_, last_name) = names.last().cloned().ok_or(())?;
                    let type_name =
                        engine::declared_type(self.path, self.slice(info.start, info.end))
                            .unwrap_or_else(|| crate::domain::facts::PATTERN_BINDING.to_owned());
                    self.bindings.push(RawBind {
                        scope_byte: elem_start,
                        name: last_name,
                        type_name,
                        call: false,
                        declared: true,
                        line: elem_start_tok.line,
                        visibility: None,
                    });
                    self.bump()?;
                    elems.push(ParamElem { type_range });
                } else {
                    self.rollback(snap);
                    let info = self.parse_type()?;
                    elems.push(ParamElem {
                        type_range: Some((info.start, info.end)),
                    });
                }
            }
            if self.eat_punct(b',') {
                continue;
            }
            if self.eat_punct(b')') {
                break;
            }
            return Err(());
        }
        Ok(elems)
    }

    /// Type parameter list `[T Constraint, U ...]`; names emit nothing (they are not
    /// type identifiers), constraints emit their type references.
    fn parse_type_params(&mut self) -> SkimResult<()> {
        self.expect_punct(b'[')?;
        loop {
            if self.eat_punct(b']') {
                break;
            }
            self.expect_word()?;
            while self.at_punct(b',') && self.peek_code2().is_some_and(|t| t.kind == Tok::Word) {
                self.next_code()?;
                self.expect_word()?;
            }
            self.bump()?;
            self.parse_type_or_union()?;
            if self.eat_punct(b',') {
                continue;
            }
            self.expect_punct(b']')?;
            break;
        }
        Ok(())
    }

    /// Turns the first reference of a plain embedded type into an inherit reference,
    /// mirroring the struct and interface embedding patterns.
    fn adjust_embed(&mut self, info: &TypeInfo) {
        if !(info.plain || info.pointer_plain) {
            return;
        }
        if let Some(index) = info.first_ref
            && let Some(raw) = self.refs.get_mut(index)
        {
            raw.kind = RefKind::Inherit;
            raw.arity = info.generic_argc;
        }
    }

    fn parse_struct_fields(&mut self) -> SkimResult<()> {
        let mut terminated = true;
        loop {
            if self.at_punct(b'}') {
                break;
            }
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if self.at_eof() {
                return Err(());
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }

            let snap = self.snapshot();
            // Candidate field names or an embedded type.
            let mut names: Vec<(usize, String)> = Vec::new();
            let mut scan_ok = true;
            loop {
                match self.peek_code() {
                    Some(token) if token.kind == Tok::Word => {
                        let word = self.next_code()?;
                        names.push((word.start as usize, self.text(&word).to_owned()));
                    }
                    _ => {
                        scan_ok = false;
                        break;
                    }
                }
                if self.at_punct(b',') && self.peek_code2().is_some_and(|t| t.kind == Tok::Word) {
                    self.next_code()?;
                    continue;
                }
                break;
            }
            // A generic instantiation glued to the word is an embedded type (`Box[int]`);
            // a spaced bracket starts an array field type (`X [3]int`).
            let glued_bracket = self.at_punct(b'[')
                && names.last().is_some_and(|(byte, _)| {
                    self.token_at(*byte).is_some_and(|token| {
                        token.end as usize
                            == self
                                .peek_code()
                                .map_or(usize::MAX, |next| next.start as usize)
                    })
                });
            let embedded = !scan_ok
                || names.is_empty()
                || self.at_punct(b';')
                || self.at_punct(b'}')
                || self.at_punct(b',')
                || self.at_punct(b'.')
                || glued_bracket;
            if embedded {
                self.rollback(snap);
                let info = self.parse_type()?;
                if !(info.plain || info.pointer_plain) {
                    // An embedded field is a type name, a qualified type name or a
                    // pointer to one (`T`, `pkg.T`, `*T`); anything else (`[]T`,
                    // `map[K]V`) can never be valid Go here.
                    return Err(());
                }
                self.adjust_embed(&info);
                terminated = false;
                continue;
            }
            let info = self.parse_type()?;
            if matches!(
                self.peek_code().map(|t| t.kind),
                Some(Tok::Str | Tok::RawStr)
            ) {
                self.next_code()?;
            }
            let type_name = engine::declared_type(self.path, self.slice(info.start, info.end))
                .unwrap_or_default();
            for (byte, name) in names {
                self.fields.push(RawField {
                    byte,
                    name,
                    type_name: type_name.clone(),
                });
                self.bump()?;
            }
            terminated = false;
        }
        Ok(())
    }

    fn parse_interface_body(&mut self) -> SkimResult<()> {
        let mut terminated = true;
        loop {
            if self.at_punct(b'}') {
                break;
            }
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if self.at_eof() {
                return Err(());
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }

            let is_method = self.peek_code().is_some_and(|t| t.kind == Tok::Word)
                && self
                    .peek_code2()
                    .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == "(");
            if is_method {
                let name_tok = self.expect_word()?;
                self.parse_params()?;
                self.parse_result_list()?;
                self.bump()?;
                self.defs.push(Def {
                    kind: SymKind::Method,
                    name: self.text(&name_tok).to_owned(),
                    name_start: name_tok.start as usize,
                    start: name_tok.start as usize,
                    end: self.last_end,
                    end_line: self.last_end_line,
                    owner: None,
                    body_brace: None,
                    doc: self.doc_comment(name_tok.start as usize),
                });
            } else {
                loop {
                    let info = self.parse_type()?;
                    self.adjust_embed(&info);
                    if !self.eat_punct(b'|') {
                        break;
                    }
                }
            }
            terminated = false;
        }
        Ok(())
    }

    fn parse_expr(&mut self, in_header: bool) -> SkimResult<Shape> {
        let mut shape = self.parse_unary(in_header)?;
        while self.consume_binary_op() {
            self.parse_unary(in_header)?;
            shape = Shape::Other;
        }
        Ok(shape)
    }

    /// Whether the tokens at the cursor form a compound assignment operator
    /// (`+=`, `<<=`, `&^=`, ...), which ends a statement's left-hand side.
    fn compound_assign_ahead(&self) -> bool {
        let Some(first) = self.peek_code() else {
            return false;
        };
        if first.kind != Tok::Punct {
            return false;
        }
        let byte0 = self.src.as_bytes()[first.start as usize];
        let byte1 = self
            .peek_code2()
            .filter(|t| t.kind == Tok::Punct)
            .map_or(0, |t| self.src.as_bytes()[t.start as usize]);
        if (byte0 == b'+' || byte0 == b'-') && byte1 == byte0 {
            // Inc/dec statement ending the left-hand side.
            return true;
        }
        if matches!(byte0, b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^') && byte1 == b'=' {
            return true;
        }
        if (byte0 == b'<' || byte0 == b'>') && byte1 == byte0 {
            return self
                .peek_code3()
                .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == "=");
        }
        if byte0 == b'&' && byte1 == b'^' {
            return self
                .peek_code3()
                .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == "=");
        }
        false
    }

    /// Consumes one binary operator (including the channel send `<-`), from single-byte
    /// punctuation tokens.
    /// Whether the next code token continues the current expression on the same
    /// line (Go inserts a semicolon at a newline after a complete operand, so a
    /// postfix or binary operator on a later line starts a new statement).
    fn same_line_cont(&self) -> bool {
        self.peek_code()
            .is_some_and(|t| t.line == self.last_end_line)
    }

    fn consume_binary_op(&mut self) -> bool {
        if self.stop_compound && self.compound_assign_ahead() {
            return false;
        }
        let Some(first) = self.peek_code() else {
            return false;
        };
        if first.line != self.last_end_line {
            return false;
        }
        if first.kind != Tok::Punct {
            return false;
        }
        let byte = self.src.as_bytes()[first.start as usize];
        let second = self.peek_code2().filter(|t| t.kind == Tok::Punct);
        let second_byte = second.map_or(0, |t| self.src.as_bytes()[t.start as usize]);
        let two = match byte {
            b'|' => second_byte == b'|',
            b'&' => second_byte == b'&' || second_byte == b'^',
            b'=' => second_byte == b'=',
            b'!' => second_byte == b'=',
            b'<' => matches!(second_byte, b'=' | b'<' | b'-'),
            b'>' => matches!(second_byte, b'=' | b'>'),
            _ => false,
        };
        let one = matches!(
            byte,
            b'|' | b'&' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%' | b'^'
        );
        if two {
            let _ = self.next_code();
            let _ = self.next_code();
            true
        } else if one {
            let _ = self.next_code();
            true
        } else {
            false
        }
    }

    fn parse_unary(&mut self, in_header: bool) -> SkimResult<Shape> {
        if self.at_punct(b'<')
            && self
                .peek_code2()
                .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == "-")
        {
            self.next_code()?;
            self.next_code()?;
            self.parse_unary(in_header)?;
            return Ok(Shape::Other);
        }
        if let Some(token) = self.peek_code().copied()
            && token.kind == Tok::Punct
            && matches!(
                self.src.as_bytes()[token.start as usize],
                b'&' | b'*' | b'-' | b'+' | b'!' | b'^'
            )
        {
            let op = self.src.as_bytes()[token.start as usize];
            self.next_code()?;
            let inner = self.parse_unary(in_header)?;
            if op == b'&'
                && let Shape::Composite {
                    type_start,
                    type_end,
                    ..
                } = inner
            {
                return Ok(Shape::UnaryComposite {
                    type_start,
                    type_end,
                });
            }
            return Ok(Shape::Other);
        }
        self.parse_postfix(in_header)
    }

    /// Parses a call argument list (`(` current). Direct-child arguments earn value
    /// references; returns the arity and the first string-literal argument when the first
    /// argument is exactly one string token.
    fn parse_call_args(
        &mut self,
        suppress_values: bool,
        first_as_type: bool,
    ) -> SkimResult<(u8, Option<String>)> {
        self.expect_punct(b'(')?;
        let mut arity = 0u8;
        let mut first_str: Option<String> = None;
        if self.eat_punct(b')') {
            return Ok((0, None));
        }
        loop {
            let before = self.pos;
            if first_as_type && arity == 0 {
                // `make(T, ...)` / `new(T)`: the first argument is a type.
                self.parse_type()?;
            } else {
                let shape = self.parse_expr(false)?;
                let variadic = self.at_punct(b'.')
                    && self.peek_code2().is_some_and(|t| self.text(t) == ".")
                    && self.peek_code3().is_some_and(|t| self.text(t) == ".");
                if variadic {
                    self.next_code()?;
                    self.next_code()?;
                    self.next_code()?;
                } else if !suppress_values {
                    self.emit_value(&shape, true)?;
                }
            }
            if arity == 0 {
                let code: Vec<&Token> = self.tokens[before..self.pos]
                    .iter()
                    .filter(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))
                    .collect();
                if code.len() == 1 && matches!(code[0].kind, Tok::Str | Tok::RawStr) {
                    first_str = Some(engine::unquote(self.text(code[0])).to_owned());
                }
            }
            arity = arity.saturating_add(1).min(254);
            if self.eat_punct(b',') {
                if self.eat_punct(b')') {
                    break;
                }
                continue;
            }
            if self.eat_punct(b')') {
                break;
            }
            return Err(());
        }
        Ok((arity, first_str))
    }

    fn parse_literal_body(&mut self, is_map: bool) -> SkimResult<()> {
        self.expect_punct(b'{')?;
        loop {
            if self.eat_punct(b'}') {
                break;
            }
            // An elided element carries its type from the outer literal; its body
            // parses like any literal body with no type of its own.
            if self.at_punct(b'{') {
                self.parse_literal_body(false)?;
            } else {
                let key = self.parse_expr(false)?;
                let keyed =
                    self.at_punct(b':') && !self.peek_code2().is_some_and(|t| self.text(t) == "=");
                if keyed {
                    self.next_code()?;
                    // Map keys and selector keys earn a value reference; plain struct
                    // field names do not.
                    if is_map || matches!(key, Shape::Selector { .. }) {
                        self.emit_value(&key, true)?;
                    }
                    if self.at_punct(b'{') {
                        self.parse_literal_body(false)?;
                    } else {
                        let value = self.parse_expr(false)?;
                        self.emit_value(&value, true)?;
                    }
                } else {
                    self.emit_value(&key, true)?;
                }
            }
            if self.eat_punct(b',') {
                continue;
            }
            if self.eat_punct(b'}') {
                break;
            }
            return Err(());
        }
        Ok(())
    }

    fn parse_func_literal(&mut self) -> SkimResult<()> {
        // The `func` word is consumed by the caller.
        if self.at_punct(b'[') {
            return Err(());
        }
        self.parse_params()?;
        self.parse_result_list()?;
        self.expect_punct(b'{')?;
        let saved_clause = self.in_clause;
        self.in_clause = false;
        self.parse_statements()?;
        self.in_clause = saved_clause;
        self.expect_punct(b'}')?;
        Ok(())
    }

    /// One bracketed type-argument list (`[` current) for the generic speculation.
    fn spec_type_args(&mut self) -> SkimResult<()> {
        self.next_code()?;
        let mut count = 0u8;
        loop {
            if self.eat_punct(b']') {
                if count == 0 {
                    return Err(());
                }
                break;
            }
            count = count.saturating_add(1);
            self.parse_type_or_union()?;
            if self.eat_punct(b',') {
                continue;
            }
            self.expect_punct(b']')?;
            break;
        }
        Ok(())
    }

    /// Classifies a speculated bracket type-argument span `[begin, end)` (brackets
    /// included): type-only content (several arguments or a type-shaped start) and
    /// single qualified content (`pkg.T`).
    /// Index of the first code (non-comment) token at or after `index`.
    fn code_from(&self, index: usize) -> Option<usize> {
        (index..self.tokens.len())
            .find(|&i| !matches!(self.tokens[i].kind, Tok::LineComment | Tok::BlockComment))
    }

    /// Token index just past the `]` matching the `[` at or after `begin`.
    fn bracket_span_end(&self, begin: usize) -> Option<usize> {
        let mut depth = 0i32;
        let mut index = begin;
        while index < self.tokens.len() {
            let token = &self.tokens[index];
            if token.kind == Tok::Punct {
                match self.text(token) {
                    "[" => depth += 1,
                    "]" => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(index + 1);
                        }
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        None
    }

    fn bracket_content(&self, begin: usize, end: usize) -> (bool, bool) {
        // Streaming classification over the span's inner code tokens: the span
        // is usually a handful of tokens, so no collection is worth its cost.
        let Some(open) = self.code_from(begin) else {
            return (false, false);
        };
        if end <= open + 1 {
            return (false, false);
        }
        let mut depth = 0i32;
        let mut multi = false;
        let mut count = 0usize;
        let mut first: Option<&Token> = None;
        let mut second: Option<&Token> = None;
        let mut third: Option<&Token> = None;
        for token in &self.tokens[open + 1..end - 1] {
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            match count {
                0 => first = Some(token),
                1 => second = Some(token),
                2 => third = Some(token),
                _ => {}
            }
            count += 1;
            if token.kind == Tok::Punct {
                match self.text(token) {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth -= 1,
                    "," if depth == 0 => multi = true,
                    _ => {}
                }
            }
        }
        let type_only_start = match first {
            Some(token) if token.kind == Tok::Punct => {
                matches!(self.text(token), "[" | "~")
                    || (self.text(token) == "<"
                        && second.is_some_and(|t| t.kind == Tok::Punct && self.text(t) == "-"))
            }
            Some(token) if token.kind == Tok::Word => {
                matches!(
                    self.text(token),
                    "map" | "struct" | "interface" | "chan" | "func"
                )
            }
            _ => false,
        };
        let qualified_single = count == 3
            && first.is_some_and(|t| t.kind == Tok::Word)
            && second.is_some_and(|t| t.kind == Tok::Punct && self.text(t) == ".")
            && third.is_some_and(|t| t.kind == Tok::Word);
        (multi || type_only_start, qualified_single)
    }

    fn parse_postfix(&mut self, in_header: bool) -> SkimResult<Shape> {
        use PostfixHead as Head;
        let first = self.peek_code().copied().ok_or(())?;
        let mut funclit_end: Option<usize> = None;
        let mut called_once = false;
        let (mut head, mut shape) = match first.kind {
            Tok::Word => {
                let word = self.text(&first);
                if word == "func" {
                    self.next_code()?;
                    self.parse_func_literal()?;
                    funclit_end = Some(self.last_end);
                    (
                        Head::Other {
                            start: first.start as usize,
                        },
                        Shape::Other,
                    )
                } else if matches!(word, "true" | "false" | "nil" | "iota") {
                    // Predeclared literal words are not identifier nodes in the grammar:
                    // no value or call reference attaches to them.
                    self.next_code()?;
                    (
                        Head::Other {
                            start: first.start as usize,
                        },
                        Shape::Other,
                    )
                } else if matches!(word, "map" | "struct" | "interface" | "chan") {
                    // A type keyword heads a composite literal or conversion here.
                    let info = self.parse_type()?;
                    (Head::TypeExpr { info }, Shape::Other)
                } else if matches!(
                    word,
                    "package"
                        | "import"
                        | "type"
                        | "const"
                        | "var"
                        | "if"
                        | "for"
                        | "switch"
                        | "select"
                        | "case"
                        | "default"
                        | "else"
                        | "go"
                        | "defer"
                        | "return"
                        | "break"
                        | "continue"
                        | "goto"
                        | "fallthrough"
                        | "range"
                ) {
                    return Err(());
                } else {
                    self.next_code()?;
                    (
                        Head::Ident {
                            byte: first.start as usize,
                            end: first.end as usize,
                        },
                        Shape::Ident {
                            byte: first.start as usize,
                        },
                    )
                }
            }
            Tok::Punct if self.text(&first) == "(" => {
                self.next_code()?;
                self.parse_expr(false)?;
                let close = self.expect_punct(b')')?;
                (
                    Head::Paren {
                        start: first.start as usize,
                        end: close.end as usize,
                    },
                    Shape::Other,
                )
            }
            Tok::Punct if self.text(&first) == "[" => {
                let info = self.parse_type()?;
                (Head::TypeExpr { info }, Shape::Other)
            }
            Tok::Number | Tok::Str | Tok::RawStr | Tok::Rune => {
                self.next_code()?;
                (
                    Head::Other {
                        start: first.start as usize,
                    },
                    Shape::Other,
                )
            }
            _ => return Err(()),
        };
        loop {
            // Selector step `.Name` on any head. The call patterns accept any operand;
            // the value patterns accept only a bare identifier operand (`x.M`), so the
            // root shape is a selector only after the first step from a plain identifier.
            if self.at_punct(b'.')
                && self.same_line_cont()
                && self.peek_code2().is_some_and(|t| t.kind == Tok::Word)
            {
                self.next_code()?;
                let name_tok = self.next_code()?;
                let name_byte = name_tok.start as usize;
                let name_end = name_tok.end as usize;
                let start = head.start();
                let (next_head, next_shape) = match &head {
                    Head::Ident { byte, .. } => (
                        Head::Selector {
                            start: *byte,
                            name_byte,
                            name_end,
                            simple: true,
                        },
                        Shape::Selector {
                            start: *byte,
                            name_byte,
                        },
                    ),
                    _ => (
                        Head::Selector {
                            start,
                            name_byte,
                            name_end,
                            simple: false,
                        },
                        Shape::Other,
                    ),
                };
                head = next_head;
                shape = next_shape;
                continue;
            }
            // Type assertion: `.(T)` or `.(type)`
            if self.at_punct(b'.')
                && self.same_line_cont()
                && self.peek_code2().is_some_and(|t| self.text(t) == "(")
            {
                self.next_code()?;
                self.expect_punct(b'(')?;
                if !self.eat_word("type") {
                    self.parse_type()?;
                }
                self.expect_punct(b')')?;
                head = Head::Other {
                    start: head.start(),
                };
                shape = Shape::Other;
                continue;
            }
            // Index or generic instantiation: `[`...
            if self.at_punct(b'[') && self.same_line_cont() {
                let instantiable = matches!(
                    &head,
                    Head::Ident { .. } | Head::Selector { simple: true, .. } | Head::Generic { .. }
                );
                if instantiable {
                    let snap = self.snapshot();
                    let head_before = head.clone();
                    let spec_begin = self.pos;
                    // Pre-classify the bracket span: speculation only pays when
                    // a commit is possible (type-shaped or qualified content, a
                    // following nonempty call, or a following composite
                    // literal). A plain index skips the type parse entirely.
                    let skip_spec = self.bracket_span_end(spec_begin).is_some_and(|end| {
                        let (type_only, qualified) = self.bracket_content(spec_begin, end);
                        if type_only || qualified {
                            return false;
                        }
                        let after = self.code_from(end);
                        let call_nonempty = after.is_some_and(|i| {
                            self.text(&self.tokens[i]) == "("
                                && self
                                    .code_from(i + 1)
                                    .is_some_and(|j| self.text(&self.tokens[j]) != ")")
                        });
                        let literal =
                            !in_header && after.is_some_and(|i| self.text(&self.tokens[i]) == "{");
                        !call_nonempty && !literal
                    });
                    let spec = if skip_spec {
                        Err(())
                    } else {
                        self.spec_type_args()
                    };
                    let (type_only_content, qualified_single) = if spec.is_ok() {
                        self.bracket_content(spec_begin, self.pos)
                    } else {
                        (false, false)
                    };
                    let second_typey = if spec.is_ok() && qualified_single && self.at_punct(b'[') {
                        // A qualified single argument followed by a second type-shaped
                        // bracket reads as a generic instantiation in the grammar.
                        let snap2 = self.snapshot();
                        let begin2 = self.pos;
                        let ok2 = self.spec_type_args().is_ok();
                        let (only2, qualified2) = if ok2 {
                            self.bracket_content(begin2, self.pos)
                        } else {
                            (false, false)
                        };
                        self.rollback(snap2);
                        ok2 && (only2 || qualified2)
                    } else {
                        false
                    };
                    // A generic call with no arguments reads as a plain index/call
                    // in the grammar (no type references); with arguments it commits.
                    // The exception is single qualified content with an empty call:
                    // the grammar reads a call of the instantiation there, so the
                    // head earns a call reference instead of a type reference.
                    let call_nonempty = self.at_punct(b'(')
                        && !self
                            .peek_code2()
                            .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == ")");
                    let empty_qualified_call = qualified_single
                        && self.at_punct(b'(')
                        && self
                            .peek_code2()
                            .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == ")");
                    if spec.is_ok()
                        && (call_nonempty
                            || empty_qualified_call
                            || (self.at_punct(b'{') && !in_header)
                            || type_only_content
                            || second_typey
                            || (matches!(head_before, Head::Generic { .. }) && qualified_single))
                    {
                        let bracket_end = self.last_end;
                        if empty_qualified_call && !type_only_content && !second_typey {
                            match &head_before {
                                Head::Ident { byte, .. } => {
                                    if let Some(token) = self.token_at(*byte).copied() {
                                        self.emit_ref(RawRef {
                                            kind: RefKind::Call,
                                            name: self.text(&token).to_owned(),
                                            qualifier: None,
                                            byte: *byte,
                                            line: token.line,
                                            arity: 0,
                                        })?;
                                    }
                                }
                                Head::Selector {
                                    start, name_byte, ..
                                } => {
                                    let (op_start, op_end) = self.operand_range(*start, *name_byte);
                                    let qualifier = self.qualifier_text(op_start, op_end);
                                    if let Some(token) = self.token_at(*name_byte).copied() {
                                        self.emit_ref(RawRef {
                                            kind: RefKind::Call,
                                            name: self.text(&token).to_owned(),
                                            qualifier: Some(qualifier),
                                            byte: *name_byte,
                                            line: token.line,
                                            arity: 0,
                                        })?;
                                    }
                                }
                                _ => {}
                            }
                        } else {
                            match &head_before {
                                Head::Ident { byte, .. } => {
                                    if let Some(token) = self.token_at(*byte).copied() {
                                        self.emit_type_ref(
                                            self.text(&token).to_owned(),
                                            None,
                                            &token,
                                        )?;
                                    }
                                }
                                Head::Selector {
                                    start, name_byte, ..
                                } => {
                                    let (op_start, op_end) = self.operand_range(*start, *name_byte);
                                    let qualifier = self.qualifier_text(op_start, op_end);
                                    if let Some(token) = self.token_at(*name_byte).copied() {
                                        self.emit_type_ref(
                                            self.text(&token).to_owned(),
                                            Some(qualifier),
                                            &token,
                                        )?;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if self.at_punct(b'{') && !in_header {
                            let type_start = head_before.start();
                            self.parse_literal_body(false)?;
                            shape = Shape::Composite {
                                type_start,
                                type_end: bracket_end,
                            };
                            head = Head::Other { start: type_start };
                            continue;
                        }
                        head = Head::Generic {
                            start: head_before.start(),
                        };
                        shape = Shape::Other;
                        continue;
                    }
                    self.rollback(snap);
                    head = head_before;
                }
                // Plain index or slice expression.
                self.expect_punct(b'[')?;
                if self.at_punct(b']') {
                    return Err(());
                }
                if !self.at_punct(b':') {
                    self.parse_expr(false)?;
                }
                if self.eat_punct(b':') {
                    if !self.at_punct(b']') && !self.at_punct(b':') {
                        self.parse_expr(false)?;
                    }
                    if self.eat_punct(b':') && !self.at_punct(b']') {
                        self.parse_expr(false)?;
                    }
                }
                self.expect_punct(b']')?;
                head = Head::Other {
                    start: head.start(),
                };
                shape = Shape::Other;
                continue;
            }
            // Call or conversion: `(`...
            if self.at_punct(b'(') && self.same_line_cont() {
                match &head {
                    Head::Ident { byte, end } => {
                        let name = self
                            .token_at(*byte)
                            .map_or_else(String::new, |t| self.text(t).to_owned());
                        let line = self.token_at(*byte).map_or(1, |t| t.line);
                        let type_first = name == "make" || name == "new";
                        let (arity, _) = self.parse_call_args(false, type_first)?;
                        self.emit_ref(RawRef {
                            kind: RefKind::Call,
                            name,
                            qualifier: None,
                            byte: *byte,
                            line,
                            arity,
                        })?;
                        shape = Shape::Call {
                            start: *byte,
                            end: *end,
                        };
                    }
                    Head::Selector {
                        start,
                        name_byte,
                        name_end,
                        ..
                    } => {
                        let (op_start, op_end) = self.operand_range(*start, *name_byte);
                        let qualifier = self.qualifier_text(op_start, op_end);
                        let name = self
                            .token_at(*name_byte)
                            .map_or_else(String::new, |t| self.text(t).to_owned());
                        let line = self.token_at(*name_byte).map_or(1, |t| t.line);
                        let (arity, first_str) = self.parse_call_args(false, false)?;
                        if qualifier == "os"
                            && matches!(name.as_str(), "Getenv" | "LookupEnv")
                            && let Some(env_name) = first_str
                        {
                            self.envs.push(RawEnv {
                                name: env_name,
                                byte: *start,
                                line: self.token_at(*start).map_or(1, |t| t.line),
                            });
                            self.bump()?;
                        }
                        self.emit_ref(RawRef {
                            kind: RefKind::Call,
                            name,
                            qualifier: Some(qualifier),
                            byte: *name_byte,
                            line,
                            arity,
                        })?;
                        shape = Shape::Call {
                            start: *start,
                            end: *name_end,
                        };
                    }
                    Head::Paren { start, end } => {
                        // A parenthesized callee earns no call reference (the function
                        // node is no bare identifier or selector), but a var binding
                        // still reads it as the call pattern's function text.
                        self.parse_call_args(false, false)?;
                        shape = Shape::Call {
                            start: *start,
                            end: *end,
                        };
                    }
                    _ => {
                        // A type-headed (conversion) or generic callee earns no value
                        // references for its arguments in the engine.
                        let suppress = matches!(head, Head::TypeExpr { .. } | Head::Generic { .. });
                        let callee_end = self.last_end;
                        self.parse_call_args(suppress, false)?;
                        shape = match (funclit_end, called_once) {
                            (Some(end), false) => Shape::Call {
                                start: head.start(),
                                end,
                            },
                            _ if matches!(head, Head::Other { .. }) => Shape::Call {
                                start: head.start(),
                                end: callee_end,
                            },
                            _ => Shape::Other,
                        };
                    }
                }
                called_once = true;
                head = Head::Other {
                    start: head.start(),
                };
                continue;
            }
            // Composite literal: `{` after a type head (not in if/for/switch headers,
            // except for an unambiguous type-expression head as in a range operand).
            if self.at_punct(b'{')
                && self.same_line_cont()
                && (!in_header || matches!(head, Head::TypeExpr { .. }))
            {
                match &head {
                    Head::Ident { byte, end } => {
                        if let Some(token) = self.token_at(*byte).copied() {
                            self.emit_type_ref(self.text(&token).to_owned(), None, &token)?;
                        }
                        self.parse_literal_body(false)?;
                        shape = Shape::Composite {
                            type_start: *byte,
                            type_end: *end,
                        };
                        head = Head::Other { start: *byte };
                        continue;
                    }
                    Head::Selector {
                        start,
                        name_byte,
                        name_end,
                        simple: true,
                    } => {
                        let (op_start, op_end) = self.operand_range(*start, *name_byte);
                        let qualifier = self.qualifier_text(op_start, op_end);
                        if let Some(token) = self.token_at(*name_byte).copied() {
                            self.emit_type_ref(
                                self.text(&token).to_owned(),
                                Some(qualifier),
                                &token,
                            )?;
                        }
                        self.parse_literal_body(false)?;
                        shape = Shape::Composite {
                            type_start: *start,
                            type_end: *name_end,
                        };
                        head = Head::Other { start: *start };
                        continue;
                    }
                    Head::TypeExpr { info } => {
                        let (type_start, type_end, is_map) = (info.start, info.end, info.is_map);
                        self.parse_literal_body(is_map)?;
                        shape = Shape::Composite {
                            type_start,
                            type_end,
                        };
                        head = Head::Other { start: type_start };
                        continue;
                    }
                    _ => break,
                }
            }
            break;
        }
        Ok(shape)
    }

    fn parse_statements(&mut self) -> SkimResult<()> {
        let mut terminated = true;
        loop {
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if self.at_punct(b'}') || self.at_eof() {
                break;
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }
            let before = self.pos;
            self.parse_stmt()?;
            if self.pos == before {
                // A statement form that consumed nothing (a stray `:`): bail rather
                // than spin (the grammar errors here).
                return Err(());
            }
            terminated = false;
        }
        Ok(())
    }

    fn parse_block(&mut self) -> SkimResult<()> {
        self.expect_punct(b'{')?;
        let saved_clause = self.in_clause;
        self.in_clause = false;
        self.parse_statements()?;
        self.in_clause = saved_clause;
        self.expect_punct(b'}')?;
        Ok(())
    }

    /// Lookahead for `name (, name)* :=` at the cursor; returns the names when present.
    fn shortvar_lookahead(&self) -> Option<Vec<(usize, usize)>> {
        fn code_at(tokens: &[Token], mut index: usize) -> Option<usize> {
            while index < tokens.len() {
                if !matches!(tokens[index].kind, Tok::LineComment | Tok::BlockComment) {
                    return Some(index);
                }
                index += 1;
            }
            None
        }
        let mut index = code_at(&self.tokens, self.pos)?;
        let mut names = Vec::new();
        loop {
            let token = &self.tokens[index];
            if token.kind != Tok::Word {
                return None;
            }
            names.push((token.start as usize, token.end as usize));
            let after = code_at(&self.tokens, index + 1)?;
            let after_tok = &self.tokens[after];
            if after_tok.kind == Tok::Punct && self.text(after_tok) == "," {
                let next = code_at(&self.tokens, after + 1)?;
                if self.tokens[next].kind != Tok::Word {
                    return None;
                }
                index = next;
                continue;
            }
            if after_tok.kind == Tok::Punct && self.text(after_tok) == ":" {
                let eq = code_at(&self.tokens, after + 1)?;
                let eq_tok = &self.tokens[eq];
                if eq_tok.kind == Tok::Punct && self.text(eq_tok) == "=" {
                    return Some(names);
                }
            }
            return None;
        }
    }

    fn parse_shortvar(
        &mut self,
        names: Vec<(usize, usize)>,
        in_header: bool,
        register_locals: bool,
    ) -> SkimResult<()> {
        let (first_byte, _) = names[0];
        let first_tok = self.token_at(first_byte).copied().ok_or(())?;
        if register_locals {
            for (byte, end) in &names {
                self.locals
                    .push((*byte, self.slice(*byte, *end).to_owned()));
            }
        }
        for _ in 0..names.len() {
            self.expect_word()?;
            if self.at_punct(b',') && self.peek_code2().is_some_and(|t| t.kind == Tok::Word) {
                self.next_code()?;
                continue;
            }
            break;
        }
        self.expect_punct(b':')?;
        self.expect_punct(b'=')?;
        let mut first_shape: Option<Shape> = None;
        let mut expressions = 0;
        loop {
            let shape = self.parse_expr(in_header)?;
            expressions += 1;
            if first_shape.is_none() {
                first_shape = Some(shape.clone());
            }
            self.emit_value(&shape, true)?;
            if self.eat_punct(b',') {
                continue;
            }
            break;
        }
        let (first_name_byte, first_name_end) = names[0];
        let first_name = self.slice(first_name_byte, first_name_end).to_owned();
        let _ = first_name_byte;
        let binding = match &first_shape {
            Some(Shape::Selector { start, name_byte }) => {
                let (begin, end) = self.operand_range(*start, *name_byte);
                let name = self.token_at(*name_byte).ok_or(())?;
                Some((
                    format!(
                        "{}{}.{}",
                        crate::domain::facts::TYPEOF_PREFIX,
                        self.qualifier_text(begin, end),
                        self.text(name)
                    ),
                    false,
                    false,
                ))
            }
            Some(Shape::Call { start, end }) => Some((
                crate::domain::facts::normalize_space(self.slice(*start, *end)),
                true,
                false,
            )),
            Some(Shape::Composite {
                type_start,
                type_end,
                ..
            })
            | Some(Shape::UnaryComposite {
                type_start,
                type_end,
            }) => Some((
                engine::type_name(self.slice(*type_start, *type_end)),
                false,
                true,
            )),
            _ => None,
        };
        if let Some((type_name, call, declared)) = binding {
            if call && expressions == 1 {
                for (slot, &(start, end)) in names.iter().enumerate().skip(1) {
                    let name = self.slice(start, end);
                    if name == "_" {
                        continue;
                    }
                    self.bindings.push(RawBind {
                        scope_byte: start,
                        name: name.to_owned(),
                        type_name: format!(
                            "{}{slot}:{type_name}",
                            crate::domain::facts::GO_RESULT_PREFIX
                        ),
                        call: true,
                        declared: false,
                        line: first_tok.line,
                        visibility: None,
                    });
                    self.bump()?;
                }
            }
            self.bindings.push(RawBind {
                scope_byte: first_byte,
                name: first_name,
                type_name,
                call,
                declared,
                line: first_tok.line,
                visibility: None,
            });
            self.bump()?;
        }
        Ok(())
    }

    /// Assignment, send, or expression statement (also the form headers take). Stops at
    /// `;`, `:`, `}` or, in headers, at the block `{`.
    fn parse_simple_stmt(&mut self, in_header: bool) -> SkimResult<()> {
        if self.at_eof()
            || self.at_punct(b';')
            || self.at_punct(b'}')
            || self.at_punct(b':')
            || (in_header && self.at_punct(b'{'))
        {
            return Ok(());
        }
        if let Some(names) = self.shortvar_lookahead() {
            self.header_assign = true;
            return self.parse_shortvar(names, in_header, true);
        }
        let saved_compound = self.stop_compound;
        self.stop_compound = true;
        let mut failure = self.parse_expr(in_header).is_err();
        let mut extra = false;
        if !failure {
            while self.at_punct(b',') {
                extra = true;
                self.next_code()?;
                if self.parse_expr(in_header).is_err() {
                    failure = true;
                    break;
                }
            }
        }
        self.stop_compound = saved_compound;
        if failure {
            return Err(());
        }
        if self.at_punct(b':') && self.peek_code2().is_some_and(|t| self.text(t) == "=") {
            return Err(());
        }
        // Inc/dec statement: `x++` / `x--` earn no references.
        let incdec = match (self.peek_code(), self.peek_code2()) {
            (Some(a), Some(b)) if a.kind == Tok::Punct && b.kind == Tok::Punct => {
                let byte = self.src.as_bytes()[a.start as usize];
                a.line == self.last_end_line
                    && (byte == b'+' || byte == b'-')
                    && self.src.as_bytes()[b.start as usize] == byte
            }
            _ => false,
        };
        if incdec {
            if extra {
                return Err(());
            }
            self.next_code()?;
            self.next_code()?;
            return Ok(());
        }
        if self.consume_assignment_op() {
            self.header_assign = true;
            loop {
                let shape = self.parse_expr(in_header)?;
                self.emit_value(&shape, true)?;
                if self.eat_punct(b',') {
                    continue;
                }
                break;
            }
        } else if extra {
            // A comma-separated expression list with no assignment or inc/dec
            // operator is no statement in the grammar.
            return Err(());
        }
        Ok(())
    }

    fn consume_assignment_op(&mut self) -> bool {
        if !self.same_line_cont() {
            return false;
        }
        if self.at_punct(b'=') {
            let _ = self.next_code();
            return true;
        }
        if matches!(
            self.peek_byte_char(),
            '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '<' | '>'
        ) && self
            .peek_code2()
            .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == "=")
        {
            let _ = self.next_code();
            let _ = self.next_code();
            return true;
        }
        if self.at_punct(b'&')
            && self.peek_code2().is_some_and(|t| self.text(t) == "^")
            && self.peek_code3().is_some_and(|t| self.text(t) == "=")
        {
            let _ = self.next_code();
            let _ = self.next_code();
            let _ = self.next_code();
            return true;
        }
        let shift_assign = match (self.peek_code(), self.peek_code2(), self.peek_code3()) {
            (Some(a), Some(b), Some(c)) => {
                let byte = self.src.as_bytes()[a.start as usize];
                (byte == b'<' || byte == b'>')
                    && self.src.as_bytes()[b.start as usize] == byte
                    && self.text(c) == "="
            }
            _ => false,
        };
        if shift_assign {
            let _ = self.next_code();
            let _ = self.next_code();
            let _ = self.next_code();
            return true;
        }
        false
    }

    fn peek_byte_char(&self) -> char {
        self.peek_code().map_or('\0', |t| {
            self.slice(t.start as usize, t.end as usize)
                .chars()
                .next()
                .unwrap_or('\0')
        })
    }

    fn parse_stmt(&mut self) -> SkimResult<()> {
        if self.at_punct(b'{') {
            return self.parse_block();
        }
        // One word comparison for the whole keyword dispatch instead of a
        // dozen sequential `at_word` probes per statement.
        let src: &'a str = self.src;
        let word: Option<&str> = self.peek_code().and_then(|token| {
            if token.kind == Tok::Word {
                Some(&src[token.start as usize..token.end as usize])
            } else {
                None
            }
        });
        match word {
            Some("if") => return self.parse_if(),
            Some("for") => return self.parse_for(),
            Some("switch") => return self.parse_switch(),
            Some("select") => return self.parse_select(),
            Some("return") => {
                self.next_code()?;
                if !self.at_punct(b';') && !self.at_punct(b'}') && !self.at_eof() {
                    loop {
                        let shape = self.parse_expr(false)?;
                        self.emit_value(&shape, false)?;
                        if self.eat_punct(b',') {
                            continue;
                        }
                        break;
                    }
                }
                return Ok(());
            }
            Some("go" | "defer") => {
                self.next_code()?;
                let shape = self.parse_expr(false)?;
                return if matches!(shape, Shape::Call { .. }) {
                    Ok(())
                } else {
                    Err(())
                };
            }
            Some("break" | "continue") => {
                let kw = self.next_code()?;
                if self
                    .peek_code()
                    .is_some_and(|t| t.kind == Tok::Word && t.line == kw.line)
                {
                    self.next_code()?;
                }
                return Ok(());
            }
            Some("goto") => {
                self.next_code()?;
                self.expect_word()?;
                return Ok(());
            }
            Some("fallthrough") => {
                self.next_code()?;
                return Ok(());
            }
            Some("var") => {
                let kw = self.next_code()?;
                return self.var_const_decl(true, false, kw.start as usize);
            }
            Some("const") => {
                let kw = self.next_code()?;
                return self.var_const_decl(false, false, kw.start as usize);
            }
            Some("type") => {
                let kw = self.next_code()?;
                return self.type_decl(kw.start as usize);
            }
            _ => {}
        }
        // Label: `Name:` at statement start.
        if self.peek_code().is_some_and(|t| t.kind == Tok::Word)
            && self
                .peek_code2()
                .is_some_and(|t| t.kind == Tok::Punct && self.text(t) == ":")
            && !self.peek_code3().is_some_and(|t| self.text(t) == "=")
        {
            self.next_code()?;
            self.next_code()?;
            return Ok(());
        }
        self.parse_simple_stmt(false)
    }

    fn parse_if(&mut self) -> SkimResult<()> {
        self.next_code()?; // `if`
        self.header_assign = false;
        self.parse_simple_stmt(true)?;
        if self.eat_punct(b';') {
            self.parse_expr(true)?;
        } else if self.header_assign {
            return Err(());
        }
        self.parse_block()?;
        if self.eat_word("else") {
            if self.at_word("if") {
                self.parse_if()?;
            } else {
                self.parse_block()?;
            }
        }
        Ok(())
    }

    fn parse_for(&mut self) -> SkimResult<()> {
        let for_tok = self.next_code()?; // `for`
        if self.at_punct(b'{') {
            return self.parse_block();
        }
        if self.eat_word("range") {
            self.parse_expr(true)?;
            return self.parse_block();
        }
        // Range with assignment: lookahead `name (, name)* (:=|=) range`.
        if let Some((names, op_len)) = self.range_lookahead() {
            let _ = op_len;
            for _ in 0..names.len() {
                self.expect_word()?;
                if self.eat_punct(b',') {
                    continue;
                }
                break;
            }
            if self.at_punct(b':') {
                self.next_code()?;
            }
            self.expect_punct(b'=')?;
            self.next_code()?; // `range`
            for (byte, name) in &names {
                self.locals.push((*byte, name.clone()));
            }
            let expression_start = self.peek_code().map_or(0, |token| token.start as usize);
            self.parse_expr(true)?;
            let visibility_start = self.last_end;
            let range_type = names
                .get(1)
                .map(|_| format!("range:{}", self.slice(expression_start, self.last_end)));
            self.parse_block()?;
            let visibility_end = self.last_end;
            if let (Some(name), Some(type_name)) = (names.get(1), range_type) {
                self.bindings.push(RawBind {
                    scope_byte: for_tok.start as usize,
                    name: name.1.clone(),
                    type_name,
                    call: false,
                    declared: false,
                    line: for_tok.line,
                    visibility: Some((visibility_start, visibility_end)),
                });
                self.bump()?;
            }
            return Ok(());
        }
        self.header_assign = false;
        self.parse_simple_stmt(true)?;
        if self.eat_punct(b';') {
            if !self.at_punct(b';') && !self.at_punct(b'{') {
                self.parse_expr(true)?;
            }
            self.expect_punct(b';')?;
            if !self.at_punct(b'{') {
                self.parse_simple_stmt(true)?;
            }
        } else if self.header_assign {
            return Err(());
        }
        self.parse_block()
    }

    /// Lookahead for a range clause left side plus `range`; returns the names.
    fn range_lookahead(&self) -> Option<(Vec<(usize, String)>, usize)> {
        let mut index = self.pos;
        let mut names = Vec::new();
        loop {
            let token = self.tokens[index..]
                .iter()
                .find(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))?;
            if token.kind != Tok::Word || self.text(token) == "range" {
                return None;
            }
            names.push((token.start as usize, self.text(token).to_owned()));
            let after_off = self.tokens[index + 1..]
                .iter()
                .position(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))?;
            let after = index + 1 + after_off;
            let after_tok = &self.tokens[after];
            if after_tok.kind == Tok::Punct && self.text(after_tok) == "," {
                let next_off = self.tokens[after + 1..]
                    .iter()
                    .position(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))?;
                index = after + 1 + next_off;
                continue;
            }
            // Operator then `range`.
            let op_index = if after_tok.kind == Tok::Punct && self.text(after_tok) == ":" {
                let eq_off = self.tokens[after + 1..]
                    .iter()
                    .position(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))?;
                let eq_end = after + 1 + eq_off;
                if self.text(&self.tokens[eq_end]) != "=" {
                    return None;
                }
                eq_end + 1
            } else if after_tok.kind == Tok::Punct && self.text(after_tok) == "=" {
                after + 1
            } else {
                return None;
            };
            let range_off = self.tokens[op_index..]
                .iter()
                .position(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))?;
            let range_tok = &self.tokens[op_index + range_off];
            if range_tok.kind == Tok::Word && self.text(range_tok) == "range" {
                return Some((names, op_index));
            }
            return None;
        }
    }

    fn header_is_type_switch(&self) -> bool {
        let mut paren = 0i32;
        let mut bracket = 0i32;
        let mut brace = 0i32;
        let codes: Vec<&Token> = self.tokens[self.pos..]
            .iter()
            .filter(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))
            .take(400)
            .collect();
        for (index, token) in codes.iter().enumerate() {
            let text = self.text(token);
            match text {
                "(" => paren += 1,
                ")" => paren -= 1,
                "[" => bracket += 1,
                "]" => bracket -= 1,
                "{" => {
                    if paren == 0 && bracket == 0 && brace == 0 {
                        break;
                    }
                    brace += 1;
                }
                "}" => brace -= 1,
                "." if paren == 0
                    && bracket == 0
                    && brace == 0
                    && codes.get(index + 1).is_some_and(|t| self.text(t) == "(")
                    && codes
                        .get(index + 2)
                        .is_some_and(|t| t.kind == Tok::Word && self.text(t) == "type")
                    && codes.get(index + 3).is_some_and(|t| self.text(t) == ")") =>
                {
                    return true;
                }
                _ => {}
            }
            if paren < 0 || bracket < 0 {
                break;
            }
        }
        false
    }

    fn parse_clause_statements(&mut self) -> SkimResult<()> {
        let saved_clause = self.in_clause;
        self.in_clause = true;
        let mut terminated = true;
        loop {
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if self.at_punct(b'}') {
                break;
            }
            if self.at_word("case") || self.at_word("default") {
                break;
            }
            if self.at_eof() {
                return Err(());
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }
            let before = self.pos;
            self.parse_stmt()?;
            if self.pos == before {
                return Err(());
            }
            terminated = false;
        }
        self.in_clause = saved_clause;
        Ok(())
    }

    fn parse_switch(&mut self) -> SkimResult<()> {
        self.next_code()?; // `switch`
        let type_switch = self.header_is_type_switch();
        self.header_assign = false;
        // A type-switch guard is its own grammar node, not a short_var_declaration: its
        // names are neither locals nor bindings in the engine.
        if type_switch && let Some(names) = self.shortvar_lookahead() {
            self.parse_shortvar(names, true, false)?;
        } else {
            self.parse_simple_stmt(true)?;
        }
        if self.eat_punct(b';') {
            if !self.at_punct(b'{') {
                self.parse_expr(true)?;
            }
        } else if self.header_assign {
            return Err(());
        }
        self.expect_punct(b'{')?;
        loop {
            if self.eat_punct(b'}') {
                break;
            }
            if self.eat_punct(b';') {
                continue;
            }
            if self.eat_word("case") {
                if type_switch {
                    loop {
                        self.parse_type()?;
                        if self.eat_punct(b',') {
                            continue;
                        }
                        break;
                    }
                } else {
                    loop {
                        self.parse_expr(false)?;
                        if self.eat_punct(b',') {
                            continue;
                        }
                        break;
                    }
                }
                self.expect_punct(b':')?;
            } else if self.eat_word("default") {
                self.expect_punct(b':')?;
            } else {
                return Err(());
            }
            self.parse_clause_statements()?;
        }
        Ok(())
    }

    fn parse_select(&mut self) -> SkimResult<()> {
        self.next_code()?; // `select`
        self.expect_punct(b'{')?;
        loop {
            if self.eat_punct(b'}') {
                break;
            }
            if self.eat_punct(b';') {
                continue;
            }
            if self.eat_word("case") {
                self.parse_simple_stmt(false)?;
                self.expect_punct(b':')?;
            } else if self.eat_word("default") {
                self.expect_punct(b':')?;
            } else {
                return Err(());
            }
            self.parse_clause_statements()?;
        }
        Ok(())
    }

    fn func_decl(&mut self) -> SkimResult<()> {
        let func_tok = self.next_code()?; // `func`
        let start = func_tok.start as usize;
        let mut kind = SymKind::Fn;
        let mut owner: Option<String> = None;
        if self.at_punct(b'(') {
            let elems = self.parse_params()?;
            if elems.len() != 1 {
                return Err(());
            }
            kind = SymKind::Method;
            if let Some((ts, te)) = elems[0].type_range {
                owner = Some(engine::type_name(self.slice(ts, te)));
            }
        }
        let name_tok = self.expect_word()?;
        if self.at_punct(b'[') {
            self.parse_type_params()?;
        }
        self.parse_params()?;
        if let Some((rs, re)) = self.parse_result_list()? {
            self.returns
                .push((start, engine::result_type(self.path, self.slice(rs, re))));
            self.bump()?;
        }
        let mut body_brace = None;
        if self.at_punct(b'{') {
            body_brace = Some(self.peek_code().map_or(0, |t| t.start as usize));
            self.next_code()?;
            let saved_clause = self.in_clause;
            self.in_clause = false;
            self.parse_statements()?;
            self.in_clause = saved_clause;
            self.expect_punct(b'}')?;
        }
        self.bump()?;
        self.defs.push(Def {
            kind,
            name: self.text(&name_tok).to_owned(),
            name_start: name_tok.start as usize,
            start,
            end: self.last_end,
            end_line: self.last_end_line,
            owner,
            body_brace,
            doc: self.doc_comment(start),
        });
        Ok(())
    }

    fn type_decl(&mut self, kw_byte: usize) -> SkimResult<()> {
        // The `type` word is consumed by the caller; for a single spec the engine's doc
        // anchor climbs to it, for grouped specs it stays at the spec.
        let grouped = self.eat_punct(b'(');
        let mut terminated = true;
        loop {
            if grouped && self.eat_punct(b')') {
                break;
            }
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if self.at_eof() {
                return Err(());
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }
            let name_tok = self.expect_word()?;
            if self.at_punct(b'[') {
                self.parse_type_params()?;
            }
            let alias_eq = self.eat_punct(b'=');
            let is_struct = self.at_word("struct");
            let is_iface = self.at_word("interface");
            let info = self.parse_type()?;
            let kind = if alias_eq {
                SymKind::Alias
            } else if is_struct {
                SymKind::Struct
            } else if is_iface {
                SymKind::Iface
            } else {
                SymKind::Alias
            };
            self.bump()?;
            terminated = false;
            self.defs.push(Def {
                kind,
                name: self.text(&name_tok).to_owned(),
                name_start: name_tok.start as usize,
                start: name_tok.start as usize,
                end: info.end,
                end_line: self.last_end_line,
                owner: None,
                body_brace: info.body_brace,
                doc: self.doc_comment(if grouped {
                    name_tok.start as usize
                } else {
                    kw_byte
                }),
            });
            if !grouped {
                break;
            }
        }
        Ok(())
    }

    fn var_const_decl(&mut self, is_var: bool, top_level: bool, kw_byte: usize) -> SkimResult<()> {
        // The `var`/`const` word is consumed by the caller; the doc anchor follows the
        // same single-versus-grouped rule as in `type_decl`.
        let grouped = self.eat_punct(b'(');
        let mut terminated = true;
        let mut seen_init = false;
        loop {
            if grouped && self.at_punct(b')') {
                // The grammar errors when a const/var group's closing paren shares the
                // last spec's line (see the differential probes); bail to the engine.
                if self.peek_code().is_some_and(|t| t.line == self.last_line) {
                    return Err(());
                }
                self.next_code()?;
                break;
            }
            if self.eat_punct(b';') {
                terminated = true;
                continue;
            }
            if self.at_eof() {
                return Err(());
            }
            if !terminated
                && self
                    .peek_code()
                    .is_some_and(|t| t.line == self.last_end_line)
            {
                return Err(());
            }
            let first = self.expect_word()?;
            let spec_start = first.start as usize;
            let mut names: Vec<(usize, String)> = vec![(spec_start, self.text(&first).to_owned())];
            while self.at_punct(b',') && self.peek_code2().is_some_and(|t| t.kind == Tok::Word) {
                self.next_code()?;
                let word = self.next_code()?;
                names.push((word.start as usize, self.text(&word).to_owned()));
            }
            let mut type_range: Option<(usize, usize)> = None;
            if !self.at_punct(b'=')
                && !self.at_punct(b')')
                && !self.at_punct(b';')
                && !self.at_eof()
                && self.peek_code().is_some_and(|t| t.line == self.last_line)
            {
                let info = self.parse_type()?;
                type_range = Some((info.start, info.end));
            }
            let mut first_shape: Option<Shape> = None;
            if self.at_punct(b'=') && self.peek_code().is_some_and(|t| t.line != self.last_line) {
                return Err(());
            }
            if self.eat_punct(b'=') {
                loop {
                    let shape = self.parse_expr(false)?;
                    if first_shape.is_none() {
                        first_shape = Some(shape.clone());
                    }
                    self.emit_value(&shape, true)?;
                    if self.eat_punct(b',') {
                        continue;
                    }
                    break;
                }
            }
            if type_range.is_none() && first_shape.is_none() && !(!is_var && grouped) {
                // A bare spec is grammatical only as a grouped const (iota-style
                // inheritance); anything else errors in the engine.
                return Err(());
            }
            if !is_var && grouped && first_shape.is_none() && !seen_init {
                // Inheritance needs a previous spec with an initializer to repeat.
                return Err(());
            }
            if first_shape.is_some() {
                seen_init = true;
            }
            // Engine @local mirror: only an ungrouped var spec directly in a plain
            // block statement list shadows; grouped specs and clause bodies do not.
            if is_var && !top_level && !grouped && !self.in_clause {
                for (byte, name) in &names {
                    self.locals.push((*byte, name.clone()));
                }
            }
            let spec_end = self.last_end;
            let end_line = self.last_end_line;
            let (_, last_name) = names.last().cloned().ok_or(())?;
            let (last_byte, _) = names.last().cloned().ok_or(())?;
            if is_var {
                let binding = match &first_shape {
                    Some(Shape::Call { start, end }) => Some((
                        crate::domain::facts::normalize_space(self.slice(*start, *end)),
                        true,
                        false,
                    )),
                    _ => type_range.map(|(ts, te)| {
                        (
                            engine::declared_type(self.path, self.slice(ts, te)).unwrap_or_else(
                                || crate::domain::facts::PATTERN_BINDING.to_owned(),
                            ),
                            false,
                            true,
                        )
                    }),
                };
                if let Some((type_name, call, declared)) = binding {
                    self.bindings.push(RawBind {
                        scope_byte: spec_start,
                        name: last_name.clone(),
                        type_name,
                        call,
                        declared,
                        line: first.line,
                        visibility: None,
                    });
                    self.bump()?;
                }
            }
            if top_level {
                self.bump()?;
                self.defs.push(Def {
                    kind: if is_var { SymKind::Var } else { SymKind::Const },
                    name: last_name,
                    name_start: last_byte,
                    start: spec_start,
                    end: spec_end,
                    end_line,
                    owner: None,
                    body_brace: None,
                    doc: self.doc_comment(if grouped { spec_start } else { kw_byte }),
                });
            }
            terminated = false;
            if !grouped {
                break;
            }
        }
        Ok(())
    }

    /// The doc comment above the declaration starting at `byte`: contiguous comment
    /// tokens on directly preceding lines, trailing markers stripped, first sentence.
    fn doc_comment(&self, byte: usize) -> String {
        let Some(start_index) = self.token_index_at(byte) else {
            return String::new();
        };
        let decl_line = self.tokens[start_index].line;
        let mut expected = decl_line;
        let mut lines: Vec<String> = Vec::new();
        let mut index = start_index;
        while index > 0 {
            index -= 1;
            let token = &self.tokens[index];
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let text = self.text(token);
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            let end_line = token.line
                + text
                    .as_bytes()
                    .iter()
                    .filter(|&&byte| byte == b'\n')
                    .count() as u32;
            if end_line + 1 < expected {
                break;
            }
            if !(token.start == 0 && text.starts_with("#!")) {
                lines.push(strip_comment(text));
            }
            expected = token.line;
        }
        lines.reverse();
        crate::domain::facts::first_sentence(&lines.join(" "))
    }

    /// The file doc: leading comment tokens before the first code token.
    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in &self.tokens {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let text = self.text(token);
            if text.starts_with("#!") {
                continue;
            }
            let stripped = text.trim_start_matches("//!").trim_start_matches("/*!");
            lines.push(strip_comment(stripped));
        }
        crate::domain::facts::clip_space(&lines.join(" "), 400)
    }

    fn assemble(self, path: &str, hooks: &Hooks) -> Parsed {
        let doc = self.file_doc();
        let Self {
            src,
            path: _,
            package,
            mut defs,
            refs,
            bindings,
            fields,
            envs,
            mut imports,
            locals,
            returns,
            ..
        } = self;
        defs.sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let mut parents: Vec<Option<usize>> = vec![None; defs.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            parents[index] = stack.last().copied();
            stack.push(index);
        }
        let scope_of = |position: usize| -> Option<usize> {
            let after = ranges.partition_point(|range| range.0 <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                    return Some(candidate);
                }
                candidate = parents[candidate]?;
            }
        };
        let context = FileContext {
            path,
            package: package.as_deref(),
        };
        // Line numbers come from one pass over the source instead of a fresh
        // prefix scan per definition.
        let mut line_starts: Vec<usize> = vec![0];
        for (index, &byte) in src.as_bytes().iter().enumerate() {
            if byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        let mut def_name_starts: Vec<usize> = defs.iter().map(|def| def.name_start).collect();
        def_name_starts.sort_unstable();
        def_name_starts.dedup();
        let mut symbols: Vec<crate::domain::facts::Symbol> = Vec::with_capacity(defs.len());
        let mut kinds: Vec<SymKind> = Vec::with_capacity(defs.len());
        for (index, def) in defs.into_iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            let owner = def.owner.or_else(|| {
                parent
                    .filter(|&p| kind == SymKind::Method && kinds[p].is_type())
                    .map(|p| symbols[p].name.to_string())
            });
            let node_text = src.get(def.start..def.end).unwrap_or_default();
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
            let exported = (hooks.exported)(&definition);
            let flags = (hooks.flags)(&definition, &context) | inherited;
            let prefix = (hooks.signature_prefix)(kind, node_text);
            let header = {
                let raw = match def.body_brace {
                    Some(brace) => src.get(def.start..brace).unwrap_or_default(),
                    None => {
                        let text = src.get(def.start..def.end).unwrap_or_default();
                        let upto = text
                            .as_bytes()
                            .iter()
                            .position(|&byte| byte == b'{' || byte == b'\n')
                            .unwrap_or(text.len());
                        &text[..upto]
                    }
                };
                let text = engine::tidy_brackets(&crate::domain::facts::normalize_space(raw));
                text.trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                    .trim_end_matches(" =")
                    .to_owned()
            };
            let joined;
            let signature_input: &str = if prefix.is_empty() {
                &header
            } else {
                joined = format!("{prefix}{header}");
                &joined
            };
            let signature = crate::domain::facts::clip(
                &engine::compact_parameters(signature_input, &def.name, 160),
                160,
            );
            let line = line_starts.partition_point(|&start| start <= def.start) as u32;
            symbols.push(crate::domain::facts::Symbol {
                kind: Some(kind),
                name: def.name.into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.unwrap_or_default().into(),
                line,
                end_line: def.end_line,
                signature: signature.into(),
                doc: def.doc.into(),
                terms: String::new().into(),
                exported,
                flags,
            });
            kinds.push(kind);
        }
        // Refs: fold by name-node byte under the engine priority, then filter.
        fn priority(kind: RefKind) -> u8 {
            match kind {
                RefKind::Inherit | RefKind::Implement => 3,
                RefKind::Call => 2,
                RefKind::Value => 0,
                _ => 1,
            }
        }
        // Fold by name-node byte under the engine priority: a stable sort by
        // byte groups the candidates in emission order, then adjacent folds
        // keep the same winner the hash map kept.
        let mut refs = refs;
        refs.sort_by_key(|raw| raw.byte);
        let mut folded: Vec<RawRef> = Vec::with_capacity(refs.len());
        for raw in refs {
            match folded.last_mut() {
                Some(existing) if existing.byte == raw.byte => {
                    if priority(raw.kind) >= priority(existing.kind) {
                        existing.kind = raw.kind;
                        existing.name = raw.name;
                        existing.arity = raw.arity;
                        existing.line = raw.line;
                        if raw.qualifier.is_some() {
                            existing.qualifier = raw.qualifier;
                        }
                    }
                }
                _ => folded.push(raw),
            }
        }
        let local_functions: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let local_names: HashSet<(Option<u32>, &str)> = locals
            .iter()
            .map(|(byte, name)| {
                (
                    scope_of(*byte).and_then(|s| u32::try_from(s).ok()),
                    name.as_str(),
                )
            })
            .collect();
        let mut rows: Vec<(Ref, usize)> = Vec::with_capacity(folded.len());
        for raw in folded {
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
            if (raw.kind == RefKind::Value || raw.kind == RefKind::Call)
                && raw.qualifier.is_none()
                && local_names.contains(&(scope, raw.name.as_str()))
            {
                continue;
            }
            rows.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name.into(),
                    qualifier: raw.qualifier.map(crate::domain::name::Name::from),
                    scope,
                    line: raw.line,
                    byte: raw.byte as u32,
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
                &a.0.arity,
            )
                .cmp(&(
                    b.0.line,
                    &b.0.name,
                    b.0.kind,
                    &b.0.qualifier,
                    b.0.scope,
                    b.1,
                    &b.0.arity,
                ))
        });
        // Dedup value references by (name, qualifier, scope), borrowing the
        // sorted rows instead of cloning each key string.
        let mut seen_values: HashSet<(&str, Option<&str>, Option<u32>)> = HashSet::new();
        let mut keep: Vec<bool> = vec![true; rows.len()];
        for (index, (reference, _)) in rows.iter().enumerate() {
            if reference.kind == RefKind::Value
                && !seen_values.insert((
                    reference.name.as_ref(),
                    reference.qualifier.as_ref().map(|q| q.as_ref()),
                    reference.scope,
                ))
            {
                keep[index] = false;
            }
        }
        let mut facts_refs: Vec<Ref> = Vec::with_capacity(rows.len());
        for ((reference, _), keep_row) in rows.into_iter().zip(keep) {
            if keep_row {
                facts_refs.push(reference);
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
        let mut facts_bindings: Vec<Binding> = Vec::with_capacity(bindings.len() + returns.len());
        for (position, type_name) in &returns {
            if let Some(scope) = scope_of(*position)
                && let Ok(scope_u32) = u32::try_from(scope)
            {
                facts_bindings.push(Binding {
                    scope: Some(scope_u32),
                    name: String::new().into(),
                    type_name: type_name.clone().into(),
                    line: symbols[scope].line,
                    visibility: None,
                    value_byte: crate::domain::facts::NO_BYTE,
                    declared: true,
                });
            }
        }
        for binding in bindings {
            let type_name = if binding.call {
                format!("{}()", binding.type_name)
            } else {
                binding.type_name
            };
            if type_name.is_empty() {
                continue;
            }
            facts_bindings.push(Binding {
                scope: scope_of(binding.scope_byte).and_then(|s| u32::try_from(s).ok()),
                name: binding.name.into(),
                type_name: type_name.into(),
                line: binding.line,
                visibility: binding
                    .visibility
                    .map(|(start, end)| start as u32..end as u32),
                value_byte: binding.scope_byte as u32,
                declared: binding.declared,
            });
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
        let mut grouped: Vec<Fields> = Vec::new();
        let mut raw_fields = fields;
        raw_fields.sort_by_key(|field| field.byte);
        for field in raw_fields {
            let Some(mut owner) = scope_of(field.byte) else {
                continue;
            };
            while !kinds[owner].is_type() {
                match parents[owner] {
                    Some(parent) => owner = parent,
                    None => break,
                }
            }
            if !kinds[owner].is_type() {
                continue;
            }
            let owner_u32 = owner as u32;
            match grouped.iter_mut().find(|group| group.owner == owner_u32) {
                Some(group) => {
                    group.names.push(FieldName::Text(field.name));
                    group.types.push(field.type_name);
                }
                None => grouped.push(Fields {
                    owner: owner_u32,
                    names: vec![FieldName::Text(field.name)],
                    types: vec![field.type_name],
                }),
            }
        }
        let mut facts_envs: Vec<EnvRead> = Vec::new();
        for env in envs {
            facts_envs.push(EnvRead {
                name: env.name,
                scope: scope_of(env.byte).and_then(|s| u32::try_from(s).ok()),
                line: env.line,
                access: EnvAccess::Read,
            });
        }
        facts_envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        Parsed {
            facts: Facts {
                package: Some(package.unwrap_or_default()),
                doc,
                symbols,
                imports,
                refs: facts_refs,
                bindings: facts_bindings,
                fields: grouped,
                envs: facts_envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}
