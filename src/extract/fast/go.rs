//! Go fast extractor (TASK 227): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/go.scm` plus engine assembly), or bails so
//! the engine runs unchanged. Bail is the only correct answer for anything the skim does not
//! understand with certainty: a syntax error, an unusual construct, an unterminated literal,
//! a match-limit risk (the engine cursor stops at 4096 matches; the skim bails well before),
//! a SQL-bearing string literal when `capture_sql` asks the engine's SQL post-parse to run
//! (that pass needs the syntax tree), or
//! `capture_identities` (signature identities follow tree-sitter leaf boundaries).
//!
//! The skim mirrors the engine contract measured by the differential oracle in
//! `super::tests`: multi-name package declarations define only their last name, conversions are
//! calls, instantiations are type references, and builtin names drop out at assembly. The rules
//! for locals and receivers are shared with the engine (`lang::go`, `domain::go_text`).

use crate::domain::hash::FastSet as HashSet;

use super::lexer::{Lexer, Tok, Token};
use super::strip_comment;
use crate::domain::facts::{
    Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, Ref, RefKind, SymKind,
};
use crate::domain::go_text;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use crate::extract::lang::go::{
    Local, LocalName, Read, Shadows, bindings as bindings_of, declare_case, declare_package,
    declare_range, declare_typed, declare_values, read_refs,
};

/// One reference per name start: an inheriting use wins over a call, a type and a value.
fn fold(mut refs: Vec<RawRef>) -> Vec<RawRef> {
    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }
    // A stable sort keeps the emission order of one byte, as the engine folds it.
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
    folded
}

/// References and operand names of the expression in `range`, which starts on `line`. The
/// grammar cannot tell an index from type arguments (`grid[row][column]`, `Map[Key](rows)`):
/// both extraction paths read such an expression here.
pub(in crate::extract) fn expression(
    source: &str,
    range: std::ops::Range<usize>,
    line: u32,
) -> Option<(Vec<Ref>, Vec<Read>)> {
    let base = range.start as u32;
    let tokens: Vec<Token> = Lexer::new(source.get(range)?.as_bytes())
        .map(|token| Token {
            start: token.start + base,
            end: token.end + base,
            line: token.line + line - 1,
            ..token
        })
        .collect();
    let mut skim = Skim::new("", source, tokens);
    skim.parse_expr(false).ok()?;
    if !skim.at_eof() {
        return None;
    }
    let refs = fold(skim.refs)
        .into_iter()
        .map(|raw| Ref {
            kind: raw.kind,
            name: raw.name,
            qualifier: raw.qualifier,
            scope: None,
            line: raw.line,
            byte: raw.byte as u32,
            arity: raw.arity,
        })
        .collect();
    Some((refs, skim.reads))
}

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;
/// Nested functions, blocks and brackets count twice or three times.
const MAX_DEPTH: usize = 200;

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
    if let Some(bad) = tokens.iter().find(|token| token.bad) {
        super::given_up(bad.start);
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
    let ends = tokens
        .iter()
        .rfind(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .is_some_and(|token| text[token.end as usize..].contains('\n'));
    super::reader_starts();
    if !ends {
        // The grammar asks for a line break behind the last token, the language does not.
        super::beyond_grammar();
    }
    let mut skim = Skim::new(path, text, tokens);
    if skim.file().is_err() {
        super::given_up(
            skim.tokens
                .get(skim.pos)
                .map_or(u32::MAX, |token| token.start),
        );
        return None;
    }
    let mut parsed = skim.assemble(path, hooks);
    super::super::go_embed::collect(text, &mut parsed);
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

fn token_text<'a>(src: &'a str, token: &Token) -> &'a str {
    src.get(token.start as usize..token.end as usize)
        .unwrap_or_default()
}

