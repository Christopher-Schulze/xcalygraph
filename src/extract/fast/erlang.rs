//! Erlang fast extractor (TASK 249): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/erlang.scm` plus engine assembly and the Beam
//! Erlang pack hooks), or bails so the engine runs unchanged. Fact identity is the contract:
//! the differential oracle in `tests` proves it over fixtures here and over the cowboy corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet as HashSet;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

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
    let tokens: Vec<Token> = Lexer::new_erl(source).collect();
    if tokens.iter().any(|token| token.bad) {
        return None;
    }
    // Erlang number tokens must spell a number (`1binary` is a parse error
    // even though the lexer reads it as one alphanumeric run).
    if tokens.iter().any(|token| {
        token.kind == Tok::Number
            && !erlang_number_valid(
                text.get(token.start as usize..token.end as usize)
                    .unwrap_or_default(),
            )
    }) {
        return None;
    }
    // Significant tokens: everything but comments. `$char` literals keep
    // their `$` as an operand marker while the char byte (and any escape
    // letter) is folded away so it never reads as syntax.
    let bytes = text.as_bytes();
    let mut sig: Vec<usize> = Vec::with_capacity(tokens.len());
    let mut position = 0;
    while position < tokens.len() {
        let token = &tokens[position];
        if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            let is_dollar =
                token.kind == Tok::Punct && bytes.get(token.start as usize) == Some(&b'$');
            if is_dollar {
                let next = tokens.get(position + 1);
                let adjacent = next.is_some_and(|next| {
                    next.start == token.end
                        && !matches!(next.kind, Tok::LineComment | Tok::BlockComment)
                });
                if adjacent {
                    sig.push(position);
                    position += 1;
                    // An escaped char (`$\n`): also fold the escape letter.
                    let escaped = tokens.get(position).is_some_and(|token| {
                        token.kind == Tok::Punct && bytes.get(token.start as usize) == Some(&b'\\')
                    });
                    if escaped {
                        position += 1;
                    }
                    position += 1;
                    continue;
                }
                if bytes.get(token.end as usize) == Some(&b'\n') {
                    position += 1;
                    continue;
                }
            }
            sig.push(position);
        }
        position += 1;
    }
    // The grammar errors on a file that ends right after a token with no newline
    // terminator (truncations); bail rather than complete.
    let &last = sig.last()?;
    let last_token = &tokens[last];
    if !(last_token.kind == Tok::Punct && bytes.get(last_token.start as usize) == Some(&b'.')) {
        return None;
    }
    if !text[last_token.end as usize..].contains('\n') {
        return None;
    }
    let match_of = brackets(&tokens, &sig, bytes)?;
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
        match_of,
        defs: Vec::new(),
        refs: Vec::new(),
        imports: Vec::new(),
        envs: Vec::new(),
        package: None,
        suppress: HashSet::default(),
    };
    skim.scan().ok()?;
    if skim.defs.len() + skim.refs.len() + skim.imports.len() + skim.envs.len() > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

/// Whether a lexer number token spells an Erlang integer or float:
/// decimal digits with `_` separators, a `base#digits` form, an optional
/// fractional part, and an optional exponent. Letters outside the
/// exponent or base digits are invalid.
fn erlang_number_valid(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let digits = |index: &mut usize| {
        let start = *index;
        while *index < bytes.len() && (bytes[*index].is_ascii_digit() || bytes[*index] == b'_') {
            *index += 1;
        }
        *index > start
    };
    if !digits(&mut index) {
        return false;
    }
    if bytes.get(index) == Some(&b'#') {
        index += 1;
        let start = index;
        while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
        {
            index += 1;
        }
        return index > start && index == bytes.len();
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        if !digits(&mut index) {
            return false;
        }
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        if !digits(&mut index) {
            return false;
        }
    }
    index == bytes.len()
}

