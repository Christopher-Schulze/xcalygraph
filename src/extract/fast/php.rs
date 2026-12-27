//! PHP fast extractor (TASK 247): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/php.scm` plus engine assembly and the PHP pack
//! hooks), or bails so the engine runs unchanged. Fact identity is the contract: the
//! differential oracle in `tests` proves it over fixtures here and over the laravel.io corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts;
use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE,
    Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastMap as HashMap;
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

/// Modifiers that may precede a declaration keyword and belong to the declaration node.
const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "static",
    "abstract",
    "final",
    "readonly",
    "var",
];

/// Words the grammar reads as primitive types, never as `named_type` references.
const PRIMITIVES: &[&str] = &[
    "int", "float", "string", "bool", "array", "object", "mixed", "void", "null", "false", "true",
    "iterable", "callable", "never",
];

/// Bare words whose following parens are not a call's arguments (language constructs
/// with parenthesized expressions, declaration parameter lists, control headers).
const NO_ARG_PAREN: &[&str] = &[
    "if",
    "elseif",
    "while",
    "for",
    "foreach",
    "switch",
    "catch",
    "match",
    "declare",
    "list",
    "array",
    "unset",
    "exit",
    "die",
    "print",
    "echo",
    "include",
    "include_once",
    "require",
    "require_once",
    "function",
    "fn",
    "return",
    "case",
    "throw",
    "yield",
    "use",
    "clone",
    "new",
    "instanceof",
    "and",
    "or",
    "xor",
];

struct RawDef {
    name: String,
    kind: SymKind,
    start: usize,
    end: usize,
    name_start: usize,
    body_brace: Option<usize>,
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

struct RawDeclBinding {
    position: usize,
    name: String,
    type_name: String,
    line: u32,
}

struct RawField {
    position: usize,
    name: String,
    type_name: String,
}

struct RawEnv {
    text: String,
    byte: usize,
    line: u32,
}

type Bail<T> = Result<T, ()>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    ClassBody,
    FnBody,
    Block,
    MatchBody,
}

/// Extracts PHP facts without a syntax tree, or returns `None` (bail) for the engine path.
/// `capture_sql` mirrors the dispatch: Src/Test/Gen code files also scan string literals
/// for embedded SQL through the engine's tree-walking post-parse.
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
    let tokens: Vec<Token> = Lexer::new(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return None;
    }
    // Constructs the base lexer cannot represent for PHP: heredocs (`<<<` runs into
    // following lines as code), inline HTML after `?>`, and short echo tags.
    let bytes = text.as_bytes();
    for window in tokens.windows(3) {
        let texts: Vec<u8> = window
            .iter()
            .map(|token| bytes.get(token.start as usize).copied().unwrap_or(0))
            .collect();
        let run = window[0].end == window[1].start && window[1].end == window[2].start;
        if run && texts == *b"<<<" {
            return None;
        }
        if run && texts[..2] == *b"<?" && texts[2] == b'=' {
            return None;
        }
    }
    for window in tokens.windows(2) {
        if window[0].kind == Tok::Punct
            && window[1].kind == Tok::Punct
            && window[0].end == window[1].start
            // `*/` without its comment is an error.
            && matches!(
                bytes.get(window[0].start as usize..=window[1].start as usize),
                Some(b"?>" | b"*/")
            )
        {
            return None;
        }
    }
    // Complex interpolation (`{$expr}`, `${expr}`) holds real expressions the skim
    // would miss inside a string token; bail so the engine parses them.
    for token in &tokens {
        if token.kind != Tok::Str {
            continue;
        }
        let inner = &bytes[token.start as usize + 1..(token.end as usize).saturating_sub(1)];
        let mut at = 0;
        while at < inner.len() {
            match inner[at] {
                b'\\' => at += 2,
                b'$' if inner.get(at + 1) == Some(&b'{') => return None,
                b'{' if inner.get(at + 1) == Some(&b'$') => return None,
                // `"$x[0]"`, `"$x[key]"`, `"$x[$i]"`: any other index is an error.
                b'$' => {
                    let word = |from: usize| {
                        from + inner[from..]
                            .iter()
                            .take_while(|byte| {
                                byte.is_ascii_alphanumeric() || **byte == b'_' || **byte >= 0x80
                            })
                            .count()
                    };
                    let name = word(at + 1);
                    if name > at + 1 && inner.get(name) == Some(&b'[') {
                        let signed = matches!(inner.get(name + 1), Some(b'$' | b'-'));
                        let from = name + 1 + usize::from(signed);
                        let end = word(from);
                        if end == from || inner.get(end) != Some(&b']') {
                            return None;
                        }
                    }
                    at = name;
                }
                _ => at += 1,
            }
        }
    }
    // Significant tokens: comments out, and `#` line comments (the base lexer has no
    // PHP `#` comment token) out from the `#` to the end of its line.
    let mut sig: Vec<usize> = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.kind == Tok::Punct && bytes.get(token.start as usize) == Some(&b'#') {
            let is_attr = tokens.get(index + 1).is_some_and(|next| {
                next.kind == Tok::Punct && bytes.get(next.start as usize) == Some(&b'[')
            });
            if !is_attr {
                let line = token.line;
                index += 1;
                while index < tokens.len() && tokens[index].line == line {
                    index += 1;
                }
                continue;
            }
        }
        if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            sig.push(index);
        }
        index += 1;
    }
    // The file must open with `<?php` (the grammar reads leading text as inline HTML,
    // whose every byte the skim cannot mirror).
    let opens = sig.len() >= 3
        && tokens[sig[0]].kind == Tok::Punct
        && bytes.get(tokens[sig[0]].start as usize) == Some(&b'<')
        && tokens[sig[1]].kind == Tok::Punct
        && bytes.get(tokens[sig[1]].start as usize) == Some(&b'?')
        && tokens[sig[2]].kind == Tok::Word
        && &text[tokens[sig[2]].start as usize..tokens[sig[2]].end as usize] == "php";
    if !opens {
        return None;
    }
    // The grammar's `<?php` tag ends at whitespace; `<?php\namespace` is an error.
    if sig.len() > 3 && tokens[sig[2]].end == tokens[sig[3]].start {
        return None;
    }
    // The grammar errors on a file that ends right after a token with no newline
    // terminator (truncations); bail rather than complete.
    if let Some(&last) = sig.last() {
        let end = tokens[last].end as usize;
        if !text[end..].contains('\n') {
            return None;
        }
        // A file must end with a terminated statement or block.
        if sig.len() > 3 {
            let tok = &tokens[last];
            let text_last = &text[tok.start as usize..tok.end as usize];
            if !(tok.kind == Tok::Punct && matches!(text_last, ";" | "}")) {
                return None;
            }
        }
    }
    // Bracket matching over significant tokens; a mismatch is grammar error territory.
    let match_of = brackets(&tokens, &sig, bytes)?;
    let literals: Vec<(usize, &str)> = if capture_sql {
        tokens
            .iter()
            .filter(|token| matches!(token.kind, Tok::Str | Tok::Rune))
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
        tokens,
        sig,
        match_of,
        hooks,
        path,
        defs: Vec::new(),
        refs: Vec::new(),
        bindings: Vec::new(),
        fields: Vec::new(),
        envs: Vec::new(),
        imports: Vec::new(),
        returns: Vec::new(),
        package: None,
        param_ranges: Vec::new(),
        no_bind_ranges: Vec::new(),
        decl_braces: crate::domain::hash::FastSet::default(),
        body_frames: HashMap::default(),
        alt_stack: Vec::new(),
    };
    skim.scan().ok()?;
    if skim.defs.len()
        + skim.refs.len()
        + skim.bindings.len()
        + skim.fields.len()
        + skim.envs.len()
        + skim.imports.len()
        + skim.returns.len()
        > MAX_MATCHES
    {
        return None;
    }
    let mut parsed = skim.assemble(path, hooks);
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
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
        let byte = *bytes.get(token.start as usize)?;
        let opens = matches!(byte, b'(' | b'[' | b'{');
        let closes = match byte {
            b')' => b'(',
            b']' => b'[',
            b'}' => b'{',
            _ => 0,
        };
        if opens {
            stack.push(position);
        } else if closes != 0 {
            let open = stack.pop()?;
            let open_byte = *bytes.get(tokens[sig[open]].start as usize)?;
            if open_byte != closes {
                return None;
            }
            matching[open] = i32::try_from(position).ok()?;
            matching[position] = i32::try_from(open).ok()?;
        }
    }
    if stack.is_empty() {
        Some(matching)
    } else {
        None
    }
}