/// Words, numbers and runes the lexer accepts but the grammar rejects; the file bails. Go identifiers are
/// unicode letters or `_`, then letters, digits, or `_`.
fn words_invalid(text: &str, tokens: &[Token]) -> bool {
    tokens.iter().any(|token| {
        if token.kind == Tok::Number {
            return !is_number(token_text(text, token));
        }
        // One character or one escape: `''` and `'ab'` are grammar errors.
        if token.kind == Tok::Rune {
            let content = token_text(text, token).trim_matches('\'');
            return !content.contains('\\') && content.chars().count() != 1;
        }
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

/// The lexer takes every letter behind a digit into the number: `2.F()` is no selector.
fn is_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    let prefixed = bytes.first() == Some(&b'0')
        && bytes
            .get(1)
            .is_some_and(|byte| matches!(byte | 0x20, b'x' | b'b' | b'o'));
    prefixed
        || text.strip_suffix('i').unwrap_or(text).bytes().all(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'e' | b'E' | b'+' | b'-')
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
    name: crate::domain::name::Name,
    qualifier: Option<crate::domain::name::Name>,
    byte: usize,
    line: u32,
    arity: u8,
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
    Call,
    Composite,
    Other,
}

/// What stands in the brackets behind a name.
#[derive(Clone, Copy)]
enum Argument {
    /// Written like a type: `[int, string]`, `[[]Row]`, `[map[string]int]`.
    Types,
    /// A type or an index: the first name of `[Row]`, `[*Row]`, `[at.Row]`, `[List[Row]]`.
    Name(usize, usize),
    /// An index, a slice range or a calculation.
    Value,
}

struct Brackets {
    argument: Argument,
    /// A `{` on the same line follows.
    literal: bool,
}

#[derive(Clone)]
enum PostfixHead {
    Ident {
        byte: usize,
    },
    Selector {
        start: usize,
        name_byte: usize,
        simple: bool,
    },
    /// A name with type arguments, or an element of an indexed value: `Map[int, string]`,
    /// `handlers[kind]`.
    Instance {
        start: usize,
        /// Index of the name in `Skim::reads`.
        read: usize,
        argument: Argument,
    },
    Paren {
        start: usize,
        /// `T` or `pkg.T` when the parentheses hold exactly `*T`.
        pointer: Option<Shape>,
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
            PostfixHead::Instance { start, .. } => *start,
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
    reads: usize,
    bindings: usize,
    matches: usize,
    last_end: usize,
    last_line: u32,
    last_end_line: u32,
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
    depth: usize,
    last_line: u32,
    last_end_line: u32,
    stop_compound: bool,
    header_assign: bool,
    package: Option<String>,
    defs: Vec<Def>,
    refs: Vec<RawRef>,
    /// Identifiers that start an operand, in source order.
    reads: Vec<Read>,
    bindings: Vec<Local>,
    fields: Vec<RawField>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    matches: usize,
    peek_pos: std::cell::Cell<usize>,
    peek_idx: std::cell::Cell<[usize; 3]>,
}

impl<'a> Skim<'a> {
    fn new(path: &'a str, src: &'a str, tokens: Vec<Token>) -> Self {
        let token_count = tokens.len();
        Skim {
            path,
            src,
            tokens,
            pos: 0,
            last_end: 0,
            depth: 0,
            last_line: 1,
            last_end_line: 1,
            stop_compound: false,
            header_assign: false,
            package: None,
            defs: Vec::with_capacity(token_count / 12),
            refs: Vec::with_capacity(token_count / 3),
            reads: Vec::with_capacity(token_count / 6),
            bindings: Vec::with_capacity(token_count / 12),
            fields: Vec::with_capacity(token_count / 24),
            envs: Vec::new(),
            imports: Vec::new(),
            matches: 0,
            peek_pos: std::cell::Cell::new(usize::MAX),
            peek_idx: std::cell::Cell::new([0; 3]),
        }
    }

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
            reads: self.reads.len(),
            bindings: self.bindings.len(),
            matches: self.matches,
            last_end: self.last_end,
            last_line: self.last_line,
            last_end_line: self.last_end_line,
            header_assign: self.header_assign,
            defs: self.defs.len(),
            fields: self.fields.len(),
            envs: self.envs.len(),
        }
    }

    fn rollback(&mut self, snap: Snapshot) {
        self.pos = snap.pos;
        self.refs.truncate(snap.refs);
        self.reads.truncate(snap.reads);
        self.bindings.truncate(snap.bindings);
        self.matches = snap.matches;
        self.last_end = snap.last_end;
        self.last_line = snap.last_line;
        self.last_end_line = snap.last_end_line;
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

    /// The selector operand as the facts record it (`go_text::receiver`).
    fn qualifier_text(&self, start: usize, end: usize) -> String {
        go_text::receiver(self.slice(start, end))
    }

    /// Runs one lexical block: its locals end with it.
    fn scoped(&mut self, parse: fn(&mut Self) -> SkimResult<()>) -> SkimResult<()> {
        let from = self.bindings.len();
        parse(self)?;
        self.close_locals(from, self.last_end);
        Ok(())
    }

    fn close_locals(&mut self, from: usize, end: usize) {
        for local in &mut self.bindings[from..] {
            local.end.get_or_insert(end);
        }
    }

    /// Text of the next expression, which `parse_expr` consumes.
    fn parse_value(&mut self, in_header: bool) -> SkimResult<(Shape, &'a str)> {
        let start = self.peek_code().map_or(0, |token| token.start as usize);
        let shape = self.parse_expr(in_header)?;
        Ok((shape, self.slice(start, self.last_end)))
    }

    /// The names starting at these bytes, as the shared declaration rules take them.
    fn local_names(&self, starts: impl Iterator<Item = usize>) -> Vec<LocalName<'a>> {
        starts
            .filter_map(|start| {
                let token = self.token_at(start)?;
                Some((token_text(self.src, token), start, token.line))
            })
            .collect()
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
                    name: name.into(),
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
                    name: name.into(),
                    qualifier: Some(qualifier.into()),
                    byte: *name_byte,
                    line,
                    arity: crate::domain::facts::NO_ARITY,
                })?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// The name behind `*` when the tokens since `from` are exactly `*T` or `*pkg.T`.
    fn pointer_operand(&self, from: usize) -> Option<Shape> {
        let mut code = self.tokens[from..self.pos]
            .iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment));
        let word = |token: &&Token| {
            token.kind == Tok::Word
                && !matches!(self.text(token), "true" | "false" | "nil" | "iota")
        };
        code.next().filter(|token| self.text(token) == "*")?;
        let start = code.next().filter(word)?.start as usize;
        if code.next().is_none() {
            return Some(Shape::Ident { byte: start });
        }
        let name_byte = code.next().filter(word)?.start as usize;
        code.next()
            .is_none()
            .then_some(Shape::Selector { start, name_byte })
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
            name: name.into(),
            qualifier: qualifier.map(Into::into),
            byte: token.start as usize,
            line: token.line,
            arity: crate::domain::facts::NO_ARITY,
        });
        Ok(index)
    }

    /// Parses a type expression, emitting a type reference for every type identifier in it.
    fn parse_type(&mut self) -> SkimResult<TypeInfo> {
        self.deeper(|skim| skim.parse_type_inside())
    }

    fn parse_type_inside(&mut self) -> SkimResult<TypeInfo> {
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
            // The parameters of a function type name no variable.
            let locals = self.bindings.len();
            self.parse_params()?;
            let end = match self.parse_result_list()? {
                Some((_, end)) => end,
                None => self.last_end,
            };
            self.bindings.truncate(locals);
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
                self.reads.push(Read {
                    start: head.start as usize,
                    end: head.end as usize,
                    line: head.line,
                    member: None,
                    call: None,
                });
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

    /// One parenthesized parameter list: every name is a local; unnamed elements are bare
    /// types. Returns the elements for receiver and result handling.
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
                    let generic_ok = self.parse_type_args().is_ok()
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
                        if names.len() > 1 {
                            return Err(());
                        }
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
                    let written = if variadic {
                        format!("...{}", self.slice(info.start, info.end))
                    } else {
                        self.slice(info.start, info.end).to_owned()
                    };
                    let names = self.local_names(names.iter().map(|(byte, _)| *byte));
                    declare_typed(&names, &written, elem_start, None, &mut self.bindings);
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

    /// Whether a field tag follows: `Base `json:"base"``.
    fn at_tag(&self) -> bool {
        self.peek_code()
            .is_some_and(|token| matches!(token.kind, Tok::Str | Tok::RawStr))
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
                || !self.same_line_cont()
                || self.at_tag()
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
                if self.at_tag() {
                    self.next_code()?;
                }
                terminated = false;
                continue;
            }
            let info = self.parse_type()?;
            if self.at_tag() {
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
                let locals = self.bindings.len();
                self.parse_params()?;
                self.parse_result_list()?;
                self.bindings.truncate(locals);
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
                    if info.plain {
                        self.adjust_embed(&info);
                    }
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
        self.deeper(|skim| skim.parse_unary_inside(in_header))
    }

    fn parse_unary_inside(&mut self, in_header: bool) -> SkimResult<Shape> {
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
            self.next_code()?;
            self.parse_unary(in_header)?;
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

    fn parse_literal_body(&mut self, is_map: bool, indexed: bool) -> SkimResult<()> {
        self.expect_punct(b'{')?;
        loop {
            if self.eat_punct(b'}') {
                break;
            }
            // An elided element carries its type from the outer literal; its body
            // parses like any literal body with no type of its own.
            if self.at_punct(b'{') {
                self.parse_literal_body(false, false)?;
                // The key of a map can be one, too: `{{1, 2}: {3}}`.
                if self.eat_punct(b':') {
                    if self.at_punct(b'{') {
                        self.parse_literal_body(false, false)?;
                    } else {
                        let value = self.parse_expr(false)?;
                        self.emit_value(&value, true)?;
                    }
                }
            } else {
                let reads = self.reads.len();
                let key = self.parse_expr(false)?;
                let keyed =
                    self.at_punct(b':') && !self.peek_code2().is_some_and(|t| self.text(t) == "=");
                if keyed {
                    self.next_code()?;
                    if !indexed && matches!(key, Shape::Ident { .. }) {
                        self.reads.truncate(reads);
                    }
                    // Map keys and selector keys earn a value reference; plain struct
                    // field names do not.
                    if is_map || matches!(key, Shape::Selector { .. }) {
                        self.emit_value(&key, true)?;
                    }
                    if self.at_punct(b'{') {
                        self.parse_literal_body(false, false)?;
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
        let locals = self.bindings.len();
        self.parse_params()?;
        self.parse_result_list()?;
        self.expect_punct(b'{')?;
        self.parse_statements()?;
        self.expect_punct(b'}')?;
        self.close_locals(locals, self.last_end);
        Ok(())
    }

    /// Reads the brackets at the cursor without consuming them.
    fn brackets(&self) -> Option<Brackets> {
        let mut code = self.tokens[self.pos..]
            .iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment));
        code.next()?;
        let mut depth = 1usize;
        let mut name = None;
        let mut plain = true;
        let mut types = false;
        let mut literal_key = false;
        let mut previous = "[";
        let close = loop {
            let token = code.next()?;
            let text = self.text(token);
            match token.kind {
                Tok::Punct => match text {
                    "[" | "(" | "{" => {
                        types |= previous == "[" && text == "[" && depth == 1 && name.is_none();
                        // `rows[[2]int{a, b}]`: a literal is the key, no type argument.
                        literal_key |= text == "{"
                            && depth == 1
                            && previous != "struct"
                            && previous != "interface";
                        plain &= text == "[";
                        depth += 1;
                    }
                    "]" | ")" | "}" => {
                        depth -= 1;
                        if depth == 0 {
                            break token;
                        }
                    }
                    "," => types |= depth == 1,
                    "." => {}
                    "~" => types |= name.is_none(),
                    "*" => plain &= matches!(previous, "[" | "," | "]" | "*"),
                    "-" => {
                        types |= previous == "<" && name.is_none();
                        plain = false;
                    }
                    _ => plain = false,
                },
                Tok::Word => {
                    types |= name.is_none()
                        && matches!(text, "map" | "struct" | "interface" | "chan" | "func");
                    plain &= !matches!(text, "true" | "false" | "nil" | "iota");
                    name = name.or(Some((token.start as usize, token.end as usize)));
                }
                _ => plain = false,
            }
            previous = text;
        };
        let literal = code
            .next()
            .is_some_and(|token| token.line == close.line && self.text(token) == "{");
        let argument = match name {
            _ if literal_key => Argument::Value,
            _ if types => Argument::Types,
            Some((start, end)) if plain => Argument::Name(start, end),
            _ => Argument::Value,
        };
        Some(Brackets { argument, literal })
    }

    /// An index `[i]` or a slice range `[from:to:cap]`.
    fn parse_index(&mut self) -> SkimResult<()> {
        self.expect_punct(b'[')?;
        if self.at_punct(b']') {
            return Err(());
        }
        if !self.at_punct(b':') {
            let index = self.parse_expr(false)?;
            if self.at_punct(b']') {
                self.emit_value(&index, true)?;
            }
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
        Ok(())
    }

    fn parse_postfix(&mut self, in_header: bool) -> SkimResult<Shape> {
        use PostfixHead as Head;
        let first = self.peek_code().copied().ok_or(())?;
        let (mut head, mut shape) = match first.kind {
            Tok::Word => {
                let word = self.text(&first);
                if word == "func" {
                    self.next_code()?;
                    self.parse_func_literal()?;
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
                    self.reads.push(Read {
                        start: first.start as usize,
                        end: first.end as usize,
                        line: first.line,
                        member: None,
                        call: None,
                    });
                    (
                        Head::Ident {
                            byte: first.start as usize,
                        },
                        Shape::Ident {
                            byte: first.start as usize,
                        },
                    )
                }
            }
            Tok::Punct if self.text(&first) == "(" => {
                self.next_code()?;
                let from = self.pos;
                let before = self.snapshot();
                if self.parse_expr(false).is_ok() && self.at_punct(b')') {
                    let pointer = self.pointer_operand(from);
                    self.next_code()?;
                    (
                        Head::Paren {
                            start: first.start as usize,
                            pointer,
                        },
                        Shape::Other,
                    )
                } else {
                    // `([]string)(nil)`, `(func(Row) error)(nil)`, `(*[4]byte)(rows)`
                    self.rollback(before);
                    let info = self.parse_type()?;
                    self.expect_punct(b')')?;
                    if !self.at_punct(b'(') {
                        return Err(());
                    }
                    (Head::TypeExpr { info }, Shape::Other)
                }
            }
            Tok::Punct if self.text(&first) == "." => {
                // `.5` is a dot and a number for the lexer.
                self.next_code()?;
                let number = self.next_code()?;
                if number.kind != Tok::Number || number.start != first.end {
                    return Err(());
                }
                (
                    Head::Other {
                        start: first.start as usize,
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
                let start = head.start();
                if let Head::Ident { byte } = head
                    && let Some(read) = self.reads.last_mut().filter(|read| read.start == byte)
                {
                    read.member = Some((name_byte, name_tok.end as usize, name_tok.line));
                }
                let (next_head, next_shape) = match &head {
                    Head::Ident { byte, .. } => (
                        Head::Selector {
                            start: *byte,
                            name_byte,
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
            // Index, slice or type arguments: `[`...
            if self.at_punct(b'[') && self.same_line_cont() {
                let start = head.start();
                let simple = matches!(
                    &head,
                    Head::Ident { .. } | Head::Selector { simple: true, .. }
                );
                let read = self.reads.len().wrapping_sub(1);
                let brackets = self.brackets().ok_or(())?;
                // Only a literal of a generic type opens a brace here: `Pair[Key, int]{}`.
                if simple && !in_header && brackets.literal {
                    let name = match &head {
                        Head::Selector { name_byte, .. } => *name_byte,
                        _ => start,
                    };
                    let token = self.token_at(name).copied().ok_or(())?;
                    let qualifier = (name != start).then(|| {
                        let (from, to) = self.operand_range(start, name);
                        self.qualifier_text(from, to)
                    });
                    self.emit_type_ref(self.text(&token).to_owned(), qualifier, &token)?;
                    self.parse_type_args()?;
                    self.parse_literal_body(false, false)?;
                    shape = Shape::Composite;
                    head = Head::Other { start };
                    continue;
                }
                let argument = brackets.argument;
                if matches!(argument, Argument::Types) {
                    self.parse_type_args()?;
                } else {
                    self.parse_index()?;
                }
                head = if simple && !matches!(argument, Argument::Value) {
                    Head::Instance {
                        start,
                        read,
                        argument,
                    }
                } else {
                    Head::Other { start }
                };
                shape = Shape::Other;
                continue;
            }
            // Call or conversion: `(`...
            if self.at_punct(b'(') && self.same_line_cont() {
                match &head {
                    Head::Ident { byte } => {
                        let name = self
                            .token_at(*byte)
                            .map_or_else(String::new, |t| self.text(t).to_owned());
                        let line = self.token_at(*byte).map_or(1, |t| t.line);
                        let type_first = name == "make" || name == "new";
                        let (arity, _) = self.parse_call_args(false, type_first)?;
                        self.emit_ref(RawRef {
                            kind: RefKind::Call,
                            name: name.into(),
                            qualifier: None,
                            byte: *byte,
                            line,
                            arity,
                        })?;
                        shape = Shape::Call;
                    }
                    Head::Selector {
                        start, name_byte, ..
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
                            name: name.into(),
                            qualifier: Some(qualifier.into()),
                            byte: *name_byte,
                            line,
                            arity,
                        })?;
                        shape = Shape::Call;
                    }
                    Head::Paren { pointer, .. } => {
                        // `(*T)(x)` converts to a pointer type.
                        if let Some(pointer) = pointer {
                            self.emit_value(pointer, true)?;
                        }
                        // A parenthesized callee earns no call reference (the function
                        // node is no bare identifier or selector), but a var binding
                        // still reads it as the call pattern's function text.
                        self.parse_call_args(false, false)?;
                        shape = Shape::Call;
                    }
                    Head::Instance { read, argument, .. } => {
                        let (read, argument) = (*read, *argument);
                        let (arity, _) = self.parse_call_args(false, false)?;
                        if let Some(read) = self.reads.get_mut(read) {
                            read.call = Some(match argument {
                                Argument::Name(start, end) => (arity, Some((start, end))),
                                _ => (arity, None),
                            });
                        }
                        shape = Shape::Call;
                    }
                    _ => {
                        // A conversion to a written type earns no value references for its
                        // arguments in the engine.
                        let suppress = matches!(head, Head::TypeExpr { .. });
                        let (arity, _) = self.parse_call_args(suppress, false)?;
                        if suppress && arity != 1 {
                            return Err(());
                        }
                        shape = if matches!(head, Head::Other { .. }) {
                            Shape::Call
                        } else {
                            Shape::Other
                        };
                    }
                }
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
                    Head::Ident { byte } => {
                        if let Some(token) = self.token_at(*byte).copied() {
                            self.emit_type_ref(self.text(&token).to_owned(), None, &token)?;
                        }
                        self.parse_literal_body(false, false)?;
                        shape = Shape::Composite;
                        head = Head::Other { start: *byte };
                        continue;
                    }
                    Head::Selector {
                        start,
                        name_byte,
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
                        self.parse_literal_body(false, false)?;
                        shape = Shape::Composite;
                        head = Head::Other { start: *start };
                        continue;
                    }
                    Head::TypeExpr { info } => {
                        let (type_start, is_map) = (info.start, info.is_map);
                        let indexed = is_map || self.src.as_bytes()[type_start] == b'[';
                        self.parse_literal_body(is_map, indexed)?;
                        shape = Shape::Composite;
                        head = Head::Other { start: type_start };
                        continue;
                    }
                    _ => break,
                }
            }
            break;
        }
        // A written type is no value: it needs a literal body or a conversion.
        if matches!(head, Head::TypeExpr { .. }) {
            return Err(());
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
        self.scoped(Self::parse_block_body)
    }

    fn parse_block_body(&mut self) -> SkimResult<()> {
        self.expect_punct(b'{')?;
        self.parse_statements()?;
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
                if eq_tok.kind == Tok::Punct
                    && self.text(eq_tok) == "="
                    && eq_tok.start == after_tok.end
                {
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
    ) -> SkimResult<&'a str> {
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
        let mut values: Vec<&'a str> = Vec::new();
        loop {
            let (shape, value) = self.parse_value(in_header)?;
            values.push(value);
            self.emit_value(&shape, true)?;
            if self.eat_punct(b',') {
                continue;
            }
            break;
        }
        if register_locals {
            let names = self.local_names(names.iter().map(|(byte, _)| *byte));
            declare_values(&names, &values, self.last_end, None, &mut self.bindings);
        }
        Ok(values[0])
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
            self.parse_shortvar(names, in_header, true)?;
            return Ok(());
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
            Some("if") => return self.scoped(Self::parse_if),
            Some("for") => return self.scoped(Self::parse_for),
            Some("switch") => return self.scoped(Self::parse_switch),
            Some("select") => return self.scoped(Self::parse_select),
            Some("return") => {
                self.next_code()?;
                // A line break ends the statement: `return` in front of `case` or a label.
                if self.same_line_cont() && !self.at_punct(b';') && !self.at_punct(b'}') {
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
                return if matches!(shape, Shape::Call) {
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
            // `retry: for {`
            if self.same_line_cont() && !self.at_punct(b';') && !self.at_punct(b'}') {
                return self.parse_stmt();
            }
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
                self.scoped(Self::parse_if)?;
            } else {
                self.parse_block()?;
            }
        }
        Ok(())
    }

    fn parse_for(&mut self) -> SkimResult<()> {
        self.next_code()?; // `for`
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
            let defines = self.eat_punct(b':');
            self.expect_punct(b'=')?;
            self.next_code()?; // `range`
            let (_, value) = self.parse_value(true)?;
            if defines {
                let names = self.local_names(names.iter().map(|(byte, _)| *byte));
                declare_range(&names, value, self.last_end, None, &mut self.bindings);
            }
            self.parse_block()?;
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

    /// Whether the header ends in `.(type)`, and whether a statement stands in front of it.
    fn header_is_type_switch(&self) -> (bool, bool) {
        let mut initial = false;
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
                    return (true, initial);
                }
                ";" => initial |= paren == 0 && bracket == 0 && brace == 0,
                _ => {}
            }
            if paren < 0 || bracket < 0 {
                break;
            }
        }
        (false, initial)
    }

    fn parse_clause_statements(&mut self) -> SkimResult<()> {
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
        Ok(())
    }

    fn parse_switch(&mut self) -> SkimResult<()> {
        self.next_code()?; // `switch`
        let (type_switch, initial) = self.header_is_type_switch();
        if type_switch && initial {
            // `switch row := load(); row.(type) {`: only the last part can name the guard.
            self.parse_simple_stmt(true)?;
            self.expect_punct(b';')?;
        }
        self.header_assign = false;
        // A type-switch guard is its own grammar node, not a short_var_declaration: its
        // name is a local of every clause.
        let mut alias = None;
        let mut value = "";
        if type_switch && let Some(names) = self.shortvar_lookahead() {
            alias = names.first().copied();
            value = self.parse_shortvar(names, true, false)?;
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
            let locals = self.bindings.len();
            let clause = self.peek_code().map_or(0, |token| token.start as usize);
            let mut types: Vec<&'a str> = Vec::new();
            if self.eat_word("case") {
                if type_switch {
                    loop {
                        let info = self.parse_type()?;
                        types.push(self.slice(info.start, info.end));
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
            let end = self.peek_code().map_or(0, |token| token.start as usize);
            self.close_locals(locals, end);
            if let Some((start, _)) = alias {
                let name = *self.local_names(std::iter::once(start)).first().ok_or(())?;
                // The guard is `operand.(type)`.
                let operand = value.rsplit_once('.').map_or(value, |(operand, _)| operand);
                declare_case(name, operand, &types, (clause, end), &mut self.bindings);
            }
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
            let locals = self.bindings.len();
            if self.eat_word("case") {
                self.parse_simple_stmt(false)?;
                self.expect_punct(b':')?;
            } else if self.eat_word("default") {
                self.expect_punct(b':')?;
            } else {
                return Err(());
            }
            self.parse_clause_statements()?;
            let end = self.peek_code().map_or(0, |token| token.start as usize);
            self.close_locals(locals, end);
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
        self.parse_result_list()?;
        let mut body_brace = None;
        if self.at_punct(b'{') {
            body_brace = Some(self.peek_code().map_or(0, |t| t.start as usize));
            self.next_code()?;
            self.parse_statements()?;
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

    /// Whether the brackets behind a type name declare parameters (`[T any]`, `[K, V any]`)
    /// rather than start an array or slice type (`[]T`, `[N]T`, `[N * M]T`).
    fn declares_type_params(&self) -> bool {
        let mut code = self.tokens[self.pos..]
            .iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment));
        if code.next().is_none_or(|token| self.text(token) != "[")
            || code.next().is_none_or(|token| token.kind != Tok::Word)
        {
            return false;
        }
        let Some(third) = code.next() else {
            return false;
        };
        match self.text(third) {
            "," | "[" | "~" | "(" => true,
            // Go reads `[N *M]` as a length; a constraint needs more: `[P *T,]`.
            "*" => code.nth(1).is_some_and(|token| self.text(token) != "]"),
            _ => third.kind == Tok::Word,
        }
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
            if self.declares_type_params() {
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
                // `const ( A = 1; B = 2 )` on one line is an error of the grammar only.
                if self.peek_code().is_some_and(|t| t.line == self.last_line) {
                    super::beyond_grammar();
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
            let mut values: Vec<&'a str> = Vec::new();
            if self.at_punct(b'=') && self.peek_code().is_some_and(|t| t.line != self.last_line) {
                return Err(());
            }
            if self.eat_punct(b'=') {
                loop {
                    let (shape, value) = self.parse_value(false)?;
                    values.push(value);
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
            let spec_end = self.last_end;
            let end_line = self.last_end_line;
            let (_, last_name) = names.last().cloned().ok_or(())?;
            let (last_byte, _) = names.last().cloned().ok_or(())?;
            let names = self.local_names(names.iter().map(|(byte, _)| *byte));
            if is_var && top_level {
                let written = type_range.map(|(start, end)| self.slice(start, end));
                declare_package(&names, written, &values, spec_end, &mut self.bindings);
            } else if !top_level {
                if let Some((start, end)) = type_range {
                    let written = self.slice(start, end);
                    declare_typed(&names, written, spec_end, None, &mut self.bindings);
                } else {
                    declare_values(&names, &values, spec_end, None, &mut self.bindings);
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
            let start = token.start as usize;
            let trails =
                crate::extract::engine::trails_code(self.src.as_bytes(), start, end_line, expected);
            if !trails && !(token.start == 0 && text.starts_with("#!")) {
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
            reads,
            bindings,
            fields,
            envs,
            mut imports,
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
            let signature = if matches!(kind, SymKind::Fn | SymKind::Method) {
                let end = def.body_brace.unwrap_or(def.end);
                engine::go_signature(src.get(def.start..end).unwrap_or_default())
            } else {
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
                crate::domain::facts::clip(
                    &engine::compact_parameters(signature_input, &def.name, 160),
                    160,
                )
            };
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
        let folded = fold(refs);
        let local_functions: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let shadows = Shadows::new(&bindings, |byte| {
            scope_of(byte).and_then(|s| u32::try_from(s).ok())
        });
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
                && shadows.hide(&raw.name, raw.byte, scope)
            {
                continue;
            }
            rows.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope,
                    line: raw.line,
                    byte: raw.byte as u32,
                    arity: raw.arity,
                },
                raw.byte,
            ));
        }
        let taken: HashSet<usize> = rows.iter().map(|(_, byte)| *byte).collect();
        let read = read_refs(reads, src, &imports, &shadows, &taken, |byte| {
            scope_of(byte).and_then(|scope| u32::try_from(scope).ok())
        });
        rows.extend(read.into_iter().map(|reference| {
            let byte = reference.byte as usize;
            (reference, byte)
        }));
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
        let facts_refs: Vec<Ref> = rows.into_iter().map(|(reference, _)| reference).collect();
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
        let mut facts_bindings = bindings_of(bindings, &facts_refs, |position| {
            scope_of(position).and_then(|scope| u32::try_from(scope).ok())
        });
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