/// Matching sig index for every bracket token (`(`/`[`/`{` and closers), `-1` otherwise.
fn brackets(tokens: &[Token], sig: &[usize], bytes: &[u8]) -> Option<Vec<i32>> {
    let mut matching = vec![-1i32; sig.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (position, &full) in sig.iter().enumerate() {
        let token = &tokens[full];
        if token.kind != Tok::Punct {
            continue;
        }
        match bytes[token.start as usize] {
            b'(' | b'[' | b'{' => stack.push(position),
            b')' | b']' | b'}' => {
                let open = stack.pop()?;
                let pair = (
                    bytes[tokens[sig[open]].start as usize],
                    bytes[token.start as usize],
                );
                if !matches!(pair, (b'(', b')') | (b'[', b']') | (b'{', b'}')) {
                    return None;
                }
                matching[open] = i32::try_from(position).ok()?;
                matching[position] = i32::try_from(open).ok()?;
            }
            _ => {}
        }
    }
    if stack.is_empty() {
        Some(matching)
    } else {
        None
    }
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
    name: String,
    qualifier: Option<String>,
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
    match_of: Vec<i32>,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    imports: Vec<Import>,
    envs: Vec<RawEnv>,
    package: Option<String>,
    suppress: HashSet<usize>,
}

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

    fn txt(&self, index: usize) -> &str {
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
        token.kind == Tok::Punct
            && self
                .src
                .as_bytes()
                .get(token.start as usize)
                .copied()
                .unwrap_or(0)
                == byte
    }

    fn at_end(&self, index: usize) -> bool {
        index >= self.sig.len()
    }

    fn match_at(&self, index: usize) -> Bail<usize> {
        match self.match_of.get(index).copied() {
            Some(value) if value >= 0 => usize::try_from(value).map_err(|_| ()),
            _ => Err(()),
        }
    }

    fn opener(&self, index: usize) -> bool {
        self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{')
    }

    fn closer(&self, index: usize) -> bool {
        self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
    }

    /// An Erlang atom: a lower-case word or a quoted atom (a `Rune` token).
    fn is_atom(&self, index: usize) -> bool {
        let token = self.tok(index);
        match token.kind {
            Tok::Rune => true,
            Tok::Word => self
                .txt(index)
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_lowercase()),
            _ => false,
        }
    }

    /// Top-level comma count plus one inside the parens at `open` (0 when empty).
    /// Counts over the full token list so `$char` arguments (folded out of
    /// the significant stream) still count, and binary segments
    /// (`<<...>>`) are one argument despite their bracket-free commas.
    fn count_args(&self, open: usize) -> Bail<usize> {
        let close = self.match_at(open)?;
        if close == open + 1 && self.sig[open] + 1 == self.sig[close] {
            return Ok(0);
        }
        if self.punct(close - 1, b',') {
            return Err(());
        }
        let bytes = self.src.as_bytes();
        let punct_at = |full: usize, byte: u8| {
            self.tokens[full].kind == Tok::Punct
                && bytes.get(self.tokens[full].start as usize) == Some(&byte)
        };
        let mut count = 0usize;
        let mut saw_arg = false;
        let mut depth = 0i32;
        let mut binary_depth = 0usize;
        // Adjacent operands at depth 0 (e.g. `f(N M)`) are a parse error.
        let mut prev_operand = false;
        let mut last_was_operator = false;
        let mut expect_operand = true;
        let mut after_hash = false;
        let mut record_name = false;
        let mut prev_dot = false;
        // Per-level (prev_operand, expect_operand, last_was_operator,
        // after_hash, record_name, prev_dot, saw_token) so adjacency inside
        // nested groups is judged with a fresh expectation at each level.
        let mut stack: Vec<(bool, bool, bool, bool, bool, bool, bool)> = Vec::new();
        let mut saw_level = false;
        // Whether each level is a map literal (`#{...}`).
        let mut level_map: Vec<bool> = Vec::new();
        // Whether the current map field already saw its `=>`/`:=` pair.
        let mut level_map_op: Vec<bool> = Vec::new();
        // Whether a clause arrow was seen at each level: `;` separates
        // clauses only after an arrow on the same level.
        let mut level_arrow: Vec<bool> = vec![false];
        // Whether a clause head is open at each level (an arrow may follow).
        let mut level_head: Vec<bool> = vec![false];
        // Block frames (case/receive/if/try/begin/fun) per bracket level:
        // whether each open block is past its clause arrow. Commas inside
        // a clause body are expression separators, not argument separators.
        let mut level_frames: Vec<Vec<bool>> = vec![Vec::new()];
        let mut full = self.sig[open] + 1;
        let end = self.sig[close];
        while full < end {
            let token = &self.tokens[full];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                full += 1;
                continue;
            }
            if punct_at(full, b'$') {
                saw_arg = true;
                if binary_depth == 0 {
                    if prev_operand {
                        return Err(());
                    }
                    prev_operand = true;
                    last_was_operator = false;
                    expect_operand = false;
                    after_hash = false;
                    record_name = false;
                    prev_dot = false;
                }
                full += 1;
                if full < end && self.tokens[full].start == token.end {
                    let escaped = punct_at(full, b'\\');
                    full += 1;
                    if escaped && full < end && self.tokens[full].start == self.tokens[full - 1].end
                    {
                        full += 1;
                    }
                }
                continue;
            }
            saw_arg = true;
            if !(token.kind == Tok::Punct
                && matches!(bytes[token.start as usize], b')' | b']' | b'}'))
            {
                saw_level = true;
            }
            if matches!(token.kind, Tok::Punct) {
                match bytes[token.start as usize] {
                    b'(' | b'[' | b'{' => {
                        if bytes[token.start as usize] == b'(' && binary_depth == 0 {
                            // `mod:name = (...)` inside arguments likewise.
                            let mut prevs: Vec<usize> = Vec::new();
                            let mut look = full;
                            while look > 0 && prevs.len() < 3 {
                                look -= 1;
                                if matches!(
                                    self.tokens[look].kind,
                                    Tok::LineComment | Tok::BlockComment
                                ) {
                                    continue;
                                }
                                prevs.push(look);
                            }
                            if prevs.len() == 3
                                && self.tokens[prevs[0]].kind == Tok::Punct
                                && !matches!(
                                    bytes[self.tokens[prevs[0]].start as usize],
                                    b')' | b']' | b'}'
                                )
                                && matches!(self.tokens[prevs[1]].kind, Tok::Word | Tok::Rune)
                                && punct_at(prevs[2], b':')
                            {
                                return Err(());
                            }
                            // An empty group `( )` is no expression.
                            let prev_operand = !prevs.is_empty()
                                && ((matches!(self.tokens[prevs[0]].kind, Tok::Word | Tok::Rune)
                                    && {
                                        let tok = &self.tokens[prevs[0]];
                                        let word = self
                                            .src
                                            .get(tok.start as usize..tok.end as usize)
                                            .unwrap_or_default();
                                        tok.kind != Tok::Word
                                            || !matches!(
                                                word,
                                                "case"
                                                    | "receive"
                                                    | "try"
                                                    | "if"
                                                    | "begin"
                                                    | "catch"
                                                    | "of"
                                                    | "after"
                                                    | "when"
                                                    | "cond"
                                                    | "andalso"
                                                    | "orelse"
                                                    | "and"
                                                    | "or"
                                                    | "rem"
                                                    | "div"
                                                    | "band"
                                                    | "bor"
                                                    | "bxor"
                                                    | "bsl"
                                                    | "bsr"
                                                    | "not"
                                                    | "bnot"
                                                    | "end"
                                            )
                                    })
                                    || matches!(
                                        bytes[self.tokens[prevs[0]].start as usize],
                                        b')' | b']' | b'}'
                                    ));
                            let mut look = full + 1;
                            while look < end
                                && matches!(
                                    self.tokens[look].kind,
                                    Tok::LineComment | Tok::BlockComment
                                )
                            {
                                look += 1;
                            }
                            if !prev_operand && punct_at(look, b')') {
                                return Err(());
                            }
                        }
                        if bytes[token.start as usize] == b'{' && record_name && binary_depth == 0 {
                            let sig_open = self.sig.partition_point(|&s| s < full);
                            if self.sig.get(sig_open) == Some(&full) {
                                let tuple_close = self.match_at(sig_open)?;
                                if !self.record_fields_valid(sig_open, tuple_close)? {
                                    return Err(());
                                }
                            }
                        }
                        if binary_depth == 0 {
                            if prev_operand && bytes[token.start as usize] != b'(' && !record_name {
                                return Err(());
                            }
                            prev_operand = true;
                            last_was_operator = false;
                            expect_operand = false;
                            after_hash = false;
                            record_name = false;
                            prev_dot = false;
                        }
                        stack.push((
                            prev_operand,
                            expect_operand,
                            last_was_operator,
                            after_hash,
                            record_name,
                            prev_dot,
                            saw_level,
                        ));
                        saw_level = false;
                        let is_map = bytes[token.start as usize] == b'{' && {
                            let mut look = full;
                            let mut found = false;
                            while look > 0 {
                                look -= 1;
                                if matches!(
                                    self.tokens[look].kind,
                                    Tok::LineComment | Tok::BlockComment
                                ) {
                                    continue;
                                }
                                found = punct_at(look, b'#');
                                break;
                            }
                            found
                        };
                        level_map.push(is_map);
                        level_map_op.push(false);
                        level_arrow.push(false);
                        level_head.push(false);
                        level_frames.push(Vec::new());
                        prev_operand = false;
                        expect_operand = true;
                        last_was_operator = false;
                        after_hash = false;
                        record_name = false;
                        prev_dot = false;
                        depth += 1;
                    }
                    b')' | b']' | b'}' => {
                        depth -= 1;
                        level_map.pop();
                        level_map_op.pop();
                        level_arrow.pop();
                        level_head.pop();
                        level_frames.pop();
                        // A trailing operator inside the group just closed
                        // (`{By=}`) is a parse error.
                        if binary_depth == 0 && expect_operand && saw_level {
                            return Err(());
                        }
                        if let Some((prev, expect, last, hash, name, dot, saw)) = stack.pop() {
                            prev_operand = prev;
                            expect_operand = expect;
                            last_was_operator = last;
                            after_hash = hash;
                            record_name = name;
                            prev_dot = dot;
                            saw_level = saw;
                        }
                        if binary_depth == 0 {
                            prev_operand = true;
                            last_was_operator = false;
                            expect_operand = false;
                            after_hash = false;
                            record_name = false;
                            prev_dot = false;
                        }
                    }
                    b'<' if punct_at(full + 1, b'<')
                        && self.tokens[full + 1].start == token.end =>
                    {
                        let sig_pos = self.sig.partition_point(|&s| s < full);
                        if self.sig.get(sig_pos) == Some(&full) {
                            let Some(after) = self.binary_close(sig_pos + 2, self.sig.len())?
                            else {
                                return Err(());
                            };
                            if !self.binary_segments_valid(sig_pos + 2, after - 2)? {
                                return Err(());
                            }
                        }
                        binary_depth += 1;
                        expect_operand = false;
                        after_hash = false;
                        record_name = false;
                        prev_dot = false;
                        full += 1;
                    }
                    b'>' if punct_at(full + 1, b'>')
                        && self.tokens[full + 1].start == token.end
                        && binary_depth > 0 =>
                    {
                        binary_depth -= 1;
                        if binary_depth == 0 {
                            prev_operand = true;
                            last_was_operator = false;
                            expect_operand = false;
                            after_hash = false;
                            record_name = false;
                            prev_dot = false;
                        }
                        full += 1;
                    }
                    b',' => {
                        if binary_depth == 0 {
                            if expect_operand {
                                return Err(());
                            }
                            if level_map.last().copied().unwrap_or(false)
                                && let Some(top) = level_map_op.last_mut()
                            {
                                *top = false;
                            }
                            prev_operand = false;
                            last_was_operator = false;
                            expect_operand = true;
                            after_hash = false;
                            record_name = false;
                            prev_dot = false;
                            if depth == 0
                                && !level_frames
                                    .last()
                                    .is_some_and(|frames| frames.iter().any(|body| *body))
                            {
                                count += 1;
                            }
                        }
                    }
                    _ => {
                        if binary_depth == 0 {
                            if punct_at(full, b'\\') {
                                // A backslash outside a char/string literal.
                                return Err(());
                            }
                            if (punct_at(full, b'=')
                                && punct_at(full + 1, b'>')
                                && self.tokens[full + 1].start == token.end)
                                || (punct_at(full, b':')
                                    && (punct_at(full + 1, b'=') || punct_at(full + 1, b':'))
                                    && self.tokens[full + 1].start == token.end)
                            {
                                // Map/type operator pair (`=>`, `:=`, `::`):
                                // only inside a map, in operator position.
                                if expect_operand || !level_map.last().copied().unwrap_or(false) {
                                    return Err(());
                                }
                                if let Some(top) = level_map_op.last_mut() {
                                    *top = true;
                                }
                                expect_operand = true;
                                full += 1;
                            } else if punct_at(full, b':')
                                && level_map.last().copied().unwrap_or(false)
                            {
                                // A lone `:` is no map field separator.
                                return Err(());
                            } else if punct_at(full, b'=')
                                && level_map.last().copied().unwrap_or(false)
                                && !level_map_op.last().copied().unwrap_or(false)
                            {
                                // `=` is no map field separator.
                                return Err(());
                            } else if punct_at(full, b';') {
                                if !level_arrow.last().copied().unwrap_or(false) {
                                    return Err(());
                                }
                                let sig_pos = self.sig.partition_point(|&s| s < full);
                                if self.sig.get(sig_pos) == Some(&full)
                                    && !self.clause_arrow_ahead(sig_pos + 1, self.sig.len())?
                                {
                                    return Err(());
                                }
                                if let Some(top) = level_arrow.last_mut() {
                                    *top = false;
                                }
                                if let Some(top) = level_head.last_mut() {
                                    *top = true;
                                }
                                if let Some(frame) =
                                    level_frames.last_mut().and_then(|frames| frames.last_mut())
                                {
                                    *frame = false;
                                }
                                expect_operand = true;
                            } else if punct_at(full, b'-')
                                && punct_at(full + 1, b'>')
                                && self.tokens[full + 1].start == token.end
                            {
                                // Clause arrow inside the arguments.
                                if expect_operand || !level_head.last().copied().unwrap_or(false) {
                                    return Err(());
                                }
                                if let Some(top) = level_arrow.last_mut() {
                                    *top = true;
                                }
                                if let Some(top) = level_head.last_mut() {
                                    *top = false;
                                }
                                if let Some(frame) =
                                    level_frames.last_mut().and_then(|frames| frames.last_mut())
                                {
                                    *frame = true;
                                }
                                expect_operand = true;
                                full += 1;
                            } else if punct_at(full, b'?') || punct_at(full, b'#') {
                                // Macro/record operand prefix.
                                if punct_at(full, b'?') {
                                    let mut look = full + 1;
                                    while look < end
                                        && matches!(
                                            self.tokens[look].kind,
                                            Tok::LineComment | Tok::BlockComment
                                        )
                                    {
                                        look += 1;
                                    }
                                    if look >= end
                                        || !matches!(self.tokens[look].kind, Tok::Word | Tok::Rune)
                                    {
                                        return Err(());
                                    }
                                }
                                if punct_at(full, b'#') {
                                    // `#name` must be a record tuple or field
                                    // access; `#{` is a map.
                                    let mut look = full + 1;
                                    while look < end
                                        && matches!(
                                            self.tokens[look].kind,
                                            Tok::LineComment | Tok::BlockComment
                                        )
                                    {
                                        look += 1;
                                    }
                                    let mut ok = punct_at(look, b'{');
                                    if !ok
                                        && look < end
                                        && matches!(self.tokens[look].kind, Tok::Word | Tok::Rune)
                                    {
                                        let mut after = look + 1;
                                        while after < end
                                            && matches!(
                                                self.tokens[after].kind,
                                                Tok::LineComment | Tok::BlockComment
                                            )
                                        {
                                            after += 1;
                                        }
                                        ok = punct_at(after, b'{')
                                            || punct_at(after, b'.')
                                            || punct_at(after, b':');
                                    }
                                    if !ok {
                                        return Err(());
                                    }
                                }
                                after_hash = punct_at(full, b'#');
                                record_name = false;
                                prev_dot = false;
                            } else if expect_operand {
                                if !punct_at(full, b'-') && !punct_at(full, b'+') {
                                    return Err(());
                                }
                            } else {
                                expect_operand = true;
                            }
                            if punct_at(full, b'.') {
                                prev_dot = true;
                                after_hash = false;
                            } else if !punct_at(full, b'#') {
                                after_hash = false;
                                record_name = false;
                                prev_dot = false;
                            }
                            prev_operand = false;
                            last_was_operator = true;
                        }
                    }
                }
            } else if binary_depth == 0 {
                let text = self
                    .src
                    .get(token.start as usize..token.end as usize)
                    .unwrap_or_default();
                let boundary = token.kind == Tok::Word
                    && matches!(
                        text,
                        "case"
                            | "receive"
                            | "try"
                            | "if"
                            | "begin"
                            | "fun"
                            | "catch"
                            | "of"
                            | "after"
                            | "end"
                            | "when"
                            | "cond"
                            | "andalso"
                            | "orelse"
                            | "and"
                            | "or"
                            | "rem"
                            | "div"
                            | "band"
                            | "bor"
                            | "bxor"
                            | "bsl"
                            | "bsr"
                            | "not"
                            | "bnot"
                    );
                record_name = after_hash || (record_name && prev_dot);
                after_hash = false;
                prev_dot = false;
                if boundary {
                    match text {
                        "end" => {
                            if expect_operand {
                                return Err(());
                            }
                            if let Some(frames) = level_frames.last_mut() {
                                frames.pop();
                            }
                            prev_operand = true;
                            expect_operand = false;
                        }
                        "case" | "receive" | "try" | "if" | "begin" | "cond" => {
                            if !expect_operand {
                                return Err(());
                            }
                            if matches!(text, "case" | "if") {
                                let sig_pos = self.sig.partition_point(|&s| s < full);
                                if self.sig.get(sig_pos) == Some(&full)
                                    && !self.clause_arrow_ahead(sig_pos + 1, self.sig.len())?
                                {
                                    return Err(());
                                }
                            }
                            if text == "receive" {
                                let sig_pos = self.sig.partition_point(|&s| s < full);
                                if self.sig.get(sig_pos) == Some(&full)
                                    && !self.receive_arrow_valid(sig_pos + 1, self.sig.len())?
                                {
                                    return Err(());
                                }
                            }
                            if matches!(text, "receive" | "if")
                                && let Some(top) = level_head.last_mut()
                            {
                                *top = true;
                            }
                            if let Some(frames) = level_frames.last_mut() {
                                frames.push(matches!(text, "try" | "begin"));
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                        "fun" => {
                            if !expect_operand {
                                return Err(());
                            }
                            let sig_pos = self.sig.partition_point(|&s| s < full);
                            let next = sig_pos + 1;
                            let ok = self.sig.get(sig_pos) == Some(&full)
                                && (self.punct(next, b'(')
                                    || (matches!(self.tok(next).kind, Tok::Word | Tok::Rune)
                                        && (self.punct(next + 1, b'(')
                                            || self.punct(next + 1, b'/')
                                            || (self.punct(next + 1, b':')
                                                && matches!(
                                                    self.tok(next + 2).kind,
                                                    Tok::Word | Tok::Rune
                                                )
                                                && self.punct(next + 3, b'/')))));
                            if !ok || !self.fun_head_valid(sig_pos, self.sig.len())? {
                                return Err(());
                            }
                            let clause_form = self.punct(next, b'(')
                                || (matches!(self.tok(next).kind, Tok::Word | Tok::Rune)
                                    && self.punct(next + 1, b'('));
                            if clause_form && let Some(top) = level_head.last_mut() {
                                *top = true;
                            }
                            if clause_form && let Some(frames) = level_frames.last_mut() {
                                frames.push(false);
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                        "of" | "when" => {
                            if expect_operand {
                                return Err(());
                            }
                            let sig_pos = self.sig.partition_point(|&s| s < full);
                            if self.sig.get(sig_pos) == Some(&full)
                                && !self.clause_arrow_ahead(sig_pos + 1, self.sig.len())?
                            {
                                return Err(());
                            }
                            if let Some(top) = level_head.last_mut() {
                                *top = true;
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                        "after" => {
                            let sig_pos = self.sig.partition_point(|&s| s < full);
                            if expect_operand
                                && !(sig_pos > 0 && self.word_is(sig_pos - 1, "receive"))
                            {
                                return Err(());
                            }
                            if self.sig.get(sig_pos) == Some(&full)
                                && !self.clause_arrow_ahead(sig_pos + 1, self.sig.len())?
                            {
                                return Err(());
                            }
                            if let Some(top) = level_head.last_mut() {
                                *top = true;
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                        "andalso" | "orelse" | "and" | "or" | "rem" | "div" | "band" | "bor"
                        | "bxor" | "bsl" | "bsr" => {
                            if expect_operand {
                                return Err(());
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                        "not" | "bnot" => {
                            if !expect_operand {
                                return Err(());
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                        _ => {
                            if text == "catch"
                                && let Some(top) = level_head.last_mut()
                            {
                                *top = true;
                            }
                            prev_operand = false;
                            expect_operand = true;
                        }
                    }
                    last_was_operator = false;
                } else {
                    if prev_operand {
                        return Err(());
                    }
                    prev_operand = true;
                    last_was_operator = false;
                    expect_operand = false;
                }
            }
            full += 1;
        }
        if last_was_operator || (expect_operand && saw_arg) {
            return Err(());
        }
        Ok(if saw_arg { count + 1 } else { 0 })
    }

    /// Documentation for a declaration whose first significant token is the sig
    /// index `start`: the comment chain directly above it, where whole
    /// attribute statements between the comments and the declaration are
    /// stepped over (the engine chains through attributes).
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
                lines.push(super::strip_comment(text));
                expected = token.line;
                continue;
            }
            // A whole attribute statement (`-spec ... .`) is stepped over:
            // its terminating dot at sig `dot` leads back to the `-atom(`.
            if token.kind == Tok::Punct && text == "." {
                let Some(dot) = self.sig.iter().rposition(|&found| found == full) else {
                    break;
                };
                if dot == 0 || !self.punct(dot - 1, b')') {
                    break;
                }
                let Ok(open) = self.match_at(dot - 1) else {
                    break;
                };
                if open < 2
                    || !self.is_atom(open - 1)
                    || !self.punct(open - 2, b'-')
                    // The `-` must start a statement (file start or after a
                    // terminator), and the attribute end must sit directly
                    // above the declaration line.
                    || !(open - 2 == 0
                        || self.punct(open - 3, b'.')
                        || self.punct(open - 3, b';'))
                    || self.tok(dot).line + 1 < expected
                {
                    break;
                }
                expected = self.tok(open - 2).line;
                full = self.sig[open - 2];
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

    /// Clause head at sig `index`: atom, parameter list, optional `when`
    /// guards, then `->`. Returns the parameter count when the shape matches.
    fn clause_params(&self, index: usize) -> Bail<Option<usize>> {
        if !self.is_atom(index) || !self.punct(index + 1, b'(') {
            return Ok(None);
        }
        let close = self.match_at(index + 1)?;
        let params = self.count_args(index + 1)?;
        let mut cursor = close + 1;
        if self.word_is(cursor, "when") {
            cursor += 1;
            // A guard cannot start with a binary operator or the arrow.
            if self.punct(cursor, b'>')
                || self.punct(cursor, b'<')
                || self.punct(cursor, b'=')
                || self.punct(cursor, b'/')
                || self.punct(cursor, b'*')
                || self.punct(cursor, b'%')
                || (self.punct(cursor, b'-') && self.punct(cursor + 1, b'>'))
            {
                return Ok(None);
            }
            // Operand/operator alternation across the guard: adjacent
            // operands, a leading binary operator, or a trailing operator
            // cannot be a guard.
            let mut expect_operand = true;
            let mut inner = cursor;
            loop {
                if self.at_end(inner) {
                    return Ok(None);
                }
                if self.opener(inner) {
                    expect_operand = false;
                    inner = self.match_at(inner)?;
                } else if self.punct(inner, b'-')
                    && self.punct(inner + 1, b'>')
                    && self.tok(inner + 1).start == self.tok(inner).end
                {
                    return Ok(if expect_operand { None } else { Some(params) });
                } else if self.punct(inner, b';') || self.punct(inner, b'.') {
                    return Ok(None);
                } else if self.closer(inner) {
                    if expect_operand {
                        return Ok(None);
                    }
                } else if self.punct(inner, b',')
                    || self.word_is(inner, "andalso")
                    || self.word_is(inner, "orelse")
                    || self.word_is(inner, "and")
                    || self.word_is(inner, "or")
                    || self.word_is(inner, "rem")
                    || self.word_is(inner, "div")
                    || self.word_is(inner, "band")
                    || self.word_is(inner, "bor")
                    || self.word_is(inner, "bxor")
                    || self.word_is(inner, "bsl")
                    || self.word_is(inner, "bsr")
                {
                    if expect_operand {
                        return Ok(None);
                    }
                    expect_operand = true;
                } else if self.word_is(inner, "not") || self.word_is(inner, "bnot") {
                    expect_operand = true;
                } else if self.tok(inner).kind == Tok::Punct {
                    if self.punct(inner, b'$') {
                        if !expect_operand {
                            return Ok(None);
                        }
                        expect_operand = false;
                    } else if expect_operand {
                        if !self.punct(inner, b'-') && !self.punct(inner, b'+') {
                            return Ok(None);
                        }
                    } else {
                        expect_operand = true;
                    }
                } else {
                    if !expect_operand {
                        return Ok(None);
                    }
                    expect_operand = false;
                }
                inner += 1;
            }
        }
        if self.punct(cursor, b'-') && self.punct(cursor + 1, b'>') {
            Ok(Some(params))
        } else {
            Ok(None)
        }
    }

    /// A `.` glued between two operand tokens on both sides, outside a
    /// record-field access (`#state.count`): the grammar reads no
    /// terminator there, and most such splices are parse errors.
    fn glued_operand_dot(&self, index: usize) -> bool {
        if !self.punct(index, b'.') || index == 0 || self.at_end(index + 1) {
            return false;
        }
        let token = self.tok(index);
        let operand = |kind: Tok| matches!(kind, Tok::Word | Tok::Rune | Tok::Number | Tok::Str);
        self.tok(index - 1).end == token.start
            && self.tok(index + 1).start == token.end
            && operand(self.tok(index - 1).kind)
            && operand(self.tok(index + 1).kind)
            && !(index >= 2 && self.punct(index - 2, b'#'))
    }

    /// A record-field dot (`#state.count`): glued on both sides with a `#`
    /// before the record name. Never a terminator.
    fn record_field_dot(&self, index: usize) -> bool {
        index >= 2
            && self.punct(index, b'.')
            && self.tok(index - 1).end == self.tok(index).start
            && !self.at_end(index + 1)
            && self.tok(index + 1).start == self.tok(index).end
            && matches!(self.tok(index - 1).kind, Tok::Word | Tok::Rune)
            && self.punct(index - 2, b'#')
    }

    /// A `.` that terminates a clause or attribute.
    fn is_terminator(&self, index: usize) -> bool {
        self.punct(index, b'.') && !self.glued_operand_dot(index) && !self.record_field_dot(index)
    }

    fn push_import(&mut self, text: String, line: u32) -> Bail<()> {
        match self.hooks.expand_import {
            engine::ImportExpansion::Text(expand) => {
                self.imports.extend(expand(&text, line, false));
            }
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            engine::ImportExpansion::Tree(_) => return Err(()),
        }
        Ok(())
    }

    /// Attribute statement at the `-` sig index `index`: module, record,
    /// behaviour, include and import facts; the terminating dot is verified
    /// but not consumed (the scan walks the tokens for nested calls).
    fn parse_attribute(&mut self, index: usize) -> Bail<()> {
        if !self.is_atom(index + 1) {
            return Err(());
        }
        let name = self.txt(index + 1).to_owned();
        self.suppress.insert(index + 1);
        // Only the fact-bearing attributes wrap their arguments in parens
        // right after the name; `-type`/`-spec` run to the terminating dot.
        if !matches!(
            name.as_str(),
            "module"
                | "record"
                | "behaviour"
                | "behavior"
                | "include"
                | "import"
                | "define"
                | "export"
        ) {
            // A type or spec head (`-type state()`, `-spec f(integer())`,
            // `-spec mod:f()`) is no call in the grammar.
            if matches!(
                name.as_str(),
                "type" | "typep" | "opaque" | "nominal" | "spec" | "callback"
            ) {
                let head = index + 2;
                let is_spec = matches!(name.as_str(), "spec" | "callback");
                let close = if self.is_atom(head) && self.punct(head + 1, b'(') {
                    self.suppress.insert(head);
                    self.count_args(head + 1)?;
                    self.match_at(head + 1)?
                } else if is_spec
                    && self.is_atom(head)
                    && self.punct(head + 1, b':')
                    && self.is_atom(head + 2)
                    && self.punct(head + 3, b'(')
                {
                    self.suppress.insert(head + 2);
                    self.count_args(head + 3)?;
                    self.match_at(head + 3)?
                } else {
                    return Err(());
                };
                let cursor = close + 1;
                if is_spec {
                    // `-spec head(args) -> sig; sig.` — glued arrow, then
                    // type expressions to the terminating dot.
                    if !(self.punct(cursor, b'-')
                        && self.punct(cursor + 1, b'>')
                        && self.tok(cursor + 1).start == self.tok(cursor).end)
                    {
                        return Err(());
                    }
                    let end = self.attr_value_end(cursor + 2);
                    if !self.type_exprs_valid(cursor + 2, end)? {
                        return Err(());
                    }
                } else {
                    // `-type name(args) :: type.` — double colon, then the
                    // type expression to the terminating dot.
                    if !(self.punct(cursor, b':') && self.punct(cursor + 1, b':')) {
                        return Err(());
                    }
                    let end = self.attr_value_end(cursor + 2);
                    if cursor + 2 >= end || self.body_has_adjacent_operands(cursor + 2, end)? {
                        return Err(());
                    }
                }
            } else if matches!(
                name.as_str(),
                "export_type"
                    | "export_record"
                    | "import_record"
                    | "optional_callbacks"
                    | "compile"
                    | "file"
                    | "deprecated"
                    | "feature"
                    | "undef"
                    | "ifdef"
                    | "ifndef"
                    | "else"
                    | "endif"
                    | "include_lib"
            ) {
                if !self.punct(index + 2, b'(') && !self.is_terminator(index + 2) {
                    return Err(());
                }
            } else {
                // Unknown attribute name: the grammar's wild attribute takes
                // a bare value expression, never a call shape or bare dot,
                // and the value must start with an operand.
                let value = index + 2;
                let operand_start = matches!(
                    self.tok(value).kind,
                    Tok::Word | Tok::Rune | Tok::Number | Tok::Str
                ) || self.punct(value, b'[')
                    || self.punct(value, b'{')
                    || self.punct(value, b'-')
                    || self.punct(value, b'+')
                    || self.punct(value, b'?')
                    || self.punct(value, b'#');
                if !operand_start {
                    return Err(());
                }
                // The wild value is a plain expression: validate it like a
                // clause body (type-shaped splices such as
                // `-ype state() :: ...` are parse errors).
                let end = self.attr_value_end(value);
                if self.body_has_adjacent_operands(value, end)? {
                    return Err(());
                }
            }
            return Ok(());
        }
        if !self.punct(index + 2, b'(') {
            return Err(());
        }
        let close = self.match_at(index + 2)?;
        if !self.punct(close + 1, b'.') {
            return Err(());
        }
        // No clause separator at the top level of an attribute argument list.
        let mut inner = index + 3;
        while inner < close {
            if self.opener(inner) {
                inner = self.match_at(inner)?;
            } else if self.punct(inner, b';') {
                return Err(());
            }
            inner += 1;
        }
        let first = index + 3;
        match name.as_str() {
            "module" => {
                if first >= close || first + 1 != close || !self.is_atom(first) {
                    return Err(());
                }
                self.package = Some(engine::unquote(self.txt(first)).to_owned());
            }
            "record" => {
                if first >= close || !self.is_atom(first) {
                    return Err(());
                }
                // Optional comma, then the field tuple; fields are
                // `name [= expr] [:: type]` separated by commas.
                let mut cur = first + 1;
                if self.punct(cur, b',') {
                    cur += 1;
                }
                if cur < close {
                    if !self.punct(cur, b'{') {
                        return Err(());
                    }
                    let tuple_close = self.match_at(cur)?;
                    if tuple_close + 1 != close {
                        return Err(());
                    }
                    if !self.record_fields_valid(cur, tuple_close)? {
                        return Err(());
                    }
                }
                let end = self.tok(close + 1).end as usize;
                let doc = self.doc_for(index);
                self.defs.push(RawDef {
                    name: self.txt(first).to_owned(),
                    kind: SymKind::Struct,
                    start: self.tok(index).start as usize,
                    end,
                    sig_end: end,
                    name_start: self.tok(first).start as usize,
                    params: 0,
                    doc,
                });
            }
            "behaviour" | "behavior" => {
                if first >= close || first + 1 != close || !self.is_atom(first) {
                    return Err(());
                }
                self.refs.push(RawRef {
                    kind: RefKind::Implement,
                    name: self.txt(first).to_owned(),
                    qualifier: None,
                    byte: self.tok(first).start as usize,
                    line: self.tok(first).line,
                    arity: 0,
                });
            }
            "include" => {
                if first >= close || first + 1 != close || self.tok(first).kind != Tok::Str {
                    return Err(());
                }
                self.push_import(self.txt(first).to_owned(), self.tok(first).line)?;
            }
            "import" => {
                if first >= close || !self.is_atom(first) {
                    return Err(());
                }
                // Grammar shape: module, comma, fa list, nothing else.
                if !self.punct(first + 1, b',') || !self.punct(first + 2, b'[') {
                    return Err(());
                }
                let list_close = self.match_at(first + 2)?;
                if list_close + 1 != close || !self.fa_list_valid(first + 2, list_close)? {
                    return Err(());
                }
                self.push_import(self.txt(first).to_owned(), self.tok(first).line)?;
            }
            "export" => {
                // Entries are `name/arity` pairs inside one list.
                if !self.punct(first, b'[') {
                    return Err(());
                }
                let list_close = self.match_at(first)?;
                if list_close + 1 != close || !self.fa_list_valid(first, list_close)? {
                    return Err(());
                }
            }
            "define" => {
                // `-define(NAME[, (args)], body)`: a macro name, an optional
                // argument list, a comma, and a body are required.
                if first >= close || !matches!(self.tok(first).kind, Tok::Word | Tok::Rune) {
                    return Err(());
                }
                let mut cursor = first + 1;
                if self.punct(cursor, b'(') {
                    // The macro head (`-define(NAME(args), body)`) is no call.
                    self.suppress.insert(first);
                    self.count_args(cursor)?;
                    cursor = self.match_at(cursor)? + 1;
                }
                if !self.punct(cursor, b',') || cursor + 1 >= close {
                    return Err(());
                }
                if self.body_has_adjacent_operands(cursor + 1, close)? {
                    return Err(());
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Call and environment references for the atom token at sig `index`.
    fn generic_call(&mut self, index: usize) -> Bail<()> {
        if self.suppress.contains(&index) || !self.is_atom(index) {
            return Ok(());
        }
        let word = self.txt(index).to_owned();
        if self.tok(index).kind == Tok::Word && KEYWORDS.contains(&word.as_str()) {
            return Ok(());
        }
        if index > 0 && (self.punct(index - 1, b'?') || self.punct(index - 1, b'#')) {
            return Ok(());
        }
        if index >= 2 && self.punct(index - 1, b':') && self.is_atom(index - 2) {
            if self.punct(index + 1, b'(') {
                let arity = self.count_args(index + 1)? as u8;
                let module = self.txt(index - 2).to_owned();
                self.refs.push(RawRef {
                    kind: RefKind::Call,
                    name: word.clone(),
                    qualifier: Some(module.clone()),
                    byte: self.tok(index).start as usize,
                    line: self.tok(index).line,
                    arity,
                });
                if module == "os" && word == "getenv" {
                    let close = self.match_at(index + 1)?;
                    let arg = index + 2;
                    if arg < close && self.tok(arg).kind == Tok::Str {
                        self.envs.push(RawEnv {
                            text: engine::unquote(self.txt(arg)).to_owned(),
                            byte: self.tok(index - 2).start as usize,
                            line: self.tok(index - 2).line,
                        });
                    }
                }
            }
            return Ok(());
        }
        if self.punct(index + 1, b'(') {
            let arity = self.count_args(index + 1)? as u8;
            self.refs.push(RawRef {
                kind: RefKind::Call,
                name: word,
                qualifier: None,
                byte: self.tok(index).start as usize,
                line: self.tok(index).line,
                arity,
            });
        }
        Ok(())
    }

    fn clause_mergeable(&self, name_idx: usize, params: usize, last_term: Option<usize>) -> bool {
        let Some(term) = last_term else {
            return false;
        };
        if term + 1 != name_idx {
            return false;
        }
        let Some(last) = self.defs.last() else {
            return false;
        };
        if last.kind != SymKind::Fn || last.name != self.txt(name_idx) || last.params != params {
            return false;
        }
        // A comment between the clauses is a named sibling in the grammar
        // and breaks the engine clause merge.
        let from = self.tok(term).end;
        let to = self.tok(name_idx).start;
        !self.tokens.iter().any(|token| {
            matches!(token.kind, Tok::LineComment | Tok::BlockComment)
                && token.start >= from
                && token.end <= to
        })
    }

    /// The glued `->` sig index of the clause head at `name_idx`.
    fn clause_arrow(&self, index: usize) -> Bail<Option<usize>> {
        let mut cursor = index + 1;
        if self.punct(cursor, b'(') {
            cursor = self.match_at(cursor)? + 1;
        }
        if self.word_is(cursor, "when") {
            cursor += 1;
            loop {
                if self.at_end(cursor) {
                    return Ok(None);
                }
                if self.opener(cursor) {
                    cursor = self.match_at(cursor)?;
                } else if self.punct(cursor, b'-')
                    && self.punct(cursor + 1, b'>')
                    && self.tok(cursor + 1).start == self.tok(cursor).end
                {
                    return Ok(Some(cursor));
                } else if self.punct(cursor, b';') || self.punct(cursor, b'.') {
                    return Ok(None);
                }
                cursor += 1;
            }
        }
        if self.punct(cursor, b'-')
            && self.punct(cursor + 1, b'>')
            && self.tok(cursor + 1).start == self.tok(cursor).end
        {
            Ok(Some(cursor))
        } else {
            Ok(None)
        }
    }

    /// Whether the clause body tokens in `from..to` cannot be an expression
    /// sequence: adjacent operands, a binary operator where an operand
    /// belongs, or a trailing operator at the end.
    fn body_has_adjacent_operands(&self, from: usize, to: usize) -> Bail<bool> {
        self.body_invalid(from, to, false)
    }

    fn body_invalid(&self, from: usize, to: usize, allow_top_arrow: bool) -> Bail<bool> {
        let mut expect_operand = true;
        // Saved expectation per bracket level; groups are descended into so
        // adjacency inside tuples and patterns is judged too.
        let mut stack: Vec<bool> = Vec::new();
        // Whether each level is a map literal (`#{...}`): the operator
        // pairs `=>`/`:=`/`::` are only valid there.
        let mut level_map: Vec<bool> = Vec::new();
        // Whether the current map field already saw its `=>`/`:=` pair.
        let mut level_map_op: Vec<bool> = Vec::new();
        // Whether a clause arrow was seen at each level (`;` needs one).
        let mut level_arrow: Vec<bool> = vec![false];
        // Whether a clause head is open at each level (an arrow may follow).
        let mut level_head: Vec<bool> = vec![allow_top_arrow];
        let mut saw_level = false;
        let mut saw_stack: Vec<bool> = Vec::new();
        let mut index = from;
        while index < to {
            if !self.closer(index) {
                saw_level = true;
            }
            if self.opener(index) {
                if self.punct(index, b'(') && index + 1 < to {
                    // An empty group `( )` is no expression (call parens
                    // after a callee are fine; keyword operators are not
                    // callees, except `fun` parameter lists).
                    let prev_word = index > 0 && self.tok(index - 1).kind == Tok::Word;
                    let prev_keyword = prev_word
                        && matches!(
                            self.txt(index - 1),
                            "case"
                                | "receive"
                                | "try"
                                | "if"
                                | "begin"
                                | "catch"
                                | "of"
                                | "after"
                                | "when"
                                | "cond"
                                | "andalso"
                                | "orelse"
                                | "and"
                                | "or"
                                | "rem"
                                | "div"
                                | "band"
                                | "bor"
                                | "bxor"
                                | "bsl"
                                | "bsr"
                                | "not"
                                | "bnot"
                                | "end"
                        );
                    let prev_operand = index > 0
                        && ((matches!(self.tok(index - 1).kind, Tok::Word | Tok::Rune)
                            && !prev_keyword)
                            || self.closer(index - 1));
                    if !prev_operand && self.match_at(index)? == index + 1 {
                        return Ok(true);
                    }
                }
                if self.punct(index, b'(')
                    && index >= 3
                    && self.tok(index - 1).kind == Tok::Punct
                    && !self.closer(index - 1)
                    && matches!(self.tok(index - 2).kind, Tok::Word | Tok::Rune)
                    && self.punct(index - 3, b':')
                {
                    // `mod:name <op> (...)`: a remote name must be called
                    // directly; an operator before the parens is an error.
                    return Ok(true);
                }
                if !expect_operand && (self.punct(index, b'[') || self.punct(index, b'{')) {
                    // A list/tuple after an operand is adjacency, except the
                    // record tuple attached to `#name` / `#mod.name`.
                    let record_tuple = self.punct(index, b'{')
                        && ((index >= 2 && self.punct(index - 2, b'#'))
                            || (index >= 4 && self.punct(index - 4, b'#')));
                    if !record_tuple {
                        return Ok(true);
                    }
                }
                if self.punct(index, b'{')
                    && ((index >= 2 && self.punct(index - 2, b'#'))
                        || (index >= 4 && self.punct(index - 4, b'#')))
                {
                    // Record tuple: fields follow the field grammar, not
                    // generic expression adjacency.
                    let close = self.match_at(index)?;
                    if !self.record_fields_valid(index, close)? {
                        return Ok(true);
                    }
                    expect_operand = false;
                    index = close + 1;
                    continue;
                }
                stack.push(expect_operand);
                saw_stack.push(saw_level);
                saw_level = false;
                level_map
                    .push(self.punct(index, b'{') && index >= 1 && self.punct(index - 1, b'#'));
                level_map_op.push(false);
                level_arrow.push(false);
                level_head.push(false);
                expect_operand = true;
                index += 1;
                continue;
            }
            if self.closer(index) {
                let matched = stack.pop().is_some();
                if !matched && expect_operand {
                    return Ok(true);
                }
                if matched {
                    // Trailing operator inside the closed group.
                    if expect_operand && saw_level {
                        return Ok(true);
                    }
                    level_map.pop();
                    level_map_op.pop();
                    level_arrow.pop();
                    level_head.pop();
                    saw_level = saw_stack.pop().unwrap_or(false);
                }
                expect_operand = false;
                index += 1;
                continue;
            }
            if self.punct(index, b'-')
                && self.punct(index + 1, b'>')
                && self.tok(index + 1).start == self.tok(index).end
                && index + 1 < to
            {
                if expect_operand || !level_head.last().copied().unwrap_or(false) {
                    return Ok(true);
                }
                if let Some(top) = level_arrow.last_mut() {
                    *top = true;
                }
                if let Some(top) = level_head.last_mut() {
                    *top = false;
                }
                expect_operand = true;
                index += 2;
                continue;
            }
            if index + 1 < to
                && self.tok(index + 1).start == self.tok(index).end
                && ((self.punct(index, b'=') && self.punct(index + 1, b'>'))
                    || (self.punct(index, b':')
                        && (self.punct(index + 1, b'=') || self.punct(index + 1, b':'))))
            {
                // Map/type operator pair (`=>`, `:=`, `::`): only inside a
                // map, and only in operator position.
                if expect_operand || !level_map.last().copied().unwrap_or(false) {
                    return Ok(true);
                }
                if let Some(top) = level_map_op.last_mut() {
                    *top = true;
                }
                expect_operand = true;
                index += 2;
                continue;
            }
            if self.punct(index, b'<')
                && self.punct(index + 1, b'<')
                && self.tok(index + 1).start == self.tok(index).end
            {
                // A binary segment is one operand; skip to its `>>`.
                let Some(inner) = self.binary_close(index + 2, to)? else {
                    return Err(());
                };
                if inner > to || !self.binary_segments_valid(index + 2, inner - 2)? {
                    return Ok(true);
                }
                expect_operand = false;
                index = inner;
                continue;
            }
            if self.tok(index).kind == Tok::Word {
                match self.txt(index) {
                    "end" => {
                        if expect_operand {
                            return Ok(true);
                        }
                        expect_operand = false;
                    }
                    // Operand starters: only where an operand belongs.
                    "case" | "receive" | "try" | "if" | "begin" | "cond" => {
                        if !expect_operand {
                            return Ok(true);
                        }
                        if matches!(self.txt(index), "case" | "if")
                            && !self.clause_arrow_ahead(index + 1, to)?
                        {
                            return Ok(true);
                        }
                        if self.txt(index) == "receive"
                            && !self.receive_arrow_valid(index + 1, to)?
                        {
                            return Ok(true);
                        }
                        if matches!(self.txt(index), "receive" | "if")
                            && let Some(top) = level_head.last_mut()
                        {
                            *top = true;
                        }
                        expect_operand = true;
                    }
                    // `fun` takes a clause head or a `name/arity` reference.
                    "fun" => {
                        if !expect_operand {
                            return Ok(true);
                        }
                        let next = index + 1;
                        let ok = self.punct(next, b'(')
                            || (matches!(self.tok(next).kind, Tok::Word | Tok::Rune)
                                && (self.punct(next + 1, b'(')
                                    || self.punct(next + 1, b'/')
                                    || (self.punct(next + 1, b':')
                                        && matches!(
                                            self.tok(next + 2).kind,
                                            Tok::Word | Tok::Rune
                                        )
                                        && self.punct(next + 3, b'/'))));
                        if !ok || !self.fun_head_valid(index, to)? {
                            return Ok(true);
                        }
                        let clause_form = self.punct(next, b'(')
                            || (matches!(self.tok(next).kind, Tok::Word | Tok::Rune)
                                && self.punct(next + 1, b'('));
                        if clause_form && let Some(top) = level_head.last_mut() {
                            *top = true;
                        }
                        expect_operand = true;
                    }
                    // `of`/`when` follow a scrutinee or pattern.
                    "of" | "when" => {
                        if expect_operand {
                            return Ok(true);
                        }
                        if !self.clause_arrow_ahead(index + 1, to)? {
                            return Ok(true);
                        }
                        if let Some(top) = level_head.last_mut() {
                            *top = true;
                        }
                        expect_operand = true;
                    }
                    "after" => {
                        if expect_operand && !(index > 0 && self.word_is(index - 1, "receive")) {
                            return Ok(true);
                        }
                        if !self.clause_arrow_ahead(index + 1, to)? {
                            return Ok(true);
                        }
                        if let Some(top) = level_head.last_mut() {
                            *top = true;
                        }
                        expect_operand = true;
                    }
                    "catch" => {
                        if let Some(top) = level_head.last_mut() {
                            *top = true;
                        }
                        expect_operand = true;
                    }
                    // Binary word operators follow an operand.
                    "andalso" | "orelse" | "and" | "or" | "rem" | "div" | "band" | "bor"
                    | "bxor" | "bsl" | "bsr" => {
                        if expect_operand {
                            return Ok(true);
                        }
                        expect_operand = true;
                    }
                    // Unary word operators start an operand.
                    "not" | "bnot" => {
                        if !expect_operand {
                            return Ok(true);
                        }
                        expect_operand = true;
                    }
                    _ => {
                        if !expect_operand {
                            return Ok(true);
                        }
                        expect_operand = false;
                    }
                }
            } else if matches!(self.tok(index).kind, Tok::Rune | Tok::Number | Tok::Str) {
                if !expect_operand {
                    return Ok(true);
                }
                expect_operand = false;
            } else if self.punct(index, b';') {
                if expect_operand || !level_arrow.last().copied().unwrap_or(false) {
                    return Ok(true);
                }
                if !self.clause_arrow_ahead(index + 1, to)? {
                    return Ok(true);
                }
                if let Some(top) = level_arrow.last_mut() {
                    *top = false;
                }
                if let Some(top) = level_head.last_mut() {
                    *top = true;
                }
                expect_operand = true;
            } else if self.punct(index, b',') {
                if expect_operand {
                    return Ok(true);
                }
                if level_map.last().copied().unwrap_or(false)
                    && let Some(top) = level_map_op.last_mut()
                {
                    *top = false;
                }
                expect_operand = true;
            } else if self.tok(index).kind == Tok::Punct {
                if self.punct(index, b'\\') {
                    // A backslash outside a char/string literal is invalid.
                    return Ok(true);
                }
                if self.punct(index, b':') && level_map.last().copied().unwrap_or(false) {
                    // A lone `:` is no map field separator (pairs are
                    // consumed by the operator-pair branch above).
                    return Ok(true);
                }
                if self.punct(index, b'=')
                    && level_map.last().copied().unwrap_or(false)
                    && !level_map_op.last().copied().unwrap_or(false)
                {
                    // `=` is no map field separator.
                    return Ok(true);
                }
                if self.punct(index, b'$') {
                    // `$char` literal: the `$` marker is the operand.
                    if !expect_operand {
                        return Ok(true);
                    }
                    expect_operand = false;
                } else if self.punct(index, b'#') {
                    // Macro/record operand prefix: the following name is the operand.
                    if !self.punct(index + 1, b'{')
                        && !(matches!(self.tok(index + 1).kind, Tok::Word | Tok::Rune)
                            && (self.punct(index + 2, b'{')
                                || self.punct(index + 2, b'.')
                                || self.punct(index + 2, b':')))
                    {
                        // `#name` must be a record tuple or field access
                        // (a bare `#name` is a parse error); `#{` is a map.
                        return Ok(true);
                    }
                    expect_operand = true;
                } else if self.punct(index, b'?') {
                    // Macro operand prefix: a macro name must follow.
                    if !matches!(self.tok(index + 1).kind, Tok::Word | Tok::Rune) {
                        return Ok(true);
                    }
                    expect_operand = true;
                } else if expect_operand {
                    if !self.punct(index, b'-') && !self.punct(index, b'+') {
                        return Ok(true);
                    }
                } else {
                    expect_operand = true;
                }
            } else {
                if !expect_operand {
                    return Ok(true);
                }
                expect_operand = false;
            }
            index += 1;
        }
        Ok(expect_operand || !stack.is_empty())
    }

    /// Sig index of the terminator ending the attribute value at `from`
    /// (or the end of the token stream when unterminated).
    fn attr_value_end(&self, from: usize) -> usize {
        let mut depth = 0i32;
        let mut nesting = 0i32;
        let mut cursor = from;
        while cursor < self.sig.len() {
            if depth == 0 && nesting == 0 && self.is_terminator(cursor) {
                return cursor;
            }
            if self.tok(cursor).kind == Tok::Word {
                match self.txt(cursor) {
                    "case" | "receive" | "if" | "try" | "begin" => nesting += 1,
                    "fun" if self.punct(cursor + 1, b'(') => nesting += 1,
                    "end" => nesting -= 1,
                    _ => {}
                }
            }
            if self.opener(cursor) {
                depth += 1;
            } else if self.closer(cursor) {
                depth -= 1;
            }
            cursor += 1;
        }
        cursor
    }

    /// Whether the type expressions in `from..to` (separated by `;` at
    /// depth 0) are each a well-formed expression-shaped token sequence.
    fn type_exprs_valid(&self, from: usize, to: usize) -> Bail<bool> {
        let mut segment = from;
        let mut index = from;
        while index < to {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
                continue;
            }
            if self.punct(index, b';') {
                if segment == index || self.body_invalid(segment, index, true)? {
                    return Ok(false);
                }
                segment = index + 1;
            }
            index += 1;
        }
        Ok(segment < to && !self.body_invalid(segment, to, true)?)
    }

    /// Sig index just past the `>>` closing the binary whose content
    /// starts at `from`, or `None` when unbalanced within `limit`.
    fn binary_close(&self, from: usize, limit: usize) -> Bail<Option<usize>> {
        let mut binary_depth = 1usize;
        let mut index = from;
        while index < limit {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
            } else if self.punct(index, b'<')
                && self.punct(index + 1, b'<')
                && self.tok(index + 1).start == self.tok(index).end
            {
                binary_depth += 1;
                index += 2;
            } else if self.punct(index, b'>')
                && self.punct(index + 1, b'>')
                && self.tok(index + 1).start == self.tok(index).end
            {
                binary_depth -= 1;
                index += 2;
                if binary_depth == 0 {
                    return Ok(Some(index));
                }
            } else {
                index += 1;
            }
        }
        Ok(None)
    }

    /// Whether each binary segment in the content range `from..to` is a
    /// well-formed `value [: size] [/ types]` sequence.
    fn binary_segments_valid(&self, from: usize, to: usize) -> Bail<bool> {
        if from >= to {
            return Ok(true);
        }
        // Binary comprehension: head segments, `||`, generators.
        let mut pipe_depth = 0usize;
        let mut scan = from;
        while scan + 1 < to {
            if self.opener(scan) {
                scan = self.match_at(scan)? + 1;
                continue;
            }
            if self.punct(scan, b'<')
                && self.punct(scan + 1, b'<')
                && self.tok(scan + 1).start == self.tok(scan).end
            {
                pipe_depth += 1;
                scan += 2;
                continue;
            }
            if self.punct(scan, b'>')
                && self.punct(scan + 1, b'>')
                && self.tok(scan + 1).start == self.tok(scan).end
                && pipe_depth > 0
            {
                pipe_depth -= 1;
                scan += 2;
                continue;
            }
            if pipe_depth == 0
                && self.punct(scan, b'|')
                && self.punct(scan + 1, b'|')
                && self.tok(scan + 1).start == self.tok(scan).end
            {
                return Ok(scan > from
                    && self.binary_segments_valid(from, scan)?
                    && !self.body_has_adjacent_operands(scan + 2, to)?);
            }
            scan += 1;
        }
        let mut segment = from;
        let mut binary_depth = 0usize;
        let mut index = from;
        while index < to {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
                continue;
            }
            if self.punct(index, b'<')
                && self.punct(index + 1, b'<')
                && self.tok(index + 1).start == self.tok(index).end
            {
                binary_depth += 1;
                index += 2;
                continue;
            }
            if self.punct(index, b'>')
                && self.punct(index + 1, b'>')
                && self.tok(index + 1).start == self.tok(index).end
                && binary_depth > 0
            {
                binary_depth -= 1;
                index += 2;
                continue;
            }
            if self.punct(index, b',') && binary_depth == 0 {
                if segment == index || !self.binary_segment_valid(segment, index)? {
                    return Ok(false);
                }
                segment = index + 1;
            }
            index += 1;
        }
        Ok(segment < to && self.binary_segment_valid(segment, to)?)
    }

    /// Whether one binary segment `value [: size] [/ types]` in
    /// `from..to` is well-formed: the value is an expression and the
    /// type specifiers are `-`-separated atoms with an optional
    /// `:size` after `unit`-style words.
    fn binary_segment_valid(&self, from: usize, to: usize) -> Bail<bool> {
        let mut slash = None;
        let mut binary_depth = 0usize;
        let mut index = from;
        while index < to {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
                continue;
            }
            if self.punct(index, b'<')
                && self.punct(index + 1, b'<')
                && self.tok(index + 1).start == self.tok(index).end
            {
                binary_depth += 1;
                index += 2;
                continue;
            }
            if self.punct(index, b'>')
                && self.punct(index + 1, b'>')
                && self.tok(index + 1).start == self.tok(index).end
                && binary_depth > 0
            {
                binary_depth -= 1;
                index += 2;
                continue;
            }
            if binary_depth == 0 && self.punct(index, b'/') {
                slash = Some(index);
                break;
            }
            index += 1;
        }
        let value_end = slash.unwrap_or(to);
        if value_end == from || self.body_has_adjacent_operands(from, value_end)? {
            return Ok(false);
        }
        let Some(slash) = slash else {
            return Ok(true);
        };
        let mut cur = slash + 1;
        if cur >= to {
            return Ok(false);
        }
        loop {
            if !matches!(self.tok(cur).kind, Tok::Word | Tok::Rune) {
                return Ok(false);
            }
            cur += 1;
            if cur == to {
                return Ok(true);
            }
            if self.punct(cur, b'-') {
                cur += 1;
                if cur >= to {
                    return Ok(false);
                }
                continue;
            }
            if self.punct(cur, b':') {
                cur += 1;
                if self.opener(cur) {
                    cur = self.match_at(cur)? + 1;
                } else if matches!(self.tok(cur).kind, Tok::Number | Tok::Word | Tok::Rune) {
                    cur += 1;
                } else {
                    return Ok(false);
                }
                if cur == to {
                    return Ok(true);
                }
                if self.punct(cur, b'-') {
                    cur += 1;
                    if cur >= to {
                        return Ok(false);
                    }
                    continue;
                }
                return Ok(false);
            }
            return Ok(false);
        }
    }

    /// Whether the receive at `from` (just past the keyword) reaches its
    /// first clause arrow, or starts directly with the `after` clause.
    fn receive_arrow_valid(&self, from: usize, to: usize) -> Bail<bool> {
        let mut nesting = 0i32;
        let mut index = from;
        while index < to {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
                continue;
            }
            if self.punct(index, b'-')
                && self.punct(index + 1, b'>')
                && self.tok(index + 1).start == self.tok(index).end
                && nesting == 0
            {
                return Ok(true);
            }
            if self.tok(index).kind == Tok::Word {
                match self.txt(index) {
                    "case" | "receive" | "if" | "try" | "begin" => nesting += 1,
                    "fun" if self.punct(index + 1, b'(') => nesting += 1,
                    "end" => {
                        if nesting == 0 {
                            return Ok(false);
                        }
                        nesting -= 1;
                    }
                    "after" if nesting == 0 => return Ok(index == from),
                    _ => {}
                }
            }
            if nesting == 0 && self.punct(index, b';') {
                return Ok(false);
            }
            index += 1;
        }
        Ok(false)
    }

    /// Whether a glued `->` appears from sig `from` before the clause
    /// list ends (`end` or `;` at nesting depth 0). Bracketed groups are
    /// jumped; block keywords track nesting.
    fn clause_arrow_ahead(&self, from: usize, to: usize) -> Bail<bool> {
        let mut nesting = 0i32;
        let mut index = from;
        while index < to {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
                continue;
            }
            if self.punct(index, b'-')
                && self.punct(index + 1, b'>')
                && self.tok(index + 1).start == self.tok(index).end
                && nesting == 0
            {
                return Ok(true);
            }
            if self.tok(index).kind == Tok::Word {
                match self.txt(index) {
                    "case" | "receive" | "if" | "try" | "begin" => nesting += 1,
                    "fun" if self.punct(index + 1, b'(') => nesting += 1,
                    "end" => {
                        if nesting == 0 {
                            return Ok(false);
                        }
                        nesting -= 1;
                    }
                    _ => {}
                }
            }
            if nesting == 0 && self.punct(index, b';') {
                return Ok(false);
            }
            index += 1;
        }
        Ok(false)
    }

    /// Whether the anonymous-fun head at sig `fun` reaches a glued `->`
    /// after its parameter list (reference forms pass trivially).
    fn fun_head_valid(&self, fun: usize, limit: usize) -> Bail<bool> {
        let next = fun + 1;
        let open = if self.punct(next, b'(') {
            next
        } else if matches!(self.tok(next).kind, Tok::Word | Tok::Rune) && self.punct(next + 1, b'(')
        {
            next + 1
        } else {
            return Ok(true);
        };
        let arrow = |cursor: usize| {
            self.punct(cursor, b'-')
                && self.punct(cursor + 1, b'>')
                && self.tok(cursor + 1).start == self.tok(cursor).end
        };
        let mut cursor = self.match_at(open)? + 1;
        if self.word_is(cursor, "when") {
            cursor += 1;
            loop {
                if cursor >= limit {
                    return Ok(false);
                }
                if self.opener(cursor) {
                    cursor = self.match_at(cursor)? + 1;
                } else if arrow(cursor) {
                    return Ok(true);
                } else if self.punct(cursor, b';') || self.punct(cursor, b'.') {
                    return Ok(false);
                }
                cursor += 1;
            }
        }
        Ok(arrow(cursor))
    }

    /// Whether the bracket list at `open..=close` holds only `name/arity`
    /// entries separated by commas (export/import fa lists).
    fn fa_list_valid(&self, open: usize, close: usize) -> Bail<bool> {
        let mut cur = open + 1;
        while cur < close {
            if !self.is_atom(cur)
                || !self.punct(cur + 1, b'/')
                || !matches!(self.tok(cur + 2).kind, Tok::Number | Tok::Word)
            {
                return Ok(false);
            }
            cur += 3;
            if cur == close {
                break;
            }
            if !self.punct(cur, b',') {
                return Ok(false);
            }
            cur += 1;
            if cur == close {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the record tuple at `tuple_open..=tuple_close` holds only
    /// fields of the shape `name [= expr] [:: type]`, comma-separated.
    fn record_fields_valid(&self, tuple_open: usize, tuple_close: usize) -> Bail<bool> {
        let mut field = tuple_open + 1;
        while field < tuple_close {
            if !self.is_atom(field) {
                return Ok(false);
            }
            field += 1;
            if self.punct(field, b'=') {
                let expr_end = self.field_expr_end(field + 1, tuple_close)?;
                if expr_end == field + 1 || self.body_has_adjacent_operands(field + 1, expr_end)? {
                    return Ok(false);
                }
                field = expr_end;
            }
            if self.punct(field, b':') && self.punct(field + 1, b':') {
                let expr_end = self.field_expr_end(field + 2, tuple_close)?;
                if expr_end == field + 2 || self.body_has_adjacent_operands(field + 2, expr_end)? {
                    return Ok(false);
                }
                field = expr_end;
            }
            if field == tuple_close {
                break;
            }
            if !self.punct(field, b',') {
                return Ok(false);
            }
            field += 1;
            if field == tuple_close {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// End of a record-field expression: the next depth-0 `,`, `}` or
    /// glued `::` at or after `from`, skipping bracketed groups and
    /// binary segments.
    fn field_expr_end(&self, from: usize, limit: usize) -> Bail<usize> {
        let mut index = from;
        while index < limit {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
                continue;
            }
            if self.punct(index, b'<')
                && self.punct(index + 1, b'<')
                && self.tok(index + 1).start == self.tok(index).end
            {
                let mut binary_depth = 1usize;
                index += 2;
                while index < limit {
                    if self.opener(index) {
                        index = self.match_at(index)? + 1;
                    } else if self.punct(index, b'<')
                        && self.punct(index + 1, b'<')
                        && self.tok(index + 1).start == self.tok(index).end
                    {
                        binary_depth += 1;
                        index += 2;
                    } else if self.punct(index, b'>')
                        && self.punct(index + 1, b'>')
                        && self.tok(index + 1).start == self.tok(index).end
                    {
                        binary_depth -= 1;
                        index += 2;
                        if binary_depth == 0 {
                            break;
                        }
                    } else {
                        index += 1;
                    }
                }
                if binary_depth > 0 {
                    return Err(());
                }
                continue;
            }
            if self.punct(index, b',') || self.punct(index, b'}') {
                return Ok(index);
            }
            if self.punct(index, b':')
                && self.punct(index + 1, b':')
                && self.tok(index + 1).start == self.tok(index).end
            {
                return Ok(index);
            }
            index += 1;
        }
        Ok(limit)
    }

    fn finish_clause(
        &mut self,
        name_idx: usize,
        params: usize,
        mergeable: bool,
        doc: String,
        end: usize,
    ) {
        if mergeable
            && let Some(last) = self.defs.last_mut()
            && last.kind == SymKind::Fn
            && last.params == params
        {
            last.end = end;
            return;
        }
        self.defs.push(RawDef {
            name: self.txt(name_idx).to_owned(),
            kind: SymKind::Fn,
            start: self.tok(name_idx).start as usize,
            end,
            sig_end: end,
            name_start: self.tok(name_idx).start as usize,
            params,
            doc,
        });
    }

    fn scan(&mut self) -> Bail<()> {
        #[derive(PartialEq)]
        enum State {
            Top,
            InAttr,
            InClause,
        }
        let mut state = State::Top;
        let mut depth = 0i32;
        let mut nesting = 0i32;
        // (name sig index, params, mergeable, doc) of the clause being walked.
        let mut pending: Option<(usize, usize, bool, String)> = None;
        let mut last_term: Option<usize> = None;
        let mut index = 0usize;
        while index < self.sig.len() {
            self.generic_call(index)?;
            if self.tok(index).kind == Tok::Word {
                match self.txt(index) {
                    "case" | "receive" | "if" | "try" | "begin" => nesting += 1,
                    "fun" if self.punct(index + 1, b'(') => nesting += 1,
                    "end" => {
                        nesting -= 1;
                        if nesting < 0 {
                            return Err(());
                        }
                    }
                    _ => {}
                }
            }
            match state {
                State::Top => {
                    if self.punct(index, b'-') && self.is_atom(index + 1) {
                        self.parse_attribute(index)?;
                        state = State::InAttr;
                    } else if self.is_atom(index) {
                        let Some(params) = self.clause_params(index)? else {
                            return Err(());
                        };
                        self.suppress.insert(index);
                        let mergeable = self.clause_mergeable(index, params, last_term);
                        let doc = self.doc_for(index);
                        pending = Some((index, params, mergeable, doc));
                        state = State::InClause;
                    } else if self.punct(index, b'.') {
                        // A stray terminator between declarations; two in
                        // a row (`..`) are a parse error.
                        if index > 0 && self.is_terminator(index - 1) {
                            return Err(());
                        }
                        last_term = Some(index);
                    } else {
                        return Err(());
                    }
                }
                State::InAttr => {
                    if self.glued_operand_dot(index) {
                        return Err(());
                    }
                    if depth == 0 && nesting == 0 && self.punct(index, b';') {
                        return Err(());
                    }
                    if depth == 0 && nesting == 0 && self.is_terminator(index) {
                        state = State::Top;
                    }
                }
                State::InClause => {
                    if self.glued_operand_dot(index) {
                        return Err(());
                    }
                    if depth == 0 && nesting == 0 && self.punct(index, b';') {
                        let (name_idx, params, mergeable, doc) = pending.take().ok_or(())?;
                        let arrow = self.clause_arrow(name_idx)?.ok_or(())?;
                        if self.body_has_adjacent_operands(arrow + 2, index)? {
                            return Err(());
                        }
                        // The clause separator belongs to the fun_decl node.
                        let end = self.tok(index).end as usize;
                        self.finish_clause(name_idx, params, mergeable, doc, end);
                        last_term = Some(index);
                        let next = index + 1;
                        if self.at_end(next) || !self.is_atom(next) {
                            return Err(());
                        }
                        let Some(next_params) = self.clause_params(next)? else {
                            return Err(());
                        };
                        self.suppress.insert(next);
                        let next_mergeable = self.clause_mergeable(next, next_params, last_term);
                        let next_doc = self.doc_for(next);
                        pending = Some((next, next_params, next_mergeable, next_doc));
                    } else if depth == 0 && nesting == 0 && self.is_terminator(index) {
                        let (name_idx, params, mergeable, doc) = pending.take().ok_or(())?;
                        let arrow = self.clause_arrow(name_idx)?.ok_or(())?;
                        if self.body_has_adjacent_operands(arrow + 2, index)? {
                            return Err(());
                        }
                        let end = self.tok(index).end as usize;
                        self.finish_clause(name_idx, params, mergeable, doc, end);
                        last_term = Some(index);
                        state = State::Top;
                    }
                }
            }
            if self.opener(index) {
                depth += 1;
            } else if self.closer(index) {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
            }
            index += 1;
        }
        if depth != 0 || nesting != 0 || pending.is_some() || state != State::Top {
            return Err(());
        }
        Ok(())
    }
}

/// Reserved words that are never atoms in call position. Quoted forms arrive
/// as `Rune` tokens and stay eligible.
const KEYWORDS: &[&str] = &[
    "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor", "case",
    "catch", "cond", "div", "end", "fun", "if", "let", "not", "of", "or", "orelse", "query",
    "receive", "rem", "try", "when", "xor",
];

impl<'a> Skim<'a> {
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
            let header_text = self.src.get(def.start..def.sig_end).unwrap_or_default();
            let upto = header_text
                .as_bytes()
                .iter()
                .position(|&byte| byte == b'{' || byte == b'\n')
                .unwrap_or(header_text.len());
            let raw = &header_text[..upto];
            let trimmed = engine::tidy_brackets(&facts::normalize_space(raw))
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .trim_end()
                .to_owned();
            let signature = facts::clip(
                &engine::compact_parameters(&format!("{prefix}{trimmed}"), &def.name, 160),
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
                    name: raw.name.clone().into(),
                    qualifier: raw.qualifier.clone().map(crate::domain::name::Name::from),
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
    use super::super::support::first_difference;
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

    const BAIL_FIXTURES: &[(&str, &str)] = &[("x.erl", "f() -> 1"), ("x.erl", "f() -> \"abc.\n")];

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
                for &insert in b"{}[]()'\";=<" {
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