struct Skim<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    /// Indices into `tokens` of the significant (non-comment) tokens.
    sig: Vec<usize>,
    match_of: Vec<i32>,
    hooks: &'a Hooks,
    path: &'a str,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    bindings: Vec<RawDeclBinding>,
    fields: Vec<RawField>,
    envs: Vec<RawEnv>,
    imports: Vec<Import>,
    returns: Vec<(usize, String)>,
    package: Option<String>,
    /// Sig ranges `[open, close]` of declaration parameter lists: an `=` there is a
    /// default value, never an assignment binding.
    param_ranges: Vec<(usize, usize)>,
    /// Sig ranges of property default values: an `=` there is a default, not a binding.
    no_bind_ranges: Vec<(usize, usize)>,
    /// Body braces of named function/method declarations (closures need a `;` after).
    decl_braces: crate::domain::hash::FastSet<usize>,
    /// Body-brace sig index to the frame kind its declaration opens.
    body_frames: HashMap<usize, FrameKind>,
    /// Expected alternative-syntax terminators (`endif` etc.), innermost last.
    alt_stack: Vec<&'static str>,
}

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> &Token {
        static EOF: Token = Token {
            kind: Tok::Punct,
            start: u32::MAX,
            end: u32::MAX,
            line: 0,
            bad: true,
        };
        match self.sig.get(index) {
            Some(&full) => &self.tokens[full],
            None => &EOF,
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
        self.tok(index).kind == Tok::Punct && self.txt(index).as_bytes() == [byte]
    }

    fn at_end(&self, index: usize) -> bool {
        index >= self.sig.len()
    }

    /// The sig index matching the bracket at `index` (precomputed; `-1` is a bail).
    fn matching(&self, index: usize) -> Bail<()> {
        if self.match_of.get(index).copied().unwrap_or(-1) < 0 {
            return Err(());
        }
        Ok(())
    }

    fn match_at(&self, index: usize) -> Bail<usize> {
        self.matching(index)?;
        Ok(self.match_of[index] as usize)
    }

    fn opener(&self, index: usize) -> bool {
        self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{')
    }

    fn closer(&self, index: usize) -> bool {
        self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
    }

    /// Whether the previous sig tokens are `->` (index points at the member name).
    fn prev_arrow(&self, index: usize) -> bool {
        index >= 2 && self.punct(index - 1, b'>') && self.punct(index - 2, b'-')
    }

    /// Whether the previous sig tokens are `::`.
    fn prev_cc(&self, index: usize) -> bool {
        index >= 2 && self.punct(index - 1, b':') && self.punct(index - 2, b':')
    }

    /// Statement boundary before `index`: start of file, `;`, `{`, `}`, `]`, a lone
    /// `:`, or the `<?php` opening tag.
    fn at_boundary(&self, index: usize) -> bool {
        if index == 0 {
            return true;
        }
        if self.prev_cc(index) {
            return false;
        }
        if index >= 3
            && self.word_is(index - 1, "php")
            && self.punct(index - 2, b'?')
            && self.punct(index - 3, b'<')
        {
            return true;
        }
        self.punct(index - 1, b';')
            || self.punct(index - 1, b'{')
            || self.punct(index - 1, b'}')
            || self.punct(index - 1, b']')
            || self.punct(index - 1, b':')
    }

    /// Member/statement boundary without the lone `:` (case labels are not member
    /// starts, and return types follow a colon).
    fn at_member_boundary(&self, index: usize) -> bool {
        if index == 0 {
            return true;
        }
        if index >= 3
            && self.word_is(index - 1, "php")
            && self.punct(index - 2, b'?')
            && self.punct(index - 3, b'<')
        {
            return true;
        }
        self.punct(index - 1, b';')
            || self.punct(index - 1, b'{')
            || self.punct(index - 1, b'}')
            || self.punct(index - 1, b']')
    }

    fn adjacent(&self, first: usize, second: usize) -> bool {
        self.tok(first).end == self.tok(second).start
    }

    /// Doc text for a definition starting at sig `start`: the engine's comment chain
    /// over the full token stream, line-adjacent, attributes inside the node excluded.
    fn doc_for(&self, start: usize) -> Bail<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut expected = self.tok(start).line;
        let mut full = self.sig[start];
        while full > 0 {
            full -= 1;
            let token = &self.tokens[full];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                let text = self
                    .src
                    .get(token.start as usize..token.end as usize)
                    .unwrap_or_default();
                if text.starts_with("//!") || text.starts_with("/*!") {
                    break;
                }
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
            // A `#` line comment lives in the token stream as ordinary tokens; find
            // its start on this line and collect the whole line as the comment text.
            let line = token.line;
            let mut at = full;
            let mut comment_start: Option<usize> = None;
            loop {
                let candidate = &self.tokens[at];
                if candidate.kind == Tok::Punct
                    && self.src.as_bytes().get(candidate.start as usize) == Some(&b'#')
                {
                    let is_attr = self.tokens.get(at + 1).is_some_and(|next| {
                        next.kind == Tok::Punct
                            && self.src.as_bytes().get(next.start as usize) == Some(&b'[')
                    });
                    if !is_attr {
                        comment_start = Some(at);
                    }
                    break;
                }
                if at == 0 || self.tokens[at - 1].line != line {
                    break;
                }
                at -= 1;
            }
            let Some(start_at) = comment_start else {
                break;
            };
            if line + 1 < expected {
                break;
            }
            let mut end = full;
            while self
                .tokens
                .get(end + 1)
                .is_some_and(|next| next.line == line)
            {
                end += 1;
            }
            let text = self
                .src
                .get(self.tokens[start_at].start as usize..self.tokens[end].end as usize)
                .unwrap_or_default();
            let start = self.tokens[start_at].start as usize;
            if !crate::extract::engine::trails_code(self.src.as_bytes(), start, line, expected) {
                lines.push(super::strip_comment(text));
            }
            expected = line;
            full = start_at;
        }
        lines.reverse();
        Ok(facts::first_sentence(&lines.join(" ")))
    }

    /// Sig index where a declaration starting at keyword `index` begins: modifiers and
    /// attribute groups immediately before it belong to the declaration node.
    fn decl_start(&self, index: usize) -> usize {
        let mut start = index;
        while start > 0 {
            let prev = start - 1;
            if self.tok(prev).kind == Tok::Word && MODIFIERS.contains(&self.txt(prev)) {
                start = prev;
                continue;
            }
            if self.punct(prev, b']')
                && let Ok(open) = self.match_at(prev)
                && open > 0
                && self.punct(open - 1, b'#')
            {
                start = open - 1;
                continue;
            }
            break;
        }
        start
    }

    /// A qualified name chain at `index`: optional leading `\`, words joined by `\`.
    /// Returns (first, last, next) sig indices.
    fn name_chain(&self, index: usize) -> Bail<(usize, usize, usize)> {
        let mut first = index;
        let mut cursor = index;
        if self.punct(cursor, b'\\') {
            cursor += 1;
        }
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
            return Err(());
        }
        let mut last = cursor;
        cursor += 1;
        while self.punct(cursor, b'\\') {
            if self.at_end(cursor + 1) || self.tok(cursor + 1).kind != Tok::Word {
                return Err(());
            }
            last = cursor + 1;
            cursor += 2;
        }
        let _ = &mut first;
        Ok((first, last, cursor))
    }

    /// Reference for the last segment of the name chain starting at `index`.
    fn emit_type_span(&mut self, start: usize, end: usize, catch: bool) -> Bail<()> {
        let mut cursor = start;
        let mut expect_operand = true;
        while cursor < end {
            if self.tok(cursor).kind == Tok::Word || self.punct(cursor, b'\\') {
                if !expect_operand {
                    return Err(());
                }
                if self.punct(cursor, b'\\') {
                    cursor += 1;
                }
                if cursor >= end || self.tok(cursor).kind != Tok::Word {
                    return Err(());
                }
                let mut words = vec![cursor];
                cursor += 1;
                while cursor < end && self.punct(cursor, b'\\') {
                    if cursor + 1 >= end || self.tok(cursor + 1).kind != Tok::Word {
                        return Err(());
                    }
                    words.push(cursor + 1);
                    cursor += 2;
                }
                if self.txt(words[0]) == "namespace" {
                    return Err(());
                }
                let single = words.len() == 1;
                let last = *words.last().ok_or(())?;
                let lowered = self.txt(last).to_ascii_lowercase();
                if single && PRIMITIVES.contains(&lowered.as_str()) {
                    if catch {
                        return Err(());
                    }
                } else {
                    self.refs.push(RawRef {
                        kind: RefKind::Type,
                        name: self.txt(last).to_owned(),
                        qualifier: None,
                        byte: usize::try_from(self.tok(last).start).unwrap_or(usize::MAX),
                        line: self.tok(last).line,
                        arity: NO_ARITY,
                    });
                }
                expect_operand = false;
            } else if self.punct(cursor, b'?') {
                if !expect_operand {
                    return Err(());
                }
                cursor += 1;
            } else if self.punct(cursor, b'|')
                || self.punct(cursor, b'&')
                || self.punct(cursor, b',')
            {
                if expect_operand {
                    return Err(());
                }
                expect_operand = true;
                cursor += 1;
            } else if self.punct(cursor, b'(') {
                if !expect_operand {
                    return Err(());
                }
                cursor += 1;
            } else if self.punct(cursor, b')') {
                if expect_operand {
                    return Err(());
                }
                expect_operand = false;
                cursor += 1;
            } else {
                return Err(());
            }
        }
        if expect_operand {
            return Err(());
        }
        Ok(())
    }

    /// Receiver qualifier start: drop leading statement keywords and cast
    /// groups, which the engine's primary-expression evidence excludes.
    fn receiver_prefix_start(&self, mut start: usize) -> usize {
        loop {
            if start >= self.sig.len() {
                return start;
            }
            if self.tok(start).kind == Tok::Word
                && matches!(
                    self.txt(start),
                    "return"
                        | "echo"
                        | "print"
                        | "throw"
                        | "yield"
                        | "case"
                        | "include"
                        | "include_once"
                        | "require"
                        | "require_once"
                )
            {
                start += 1;
                continue;
            }
            if self.punct(start, b'(')
                && let Ok(close) = self.match_at(start)
                && self.is_cast_close(close)
            {
                start = close + 1;
                continue;
            }
            return start;
        }
    }

    /// Argument count of the paren group at `open`: non-empty top-level segments, capped
    /// like the engine's `u8` conversion (255 stays the no-arguments sentinel).
    fn count_args(&self, open: usize) -> Bail<u8> {
        let close = self.match_at(open)?;
        if close == open + 1 {
            return Ok(0);
        }
        let mut count = 0usize;
        let mut has = false;
        let mut cursor = open + 1;
        while cursor < close {
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
                has = true;
            } else if self.punct(cursor, b',') {
                if has {
                    count += 1;
                }
                has = false;
                cursor += 1;
            } else {
                has = true;
                cursor += 1;
            }
        }
        if has {
            count += 1;
        }
        Ok(u8::try_from(count.min(254)).unwrap_or(254))
    }

    /// Receiver start sig index for a member or scoped call whose arrow starts at
    /// `arrow` (the `-` of `->`, the `?` of `?->`, the first `:` of `::`): walk back
    /// over operands, postfix chains and balanced groups.
    fn receiver_start(&self, arrow: usize) -> Bail<usize> {
        if arrow == 0 {
            return Err(());
        }
        let mut index = arrow - 1;
        let mut start = arrow;
        let mut primary = true;
        let mut callee = false;
        loop {
            if self.punct(index, b')') || self.punct(index, b']') {
                let open = self.match_at(index)?;
                start = start.min(open);
                if open == 0 {
                    return Ok(self.receiver_prefix_start(start));
                }
                index = open - 1;
                primary = false;
                callee = true;
                continue;
            }
            match self.tok(index).kind {
                Tok::Word => {
                    if primary
                        || callee
                        || (index + 1 < self.sig.len() && self.punct(index + 1, b'\\'))
                    {
                        start = start.min(index);
                        primary = false;
                        callee = false;
                        if index == 0 {
                            return Ok(self.receiver_prefix_start(start));
                        }
                        index -= 1;
                        continue;
                    }
                    break;
                }
                Tok::Str | Tok::Rune | Tok::Number => {
                    if !primary {
                        break;
                    }
                    start = start.min(index);
                    primary = false;
                    if index == 0 {
                        return Ok(self.receiver_prefix_start(start));
                    }
                    index -= 1;
                    continue;
                }
                Tok::Punct => {
                    if self.punct(index, b'$') || self.punct(index, b'\\') {
                        start = start.min(index);
                        primary = false;
                        if index == 0 {
                            return Ok(self.receiver_prefix_start(start));
                        }
                        index -= 1;
                        continue;
                    }
                    if self.punct(index, b'>') && index > 0 && self.punct(index - 1, b'-') {
                        if index < 2 {
                            break;
                        }
                        index -= 2;
                        primary = true;
                        callee = false;
                        continue;
                    }
                    if self.punct(index, b':') && index > 0 && self.punct(index - 1, b':') {
                        if index < 2 {
                            break;
                        }
                        index -= 2;
                        primary = true;
                        callee = false;
                        continue;
                    }
                    if self.punct(index, b'?')
                        && index > 0
                        && index + 1 < self.sig.len()
                        && self.punct(index + 1, b'-')
                    {
                        index -= 1;
                        primary = true;
                        callee = false;
                        continue;
                    }
                    break;
                }
                _ => break,
            }
        }
        Ok(self.receiver_prefix_start(start))
    }

    /// Whether the single `:` at `colon` has a matching `?` earlier in the expression.
    fn ternary_match(&self, colon: usize) -> bool {
        let mut nested = 0usize;
        let mut index = colon;
        while index > 0 {
            index -= 1;
            if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}') {
                match self.match_at(index) {
                    Ok(open) => {
                        if open == 0 {
                            return false;
                        }
                        index = open - 1;
                        continue;
                    }
                    Err(()) => return false,
                }
            }
            if self.punct(index, b'?') && index > 1 {
                if nested == 0 {
                    return true;
                }
                nested -= 1;
                continue;
            }
            if self.punct(index, b':') && !self.punct(index + 1, b':') {
                nested += 1;
                continue;
            }
            if self.punct(index, b';')
                || self.punct(index, b'{')
                || self.punct(index, b'}')
                || self.punct(index, b',')
                || self.punct(index, b'=')
                || self.opener(index)
            {
                return false;
            }
        }
        false
    }

    /// Closure `use (...)` lists hold only `&?$var` items separated by commas.
    fn validate_use_list(&self, open: usize) -> Bail<()> {
        let close = self.match_at(open)?;
        let mut cursor = open + 1;
        let mut seen = false;
        loop {
            if cursor >= close {
                break;
            }
            if self.punct(cursor, b'&') {
                cursor += 1;
            }
            if cursor + 1 >= close
                || !self.punct(cursor, b'$')
                || self.tok(cursor + 1).kind != Tok::Word
                || !self.adjacent(cursor, cursor + 1)
            {
                return Err(());
            }
            seen = true;
            cursor += 2;
            if cursor >= close {
                break;
            }
            if !self.punct(cursor, b',') {
                return Err(());
            }
            cursor += 1;
        }
        if seen { Ok(()) } else { Err(()) }
    }

    fn qualifier_text(&self, start: usize, end: usize) -> String {
        let slice = self
            .src
            .get(self.tok(start).start as usize..self.tok(end).end as usize)
            .unwrap_or_default();
        facts::clip_receiver(slice, facts::QUALIFIER_TEXT_BUDGET)
    }

    /// First string content of a quoted literal token: the raw inner text, cut at the
    /// first interpolation in double-quoted strings.
    fn string_content(&self, index: usize) -> String {
        let text = self.txt(index);
        let inner = text
            .strip_prefix(['"', '\''])
            .and_then(|rest| rest.strip_suffix(['"', '\'']))
            .unwrap_or(text);
        if !text.starts_with('"') {
            return inner.to_owned();
        }
        let bytes = inner.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => at += 2,
                b'$' => break,
                b'{' if bytes.get(at + 1) == Some(&b'$') => break,
                _ => at += 1,
            }
        }
        inner[..at.min(inner.len())].to_owned()
    }

    /// Parameter list at `open`: records type refs, declaration bindings for simple
    /// parameters and field entries for promoted ones. Returns the close index.
    fn parse_params(&mut self, open: usize) -> Bail<usize> {
        let close = self.match_at(open)?;
        self.param_ranges.push((open, close));
        let mut segments: Vec<(usize, usize)> = Vec::new();
        let mut start = open + 1;
        let mut cursor = open + 1;
        while cursor < close {
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
            } else if self.punct(cursor, b',') {
                segments.push((start, cursor));
                start = cursor + 1;
                cursor += 1;
            } else {
                cursor += 1;
            }
        }
        if start < close {
            segments.push((start, close));
        }
        for (seg_start, seg_end) in segments {
            let mut cursor = seg_start;
            while cursor < seg_end
                && self.punct(cursor, b'#')
                && cursor + 1 < seg_end
                && self.punct(cursor + 1, b'[')
            {
                cursor = self.match_at(cursor + 1)? + 1;
            }
            let mut promoted = false;
            while cursor < seg_end
                && self.tok(cursor).kind == Tok::Word
                && matches!(
                    self.txt(cursor),
                    "public" | "private" | "protected" | "readonly"
                )
            {
                promoted = true;
                cursor += 1;
            }
            let type_start = cursor;
            let mut var: Option<usize> = None;
            let mut scan = cursor;
            while scan + 1 < seg_end {
                if self.punct(scan, b'$')
                    && self.tok(scan + 1).kind == Tok::Word
                    && self.adjacent(scan, scan + 1)
                {
                    var = Some(scan);
                    break;
                }
                scan += 1;
            }
            let Some(var) = var else {
                return Err(());
            };
            if var + 2 < seg_end && !self.punct(var + 2, b'=') {
                return Err(());
            }
            let mut scan2 = var + 2;
            while scan2 < seg_end {
                if self.opener(scan2) {
                    scan2 = self.match_at(scan2)? + 1;
                } else if self.punct(scan2, b'$') && self.operand_end(scan2 - 1) {
                    return Err(());
                } else {
                    scan2 += 1;
                }
            }
            let mut type_end = var;
            while type_end > type_start
                && (self.punct(type_end - 1, b'&') || self.punct(type_end - 1, b'.'))
            {
                type_end -= 1;
            }
            if type_end > type_start {
                self.emit_type_span(type_start, type_end, false)?;
                let raw = self
                    .src
                    .get(self.tok(type_start).start as usize..self.tok(type_end - 1).end as usize)
                    .unwrap_or_default()
                    .to_owned();
                let var_name = format!("${}", self.txt(var + 1));
                if promoted {
                    self.fields.push(RawField {
                        position: self.tok(seg_start).start as usize,
                        name: self.txt(var + 1).to_owned(),
                        type_name: engine::declared_type(self.path, &raw).unwrap_or_default(),
                    });
                } else {
                    self.bindings.push(RawDeclBinding {
                        position: self.tok(seg_start).start as usize,
                        name: var_name,
                        type_name: engine::declared_type(self.path, &raw)
                            .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned()),
                        line: self.tok(seg_start).line,
                    });
                }
            }
        }
        Ok(close)
    }

    /// Optional return type after sig `cursor` (at `:`): emits its type refs and
    /// returns the raw type text slice range, advancing `cursor` past the type.
    fn parse_return_type(
        &mut self,
        cursor: &mut usize,
        arrow: bool,
    ) -> Bail<Option<(usize, usize)>> {
        if !self.punct(*cursor, b':') {
            return Ok(None);
        }
        let start = *cursor + 1;
        let mut index = start;
        while !self.at_end(index)
            && !self.punct(index, b'{')
            && !self.punct(index, b';')
            && !(arrow && self.punct(index, b'=') && self.punct(index + 1, b'>'))
        {
            if self.opener(index) {
                index = self.match_at(index)? + 1;
            } else {
                index += 1;
            }
        }
        if index == start {
            return Err(());
        }
        self.emit_type_span(start, index, false)?;
        *cursor = index;
        Ok(Some((start, index)))
    }

    fn parse_function(&mut self, index: usize, frames: &[FrameKind]) -> Bail<()> {
        let mut cursor = index + 1;
        if self.punct(cursor, b'&') {
            cursor += 1;
        }
        if self.punct(cursor, b'(') {
            if frames.last() == Some(&FrameKind::ClassBody) {
                return Err(());
            }
            // A nameless `function` at a statement boundary is a grammar
            // error; closures only appear inside expressions.
            if index == 0
                || self.punct(index - 1, b';')
                || self.punct(index - 1, b'{')
                || self.punct(index - 1, b'}')
                || self.txt(index - 1).starts_with("<?")
            {
                return Err(());
            }
            // Closure: parameters bind, the body is a plain function frame.
            let close = self.parse_params(cursor)?;
            cursor = close + 1;
            for _ in 0..2 {
                if self.word_is(cursor, "use") && self.punct(cursor + 1, b'(') {
                    cursor = self.match_at(cursor + 1)? + 1;
                } else if self.punct(cursor, b':') {
                    let _ = self.parse_return_type(&mut cursor, false)?;
                } else {
                    break;
                }
            }
            if !self.punct(cursor, b'{') {
                return Err(());
            }
            self.body_frames.insert(cursor, FrameKind::FnBody);
            return Ok(());
        }
        if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
            return Err(());
        }
        let name = cursor;
        if !self.punct(cursor + 1, b'(') {
            return Err(());
        }
        let close = self.parse_params(cursor + 1)?;
        cursor = close + 1;
        let ret = self.parse_return_type(&mut cursor, false)?;
        let (end, body_brace) = if self.punct(cursor, b'{') {
            let close_brace = self.match_at(cursor)?;
            self.body_frames.insert(cursor, FrameKind::FnBody);
            self.decl_braces.insert(cursor);
            (
                self.tok(close_brace).end as usize,
                Some(self.tok(cursor).start as usize),
            )
        } else if self.punct(cursor, b';') {
            (self.tok(cursor).end as usize, None)
        } else {
            return Err(());
        };
        let start = self.decl_start(index);
        let is_method = frames.last() == Some(&FrameKind::ClassBody);
        self.defs.push(RawDef {
            name: self.txt(name).to_owned(),
            kind: if is_method {
                SymKind::Method
            } else {
                SymKind::Fn
            },
            start: self.tok(start).start as usize,
            end,
            name_start: self.tok(name).start as usize,
            body_brace,
            doc: self.doc_for(start)?,
        });
        if is_method && let Some((ret_start, ret_end)) = ret {
            let raw = self
                .src
                .get(self.tok(ret_start).start as usize..self.tok(ret_end - 1).end as usize)
                .unwrap_or_default();
            let type_name = engine::result_type(self.path, raw);
            self.returns
                .push((self.tok(start).start as usize, type_name));
        }
        Ok(())
    }

    /// `class`/`interface`/`trait`/`enum` at `index`, named or anonymous (`new class`).
    fn parse_class_like(&mut self, index: usize) -> Bail<()> {
        let keyword = self.txt(index).to_owned();
        let anonymous = self.prev_is_new(index);
        let mut cursor = index + 1;
        let mut name: Option<usize> = None;
        if !anonymous {
            if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            name = Some(cursor);
            cursor += 1;
        }
        let brace;
        loop {
            if self.at_end(cursor) || self.punct(cursor, b';') {
                return Err(());
            }
            if self.punct(cursor, b'{') {
                brace = cursor;
                break;
            }
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
                continue;
            }
            if self.word_is(cursor, "extends") {
                cursor += 1;
                loop {
                    let (_, last, next) = self.name_chain(cursor)?;
                    self.refs.push(RawRef {
                        kind: RefKind::Inherit,
                        name: self.txt(last).to_owned(),
                        qualifier: None,
                        byte: self.tok(last).start as usize,
                        line: self.tok(last).line,
                        arity: 0,
                    });
                    cursor = next;
                    if self.punct(cursor, b',') {
                        if keyword != "interface" {
                            return Err(());
                        }
                        cursor += 1;
                        continue;
                    }
                    break;
                }
                continue;
            }
            if self.word_is(cursor, "implements") {
                cursor += 1;
                loop {
                    let (_, last, next) = self.name_chain(cursor)?;
                    self.refs.push(RawRef {
                        kind: RefKind::Implement,
                        name: self.txt(last).to_owned(),
                        qualifier: None,
                        byte: self.tok(last).start as usize,
                        line: self.tok(last).line,
                        arity: 0,
                    });
                    cursor = next;
                    if self.punct(cursor, b',') {
                        cursor += 1;
                        continue;
                    }
                    break;
                }
                continue;
            }
            if self.tok(cursor).kind == Tok::Word
                && !(self.punct(cursor - 1, b':') && matches!(self.txt(cursor), "string" | "int"))
            {
                return Err(());
            }
            cursor += 1;
        }
        self.body_frames.insert(brace, FrameKind::ClassBody);
        if anonymous {
            let close = self.match_at(brace)?;
            let next = close + 1;
            if self.at_end(next)
                || self.punct(next, b'$')
                || (matches!(
                    self.tok(next).kind,
                    Tok::Word | Tok::Number | Tok::Str | Tok::Rune
                ) && self.txt(next) != "instanceof")
            {
                return Err(());
            }
        }
        if let Some(name) = name {
            let kind = match keyword.as_str() {
                "interface" => SymKind::Iface,
                "trait" => SymKind::Trait,
                "enum" => SymKind::Enum,
                _ => SymKind::Class,
            };
            let start = self.decl_start(index);
            self.defs.push(RawDef {
                name: self.txt(name).to_owned(),
                kind,
                start: self.tok(start).start as usize,
                end: self.tok(self.match_at(brace)?).end as usize,
                name_start: self.tok(name).start as usize,
                body_brace: Some(self.tok(brace).start as usize),
                doc: self.doc_for(start)?,
            });
        }
        Ok(())
    }

    fn prev_is_new(&self, index: usize) -> bool {
        if index > 0 && self.word_is(index - 1, "new") {
            return true;
        }
        if index > 1
            && self.punct(index - 1, b']')
            && let Ok(open) = self.match_at(index - 1)
            && open > 1
            && self.punct(open - 1, b'#')
        {
            return self.word_is(open - 2, "new");
        }
        false
    }

    /// The `,` or `;` behind the value of a constant or enum case.
    fn constant_value_end(&self, mut cursor: usize) -> Bail<usize> {
        let mut prev_primary_end = false;
        loop {
            if self.at_end(cursor) || self.punct(cursor, b'#') {
                return Err(());
            }
            let cur_start = self.tok(cursor).kind == Tok::Word
                || self.punct(cursor, b'$')
                || matches!(self.tok(cursor).kind, Tok::Str | Tok::Rune | Tok::Number);
            if prev_primary_end && cur_start {
                return Err(());
            }
            prev_primary_end = matches!(
                self.tok(cursor).kind,
                Tok::Word | Tok::Str | Tok::Rune | Tok::Number
            ) || self.punct(cursor, b')')
                || self.punct(cursor, b']');
            if self.opener(cursor) {
                cursor = self.match_at(cursor)? + 1;
            } else if self.punct(cursor, b',') || self.punct(cursor, b';') {
                return Ok(cursor);
            } else {
                cursor += 1;
            }
        }
    }

    fn parse_const(&mut self, index: usize) -> Bail<()> {
        let mut cursor = index + 1;
        let mut last_name: Option<usize>;
        let end;
        loop {
            if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            last_name = Some(cursor);
            cursor += 1;
            if !self.punct(cursor, b'=') {
                return Err(());
            }
            cursor += 1;
            cursor = self.constant_value_end(cursor)?;
            if self.punct(cursor, b',') {
                cursor += 1;
                continue;
            }
            if self.punct(cursor, b';') {
                end = self.tok(cursor).end as usize;
                break;
            }
            return Err(());
        }
        let name = last_name.ok_or(())?;
        self.param_ranges.push((index, cursor - 1));
        let start = self.decl_start(index);
        self.defs.push(RawDef {
            name: self.txt(name).to_owned(),
            kind: SymKind::Const,
            start: self.tok(start).start as usize,
            end,
            name_start: self.tok(name).start as usize,
            body_brace: None,
            doc: self.doc_for(start)?,
        });
        Ok(())
    }

    fn parse_namespace(&mut self, index: usize) -> Bail<()> {
        let cursor = index + 1;
        if self.punct(cursor, b';') {
            return Err(());
        }
        if self.punct(cursor, b'\\') {
            return Err(());
        }
        let (first, last, next) = self.name_chain(cursor)?;
        self.param_ranges.push((index, next));
        if self.punct(next, b'{') {
            self.body_frames.insert(next, FrameKind::Block);
        }
        if self.punct(next, b';') || self.punct(next, b'{') {
            if self.package.is_none() {
                self.package = Some(
                    self.src
                        .get(self.tok(first).start as usize..self.tok(last).end as usize)
                        .unwrap_or_default()
                        .to_owned(),
                );
            }
            return Ok(());
        }
        Err(())
    }

    fn parse_import(&mut self, index: usize) -> Bail<()> {
        let mut cursor = index + 1;
        if self.word_is(cursor, "function") || self.word_is(cursor, "const") {
            cursor += 1;
        }
        loop {
            if self.punct(cursor, b'\\') {
                cursor += 1;
            }
            if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            cursor += 1;
            while self.punct(cursor, b'\\') && !self.punct(cursor + 1, b'{') {
                cursor += 1;
                if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                    return Err(());
                }
                cursor += 1;
            }
            if self.word_is(cursor, "as") {
                cursor += 1;
                if self.at_end(cursor) || self.tok(cursor).kind != Tok::Word {
                    return Err(());
                }
                cursor += 1;
            }
            if self.punct(cursor, b',') {
                cursor += 1;
                continue;
            }
            break;
        }
        if self.punct(cursor, b'\\') && self.punct(cursor + 1, b'{') {
            cursor += 1;
        }
        let semi = if self.punct(cursor, b'{') {
            let close = self.match_at(cursor)?;
            let mut depth = 0usize;
            let mut prev_word_at = false;
            for at in cursor + 1..close {
                if self.punct(at, b'{') {
                    depth += 1;
                } else if self.punct(at, b'}') {
                    depth = depth.saturating_sub(1);
                }
                if self.tok(at).kind == Tok::Word {
                    if self.txt(at) == "as" && !matches!(self.tok(at + 1).kind, Tok::Word) {
                        return Err(());
                    }
                    if prev_word_at && self.txt(at - 1) != "as" && self.txt(at) != "as" {
                        return Err(());
                    }
                    prev_word_at = true;
                } else if !self.punct(at, b'\\') && !self.punct(at, b'{') {
                    prev_word_at = false;
                }
            }
            let after = close + 1;
            if !self.punct(after, b';') {
                return Err(());
            }
            after
        } else if self.punct(cursor, b';') {
            cursor
        } else {
            return Err(());
        };
        self.param_ranges.push((index, semi));
        let text = self
            .src
            .get(self.tok(index).start as usize..self.tok(semi).end as usize)
            .unwrap_or_default()
            .to_owned();
        let line = self.tok(index).line;
        match self.hooks.expand_import {
            ImportExpansion::Text(expand) => {
                self.imports.extend(expand(&text, line, false));
            }
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            ImportExpansion::Tree(_) => return Err(()),
        }
        Ok(())
    }

    fn parse_trait_use(&mut self, index: usize) -> Bail<()> {
        let mut cursor = index + 1;
        loop {
            let (_, last, next) = self.name_chain(cursor)?;
            self.refs.push(RawRef {
                kind: RefKind::Implement,
                name: self.txt(last).to_owned(),
                qualifier: None,
                byte: self.tok(last).start as usize,
                line: self.tok(last).line,
                arity: 0,
            });
            cursor = next;
            if self.punct(cursor, b',') {
                cursor += 1;
                continue;
            }
            if self.punct(cursor, b';') {
                return Ok(());
            }
            if self.punct(cursor, b'{') {
                self.body_frames.insert(cursor, FrameKind::Block);
                let close = self.match_at(cursor)?;
                self.param_ranges.push((cursor, close));
                return self.validate_adaptations(cursor);
            }
            return Err(());
        }
    }

    /// Trait adaptation items: `[Name::]method [as alias | insteadof Names]`, `;` separated.
    fn validate_adaptations(&self, open: usize) -> Bail<()> {
        let close = self.match_at(open)?;
        let mut cursor = open + 1;
        loop {
            if cursor >= close {
                return Ok(());
            }
            // Name chain (trait scope or plain method name).
            if self.punct(cursor, b'\\') {
                cursor += 1;
            }
            if cursor >= close || self.tok(cursor).kind != Tok::Word {
                return Err(());
            }
            cursor += 1;
            while self.punct(cursor, b'\\') {
                if cursor + 1 >= close || self.tok(cursor + 1).kind != Tok::Word {
                    return Err(());
                }
                cursor += 2;
            }
            if self.punct(cursor, b':') && self.punct(cursor + 1, b':') {
                cursor += 2;
                if cursor >= close || self.tok(cursor).kind != Tok::Word {
                    return Err(());
                }
                cursor += 1;
            }
            if self.word_is(cursor, "as") {
                cursor += 1;
                if cursor >= close || self.tok(cursor).kind != Tok::Word {
                    return Err(());
                }
                cursor += 1;
            } else if self.word_is(cursor, "insteadof") {
                cursor += 1;
                loop {
                    if self.punct(cursor, b'\\') {
                        cursor += 1;
                    }
                    if cursor >= close || self.tok(cursor).kind != Tok::Word {
                        return Err(());
                    }
                    cursor += 1;
                    while self.punct(cursor, b'\\') {
                        if cursor + 1 >= close || self.tok(cursor + 1).kind != Tok::Word {
                            return Err(());
                        }
                        cursor += 2;
                    }
                    if self.punct(cursor, b',') {
                        cursor += 1;
                        continue;
                    }
                    break;
                }
            }
            if cursor >= close {
                return Ok(());
            }
            if !self.punct(cursor, b';') {
                return Err(());
            }
            cursor += 1;
        }
    }

    /// Property at member start `index` in a class-like body: type refs and the field
    /// entry (a multi-element declaration keeps only its last element, like the engine).
    fn parse_property(&mut self, index: usize) -> Bail<()> {
        let mut cursor = index;
        while cursor < self.sig.len()
            && self.punct(cursor, b'#')
            && cursor + 1 < self.sig.len()
            && self.punct(cursor + 1, b'[')
        {
            cursor = self.match_at(cursor + 1)? + 1;
        }
        let type_start = cursor;
        while cursor < self.sig.len()
            && self.tok(cursor).kind == Tok::Word
            && MODIFIERS.contains(&self.txt(cursor))
        {
            cursor += 1;
        }
        let after_modifiers = cursor;
        if self.word_is(cursor, "case") {
            let name = cursor + 1;
            if name >= self.sig.len() || self.tok(name).kind != Tok::Word {
                return Err(());
            }
            let mut at = name + 1;
            if self.punct(at, b'=') {
                at = self.constant_value_end(at + 1)?;
            }
            if !self.punct(at, b';') {
                return Err(());
            }
            // Behind an attribute the case was read from the attribute on.
            if index == cursor && index > 0 && self.punct(index - 1, b']') {
                return Ok(());
            }
            self.defs.push(RawDef {
                name: self.txt(name).to_owned(),
                kind: SymKind::Const,
                start: self.tok(index).start as usize,
                end: self.tok(at).end as usize,
                name_start: self.tok(name).start as usize,
                body_brace: None,
                doc: self.doc_for(index)?,
            });
            return Ok(());
        }
        let mut var: Option<usize> = None;
        let mut scan = after_modifiers;
        while scan < self.sig.len() && scan < after_modifiers + 64 {
            if self.punct(scan, b'$')
                && scan + 1 < self.sig.len()
                && self.tok(scan + 1).kind == Tok::Word
                && self.adjacent(scan, scan + 1)
            {
                var = Some(scan);
                break;
            }
            if scan == after_modifiers
                && self.tok(scan).kind == Tok::Word
                && matches!(self.txt(scan), "function" | "const" | "use")
            {
                return Ok(());
            }
            if self.punct(scan, b';')
                || self.punct(scan, b'{')
                || self.punct(scan, b'(')
                || self.punct(scan, b'}')
            {
                return Err(());
            }
            scan += 1;
        }
        let Some(mut cursor) = var else {
            return Err(());
        };
        if after_modifiers == type_start {
            return Err(());
        }
        if cursor > after_modifiers {
            self.emit_type_span(after_modifiers, cursor, false)?;
        }
        let typed = cursor > after_modifiers;
        let type_text = if typed {
            self.src
                .get(self.tok(after_modifiers).start as usize..self.tok(cursor - 1).end as usize)
                .unwrap_or_default()
                .to_owned()
        } else {
            String::new()
        };
        let mut last_name: Option<String> = None;
        loop {
            if self.at_end(cursor + 1) {
                break;
            }
            last_name = Some(self.txt(cursor + 1).to_owned());
            cursor += 2;
            if self.punct(cursor, b'=') {
                let eq = cursor;
                cursor += 1;
                let expr_start = cursor;
                while !self.at_end(cursor) && !self.punct(cursor, b',') && !self.punct(cursor, b';')
                {
                    if self.opener(cursor) {
                        cursor = self.match_at(cursor)?;
                    }
                    cursor += 1;
                }
                if cursor > expr_start {
                    self.no_bind_ranges.push((eq, cursor - 1));
                }
            }
            if self.punct(cursor, b',') {
                let next = cursor + 1;
                if self.punct(next, b'$')
                    && next + 1 < self.sig.len()
                    && self.tok(next + 1).kind == Tok::Word
                    && self.adjacent(next, next + 1)
                {
                    cursor = next;
                    continue;
                }
                return Err(());
            }
            if !self.punct(cursor, b';') {
                return Err(());
            }
            break;
        }
        if typed && let Some(name) = last_name {
            let _ = type_start;
            self.fields.push(RawField {
                position: self.tok(index).start as usize,
                name,
                type_name: engine::declared_type(self.path, &type_text).unwrap_or_default(),
            });
        }
        Ok(())
    }

    fn parse_catch(&mut self, index: usize) -> Bail<()> {
        if !self.punct(index + 1, b'(') {
            return Err(());
        }
        let close = self.match_at(index + 1)?;
        self.param_ranges.push((index + 1, close));
        let mut type_end = close;
        let mut cursor = index + 2;
        while cursor + 1 < close {
            if self.punct(cursor, b'$') && self.tok(cursor + 1).kind == Tok::Word {
                type_end = cursor;
                break;
            }
            cursor += 1;
        }
        self.emit_type_span(index + 2, type_end, true)
    }

    fn parse_new(&mut self, index: usize) -> Bail<()> {
        let cursor = index + 1;
        if self.word_is(cursor, "class") {
            return Ok(());
        }
        if !(self.tok(cursor).kind == Tok::Word || self.punct(cursor, b'\\')) {
            return Ok(());
        }
        let (first, last, next) = self.name_chain(cursor)?;
        let arity = if self.punct(next, b'(') {
            self.count_args(next)?
        } else {
            NO_ARITY
        };
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name: self.txt(last).to_owned(),
            qualifier: None,
            byte: self.tok(last).start as usize,
            line: self.tok(last).line,
            arity,
        });
        // `$var = new Name`: the assignment fixes a declared binding of that type.
        if index >= 3
            && self.punct(index - 1, b'=')
            && self.tok(index - 2).kind == Tok::Word
            && self.punct(index - 3, b'$')
            && self.adjacent(index - 3, index - 2)
            && !self
                .param_ranges
                .iter()
                .chain(self.no_bind_ranges.iter())
                .any(|&(open, close)| index > open && index - 1 <= close)
        {
            let raw = self
                .src
                .get(self.tok(first).start as usize..self.tok(last).end as usize)
                .unwrap_or_default();
            self.bindings.push(RawDeclBinding {
                position: self.tok(index - 3).start as usize,
                name: format!("${}", self.txt(index - 2)),
                type_name: engine::type_name(raw),
                line: self.tok(index - 3).line,
            });
        }
        Ok(())
    }
}

/// One open `(...)` group during the scan: whether it is a call's argument list and
/// the current argument's direct tokens (first four kept, the count exact).
struct ParenFrame {
    is_args: bool,
    toks: Vec<usize>,
    count: usize,
    open: usize,
}

enum ScanFrame {
    Paren(ParenFrame),
    Bracket { subscript: bool },
}

impl<'a> Skim<'a> {
    fn finish_arg(&mut self, frame: &ParenFrame) {
        if !frame.is_args || frame.count > 4 || frame.toks.len() != frame.count {
            return;
        }
        let toks = &frame.toks;
        let dollar: Option<usize> = match toks.len() {
            2 if self.punct(toks[0], b'$')
                && self.tok(toks[1]).kind == Tok::Word
                && self.adjacent(toks[0], toks[1]) =>
            {
                Some(toks[0])
            }
            3 if self.punct(toks[0], b'&')
                && self.punct(toks[1], b'$')
                && self.tok(toks[2]).kind == Tok::Word
                && self.adjacent(toks[1], toks[2]) =>
            {
                Some(toks[1])
            }
            4 if self.tok(toks[0]).kind == Tok::Word
                && self.punct(toks[1], b':')
                && self.punct(toks[2], b'$')
                && self.tok(toks[3]).kind == Tok::Word
                && self.adjacent(toks[2], toks[3]) =>
            {
                Some(toks[2])
            }
            _ => None,
        };
        if let Some(dollar) = dollar {
            let var = toks[toks.iter().position(|&t| t == dollar).unwrap_or(0) + 1];
            self.refs.push(RawRef {
                kind: RefKind::Value,
                name: format!("${}", self.txt(var)),
                qualifier: None,
                byte: self.tok(dollar).start as usize,
                line: self.tok(dollar).line,
                arity: NO_ARITY,
            });
        }
    }

    fn paren_is_args(&self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        let prev = index - 1;
        match self.tok(prev).kind {
            Tok::Word => {
                let word = self.txt(prev);
                if prev >= 2
                    && ((self.punct(prev - 1, b'>') && self.punct(prev - 2, b'-'))
                        || (self.punct(prev - 1, b':') && self.punct(prev - 2, b':')))
                {
                    return true;
                }
                if matches!(word, "isset" | "empty") {
                    return true;
                }
                if prev > 0
                    && (self.word_is(prev - 1, "function")
                        || (self.punct(prev - 1, b'&')
                            && prev > 1
                            && self.word_is(prev - 2, "function")))
                {
                    return false;
                }
                if NO_ARG_PAREN.contains(&word) {
                    // After a binary `>`/`-` a control word is a call name, not
                    // a loop (`$a > for($x)`), mirroring the grammar.
                    return matches!(
                        word,
                        "if" | "elseif" | "while" | "for" | "foreach" | "switch" | "catch"
                    ) && prev > 0
                        && (self.punct(prev - 1, b'>') || self.punct(prev - 1, b'-'));
                }
                true
            }
            Tok::Punct => self.punct(prev, b')') || self.punct(prev, b']'),
            _ => false,
        }
    }

    /// Whether the `)` at `close` ends a cast group like `(int)` or `(string)`.
    fn is_cast_close(&self, close: usize) -> bool {
        matches!(self.match_at(close), Ok(open) if open + 2 == close
        && self.tok(open + 1).kind == Tok::Word
        && matches!(
            self.txt(open + 1).to_ascii_lowercase().as_str(),
            "int" | "integer" | "float" | "double" | "string" | "bool" | "boolean"
                | "array" | "object" | "unset" | "binary"
        ))
    }

    fn detect_call(&mut self, index: usize) -> Bail<()> {
        let open = index + 1;
        let name = self.txt(index).to_owned();
        // An attribute name directly after `#[` is not a call.
        {
            let mut first = index;
            while first > 0 && self.punct(first - 1, b'\\') {
                first -= 1;
                if first > 0 && self.tok(first - 1).kind == Tok::Word {
                    first -= 1;
                } else {
                    break;
                }
            }
            if first > 1 && self.punct(first - 1, b'[') && self.punct(first - 2, b'#') {
                return Ok(());
            }
        }
        if self.prev_arrow(index) {
            let mut arrow = index - 2;
            if arrow > 0 && self.punct(arrow - 1, b'?') {
                arrow -= 1;
            }
            let start = self.receiver_start(arrow)?;
            let qualifier = self.qualifier_text(start, arrow - 1);
            self.refs.push(RawRef {
                kind: RefKind::Call,
                name,
                qualifier: Some(qualifier),
                byte: self.tok(index).start as usize,
                line: self.tok(index).line,
                arity: self.count_args(open)?,
            });
            return Ok(());
        }
        if self.prev_cc(index) {
            let start = self.receiver_start(index - 2)?;
            let qualifier = self.qualifier_text(start, index - 3);
            self.refs.push(RawRef {
                kind: RefKind::Call,
                name,
                qualifier: Some(qualifier),
                byte: self.tok(index).start as usize,
                line: self.tok(index).line,
                arity: self.count_args(open)?,
            });
            return Ok(());
        }
        if index > 0 && self.punct(index - 1, b'\\') {
            self.refs.push(RawRef {
                kind: RefKind::Call,
                name,
                qualifier: None,
                byte: self.tok(index).start as usize,
                line: self.tok(index).line,
                arity: self.count_args(open)?,
            });
            return Ok(());
        }
        if index > 0 && self.punct(index - 1, b'$') && self.adjacent(index - 1, index) {
            return Ok(());
        }
        if index > 0
            && (self.word_is(index - 1, "function")
                || (self.punct(index - 1, b'&')
                    && index > 1
                    && self.word_is(index - 2, "function")))
        {
            return Ok(());
        }
        if index > 0
            && (self.punct(index - 1, b']')
                || (self.punct(index - 1, b')') && !self.is_cast_close(index - 1)))
        {
            return Ok(());
        }
        if (NO_ARG_PAREN.contains(&name.as_str())
            && !(matches!(
                name.as_str(),
                "if" | "elseif" | "while" | "for" | "foreach" | "switch" | "catch"
            ) && index > 0
                && (self.punct(index - 1, b'>') || self.punct(index - 1, b'-'))))
            || matches!(name.as_str(), "isset" | "empty")
        {
            return Ok(());
        }
        if name == "class" {
            return Ok(());
        }
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name: name.clone(),
            qualifier: None,
            byte: self.tok(index).start as usize,
            line: self.tok(index).line,
            arity: self.count_args(open)?,
        });
        // `env('NAME')` is the reader of Laravel and Symfony.
        if matches!(name.as_str(), "getenv" | "env") {
            let first = open + 1;
            if first < self.sig.len() && matches!(self.tok(first).kind, Tok::Str | Tok::Rune) {
                let text = self.string_content(first);
                let upper =
                    |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_';
                if name == "getenv"
                    || text.starts_with(|first: char| first.is_ascii_uppercase())
                        && text.bytes().all(upper)
                {
                    self.envs.push(RawEnv {
                        text,
                        byte: self.tok(index).start as usize,
                        line: self.tok(index).line,
                    });
                }
            }
        }
        Ok(())
    }

    /// `Name::CONSTANT` class-constant access at the first `:` of `::`: a type
    /// reference unless the access is a call or the scope is not a plain name.
    fn cc_access(&mut self, index: usize) -> Bail<()> {
        let name = index + 2;
        if name >= self.sig.len() || self.tok(name).kind != Tok::Word {
            return Ok(());
        }
        if self.punct(name + 1, b'(') {
            return Ok(());
        }
        if index == 0 || self.tok(index - 1).kind != Tok::Word {
            return Ok(());
        }
        let mut leftmost = index - 1;
        while leftmost > 0 && self.punct(leftmost - 1, b'\\') {
            leftmost -= 1;
            if leftmost > 0 && self.tok(leftmost - 1).kind == Tok::Word {
                leftmost -= 1;
            } else {
                break;
            }
        }
        if leftmost > 0
            && (self.punct(leftmost - 1, b'$')
                || (self.punct(leftmost - 1, b'>')
                    && leftmost > 1
                    && self.punct(leftmost - 2, b'-')))
        {
            return Ok(());
        }
        let last = index - 1;
        self.refs.push(RawRef {
            kind: RefKind::Type,
            name: self.txt(last).to_owned(),
            qualifier: None,
            byte: self.tok(last).start as usize,
            line: self.tok(last).line,
            arity: NO_ARITY,
        });
        Ok(())
    }

    fn env_subscript(&mut self, index: usize) -> Bail<()> {
        if index + 3 >= self.sig.len()
            || self.tok(index + 1).kind != Tok::Word
            || !self.adjacent(index, index + 1)
            || !matches!(self.txt(index + 1), "_ENV" | "_SERVER")
            || !self.punct(index + 2, b'[')
            || !matches!(self.tok(index + 3).kind, Tok::Str | Tok::Rune)
        {
            return Ok(());
        }
        let text = self.string_content(index + 3);
        self.envs.push(RawEnv {
            text,
            byte: self.tok(index).start as usize,
            line: self.tok(index).line,
        });
        Ok(())
    }

    /// Whether sig token `index` can end an operand, so a following `$` or `!`
    /// is a juxtaposition error. Statement keywords that legitimately precede an
    /// expression are not operand ends.
    fn operand_end(&self, index: usize) -> bool {
        match self.tok(index).kind {
            Tok::Number | Tok::Str | Tok::Rune => true,
            Tok::Word => {
                !(index == 2 && self.txt(index) == "php")
                    && !matches!(
                        self.txt(index),
                        "return"
                            | "throw"
                            | "echo"
                            | "print"
                            | "case"
                            | "global"
                            | "static"
                            | "as"
                            | "yield"
                            | "include"
                            | "include_once"
                            | "require"
                            | "require_once"
                            | "new"
                            | "clone"
                            | "instanceof"
                            | "else"
                            | "do"
                            | "if"
                            | "elseif"
                            | "while"
                            | "for"
                            | "foreach"
                            | "switch"
                            | "catch"
                            | "match"
                            | "try"
                            | "finally"
                            | "goto"
                            | "declare"
                            | "function"
                            | "fn"
                            | "namespace"
                            | "use"
                            | "const"
                            | "extends"
                            | "implements"
                    )
            }
            Tok::Punct => self.punct(index, b')') || self.punct(index, b']'),
            _ => false,
        }
    }

    /// Whether sig token `index` sits inside an unmatched `[` (backward scan).
    fn inside_brackets(&self, index: usize) -> bool {
        let mut depth = 0i32;
        let mut cursor = index;
        while cursor > 0 {
            cursor -= 1;
            if self.punct(cursor, b']') {
                depth += 1;
            } else if self.punct(cursor, b'[') {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
        }
        false
    }

    /// Whether the `[` group at `open` is a destructuring target: its match is
    /// followed by `=` (possibly through enclosing groups), or it is a
    /// `foreach` value list.
    fn destructure_target(&self, mut open: usize) -> Bail<bool> {
        loop {
            let close = self.match_at(open)?;
            let next = close + 1;
            if self.punct(next, b'=') && !self.punct(next + 1, b'>') && !self.punct(next + 1, b'=')
            {
                return Ok(true);
            }
            if self.punct(next, b',') || self.punct(next, b']') {
                let mut depth = 0i32;
                let mut cursor = open;
                let mut enclosing = None;
                while cursor > 0 {
                    cursor -= 1;
                    if self.punct(cursor, b']') {
                        depth += 1;
                    } else if self.punct(cursor, b'[') {
                        if depth == 0 {
                            enclosing = Some(cursor);
                            break;
                        }
                        depth -= 1;
                    }
                }
                match enclosing {
                    Some(found) => open = found,
                    None => return Ok(false),
                }
                continue;
            }
            if self.punct(next, b')') {
                let mut depth = 0i32;
                let mut cursor = open;
                while cursor > 0 {
                    cursor -= 1;
                    if self.punct(cursor, b')') {
                        depth += 1;
                    } else if self.punct(cursor, b'(') {
                        if depth == 0 {
                            return Ok(cursor > 0 && self.word_is(cursor - 1, "foreach"));
                        }
                        depth -= 1;
                    }
                }
                return Ok(false);
            }
            return Ok(false);
        }
    }

    /// Backward scan from a single `:` at `index`: is there a ternary `?` at
    /// this nesting level before a statement or argument boundary?
    fn colon_ternary_backward(&self, index: usize) -> bool {
        let mut depth = 0i32;
        let mut cursor = index;
        while cursor > 0 {
            cursor -= 1;
            if self.punct(cursor, b')') || self.punct(cursor, b']') || self.punct(cursor, b'}') {
                depth += 1;
            } else if self.punct(cursor, b'(')
                || self.punct(cursor, b'[')
                || self.punct(cursor, b'{')
            {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            } else if depth == 0 {
                if self.punct(cursor, b'?')
                    && cursor > 1
                    && (cursor == 0 || !self.punct(cursor - 1, b'?'))
                    && !self.punct(cursor + 1, b'?')
                {
                    return true;
                }
                if self.punct(cursor, b';') || self.punct(cursor, b',') || self.punct(cursor, b'=')
                {
                    return false;
                }
            }
        }
        false
    }

    /// Backward scan from a single `:` at `index`: does a `case` keyword head
    /// this level (switch arm colon)?
    fn colon_case_backward(&self, index: usize) -> bool {
        let mut depth = 0i32;
        let mut cursor = index;
        while cursor > 0 {
            cursor -= 1;
            if self.punct(cursor, b')') || self.punct(cursor, b']') || self.punct(cursor, b'}') {
                depth += 1;
            } else if self.punct(cursor, b'(')
                || self.punct(cursor, b'[')
                || self.punct(cursor, b'{')
            {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            } else if depth == 0 {
                if self.word_is(cursor, "case") {
                    return true;
                }
                if self.punct(cursor, b';') || self.punct(cursor, b':') {
                    return false;
                }
            }
        }
        false
    }

    /// Is the single `:` at `index` a named-argument colon (`name:` right
    /// after `(` or `,` inside a paren group)?
    fn colon_named_arg(&self, index: usize) -> bool {
        if index < 2
            || self.tok(index - 1).kind != Tok::Word
            || !(self.punct(index - 2, b'(') || self.punct(index - 2, b','))
        {
            return false;
        }
        let mut depth = 0i32;
        let mut cursor = index - 1;
        while cursor > 0 {
            cursor -= 1;
            if self.punct(cursor, b')') || self.punct(cursor, b']') || self.punct(cursor, b'}') {
                depth += 1;
            } else if self.punct(cursor, b'(') {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            } else if self.punct(cursor, b'[') || self.punct(cursor, b'{') {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            } else if depth == 0 && self.punct(cursor, b';') {
                return false;
            }
        }
        false
    }

    /// Shape checks that mirror grammar statements, run per sig token: member
    /// names after `->`/`::`, namespace separators, alternative-syntax colons
    /// and terminators, match-arm `=>`, ternary colons, empty `()` groups,
    /// leading commas, `list(...)` elements, `global`/`static`/`unset` operand
    /// shapes, operand juxtapositions, `fn` arrows, and `declare(...)`.
    fn check_colon_brace(&mut self, index: usize, in_match: bool, in_class: bool) -> Bail<()> {
        // `{` after a word needs a registered body or a control keyword.
        if self.punct(index, b'{')
            && index > 0
            && self.tok(index - 1).kind == Tok::Word
            && !self.body_frames.contains_key(&index)
            && !self.decl_braces.contains(&index)
        {
            let prev = self.txt(index - 1);
            if !matches!(prev, "else" | "try" | "finally" | "do") {
                return Err(());
            }
        }
        // `\` separates name parts (or opens a group use): a word or `{` follows.
        if self.punct(index, b'\\') {
            let next = index + 1;
            if self.at_end(next) || !(self.tok(next).kind == Tok::Word || self.punct(next, b'{')) {
                return Err(());
            }
        }
        // Member name after `->` / `?->` (checked at the `>`).
        if self.punct(index, b'>')
            && index >= 2
            && self.punct(index - 1, b'-')
            && (self.punct(index - 2, b'?') || !self.punct(index - 2, b'-'))
        {
            let next = index + 1;
            if self.at_end(next)
                || !(self.tok(next).kind == Tok::Word
                    || self.punct(next, b'$')
                    || self.punct(next, b'{'))
            {
                return Err(());
            }
        }
        // Member name after `::` (checked at the second colon).
        if self.punct(index, b':') && index > 0 && self.punct(index - 1, b':') {
            let next = index + 1;
            if self.at_end(next)
                || !(self.tok(next).kind == Tok::Word
                    || self.punct(next, b'$')
                    || self.punct(next, b'{'))
            {
                return Err(());
            }
        }
        let prev_member = index > 0
            && (self.punct(index - 1, b':')
                || (index >= 2 && self.punct(index - 1, b'>') && self.punct(index - 2, b'-')));
        if self.tok(index).kind == Tok::Word {
            let word = self.txt(index);
            if matches!(
                word,
                "endif" | "endwhile" | "endfor" | "endforeach" | "endswitch"
            ) && !prev_member
            {
                if matches!(self.alt_stack.last(), Some(end) if *end == word) {
                    self.alt_stack.pop();
                } else {
                    return Err(());
                }
            }
            if word == "global" && !prev_member && !self.punct(index + 1, b'$') {
                return Err(());
            }
            if word == "static"
                && !prev_member
                && self.tok(index + 1).kind == Tok::Word
                && !matches!(self.txt(index + 1), "function" | "fn")
                && !(index > 0
                    && ((self.tok(index - 1).kind == Tok::Punct
                        && matches!(self.txt(index - 1), ":" | "|" | "&" | "," | "("))
                        || (self.tok(index - 1).kind == Tok::Word
                            && MODIFIERS.contains(&self.txt(index - 1)))))
            {
                return Err(());
            }
            if word == "unset"
                && !prev_member
                && self.punct(index + 1, b'(')
                && !self.punct(index + 2, b'$')
                && !self.punct(index + 2, b'[')
            {
                return Err(());
            }
            if word == "fn" && !prev_member && self.punct(index + 1, b'(') {
                let mut cursor = self.match_at(index + 1)? + 1;
                if self.punct(cursor, b':') {
                    cursor += 1;
                    while !self.at_end(cursor)
                        && !(self.punct(cursor, b'=') && self.punct(cursor + 1, b'>'))
                    {
                        if self.opener(cursor) {
                            cursor = self.match_at(cursor)? + 1;
                        } else {
                            cursor += 1;
                        }
                    }
                }
                if !(self.punct(cursor, b'=') && self.punct(cursor + 1, b'>')) {
                    return Err(());
                }
            }
            if word == "list" && !prev_member && self.punct(index + 1, b'(') {
                let close = self.match_at(index + 1)?;
                let mut seg = index + 2;
                let mut cursor = seg;
                loop {
                    if cursor >= close {
                        if seg < close
                            && !(self.punct(seg, b'$')
                                || self.punct(seg, b'[')
                                || self.word_is(seg, "list"))
                        {
                            return Err(());
                        }
                        break;
                    }
                    if self.opener(cursor) {
                        cursor = self.match_at(cursor)? + 1;
                    } else if self.punct(cursor, b',') {
                        if seg < cursor
                            && !(self.punct(seg, b'$')
                                || self.punct(seg, b'[')
                                || self.word_is(seg, "list"))
                        {
                            return Err(());
                        }
                        seg = cursor + 1;
                        cursor += 1;
                    } else {
                        cursor += 1;
                    }
                }
            }
        }
        if self.word_is(index, "declare") && self.punct(index + 1, b'(') {
            let name = index + 2;
            let ok_name = !self.at_end(name)
                && self.tok(name).kind == Tok::Word
                && matches!(self.txt(name), "ticks" | "encoding" | "strict_types");
            let value = name + 1;
            let ok_value = !self.at_end(value + 1)
                && self.punct(value, b'=')
                && (matches!(self.tok(value + 1).kind, Tok::Number | Tok::Str | Tok::Rune)
                    || (self.tok(value + 1).kind == Tok::Word
                        && matches!(
                            self.txt(value + 1).to_ascii_lowercase().as_str(),
                            "true" | "false" | "null"
                        )));
            if !ok_name || !ok_value || !self.punct(value + 2, b')') {
                return Err(());
            }
        }
        if self.word_is(index, "default")
            && in_match
            && !(self.punct(index + 1, b'=') && self.punct(index + 2, b'>'))
        {
            return Err(());
        }
        // Empty `()` group in expression position.
        if self.punct(index, b'(') && self.punct(index + 1, b')') {
            let bad_prev = index == 0
                || self.txt(index - 1).starts_with("<?")
                || self.punct(index - 1, b';')
                || self.punct(index - 1, b'{')
                || (self.punct(index - 1, b'}')
                    && !matches!(self.match_at(index - 1), Ok(open) if open > 0
                        && (self.punct(open - 1, b'$')
                            || (self.punct(open - 1, b'>')
                                && open > 1
                                && self.punct(open - 2, b'-')))))
                || self.punct(index - 1, b'=')
                || self.punct(index - 1, b',')
                || self.punct(index - 1, b'(')
                || self.punct(index - 1, b'[')
                || self.punct(index - 1, b':')
                || (self.tok(index - 1).kind == Tok::Word
                    && matches!(
                        self.txt(index - 1),
                        "return"
                            | "throw"
                            | "case"
                            | "echo"
                            | "print"
                            | "include"
                            | "include_once"
                            | "require"
                            | "require_once"
                            | "if"
                            | "elseif"
                            | "while"
                            | "for"
                            | "foreach"
                            | "switch"
                            | "catch"
                            | "match"
                            | "use"
                            | "else"
                            | "do"
                    ));
            if bad_prev {
                return Err(());
            }
        }
        // Leading comma in a group: only `list(...)` elision and destructuring
        // targets allow it.
        if self.punct(index, b',')
            && index > 0
            && (self.punct(index - 1, b'(') || self.punct(index - 1, b'['))
        {
            if self.punct(index - 1, b'[') {
                if !self.destructure_target(index - 1)? {
                    return Err(());
                }
            } else {
                let open = index - 1;
                if !(open > 0 && self.word_is(open - 1, "list")) {
                    return Err(());
                }
            }
        }
        // A lone `!` after an operand (not `!=`).
        if self.punct(index, b'!')
            && index > 0
            && !self.punct(index + 1, b'=')
            && (self.operand_end(index - 1) || self.punct(index - 1, b'}'))
        {
            return Err(());
        }
        // `$var` after an operand with no operator. Declaration parens and
        // class bodies legitimately pair a type word with its variable; a
        // cast `)` legitimately precedes its operand.
        if self.punct(index, b'$') && index > 0 && !in_class && self.operand_end(index - 1) {
            let prev_is_cast = self.punct(index - 1, b')')
                && self.is_cast_close(index - 1)
                && match self.match_at(index - 1) {
                    Ok(open) => !(open > 0 && self.operand_end(open - 1)),
                    Err(()) => false,
                };
            let in_decl = self
                .param_ranges
                .iter()
                .any(|&(open, close)| index >= open && index <= close);
            if !prev_is_cast && !in_decl {
                return Err(());
            }
        }
        // `)` followed by an operand start: only control parens (statement
        // bodies), closure `use`, casts, and `instanceof` allow that.
        if self.punct(index, b')') && !self.at_end(index + 1) {
            let next = index + 1;
            let operand_start = self.punct(next, b'$')
                || (self.tok(next).kind == Tok::Word
                    && !matches!(self.txt(next), "instanceof" | "as"));
            if operand_start {
                let open = usize::try_from(self.match_of.get(index).copied().unwrap_or(-1))
                    .unwrap_or(usize::MAX);
                let open_word =
                    if open != usize::MAX && open > 0 && self.tok(open - 1).kind == Tok::Word {
                        self.txt(open - 1)
                    } else {
                        ""
                    };
                let control = matches!(
                    open_word,
                    "if" | "elseif" | "while" | "for" | "foreach" | "switch" | "catch" | "declare"
                );
                let closure_use = open_word == "function" && self.word_is(next, "use");
                let anon_class_head =
                    open_word == "class" && matches!(self.txt(next), "extends" | "implements");
                let cast = open != usize::MAX
                    && index == open + 2
                    && self.tok(open + 1).kind == Tok::Word
                    && matches!(
                        self.txt(open + 1).to_ascii_lowercase().as_str(),
                        "int"
                            | "integer"
                            | "float"
                            | "double"
                            | "real"
                            | "string"
                            | "bool"
                            | "boolean"
                            | "array"
                            | "object"
                            | "unset"
                            | "binary"
                    )
                    && !(open > 0 && self.operand_end(open - 1));
                if !control && !closure_use && !anon_class_head && !cast {
                    return Err(());
                }
            }
        }
        // A ternary `?` needs its colon before the statement ends. Nullable
        // type `?` (after `(`/`,`/`:`/modifiers) and `??`/`?->` are exempt.
        if self.punct(index, b'?')
            && index > 0
            && !self.punct(index - 1, b'?')
            && !self.punct(index + 1, b'?')
            && !(self.punct(index + 1, b'-') && self.punct(index + 2, b'>'))
            && self.operand_end(index - 1)
            && !(self.tok(index - 1).kind == Tok::Word && MODIFIERS.contains(&self.txt(index - 1)))
        {
            let mut depth = 0i32;
            let mut cursor = index + 1;
            let mut found = false;
            while cursor < self.sig.len() {
                if self.opener(cursor) {
                    depth += 1;
                } else if self.closer(cursor) {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                } else if depth == 0 && self.punct(cursor, b':') && !self.punct(cursor + 1, b':') {
                    found = true;
                    break;
                } else if depth == 0 && (self.punct(cursor, b';') || self.punct(cursor, b',')) {
                    break;
                }
                cursor += 1;
            }
            if !found {
                return Err(());
            }
        }
        // Match arms: `=>` needs a condition; a bare `=` arm is not `=>`.
        if in_match
            && self.punct(index, b'=')
            && self.punct(index + 1, b'>')
            && (index == 0 || self.punct(index - 1, b'{') || self.punct(index - 1, b','))
        {
            return Err(());
        }
        if in_match
            && self.punct(index, b'=')
            && !self.punct(index + 1, b'>')
            && !self.punct(index + 1, b'=')
            && index > 0
            && self.operand_end(index - 1)
        {
            let mut depth = 0i32;
            let mut cursor = index;
            let mut found = false;
            while cursor > 0 {
                cursor -= 1;
                if self.punct(cursor, b')') || self.punct(cursor, b']') || self.punct(cursor, b'}')
                {
                    depth += 1;
                } else if self.punct(cursor, b'(')
                    || self.punct(cursor, b'[')
                    || self.punct(cursor, b'{')
                {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                } else if depth == 0 {
                    if self.punct(cursor, b'=') && self.punct(cursor + 1, b'>') {
                        found = true;
                        break;
                    }
                    if self.punct(cursor, b',') {
                        break;
                    }
                }
            }
            if !found {
                return Err(());
            }
        }
        // Stray `=>` after a call paren: only `fn(...) =>` and bracket/match
        // contexts allow `)` before `=>`.
        if self.punct(index, b'=')
            && self.punct(index + 1, b'>')
            && index > 0
            && self.punct(index - 1, b')')
            && !in_match
        {
            let open = usize::try_from(self.match_of.get(index - 1).copied().unwrap_or(-1))
                .unwrap_or(usize::MAX);
            let open_word =
                if open != usize::MAX && open > 0 && self.tok(open - 1).kind == Tok::Word {
                    self.txt(open - 1)
                } else {
                    ""
                };
            if open_word != "fn" && !self.inside_brackets(index) {
                return Err(());
            }
        }
        // Single-colon contexts: match-arm ternaries, alternative syntax,
        // ternary, `case`, named argument, `default`, and labels.
        if self.punct(index, b':')
            && !self.punct(index + 1, b':')
            && (index == 0 || !self.punct(index - 1, b':'))
        {
            if in_match {
                // Ternary colon inside an arm: a `?` since the last `,`/`=>`.
                let mut depth = 0i32;
                let mut cursor = index;
                let mut ternary = false;
                while cursor > 0 {
                    cursor -= 1;
                    if self.punct(cursor, b')')
                        || self.punct(cursor, b']')
                        || self.punct(cursor, b'}')
                    {
                        depth += 1;
                    } else if self.punct(cursor, b'(')
                        || self.punct(cursor, b'[')
                        || self.punct(cursor, b'{')
                    {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    } else if depth == 0 {
                        if self.punct(cursor, b'?') {
                            ternary = true;
                            break;
                        }
                        if self.punct(cursor, b',')
                            || (self.punct(cursor, b'=') && self.punct(cursor + 1, b'>'))
                        {
                            break;
                        }
                    }
                }
                if !ternary {
                    return Err(());
                }
            } else {
                let mut allowed = false;
                // Return-type colon after a declaration parameter list.
                if index > 0
                    && self.punct(index - 1, b')')
                    && self
                        .param_ranges
                        .iter()
                        .any(|&(_, close)| close == index - 1)
                {
                    allowed = true;
                }
                if !allowed && index > 0 && self.punct(index - 1, b')') {
                    let open = usize::try_from(self.match_of.get(index - 1).copied().unwrap_or(-1))
                        .unwrap_or(usize::MAX);
                    let starter =
                        if open != usize::MAX && open > 0 && self.tok(open - 1).kind == Tok::Word {
                            self.txt(open - 1)
                        } else {
                            ""
                        };
                    if matches!(
                        starter,
                        "if" | "elseif" | "while" | "for" | "foreach" | "switch"
                    ) {
                        allowed = true;
                        if starter != "elseif" {
                            let end = match starter {
                                "while" => "endwhile",
                                "for" => "endfor",
                                "foreach" => "endforeach",
                                "switch" => "endswitch",
                                _ => "endif",
                            };
                            self.alt_stack.push(end);
                        }
                    }
                }
                if !allowed {
                    allowed = self.colon_ternary_backward(index)
                        || self.colon_case_backward(index)
                        || self.colon_named_arg(index);
                }
                if !allowed && index >= 2 && self.word_is(index - 2, "enum") {
                    allowed = true;
                }
                if !allowed
                    && index > 0
                    && self.tok(index - 1).kind == Tok::Word
                    && (self.txt(index - 1) == "default"
                        || index < 2
                        || self.punct(index - 2, b';')
                        || self.punct(index - 2, b'{')
                        || self.punct(index - 2, b'}')
                        || self.txt(index - 2).starts_with("<?"))
                {
                    allowed = true;
                }
                if !allowed {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn scan(&mut self) -> Bail<()> {
        let mut frames: Vec<FrameKind> = Vec::new();
        let mut stack: Vec<ScanFrame> = Vec::new();
        // Bracket-stack depths at pending `match` keywords, innermost last.
        let mut match_pending: Vec<usize> = Vec::new();
        // `${...}` braces: no missing-semicolon check at their close.
        let mut var_curly: crate::domain::hash::FastSet<usize> =
            crate::domain::hash::FastSet::default();
        let note = |stack: &mut Vec<ScanFrame>, index: usize| {
            if let Some(ScanFrame::Paren(frame)) = stack.last_mut() {
                frame.count += 1;
                if frame.toks.len() < 4 {
                    frame.toks.push(index);
                }
            }
        };
        let mut index = 0;
        while index < self.sig.len() {
            let token = self.tokens[self.sig[index]];
            if token.kind == Tok::Word {
                let word = self.txt(index).to_owned();
                // A bare word at a statement boundary must continue a valid
                // expression or be a construct keyword. Anything else (a second
                // word, `{`, `$`, `=`, `,`) is grammar error-recovery territory.
                if frames.last() != Some(&FrameKind::ClassBody)
                    && self.at_member_boundary(index)
                    && !self
                        .param_ranges
                        .iter()
                        .any(|&(open, close)| index >= open && index <= close)
                {
                    const KEYWORD_OK: &[&str] = &[
                        "class",
                        "interface",
                        "trait",
                        "enum",
                        "function",
                        "fn",
                        "const",
                        "namespace",
                        "use",
                        "declare",
                        "if",
                        "elseif",
                        "else",
                        "endif",
                        "while",
                        "endwhile",
                        "do",
                        "for",
                        "endfor",
                        "foreach",
                        "endforeach",
                        "switch",
                        "endswitch",
                        "try",
                        "catch",
                        "finally",
                        "match",
                        "return",
                        "echo",
                        "print",
                        "throw",
                        "new",
                        "include",
                        "include_once",
                        "require",
                        "require_once",
                        "case",
                        "default",
                        "goto",
                        "yield",
                        "global",
                        "unset",
                        "list",
                        "array",
                        "isset",
                        "empty",
                        "eval",
                        "exit",
                        "die",
                        "clone",
                        "instanceof",
                        "and",
                        "or",
                        "xor",
                        "as",
                    ];
                    if !MODIFIERS.contains(&word.as_str())
                        && !KEYWORD_OK.contains(&word.as_str())
                        && index + 1 < self.sig.len()
                    {
                        let next = index + 1;
                        let bad = match self.tok(next).kind {
                            Tok::Word => true,
                            Tok::Punct => matches!(
                                self.txt(next).as_bytes(),
                                b"{" | b"}" | b"$" | b"=" | b"," | b")" | b"]"
                            ),
                            _ => false,
                        };
                        if bad {
                            return Err(());
                        }
                    }
                }
                // A word that starts with a keyword at a member or statement
                // start is a merged keyword (`classShape`, `publicstatic`), not
                // a name; calls are exempt (user functions share the prefixes).
                if (self.at_member_boundary(index)
                    || (index > 0
                        && self.tok(index - 1).kind == Tok::Word
                        && MODIFIERS.contains(&self.txt(index - 1))))
                    && !self.punct(index + 1, b'(')
                {
                    const DECL_PREFIX: &[&str] = &[
                        "class",
                        "interface",
                        "trait",
                        "enum",
                        "namespace",
                        "const",
                        "use",
                        "function",
                        "fn",
                        "public",
                        "private",
                        "protected",
                        "static",
                        "abstract",
                        "readonly",
                        "var",
                        "new",
                        "match",
                        "declare",
                        "return",
                        "echo",
                        "print",
                        "throw",
                        "include",
                        "require",
                        "instanceof",
                        "clone",
                        "yield",
                        "global",
                        "goto",
                        "list",
                        "array",
                        "isset",
                        "empty",
                        "unset",
                        "eval",
                        "exit",
                        "die",
                        "case",
                        "default",
                        "try",
                        "catch",
                        "finally",
                        "switch",
                        "while",
                        "foreach",
                        "for",
                        "if",
                        "else",
                        "elseif",
                        "do",
                        "and",
                        "or",
                        "xor",
                        "as",
                    ];
                    for keyword in DECL_PREFIX {
                        if word.len() > keyword.len()
                            && word.starts_with(keyword)
                            && word.as_bytes()[keyword.len()].is_ascii_alphabetic()
                        {
                            return Err(());
                        }
                    }
                }
                let guarded = self.prev_arrow(index) || self.prev_cc(index);
                if !guarded && word == "match" {
                    match_pending.push(stack.len());
                }
                if !guarded
                    && word == "use"
                    && index > 0
                    && self.punct(index - 1, b')')
                    && self.punct(index + 1, b'(')
                    && self.validate_use_list(index + 1).is_err()
                {
                    return Err(());
                }
                if !guarded {
                    match word.as_str() {
                        "class" | "interface" | "trait" | "enum" => {
                            self.parse_class_like(index)?;
                        }
                        "function" if !(index > 0 && self.word_is(index - 1, "use")) => {
                            self.parse_function(index, &frames)?;
                        }
                        "fn" => {
                            if self.punct(index + 1, b'(') {
                                let close = self.parse_params(index + 1)?;
                                let mut cursor = close + 1;
                                let _ = self.parse_return_type(&mut cursor, true)?;
                            }
                        }
                        "const"
                            if self.at_boundary(index)
                                || (index > 0
                                    && self.tok(index - 1).kind == Tok::Word
                                    && MODIFIERS.contains(&self.txt(index - 1))) =>
                        {
                            self.parse_const(index)?;
                        }
                        "namespace" if self.at_boundary(index) => {
                            self.parse_namespace(index)?;
                        }
                        "use" if self.at_boundary(index) => {
                            if frames.last() == Some(&FrameKind::ClassBody) {
                                self.parse_trait_use(index)?;
                            } else if !frames.contains(&FrameKind::FnBody)
                                && !frames.contains(&FrameKind::ClassBody)
                            {
                                self.parse_import(index)?;
                            }
                        }
                        "catch" => {
                            self.parse_catch(index)?;
                        }
                        "new" => {
                            self.parse_new(index)?;
                        }
                        _ => {}
                    }
                }
                if frames.last() == Some(&FrameKind::ClassBody)
                    && self.at_member_boundary(index)
                    && !stack
                        .iter()
                        .any(|frame| matches!(frame, ScanFrame::Paren(_)))
                    && !matches!(word.as_str(), "function" | "const" | "use")
                {
                    self.parse_property(index)?;
                }
                if self.punct(index + 1, b'(') {
                    self.detect_call(index)?;
                }
            } else if self.punct(index, b'#')
                && frames.last() == Some(&FrameKind::ClassBody)
                && self.at_member_boundary(index)
                && !stack
                    .iter()
                    .any(|frame| matches!(frame, ScanFrame::Paren(_)))
            {
                self.parse_property(index)?;
            }
            if token.kind == Tok::Word
                && index >= 3
                && self.tok(index - 1).kind == Tok::Word
                && self.punct(index - 2, b':')
                && self.punct(index - 3, b':')
                && !matches!(self.txt(index), "as" | "insteadof")
            {
                return Err(());
            }
            if self.punct(index, b'$') {
                // A variable name is one adjacent token; `$` before anything but a
                // word, another `$`, or `${` is a grammar error.
                let next = index + 1;
                let ok = next < self.sig.len()
                    && ((self.tok(next).kind == Tok::Word && self.adjacent(index, next))
                        || self.punct(next, b'$')
                        || self.punct(next, b'{'));
                if !ok {
                    return Err(());
                }
                self.env_subscript(index)?;
            }
            if self.punct(index, b':')
                && self.punct(index + 1, b':')
                && self.adjacent(index, index + 1)
            {
                self.cc_access(index)?;
            }
            // Operand followed directly by another operand (`$x fn()`, `Foo "s"`):
            // the grammar has no such juxtaposition outside declarations.
            if index > 3 {
                let prev = index - 1;
                const OPERAND_PREV: &[&str] = &[
                    "return",
                    "echo",
                    "print",
                    "throw",
                    "new",
                    "include",
                    "include_once",
                    "require",
                    "require_once",
                    "case",
                    "yield",
                    "from",
                    "instanceof",
                    "clone",
                    "global",
                    "goto",
                    "use",
                    "const",
                    "namespace",
                    "class",
                    "interface",
                    "trait",
                    "enum",
                    "function",
                    "fn",
                    "extends",
                    "implements",
                    "as",
                    "else",
                ];
                let prev_is_end = matches!(self.tok(prev).kind, Tok::Str | Tok::Rune | Tok::Number)
                    || self.punct(prev, b')')
                    || self.punct(prev, b']')
                    || (self.tok(prev).kind == Tok::Word
                        && !OPERAND_PREV.contains(&self.txt(prev))
                        && !MODIFIERS.contains(&self.txt(prev)));
                let cur_is_start = self.tok(index).kind == Tok::Word
                    || self.punct(index, b'$')
                    || matches!(self.tok(index).kind, Tok::Str | Tok::Rune | Tok::Number);
                // `$var \Name` is two operands; `Word\Name` is one qualified name.
                let backslash_start = self.punct(index, b'\\')
                    && prev > 0
                    && self.punct(prev - 1, b'$')
                    && self.adjacent(prev - 1, prev);
                if prev_is_end && (cur_is_start || backslash_start) {
                    let attr_before = self.punct(prev, b']')
                        && self
                            .match_at(prev)
                            .is_ok_and(|open| open > 0 && self.punct(open - 1, b'#'));
                    let cast_before = self.punct(prev, b')') && self.is_cast_close(prev);
                    let type_var = self.tok(prev).kind == Tok::Word
                        && self.punct(index, b'$')
                        && frames.last() == Some(&FrameKind::ClassBody);
                    let skip = cast_before
                        || type_var
                        || attr_before
                        || matches!(
                            self.txt(index),
                            "as" | "insteadof" | "extends" | "implements" | "instanceof"
                        )
                        || (self.punct(prev, b')') && self.word_is(index, "use"))
                        || self
                            .param_ranges
                            .iter()
                            .any(|&(open, close)| index >= open && index <= close);
                    if !skip {
                        return Err(());
                    }
                }
            }
            // `word =` at an argument start is a named argument written with `=`
            // (only `:` is legal); `declare(...)` is the one exception.
            if self.punct(index, b'=')
                && matches!(stack.last(), Some(ScanFrame::Paren(_)))
                && index >= 2
                && self.tok(index - 1).kind == Tok::Word
                && (self.punct(index - 2, b'(') || self.punct(index - 2, b','))
                && !self
                    .param_ranges
                    .iter()
                    .any(|&(open, close)| index >= open && index <= close)
            {
                let paren_open = match stack.last() {
                    Some(ScanFrame::Paren(frame)) => Some(frame.open),
                    _ => None,
                };
                let in_declare =
                    paren_open.is_some_and(|open| open > 0 && self.word_is(open - 1, "declare"));
                if !in_declare {
                    return Err(());
                }
            }
            // `?-` without `>`: a nullsafe typo unless a ternary colon follows
            // in this statement.
            if self.punct(index, b'?')
                && self.punct(index + 1, b'-')
                && !self.punct(index + 2, b'>')
            {
                let mut cursor = index + 1;
                let mut found = false;
                while cursor < self.sig.len() {
                    if self.opener(cursor) {
                        match self.match_at(cursor) {
                            Ok(close) => cursor = close + 1,
                            Err(()) => break,
                        }
                        continue;
                    }
                    if self.punct(cursor, b':')
                        && !self.punct(cursor + 1, b':')
                        && !self.prev_cc(cursor)
                    {
                        found = true;
                        break;
                    }
                    if self.punct(cursor, b';')
                        || self.punct(cursor, b'{')
                        || self.punct(cursor, b'}')
                    {
                        break;
                    }
                    cursor += 1;
                }
                if !found {
                    return Err(());
                }
            }
            // An operator with no right operand (`$x = ;`, `1 +}`).
            if self.tok(index).kind == Tok::Punct {
                let byte = self.txt(index).as_bytes()[0];
                if matches!(
                    byte,
                    b'+' | b'-'
                        | b'*'
                        | b'/'
                        | b'%'
                        | b'.'
                        | b'='
                        | b'<'
                        | b'>'
                        | b'&'
                        | b'|'
                        | b'^'
                        | b'?'
                        | b'!'
                        | b'~'
                ) {
                    let next = index + 1;
                    let missing = if next >= self.sig.len() {
                        !(matches!(byte, b'+' | b'-') && index > 0 && self.punct(index - 1, byte))
                    } else {
                        matches!(self.tok(next).kind, Tok::Punct)
                            && matches!(
                                self.txt(next).as_bytes(),
                                b";" | b"," | b")" | b"]" | b"}" | b"{"
                            )
                            && !(matches!(byte, b'+' | b'-')
                                && index > 0
                                && self.punct(index - 1, byte))
                            && !(byte == b'>' && index > 0 && self.punct(index - 1, b'-'))
                    };
                    if missing {
                        return Err(());
                    }
                }
            }
            // `word : word {` is a return or backed-enum type; after a label it is
            // a bare word before a block, which the grammar rejects.
            if self.punct(index, b':')
                && !self.prev_cc(index)
                && index > 0
                && self.tok(index - 1).kind == Tok::Word
                && index + 2 < self.sig.len()
                && self.tok(index + 1).kind == Tok::Word
                && self.punct(index + 2, b'{')
            {
                let mut chain = index - 1;
                while chain > 0 && self.punct(chain - 1, b'\\') {
                    chain -= 1;
                    if chain > 0 && self.tok(chain - 1).kind == Tok::Word {
                        chain -= 1;
                    } else {
                        break;
                    }
                }
                let allowed = self.punct(index - 1, b')')
                    || (chain > 0
                        && self.tok(chain - 1).kind == Tok::Word
                        && self.word_is(chain - 1, "enum"));
                if !allowed {
                    return Err(());
                }
            }
            // A single `:` between two words in expression context is a ternary
            // colon; without its `?` the grammar error-recovered.
            if self.punct(index, b':')
                && !self.punct(index + 1, b':')
                && !self.prev_cc(index)
                && index > 0
                && self.tok(index - 1).kind == Tok::Word
                && index + 1 < self.sig.len()
                && self.tok(index + 1).kind == Tok::Word
            {
                let expr_prev = index >= 2
                    && (matches!(self.tok(index - 2).kind, Tok::Punct)
                        && matches!(
                            self.txt(index - 2).as_bytes(),
                            b"=" | b"("
                                | b","
                                | b"+"
                                | b"-"
                                | b"*"
                                | b"/"
                                | b"%"
                                | b"."
                                | b"<"
                                | b">"
                                | b"&"
                                | b"|"
                                | b"!"
                                | b"?"
                                | b"~"
                        )
                        || (self.tok(index - 2).kind == Tok::Word
                            && matches!(
                                self.txt(index - 2),
                                "return" | "echo" | "print" | "throw" | "yield"
                            )));
                if expr_prev && !self.ternary_match(index) && !self.colon_named_arg(index) {
                    return Err(());
                }
            }
            // Frame bookkeeping.
            if self.punct(index, b'(') {
                let is_args = self.paren_is_args(index);
                note(&mut stack, index);
                stack.push(ScanFrame::Paren(ParenFrame {
                    is_args,
                    toks: Vec::new(),
                    count: 0,
                    open: index,
                }));
            } else if self.punct(index, b'[') {
                note(&mut stack, index);
                const OPERAND_PREV: &[&str] = &[
                    "return",
                    "echo",
                    "print",
                    "throw",
                    "new",
                    "include",
                    "include_once",
                    "require",
                    "require_once",
                    "case",
                    "yield",
                    "from",
                    "instanceof",
                    "clone",
                    "global",
                    "goto",
                    "use",
                    "const",
                    "namespace",
                    "class",
                    "interface",
                    "trait",
                    "enum",
                    "function",
                    "fn",
                    "extends",
                    "implements",
                    "as",
                    "else",
                ];
                let subscript = index > 0
                    && (self.punct(index - 1, b')')
                        || self.punct(index - 1, b']')
                        || (matches!(
                            self.tok(index - 1).kind,
                            Tok::Word | Tok::Str | Tok::Rune | Tok::Number
                        ) && !(self.tok(index - 1).kind == Tok::Word
                            && (OPERAND_PREV.contains(&self.txt(index - 1))
                                || MODIFIERS.contains(&self.txt(index - 1))))));
                stack.push(ScanFrame::Bracket { subscript });
            } else if self.punct(index, b')') {
                match stack.pop() {
                    Some(ScanFrame::Paren(frame)) => self.finish_arg(&frame),
                    _ => return Err(()),
                }
                note(&mut stack, index);
            } else if self.punct(index, b']') {
                match stack.pop() {
                    Some(ScanFrame::Bracket { .. }) => {}
                    _ => return Err(()),
                }
                note(&mut stack, index);
            } else if self.punct(index, b'{') {
                if index > 0 && self.punct(index - 1, b')') {
                    // A block after `)` is a header paren group, never a call.
                    let open = self.match_at(index - 1)?;
                    let allowed = if open == 0 {
                        false
                    } else {
                        let before = open - 1;
                        if self.word_is(before, "use") {
                            before > 1
                                && self.punct(before - 1, b')')
                                && matches!(self.match_at(before - 1), Ok(params_open) if params_open > 0
                                    && (self.word_is(params_open - 1, "function")
                                        || (params_open > 1
                                            && self.punct(params_open - 1, b'&')
                                            && self.word_is(params_open - 2, "function"))))
                        } else if self.tok(before).kind == Tok::Word {
                            matches!(
                                self.txt(before),
                                "if" | "elseif"
                                    | "while"
                                    | "for"
                                    | "foreach"
                                    | "switch"
                                    | "catch"
                                    | "match"
                                    | "function"
                                    | "fn"
                                    | "class"
                            ) || (before > 0 && self.word_is(before - 1, "function"))
                                || (before > 1
                                    && self.punct(before - 1, b'&')
                                    && self.word_is(before - 2, "function"))
                        } else {
                            false
                        }
                    };
                    if !allowed {
                        return Err(());
                    }
                }
                if index > 0
                    && (self.punct(index - 1, b'$')
                        || self.punct(index - 1, b'\\')
                        || (self.punct(index - 1, b'>')
                            && index > 1
                            && self.punct(index - 2, b'-')))
                {
                    var_curly.insert(index);
                }
                note(&mut stack, index);
                let kind = if let Some(kind) = self.body_frames.get(&index).copied() {
                    kind
                } else if match_pending.last() == Some(&stack.len()) {
                    match_pending.pop();
                    FrameKind::MatchBody
                } else {
                    FrameKind::Block
                };
                frames.push(kind);
            } else if self.punct(index, b'}') {
                let Some(kind) = frames.pop() else {
                    return Err(());
                };
                if kind != FrameKind::MatchBody && index > 0 {
                    let open = self.match_at(index)?;
                    if !var_curly.contains(&open) {
                        let prev = index - 1;
                        if matches!(
                            self.tok(prev).kind,
                            Tok::Word | Tok::Str | Tok::Rune | Tok::Number
                        ) || self.punct(prev, b')')
                            || self.punct(prev, b']')
                        {
                            return Err(());
                        }
                    }
                }
                if kind == FrameKind::FnBody && !self.decl_braces.contains(&self.match_at(index)?) {
                    let next = index + 1;
                    if next >= self.sig.len() {
                        return Err(());
                    }
                    if next < self.sig.len()
                        && (self.punct(next, b'$')
                            || matches!(self.tok(next).kind, Tok::Str | Tok::Rune | Tok::Number)
                            || (self.tok(next).kind == Tok::Word && self.txt(next) != "instanceof"))
                    {
                        return Err(());
                    }
                }
                if kind == FrameKind::MatchBody {
                    let next = index + 1;
                    if next >= self.sig.len() {
                        return Err(());
                    }
                    let enclosing_match = frames.last() == Some(&FrameKind::MatchBody);
                    if (self.punct(next, b'}') && !enclosing_match)
                        || self.punct(next, b'$')
                        || matches!(self.tok(next).kind, Tok::Str | Tok::Rune | Tok::Number)
                        || (self.tok(next).kind == Tok::Word && self.txt(next) != "instanceof")
                    {
                        return Err(());
                    }
                }
                note(&mut stack, index);
            } else if self.punct(index, b',') {
                if matches!(stack.last(), Some(ScanFrame::Bracket { subscript: true })) {
                    return Err(());
                }
                let mut done: Option<ParenFrame> = None;
                if let Some(ScanFrame::Paren(frame)) = stack.last_mut() {
                    done = Some(ParenFrame {
                        is_args: frame.is_args,
                        toks: std::mem::take(&mut frame.toks),
                        count: frame.count,
                        open: frame.open,
                    });
                    if let Some(ScanFrame::Paren(frame)) = stack.last_mut() {
                        frame.count = 0;
                    }
                }
                if let Some(frame) = done {
                    self.finish_arg(&frame);
                }
            } else {
                note(&mut stack, index);
            }
            let in_match = frames.last() == Some(&FrameKind::MatchBody);
            let in_class = frames.last() == Some(&FrameKind::ClassBody);
            self.check_colon_brace(index, in_match, in_class)?;
            index += 1;
        }
        if !frames.is_empty() || !stack.is_empty() || !self.alt_stack.is_empty() {
            return Err(());
        }
        Ok(())
    }

    /// File doc: only comments before the `<?php` tag count (the engine stops at the
    /// first non-comment root child, which is normally the php tag itself).
    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in &self.tokens {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let text = self
                .src
                .get(token.start as usize..token.end as usize)
                .unwrap_or_default();
            if text.starts_with("#!") {
                continue;
            }
            lines.push(super::strip_comment(
                text.trim_start_matches("//!").trim_start_matches("/*!"),
            ));
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    /// Folds the skim's raw candidates into `Parsed` facts with the engine's assembly
    /// rules: sorted definitions with parents, folded and filtered references
    /// (definition names and builtins drop out), value-reference dedup per scope,
    /// declaration and return bindings, fields and environment reads.
    fn assemble(mut self, path: &str, hooks: &Hooks) -> Parsed {
        let doc = self.file_doc();
        let src = self.src;
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let defs = std::mem::take(&mut self.defs);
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
            package: None,
        };
        let mut line_starts: Vec<usize> = vec![0];
        for (index, &byte) in src.as_bytes().iter().enumerate() {
            if byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        let line_at =
            |position: usize| line_starts.partition_point(|&start| start <= position) as u32;
        let mut def_name_starts: Vec<usize> = defs.iter().map(|def| def.name_start).collect();
        def_name_starts.sort_unstable();
        def_name_starts.dedup();
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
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
            let owner: String = parent
                .filter(|&p| kind == SymKind::Method && kinds[p].is_type())
                .map_or_else(String::new, |p| symbols[p].name.to_string());
            let node_text = src.get(def.start..def.end).unwrap_or_default();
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
                let text = engine::tidy_brackets(&facts::normalize_space(raw));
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
            let signature = facts::clip(
                &engine::compact_parameters(signature_input, &def.name, 160),
                160,
            );
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: line_at(def.start),
                end_line: line_at(
                    if def.end > def.start && src.as_bytes().get(def.end - 1) == Some(&b'\n') {
                        def.end
                    } else {
                        def.end.saturating_sub(1).max(def.start)
                    },
                ),
                signature: signature.into(),
                doc: def.doc.into(),
                terms: String::new().into(),
                exported,
                flags,
            });
            kinds.push(kind);
        }
        fn priority(kind: RefKind) -> u8 {
            match kind {
                RefKind::Inherit | RefKind::Implement => 3,
                RefKind::Call => 2,
                RefKind::Value => 0,
                _ => 1,
            }
        }
        let mut refs = std::mem::take(&mut self.refs);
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
        let local_functions: crate::domain::hash::FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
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
            rows.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name.into(),
                    qualifier: raw.qualifier.map(crate::domain::name::Name::from),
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
        self.imports.sort_by(|a, b| {
            (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
                b.line,
                &b.spec,
                &b.names,
                &b.alias,
                b.reexport,
                b.type_only,
            ))
        });
        let mut facts_bindings: Vec<Binding> =
            Vec::with_capacity(self.bindings.len() + self.returns.len());
        for (position, type_name) in &self.returns {
            if let Some(scope) = scope_of(*position)
                && let Ok(scope_u32) = u32::try_from(scope)
            {
                facts_bindings.push(Binding {
                    scope: Some(scope_u32),
                    name: String::new().into(),
                    type_name: type_name.clone().into(),
                    line: symbols[scope].line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: true,
                });
            }
        }
        for binding in &self.bindings {
            if binding.type_name.is_empty() {
                continue;
            }
            facts_bindings.push(Binding {
                scope: scope_of(binding.position).and_then(|s| u32::try_from(s).ok()),
                name: binding.name.clone().into(),
                type_name: binding.type_name.clone().into(),
                line: binding.line,
                visibility: None,
                value_byte: u32::try_from(binding.position).unwrap_or(NO_BYTE),
                declared: true,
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
        self.fields.sort_by_key(|field| field.position);
        for field in &self.fields {
            let Some(mut owner) = scope_of(field.position) else {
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
                    group.names.push(FieldName::Text(field.name.clone()));
                    group.types.push(field.type_name.clone());
                }
                None => grouped.push(Fields {
                    owner: owner_u32,
                    names: vec![FieldName::Text(field.name.clone())],
                    types: vec![field.type_name.clone()],
                }),
            }
        }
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
        Parsed {
            facts: Facts {
                doc,
                package: self.package,
                symbols,
                imports: std::mem::take(&mut self.imports),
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

#[cfg(all(test, feature = "lang-php"))]
#[allow(clippy::expect_used)]
mod tests {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::Coverage;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a PHP file: grammar
    /// pack plus the SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Php, path, Some(source))
                .expect("PHP pack");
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
            crate::extract::lang::lookup_for_source(FileType::Php, path, Some(source))
                .expect("PHP pack");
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
            "x.php",
            "<?php\nnamespace App\\Store;\nclass Repo extends Base implements Worker {\n  public function find(int $id): ?Row { return $this->db->row($id); }\n}\n",
        ),
        (
            "x.php",
            "<?php\ninterface Worker { public function run(): void; }\n",
        ),
        (
            "x.php",
            "<?php\ntrait Logs { public function log($m) { echo $m; } }\nclass Job { use Logs; }\n",
        ),
        (
            "x.php",
            "<?php\nenum Suit: string { case Hearts = 'H'; case Spades = 'S'; }\n",
        ),
        (
            "x.php",
            "<?php\n/** Level. */\nenum Level: string\n{\n    // low one\n    case Low = 'low';\n    /** High one. */\n    #[Label('x')]\n    case High = self::BASE . 'x';\n    const BASE = 'a';\n}\n",
        ),
        (
            "x.php",
            "<?php\nfunction helper($x) { return $x * 2; }\n$r = helper(41);\n",
        ),
        (
            "x.php",
            "<?php\nconst LIMIT = 10, NAME_MAX = 5;\nclass C { const KIND = 'x'; private int $count = 0; protected static $cache; }\n",
        ),
        (
            "x.php",
            "<?php\nclass Point { public function __construct(private float $x, protected ?Repo $repo) {} }\n",
        ),
        (
            "x.php",
            "<?php\n$a = new \\App\\Thing();\n$b = Thing::create();\n$c = $a->render($b);\n$d = $a?->maybe();\n",
        ),
        (
            "x.php",
            "<?php\nuse App\\Store\\{Repo, Row as R};\nuse function App\\helpers\\format;\nuse const App\\LIMIT;\n",
        ),
        (
            "x.php",
            "<?php\n$x = getenv('APP_ENV');\n$y = $_ENV['DEBUG'];\n$z = $_SERVER['REQUEST_METHOD'];\n$d = (bool) env('APP_DEBUG', false);\n$e = env('lower.name');\n$f = $app->env('NOT_THIS');\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m(): string { return Foo::BAR; } }\n",
        ),
        (
            "x.php",
            "<?php\n#[Test]\nclass T extends TestCase { private function helper2() {} public function testThing() { $this->assertTrue(true); } }\n",
        ),
        (
            "xTest.php",
            "<?php\nclass T { public function testThing() {} private function testSecret() {} }\n",
        ),
        (
            "x.php",
            "<?php\n$f = function ($q) use ($y) { return $q; };\n$g = fn($q) => $q * 2;\n",
        ),
        (
            "x.php",
            "<?php\nabstract class Shape { abstract public function area(): float; final public static function kind(): string { return 's'; } }\n",
        ),
        (
            "x.php",
            "<?php\n$x = [1, 2];\n$y = $x[0];\nfoo(bar($x), BAZ);\n",
        ),
        (
            "x.php",
            "<?php\nnamespace A;\nfunction outer() { function inner() { return 1; } return inner(); }\n",
        ),
        (
            "x.php",
            "<?php\nclass C extends \\Vendor\\Pkg\\Base implements A, B\\C { }\n",
        ),
        (
            "x.php",
            "<?php\nif ($x) { process($x); } elseif ($y) { other(1); }\nforeach ($items as $k => $v) { handle($v); }\n",
        ),
        (
            "x.php",
            "<?php\ntry { risky(); } catch (RuntimeException $e) { report($e); } finally { cleanup(); }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public static $prop; public function &ref_method() { return $this->prop; } }\n",
        ),
        (
            "x.php",
            "<?php\n$a = \\A\\B::create();\n$b = A\\B::create();\n$c = self::create();\n$d = static::create();\n$e = parent::create();\n",
        ),
        (
            "x.php",
            "<?php\n$x = Foo::class;\n$y = Foo::CONSTANT;\n$z = Foo::$prop;\n",
        ),
        (
            "x.php",
            "<?php\nfunction f(A|B|null $x, ?Foo $y, C&D $z, iterable $w, array $v) { return $x; }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { private Foo|Bar $p; public static ?int $n; protected array $items = []; }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function __construct(Foo $a, private Bar $b, #[Sensitive] string $secret) {} }\n",
        ),
        (
            "x.php",
            "<?php\n/** Repository docs.\n * Second line.\n */\nclass Repo { /** Find one. */ public function find() {} }\n",
        ),
        (
            "x.php",
            "<?php\n$x = new class extends Base { public function m() { return 1; } };\n$y = new class($a) extends Base { };\n",
        ),
        ("x.php", "<?php\n$a = \"value $x end\";\nbar(\"$y\");\n"),
        ("x.php", "<?php\n$f = fn(Foo $x): Bar => $x->m();\n"),
        (
            "x.php",
            "<?php\necho foo();\nprint bar();\ninclude 'x.php';\nrequire_once $p;\n",
        ),
        (
            "x.php",
            "<?php\n$a = new Thing();\n$b = $a;\n$c = make();\n$d = $x->y;\n$e = Thing::make();\n",
        ),
        (
            "x.php",
            "<?php\ntry { risky(); } catch (A|B $e) { report($e); }\n",
        ),
        (
            "x.php",
            "<?php\n$a = isset($x);\n$b = empty($y);\nlist($p, $q) = $arr;\n$c = array(1, 2);\n",
        ),
        (
            "x.php",
            "<?php\n$r = match($x) { 1 => foo(), default => bar() };\n",
        ),
        (
            "x.php",
            "<?php\nnamespace A { class C {} }\nnamespace B { class D {} }\n",
        ),
        (
            "x.php",
            "<?php\ndeclare(strict_types=1);\nclass C { use T { T::m as alias; } }\n",
        ),
        ("x.php", "<?php\ninterface I extends A, B\\C {}\n"),
        (
            "x.php",
            "<?php\nenum E implements HasLabel { case X; public function label(): string { return 'x'; } }\n",
        ),
        (
            "x.php",
            "<?php\n$x = $arr['k'];\n$y = $obj->prop;\n$z = $obj->prop->method();\n$w = strlen('abc');\n",
        ),
        (
            "x.php",
            "<?php\n$a = \\A\\B::CONSTX;\n$b = new \\A\\B();\n$c = new A\\B\\Thing;\n$d = A\\B::OTHER;\n",
        ),
        (
            "x.php",
            "<?php\nclass C { private Foo $p; public Bar $q = new Bar(); }\n",
        ),
        (
            "x.php",
            "<?php\nfunction f(): Foo {}\nfunction g(): array {}\nfunction h(): void {}\nfunction i(): ?Foo2 {}\nfunction j(): Foo|Bar {}\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m(): string {} public function n(): Repo {} }\n",
        ),
        (
            "x.php",
            "<?php\n/** Line1.\n *\n * Para2 here.\n */\nclass C { /** {@inheritdoc} */ public function m() {} }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { use T, U { T::x as y; } }\nclass D { use V { } }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m() { try { x(); } catch (Foo $e) { y($e); } catch (A|B $f) { z($f); } } }\n",
        ),
        (
            "x.php",
            "<?php\n$x = new $cls();\n$y = $cls::create();\n$z = $obj::create();\n",
        ),
        (
            "x.php",
            "<?php\n$f = function(Foo $x) use ($y, $z) { return $x->m($y); };\n$g = fn(Bar $b) => $b->n();\n",
        ),
        (
            "x.php",
            "<?php\nfunction f() { global $g; static $s = 1; $h = HEREDOCless; }\n",
        ),
        (
            "x.php",
            "<?php\n$x = Foo::class;\n$y = \\Foo\\Bar::class;\n",
        ),
        ("x.php", "<?php\ntry { a(); } catch (Foo $e) { b($e); }\n"),
        (
            "x.php",
            "<?php\ntry { a(); } catch (Foo $e) { b($e); } finally { c(); }\n",
        ),
        (
            "x.php",
            "<?php\ntry { a(); } catch (RuntimeException $e) { b($e); }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m() { try { a(); } catch (Foo $e) { b($e); } finally { c(); } } }\n",
        ),
        ("x.php", "<?php\nclass C { use T, U { U::x as y; } }\n"),
        (
            "x.php",
            "<?php\nfunction f($x) { return $x; }\nfunction g($x) { throw new E($x); }\n",
        ),
        (
            "x.php",
            "<?php\nfoo([$x]);\nfoo($x->y);\nfoo(bar($x));\nfoo(($x));\nnew Thing($x);\nFoo::m($x);\n$obj->m($y);\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m(): A|B {} public function n(): ?Foo {} public function o(): Foo|null {} }\n",
        ),
        (
            "x.php",
            "<?php\n$x = match(true) { default => $y };\n$z = fn() => $w;\n",
        ),
        ("x.php", "<?php\n/** File doc here. */\nclass C {}\n"),
        (
            "x.php",
            "<?php\nclass C { private Foo $a, $b; public ?int $n; var $v; protected static Bar $s1, $s2 = 1; }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public const KIND = 'x', OTHER = 2; const SINGLE = 1; }\n",
        ),
        (
            "x.php",
            "<?php\nclass C {\n  #[Route('/x')]\n  public function m() {}\n}\n",
        ),
        ("x.php", "<?php\n$a\n  ->m();\n$b = $c\n  ->n();\n"),
        (
            "x.php",
            "<?php\nfunction f($x) { new Thing($x); $y = new Thing($x); }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { use T, U { T::a as x; U::b as y; } }\n",
        ),
        ("x.php", "<?php\n$x = array($y);\nunset($z);\neval($w);\n"),
        (
            "x.php",
            "<?php\nclass C { public function __construct(private $untyped, Foo $typed, #[\\Sensitive] Bar $b) {} }\n",
        ),
        (
            "x.php",
            "<?php\nabstract\nclass C { abstract\npublic function m(\n int $a\n ); }\n",
        ),
        (
            "x.php",
            "<?php\n$x = Foo::BAR->m();\n$y = $a[0]->n();\n$z = foo()->o();\n$w = (new Foo())->p();\n",
        ),
        (
            "x.php",
            "<?php\n$f = function(Foo $x = null, $y = 'd') use ($z) { return $x; };\n",
        ),
        (
            "x.php",
            "<?php\nnamespace A\\B;\nnamespace C;\nclass D {}\n",
        ),
        ("x.php", "<?php\n$x = new \\A\\B\\C;\n$y = new Foo;\n"),
        (
            "x.php",
            "<?php\nclass C { public function m(): A|B {} }\n$x = new class extends Base implements I { };\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m() { return match($this) { self::A => Foo::class, default => 'x' }; } }\n",
        ),
        (
            "x.php",
            "<?php\n$a = $b ?? $c;\n$d = $e ?: $f;\n$g = -$h;\n$i = !$j;\n$k = (int)$l;\n",
        ),
        (
            "x.php",
            "<?php\nif ($x): foo(); endif;\nwhile ($y): bar(); endwhile;\n",
        ),
        (
            "x.php",
            "<?php\n$x = $b ?? new Thing($x);\nfoo(name: $v, &$r, ...$rest);\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m() { $s = \"SELECT * FROM t WHERE id = 1\"; } }\n",
        ),
        (
            "x.php",
            "<?php\n$t = Thread::factory()->for($user, 'authorRelation')->count(5)->create();\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m($request) { return (array) $request->validated(); } public function n() { return (string) $this->get('x'); } }\n",
        ),
        (
            "x.php",
            "<?php\nclass C { public function m() { return (new Email($this->a))->to($this); } }\n",
        ),
        (
            "x.php",
            "<?php\n$x = Auth::user()?->notifications()->unread()->exists();\n",
        ),
        (
            "x.php",
            "<?php\nforeach ($q->get() as $row) { use_row($row); }\nif (!( $node instanceof Embed)) { continue; }\n",
        ),
    ];

    const BAIL_FIXTURES: &[&str] = &[
        "<?php\n$a = <<<EOT\nhello $x\nEOT;\n",
        "<?php class C {}\n?>\nplain html\n",
        "<?php\n$x = `ls $dir`;\n",
        "not php at all {{{\n",
        "",
        "<?php\nclass {\n",
        "<?php\n$x = 'open\n",
        "<?php\n$x = \"id [{$r->id()}] end\";\n",
        "<?php\n$x = \"${expr}\";\n",
    ];

    #[test]
    fn differential_oracle_fixtures() {
        let mut diffs = Vec::new();
        let mut bails = Vec::new();
        for (index, (path, source)) in MATCH_FIXTURES.iter().enumerate() {
            match check(path, source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => bails.push(index),
                Err(diff) => diffs.push(format!("fixture {index} ({path}): {diff}")),
            }
        }
        for (index, source) in BAIL_FIXTURES.iter().enumerate() {
            match check("x.php", source.as_bytes()) {
                Ok(false) => {}
                Ok(true) => diffs.push(format!("bail fixture {index} matched, must bail")),
                Err(diff) => diffs.push(format!("bail fixture {index}: {diff}")),
            }
        }
        eprintln!(
            "php fixtures: {} match, bails at {bails:?}",
            MATCH_FIXTURES.len()
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
        assert!(bails.is_empty(), "match fixtures must not bail: {bails:?}");
    }

    fn corpus_php_files() -> Vec<PathBuf> {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let clone_root = manifest.join("research/corpora/laravel");
        let root = if clone_root.is_dir() {
            Some(clone_root)
        } else {
            let snapshots = manifest.join(".cache/corpus-snapshots");
            std::fs::read_dir(&snapshots).ok().and_then(|entries| {
                let mut found = None;
                for entry in entries.flatten() {
                    let candidate = entry.path().join("source/source");
                    if candidate.join("artisan").is_file() {
                        found = Some(candidate);
                        break;
                    }
                }
                found
            })
        };
        let Some(root) = root else {
            return Vec::new();
        };
        fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if !matches!(
                        path.file_name().and_then(|n| n.to_str()),
                        Some("vendor" | "node_modules" | ".git")
                    ) {
                        walk(&path, out);
                    }
                } else if path.extension().is_some_and(|ext| ext == "php") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&root, &mut files);
        files.sort();
        files
    }

    /// Gate sample: the first 48 corpus PHP files by path. Skips silently when absent.
    #[test]
    fn differential_oracle_corpus_sample() {
        let files = corpus_php_files();
        let mut diffs = Vec::new();
        for path in files.iter().take(48) {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            if let Err(diff) = check(&name, &source) {
                diffs.push(format!("{name}: {diff}"));
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    /// Full-corpus oracle with bail-share report (ignored; run with `--ignored`).
    #[test]
    #[ignore = "full-corpus differential; run with --ignored"]
    fn differential_oracle_corpus_full() {
        let files = corpus_php_files();
        assert!(!files.is_empty(), "laravel corpus absent");
        let mut diffs = Vec::new();
        let mut bailed = 0usize;
        let mut matched = 0usize;
        let mut bail_log: Vec<String> = Vec::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check(&name, &source) {
                Ok(true) => matched += 1,
                Ok(false) => {
                    bailed += 1;
                    let engine = engine_parsed(&name, &source);
                    if engine.facts.coverage == Coverage::Complete && bail_log.len() < 25 {
                        bail_log.push(format!("{} ({} bytes)", name, source.len()));
                    }
                }
                Err(diff) => diffs.push(format!("{name}: {diff}")),
            }
        }
        let total = files.len().max(1);
        eprintln!(
            "php differential: {} files, {} identical, {} bail ({:.1}%), {} diffs\nbail sample (engine Complete):\n{}",
            files.len(),
            matched,
            bailed,
            bailed as f64 * 100.0 / total as f64,
            diffs.len(),
            bail_log.join("\n")
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn differential_oracle_mutations() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'", check)
    }
}
