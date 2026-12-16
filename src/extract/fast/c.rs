//! C fast extractor (TASK 243): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/c.scm` plus engine assembly and the C pack
//! hooks), or bails so the engine runs unchanged. Coverage: file-scope and local
//! declarations (including multi-declarator forms), function definitions and prototypes
//! with named parameters, struct/union/enum specifiers with fields and enumerators,
//! typedefs, macros, `#include` imports, doc comments, and the value/call/type/reference
//! slots of `c.scm` walked token-wise through bodies and expressions. Anything the skim
//! cannot mirror with certainty bails to the engine; the differential oracle in the tests
//! below proves identity over fixtures and the lua corpus, never by dispatching a partial
//! skim.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts;
use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE,
    Ref, RefKind, SymKind, Symbol,
};
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};

/// The skim refuses files whose engine match count could approach the cursor limit.
const MAX_MATCHES: usize = 3072;

/// One definition candidate, mirroring the engine's assembled `RawDef` fields the skim needs.
struct RawDef {
    name: String,
    kind: SymKind,
    start: usize,
    end: usize,
    name_start: usize,
    body_brace: Option<usize>,
    doc: String,
}

/// One declaration binding candidate: `@binding` patterns bind the declarator name with
/// the declared type at the declaration's start position.
struct RawDeclBinding {
    position: usize,
    name: String,
    type_name: String,
    line: u32,
}

/// One `@field` capture candidate: the owning field declaration's start, name, declared type.
struct RawField {
    position: usize,
    name: String,
    type_name: String,
}

/// One `@env` capture candidate: the string literal text, the call's byte and line.
struct RawEnv {
    text: String,
    byte: usize,
    line: u32,
}

/// How an initializer walk ended: at the declaration's `;`, at a declarator-separating
/// `,`, or at the caller's limit (a for-header segment).
#[derive(Clone, Copy, PartialEq, Eq)]
enum InitEnd {
    Semi,
    Comma,
    Limit,
}

/// `Skim::declarator`'s return: the name token, whether a parameter suffix was seen,
/// the outer pointer-star count, whether the core was parenthesized, whether an array
/// suffix was seen, parameter bindings, and the index after the declarator.
type DeclaratorParts = (
    Option<usize>,
    bool,
    u32,
    bool,
    bool,
    Vec<RawDeclBinding>,
    usize,
);

/// One reference candidate before assembly folding and filtering.
struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    byte: usize,
    line: u32,
    arity: u8,
}

/// Extracts C facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let text = std::str::from_utf8(source).ok()?;
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens.iter().any(|token| token.bad) {
        return None;
    }
    // Constructs the base lexer cannot represent for C: backtick raw strings, bare `$`
    // (GCC identifier extension, unsupported by the grammar scan here), backslash splices
    // outside literals, trigraphs, empty char literals, and non-ASCII identifier bytes.
    if tokens.iter().any(|token| token.kind == Tok::RawStr) {
        return None;
    }
    if tokens.iter().any(|token| {
        (token.kind == Tok::Punct && matches!(token_text(text, token), "\\" | "$"))
            || (token.kind == Tok::Rune && token.end - token.start == 2)
            || (token.kind == Tok::Word && !token_text(text, token).is_ascii())
    }) {
        return None;
    }
    if source.windows(3).any(|w| {
        w[0] == b'?'
            && w[1] == b'?'
            && matches!(
                w[2],
                b'=' | b'/' | b'\'' | b'(' | b')' | b'!' | b'<' | b'>' | b'-'
            )
    }) {
        return None;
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
        src: text,
        tokens,
        hooks,
        defs: Vec::with_capacity(token_count / 16 + 1),
        refs: Vec::new(),
        imports: Vec::new(),
        returns: Vec::new(),
        bindings: Vec::new(),
        raw_fields: Vec::new(),
        raw_envs: Vec::new(),
        cond_ifdef: Vec::new(),
        matches: 0,
    };
    skim.file().ok()?;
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

struct Skim<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    hooks: &'a Hooks,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    imports: Vec<Import>,
    returns: Vec<(usize, String)>,
    bindings: Vec<RawDeclBinding>,
    raw_fields: Vec<RawField>,
    raw_envs: Vec<RawEnv>,
    /// Preprocessor conditional stack: `true` for `#ifdef`/`#ifndef` frames (a variable
    /// directly inside one still defines), `false` for `#if`/`#elif`/`#else` frames.
    cond_ifdef: Vec<bool>,
    matches: usize,
}

type Bail = Result<(), ()>;

impl<'a> Skim<'a> {
    fn text_at(&self, index: usize) -> &'a str {
        self.tokens
            .get(index)
            .map_or("", |token| token_text(self.src, token))
    }

    /// Next non-comment token at or after `index` (`tokens.len()` at the end).
    fn sig(&self, mut index: usize) -> usize {
        while index < self.tokens.len()
            && matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            )
        {
            index += 1;
        }
        index
    }

    fn punct(&self, index: usize, byte: u8) -> bool {
        self.tokens.get(index).is_some_and(|token| {
            token.kind == Tok::Punct
                && self
                    .src
                    .as_bytes()
                    .get(token.start as usize..token.end as usize)
                    == Some(&[byte])
        })
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| token.kind == Tok::Word && self.text_at(index) == word)
    }

    fn first_on_line(&self, index: usize) -> bool {
        index == 0
            || self
                .tokens
                .get(index - 1)
                .is_some_and(|prev| prev.line != self.tokens[index].line)
    }

    /// The logical line starting at `pos`: physical lines joined by trailing
    /// backslashes. Returns the first token index after it and its last token index.
    fn logical_line(&self, pos: usize) -> (usize, usize) {
        let bytes = self.src.as_bytes();
        let mut end = self.tokens[pos].start as usize;
        loop {
            match bytes[end..].iter().position(|&byte| byte == b'\n') {
                Some(rel) => {
                    let nl = end + rel;
                    let continued = nl > 0
                        && (bytes[nl - 1] == b'\\'
                            || (bytes[nl - 1] == b'\r' && nl >= 2 && bytes[nl - 2] == b'\\'));
                    end = nl + 1;
                    if !continued {
                        break;
                    }
                }
                None => {
                    end = bytes.len();
                    break;
                }
            }
        }
        let mut next = pos;
        while next < self.tokens.len() && (self.tokens[next].start as usize) < end {
            next += 1;
        }
        (next, next.saturating_sub(1))
    }

    fn note(&mut self) -> Bail {
        self.matches += 1;
        if self.matches > MAX_MATCHES {
            return Err(());
        }
        Ok(())
    }

    /// Pushes one comment onto a doc chain when the engine's line arithmetic accepts
    /// it (its end line must reach the line below the chain so far). Returns whether
    /// the chain continues.
    fn push_doc_comment(&self, lines: &mut Vec<String>, expected: &mut u32, index: usize) -> bool {
        let token = &self.tokens[index];
        let text = token_text(self.src, token);
        if text.starts_with("//!") || text.starts_with("/*!") {
            return false;
        }
        let end_line = token.line + text.bytes().filter(|byte| *byte == b'\n').count() as u32;
        if end_line + 1 < *expected {
            return false;
        }
        if !(token.start == 0 && text.starts_with("#!")) {
            lines.push(super::strip_comment(text));
        }
        *expected = token.line;
        true
    }

    /// Whether a conditional directive (`#if`/`#ifdef`/`#ifndef`/`#elif`/`#else`) opens
    /// the token line starting at `first`: comments on such a line are chain siblings
    /// of a definition inside the branch, unlike `#define`/`#include`/`#endif` lines.
    fn conditional_directive(&self, first: usize) -> bool {
        if !self.punct(first, b'#') {
            return false;
        }
        let word = self.sig(first + 1);
        word < self.tokens.len()
            && self.tokens[word].line == self.tokens[first].line
            && matches!(
                self.text_at(word),
                "if" | "ifdef" | "ifndef" | "elif" | "else"
            )
    }

    /// The doc of a definition starting at token `index`: the comment chain directly
    /// above it (each comment's end line must reach the next line down), first sentence,
    /// mirroring the engine's `doc_comment` over token lines.
    fn def_doc(&self, index: usize) -> String {
        let mut expected = self.tokens[index].line;
        let mut lines: Vec<String> = Vec::new();
        let mut pos = index;
        'outer: while pos > 0 {
            pos -= 1;
            let token = &self.tokens[pos];
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                // A comment on a definition-directive line (#define, #include, #endif)
                // belongs to that directive node, not to this chain.
                let mut first = pos;
                while first > 0 && self.tokens[first - 1].line == token.line {
                    first -= 1;
                }
                if self.punct(first, b'#') && !self.conditional_directive(first) {
                    break;
                }
                if !self.push_doc_comment(&mut lines, &mut expected, pos) {
                    break;
                }
                continue;
            }
            // A conditional directive line directly above: its trailing comments are
            // chain siblings inside the branch; its condition tokens end the chain.
            let mut first = pos;
            while first > 0 && self.tokens[first - 1].line == token.line {
                first -= 1;
            }
            if !self.conditional_directive(first) {
                break;
            }
            let word = self.sig(first + 1);
            let mut scan = pos;
            loop {
                if matches!(self.tokens[scan].kind, Tok::LineComment | Tok::BlockComment)
                    && !self.push_doc_comment(&mut lines, &mut expected, scan)
                {
                    break 'outer;
                }
                if scan == word {
                    break;
                }
                scan -= 1;
            }
            // The directive's condition is the next sibling in the branch: it ends
            // the chain whatever came before the directive line.
            break;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    fn file(&mut self) -> Bail {
        let mut pos = 0;
        while pos < self.tokens.len() {
            let token = &self.tokens[pos];
            match token.kind {
                Tok::LineComment | Tok::BlockComment => pos += 1,
                Tok::Punct if self.punct(pos, b'#') => {
                    if !self.first_on_line(pos) {
                        return Err(());
                    }
                    pos = self.preproc(pos)?;
                }
                Tok::Punct if self.punct(pos, b';') => pos += 1,
                Tok::Word => {
                    pos = self.declaration(pos, self.tokens.len(), false)?;
                }
                _ => return Err(()),
            }
        }
        Ok(())
    }

    fn preproc(&mut self, pos: usize) -> Result<usize, ()> {
        let line = self.tokens[pos].line;
        let (logical_next, _) = self.logical_line(pos);
        let directive = self.sig(pos + 1);
        if directive >= self.tokens.len() || self.tokens[directive].line != line {
            return Ok(logical_next);
        }
        if self.tokens[directive].kind != Tok::Word {
            return Ok(logical_next);
        }
        match self.text_at(directive) {
            "if" => self.cond_ifdef.push(false),
            "ifdef" | "ifndef" => self.cond_ifdef.push(true),
            "elif" | "else" => {
                if let Some(top) = self.cond_ifdef.last_mut() {
                    *top = false;
                }
            }
            "endif" => {
                self.cond_ifdef.pop();
            }
            _ => {}
        }
        match self.text_at(directive) {
            "include" => {
                let first = self.sig(directive + 1);
                if first >= logical_next || self.tokens[first].line != line {
                    return Err(());
                }
                let mut last = first;
                for index in first..logical_next {
                    if !matches!(
                        self.tokens[index].kind,
                        Tok::LineComment | Tok::BlockComment
                    ) {
                        last = index;
                    }
                }
                let slice =
                    &self.src[self.tokens[first].start as usize..self.tokens[last].end as usize];
                match self.hooks.expand_import {
                    ImportExpansion::Text(expand) => {
                        self.imports.extend(expand(slice, line, false));
                    }
                    _ => return Err(()),
                }
                self.note()?;
                Ok(logical_next)
            }
            "define" => {
                let name = self.sig(directive + 1);
                if name >= logical_next
                    || self.tokens[name].line != line
                    || self.tokens[name].kind != Tok::Word
                {
                    return Err(());
                }
                let mut end = self.tokens[logical_next - 1].end as usize;
                // The grammar node spans the terminating newline when only blanks follow
                // the last token on the directive line.
                if let Some(rel) = self.src[end..].find('\n')
                    && self.src[end..end + rel].trim().is_empty()
                {
                    end += rel + 1;
                }
                self.defs.push(RawDef {
                    name: self.text_at(name).to_owned(),
                    kind: SymKind::Macro,
                    start: self.tokens[pos].start as usize,
                    end,
                    name_start: self.tokens[name].start as usize,
                    body_brace: None,
                    doc: self.def_doc(pos),
                });
                self.note()?;
                Ok(logical_next)
            }
            "if" | "elif" => {
                // The condition is a real expression node: its binary/assignment slots
                // carry value references like anywhere else.
                self.walk_expr(directive + 1, logical_next)?;
                Ok(logical_next)
            }
            _ => Ok(logical_next),
        }
    }

    /// One declaration: specifiers, one declarator, then `;`, an initializer or a function
    /// body. `limit` bounds the scan (a for-header segment ends at its `;`); `in_body`
    /// suppresses the file-level variable definition (bindings still emit). Anything
    /// outside the rules bails.
    fn declaration(&mut self, start: usize, limit: usize, in_body: bool) -> Result<usize, ()> {
        let mut pos = start;
        let mut typedef = false;
        let mut first = true;
        let mut kw_types = 0usize;
        let mut prim_words = 0usize;
        let mut struct_specs = 0usize;
        let mut type_words: Vec<String> = Vec::new();
        let mut struct_tag_only: Option<String> = None;
        let mut type_range: Option<(usize, usize)> = None;
        loop {
            pos = self.sig(pos);
            if pos >= limit {
                return Err(());
            }
            if self.word_is(pos, "typedef") {
                if !first {
                    return Err(());
                }
                typedef = true;
                first = false;
                pos += 1;
                continue;
            }
            if self.word_is(pos, "struct")
                || self.word_is(pos, "union")
                || self.word_is(pos, "enum")
            {
                let (next, tag, had_body, spec_end) = self.specifier(pos)?;
                extend_type(&mut type_range, self.tokens[pos].start as usize, spec_end);
                struct_specs += 1;
                pos = next;
                struct_tag_only = if had_body { None } else { tag };
                first = false;
                continue;
            }
            if self.tokens[pos].kind != Tok::Word {
                break;
            }
            let word = self.text_at(pos).to_owned();
            if matches!(
                word.as_str(),
                "__attribute__" | "__declspec" | "_Pragma" | "__asm__" | "asm" | "_Atomic"
            ) {
                return Err(());
            }
            if is_qualifier_or_storage(&word) {
                if is_qualifier(&word) {
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[pos].end as usize,
                    );
                }
                first = false;
                pos += 1;
                continue;
            }
            if is_type_keyword(&word) {
                kw_types += 1;
                if is_primitive_word(&word) {
                    prim_words += 1;
                }
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                first = false;
                pos += 1;
                continue;
            }
            // A type-name word is a specifier only when a declarator must follow it; the
            // next word (or `*`) proves that, anything else makes this word the declarator.
            let next = self.sig(pos + 1);
            if next < self.tokens.len()
                && (self.tokens[next].kind == Tok::Word || self.punct(next, b'*'))
            {
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: word.clone(),
                    qualifier: None,
                    byte: self.tokens[pos].start as usize,
                    line: self.tokens[pos].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                type_words.push(word);
                first = false;
                pos += 1;
                continue;
            }
            break;
        }
        if spec_bail(type_words.len(), prim_words, struct_specs, kw_types) {
            return Err(());
        }
        if kw_types == 0 && type_words.is_empty() && struct_specs == 0 {
            // The grammar requires a type specifier; a bare declarator here is a
            // macro-shaped declaration the engine does not parse as one.
            return Err(());
        }
        pos = self.sig(pos);
        if self.punct(pos, b';') {
            // Specifier-only declaration (`struct S { ... };`): definitions already emitted.
            return Ok(pos + 1);
        }
        // One record per declarator: definitions span the whole declaration in the
        // engine, so records emit only once its end is known.
        let def_start = self.tokens[start].start as usize;
        let mut records: Vec<(usize, Option<SymKind>, bool, Option<usize>)> = Vec::new();
        let mut body_brace: Option<usize> = None;
        let (end, next_pos) = loop {
            let (name_idx, is_function, stars, parenthesized, array, param_bindings, after) =
                self.declarator(pos, 0)?;
            for binding in param_bindings {
                self.bindings.push(binding);
                self.note()?;
            }
            let Some(name_idx) = name_idx else {
                return Err(());
            };
            // Pointer stars around a parenthesized core, by position: the engine's
            // function patterns cover stars before the core (`*(f)(...)`, a
            // declaration only) and a bare core (`(f)(...)`), never stars inside
            // the core before the name (`(*f)(...)`).
            let mut stars_before_core = 0u32;
            let mut stars_inside_core = 0u32;
            if parenthesized && is_function && !typedef {
                let mut seen_paren = false;
                for index in pos..name_idx {
                    if self.punct(index, b'(') {
                        seen_paren = true;
                    } else if self.punct(index, b'*') {
                        if seen_paren {
                            stars_inside_core += 1;
                        } else {
                            stars_before_core += 1;
                        }
                    }
                }
                if stars_inside_core > 0 {
                    return Err(());
                }
            }
            if typedef {
                // A typedef declarator name is a type_identifier: a type reference
                // unless it is the winning definition's own name (folded at assembly).
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(name_idx).to_owned(),
                    qualifier: None,
                    byte: self.tokens[name_idx].start as usize,
                    line: self.tokens[name_idx].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            }
            let probe = self.sig(after);
            let is_init = self.punct(probe, b'=');
            let kind: Option<SymKind> = if typedef {
                if !is_function && !parenthesized && !array && stars <= 1 {
                    Some(SymKind::Alias)
                } else {
                    None
                }
            } else if is_function {
                Some(SymKind::Fn)
            } else if stars == 0
                && !parenthesized
                && (!array || is_init)
                && !in_body
                && self.cond_ifdef.last().copied().unwrap_or(true)
            {
                Some(SymKind::Var)
            } else {
                None
            };
            let bind = !typedef
                && !is_function
                && !parenthesized
                && !array
                && stars <= 1
                && type_range.is_some();
            if self.punct(probe, b'=') {
                let (next, end_kind) = self.walk_initializer(probe, limit)?;
                records.push((name_idx, kind, bind, None));
                match end_kind {
                    InitEnd::Comma => {
                        pos = next;
                        continue;
                    }
                    InitEnd::Semi => {
                        break (self.tokens[next - 1].end as usize, next);
                    }
                    InitEnd::Limit => {
                        if limit >= self.tokens.len() {
                            return Err(());
                        }
                        break (self.tokens[next - 1].end as usize, next);
                    }
                }
            } else if self.punct(probe, b'{') {
                if !is_function || !records.is_empty() {
                    return Err(());
                }
                // The engine's function-definition patterns miss the
                // pointer-before-parenthesized-core shape
                // (`lua_State *(f) (void) { ... }`): no function symbol there,
                // so the skim must not emit one either.
                if parenthesized && stars_before_core > 0 {
                    return Err(());
                }
                body_brace = Some(self.tokens[probe].start as usize);
                let close = self.matching(probe, b'{', b'}')?;
                self.walk_body(probe + 1, close)?;
                records.push((name_idx, kind, bind, body_brace));
                break (self.tokens[close].end as usize, close + 1);
            } else if self.punct(probe, b';') {
                records.push((name_idx, kind, bind, None));
                break (self.tokens[probe].end as usize, probe + 1);
            } else if self.punct(probe, b',') {
                records.push((name_idx, kind, bind, None));
                pos = probe + 1;
                continue;
            } else if probe >= limit && limit < self.tokens.len() {
                // A for-header declaration ends at the header boundary.
                records.push((name_idx, kind, bind, None));
                break (self.tokens[after - 1].end as usize, after);
            } else {
                return Err(());
            }
        };
        let doc = self.def_doc(start);
        // The engine keys definition and binding entries by the declaration node, so
        // with several declarators the last matching capture wins and emits one fact.
        let def_rec = records.iter().rposition(|record| record.1.is_some());
        let bind_rec = records.iter().rposition(|record| record.2);
        for (index, (name_idx, kind, bind, rec_body)) in records.into_iter().enumerate() {
            if Some(index) == def_rec
                && let Some(kind) = kind
            {
                self.defs.push(RawDef {
                    name: self.text_at(name_idx).to_owned(),
                    kind,
                    start: def_start,
                    end,
                    name_start: self.tokens[name_idx].start as usize,
                    body_brace: rec_body,
                    doc: doc.clone(),
                });
                self.note()?;
            }
            if bind
                && Some(index) == bind_rec
                && let Some((type_start, type_end)) = type_range
            {
                self.bindings.push(RawDeclBinding {
                    position: def_start,
                    name: self.text_at(name_idx).to_owned(),
                    type_name: engine::type_name(&self.src[type_start..type_end]),
                    line: self.tokens[start].line,
                });
                self.note()?;
            }
        }
        if body_brace.is_some() {
            let return_type = if kw_types == 0 && type_words.len() == 1 {
                Some(type_words[0].clone())
            } else if kw_types == 0 && type_words.is_empty() {
                struct_tag_only.clone()
            } else {
                None
            };
            if let Some(return_type) = return_type {
                self.returns.push((def_start, return_type));
            }
        }
        Ok(next_pos)
    }

    /// Walks an initializer expression from `=` to its depth-zero terminator, emitting
    /// its references. Returns the index after the terminator and which one ended the
    /// initializer: the declaration's `;`, a `,` before the next declarator, or `limit`.
    fn walk_initializer(&mut self, eq: usize, limit: usize) -> Result<(usize, InitEnd), ()> {
        let mut depth = 0i32;
        let mut index = eq + 1;
        let (term, kind) = loop {
            if index >= limit {
                break (limit, InitEnd::Limit);
            }
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
            } else if self.punct(index, b',') && depth == 0 {
                break (index, InitEnd::Comma);
            } else if self.punct(index, b';') && depth == 0 {
                break (index, InitEnd::Semi);
            }
            index += 1;
        };
        self.walk_expr_inner(eq + 1, term, true, eq)?;
        Ok(if kind == InitEnd::Limit {
            (term, kind)
        } else {
            (term + 1, kind)
        })
    }

    /// Index of the bracket matching the opener at `open` (`{`/`}` or `[`/`]` pairs only).
    fn matching(&self, open: usize, open_byte: u8, close_byte: u8) -> Result<usize, ()> {
        let mut depth = 0i32;
        let mut index = open;
        while index < self.tokens.len() {
            if self.punct(index, open_byte) {
                depth += 1;
            } else if self.punct(index, close_byte) {
                depth -= 1;
                if depth == 0 {
                    return Ok(index);
                }
            }
            index += 1;
        }
        Err(())
    }

    /// Parses one declarator: pointer prefixes, a parenthesized or plain name, then array
    /// and function suffixes. Returns the name token index, whether a function suffix was
    /// seen, the outer pointer-star count, whether the core was parenthesized, whether an
    /// array suffix was seen, and the index after the declarator. Named parameters bail.
    fn declarator(&mut self, pos: usize, depth: usize) -> Result<DeclaratorParts, ()> {
        if depth > 32 {
            return Err(());
        }
        let mut index = self.sig(pos);
        let mut stars = 0u32;
        while self.punct(index, b'*') {
            stars += 1;
            index = self.sig(index + 1);
            while index < self.tokens.len()
                && self.tokens[index].kind == Tok::Word
                && is_qualifier(self.text_at(index))
            {
                index = self.sig(index + 1);
            }
        }
        let mut bindings: Vec<RawDeclBinding> = Vec::new();
        let name: Option<usize>;
        let mut is_function = false;
        let mut parenthesized = false;
        if self.punct(index, b'(') {
            let (inner_name, inner_function, _, _, _, inner_bindings, after) =
                self.declarator(self.sig(index + 1), depth + 1)?;
            bindings.extend(inner_bindings);
            name = inner_name;
            is_function = inner_function;
            parenthesized = true;
            let close = self.sig(after);
            if !self.punct(close, b')') {
                return Err(());
            }
            index = self.sig(close + 1);
        } else if index < self.tokens.len() && self.tokens[index].kind == Tok::Word {
            name = Some(index);
            index = self.sig(index + 1);
        } else {
            return Err(());
        }
        let mut array = false;
        loop {
            if self.punct(index, b'[') {
                array = true;
                let close = self.matching(index, b'[', b']')?;
                // A call inside an array size is a plain call reference this parse skips.
                let mut scan = index + 1;
                while scan < close {
                    if self.tokens[scan].kind == Tok::Word && self.punct(self.sig(scan + 1), b'(') {
                        return Err(());
                    }
                    scan += 1;
                }
                index = self.sig(close + 1);
            } else if self.punct(index, b'(') {
                let (next, param_bindings) = self.params(index)?;
                bindings.extend(param_bindings);
                is_function = true;
                index = next;
            } else {
                break;
            }
        }
        Ok((
            name,
            is_function,
            stars,
            parenthesized,
            array,
            bindings,
            index,
        ))
    }

    /// Parses a parameter list starting at `(`: entries split at top-level commas, each
    /// parsed as a mini-declaration for its binding. Returns the index after `)` and the
    /// bindings. A bare-identifier entry (K&R parameter list) bails the whole file.
    fn params(&mut self, open: usize) -> Result<(usize, Vec<RawDeclBinding>), ()> {
        let close = self.matching(open, b'(', b')')?;
        let mut bindings = Vec::new();
        let mut entry = self.sig(open + 1);
        while entry < close {
            // Entry end: next top-level comma or the closing paren.
            let mut scan = entry;
            let mut depth = 0i32;
            while scan < close {
                if self.punct(scan, b'(') || self.punct(scan, b'[') || self.punct(scan, b'{') {
                    depth += 1;
                } else if self.punct(scan, b')') || self.punct(scan, b']') || self.punct(scan, b'}')
                {
                    depth -= 1;
                } else if self.punct(scan, b',') && depth == 0 {
                    break;
                }
                scan += 1;
            }
            if let Some(binding) = self.param_entry(entry, scan)? {
                bindings.push(binding);
            }
            entry = self.sig(scan + 1);
            if self.punct(scan, b')') || scan >= close {
                break;
            }
        }
        Ok((self.sig(close + 1), bindings))
    }

    /// One parameter entry as a mini-declaration over `[start, end)`. Returns its binding
    /// when the declarator is a plain or single-pointer name with a type; `None` for
    /// unnamed, variadic, array, parenthesized or function parameters.
    fn param_entry(&mut self, start: usize, end: usize) -> Result<Option<RawDeclBinding>, ()> {
        let mut pos = start;
        let mut type_range: Option<(usize, usize)> = None;
        let mut had_type = false;
        let mut tw = 0usize;
        let mut prim = 0usize;
        let mut structs = 0usize;
        let mut kws = 0usize;
        loop {
            pos = self.sig(pos);
            if pos >= end {
                return if spec_bail(tw, prim, structs, kws) {
                    Err(())
                } else {
                    Ok(None)
                };
            }
            if self.word_is(pos, "struct")
                || self.word_is(pos, "union")
                || self.word_is(pos, "enum")
            {
                let (next, _, _, spec_end) = self.specifier(pos)?;
                extend_type(&mut type_range, self.tokens[pos].start as usize, spec_end);
                structs += 1;
                had_type = true;
                pos = next;
                continue;
            }
            if self.tokens[pos].kind != Tok::Word {
                break;
            }
            let word = self.text_at(pos).to_owned();
            if matches!(
                word.as_str(),
                "__attribute__" | "__declspec" | "_Pragma" | "__asm__" | "asm" | "_Atomic"
            ) {
                return Err(());
            }
            if is_qualifier(&word) {
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                pos += 1;
                continue;
            }
            if is_qualifier_or_storage(&word) {
                pos += 1;
                continue;
            }
            if is_type_keyword(&word) {
                kws += 1;
                if is_primitive_word(&word) {
                    prim += 1;
                }
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                had_type = true;
                pos += 1;
                continue;
            }
            let next = self.sig(pos + 1);
            if next < end && (self.tokens[next].kind == Tok::Word || self.punct(next, b'*')) {
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                had_type = true;
                tw += 1;
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: word.clone(),
                    qualifier: None,
                    byte: self.tokens[pos].start as usize,
                    line: self.tokens[pos].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                pos += 1;
                continue;
            }
            break;
        }
        if spec_bail(tw, prim, structs, kws) {
            return Err(());
        }
        pos = self.sig(pos);
        if pos >= end || self.punct(pos, b'.') {
            return Ok(None);
        }
        let (name_idx, is_function, stars, parenthesized, array, nested, after) =
            self.declarator(pos, 0)?;
        for binding in nested {
            self.bindings.push(binding);
            self.note()?;
        }
        if self.sig(after) < end {
            return Err(());
        }
        let Some(name_idx) = name_idx else {
            return Ok(None);
        };
        if !had_type {
            // A bare identifier entry: a K&R parameter list this slice does not reproduce.
            return Err(());
        }
        if is_function || parenthesized || array || stars > 1 {
            return Ok(None);
        }
        let Some((type_start, type_end)) = type_range else {
            return Ok(None);
        };
        self.note()?;
        Ok(Some(RawDeclBinding {
            position: self.tokens[start].start as usize,
            name: self.text_at(name_idx).to_owned(),
            type_name: engine::type_name(&self.src[type_start..type_end]),
            line: self.tokens[start].line,
        }))
    }

    /// Parses a struct/union/enum specifier at `pos`. Returns the index after it, the tag
    /// name when present, and whether a body was present. A tagged body emits the type
    /// definition; enum bodies also emit enumerators, struct/union bodies emit fields.
    fn specifier(&mut self, pos: usize) -> Result<(usize, Option<String>, bool, usize), ()> {
        let is_enum = self.word_is(pos, "enum");
        let mut index = self.sig(pos + 1);
        let mut tag: Option<usize> = None;
        if index < self.tokens.len() && self.tokens[index].kind == Tok::Word {
            tag = Some(index);
            index = self.sig(index + 1);
        }
        if self.punct(index, b'{') {
            let close = self.matching(index, b'{', b'}')?;
            let tag_name = tag.map(|t| self.text_at(t).to_owned());
            if let Some(tag_idx) = tag {
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(tag_idx).to_owned(),
                    qualifier: None,
                    byte: self.tokens[tag_idx].start as usize,
                    line: self.tokens[tag_idx].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                self.defs.push(RawDef {
                    name: self.text_at(tag_idx).to_owned(),
                    kind: if is_enum {
                        SymKind::Enum
                    } else {
                        SymKind::Struct
                    },
                    start: self.tokens[pos].start as usize,
                    end: self.tokens[close].end as usize,
                    name_start: self.tokens[tag_idx].start as usize,
                    body_brace: Some(self.tokens[index].start as usize),
                    doc: self.def_doc(pos),
                });
                self.note()?;
            }
            if is_enum {
                self.enumerators(index + 1, close)?;
            } else {
                self.fields(index + 1, close)?;
            }
            return Ok((
                self.sig(close + 1),
                tag_name,
                true,
                self.tokens[close].end as usize,
            ));
        }
        let Some(tag_idx) = tag else {
            return Err(());
        };
        self.refs.push(RawRef {
            kind: RefKind::Type,
            name: self.text_at(tag_idx).to_owned(),
            qualifier: None,
            byte: self.tokens[tag_idx].start as usize,
            line: self.tokens[tag_idx].line,
            arity: NO_ARITY,
        });
        self.note()?;
        Ok((
            index,
            Some(self.text_at(tag_idx).to_owned()),
            false,
            self.tokens[tag_idx].end as usize,
        ))
    }

    /// Emits one field candidate per field declaration between the braces at `open`/`close`:
    /// the last declarator shaped like the `@field` patterns (plain or single-pointer name)
    /// wins, mirroring the engine's per-node entry keyed by the declaration node.
    fn fields(&mut self, mut pos: usize, close: usize) -> Bail {
        while pos < close {
            pos = self.sig(pos);
            if pos >= close {
                break;
            }
            if self.punct(pos, b';') {
                pos += 1;
                continue;
            }
            let fstart = pos;
            let mut type_range: Option<(usize, usize)> = None;
            let mut tw = 0usize;
            let mut prim = 0usize;
            let mut structs = 0usize;
            let mut kws = 0usize;
            loop {
                pos = self.sig(pos);
                if pos >= close {
                    return Err(());
                }
                if self.word_is(pos, "struct")
                    || self.word_is(pos, "union")
                    || self.word_is(pos, "enum")
                {
                    let (next, _, _, spec_end) = self.specifier(pos)?;
                    extend_type(&mut type_range, self.tokens[pos].start as usize, spec_end);
                    structs += 1;
                    pos = next;
                    continue;
                }
                if self.tokens[pos].kind != Tok::Word {
                    break;
                }
                let word = self.text_at(pos).to_owned();
                if matches!(
                    word.as_str(),
                    "__attribute__"
                        | "__declspec"
                        | "_Pragma"
                        | "__asm__"
                        | "asm"
                        | "_Atomic"
                        | "typedef"
                ) {
                    return Err(());
                }
                if is_qualifier_or_storage(&word) {
                    if is_qualifier(&word) {
                        extend_type(
                            &mut type_range,
                            self.tokens[pos].start as usize,
                            self.tokens[pos].end as usize,
                        );
                    }
                    pos += 1;
                    continue;
                }
                if is_type_keyword(&word) {
                    kws += 1;
                    if is_primitive_word(&word) {
                        prim += 1;
                    }
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[pos].end as usize,
                    );
                    pos += 1;
                    continue;
                }
                let next = self.sig(pos + 1);
                if next < close && (self.tokens[next].kind == Tok::Word || self.punct(next, b'*')) {
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[pos].end as usize,
                    );
                    tw += 1;
                    self.refs.push(RawRef {
                        kind: RefKind::Type,
                        name: word,
                        qualifier: None,
                        byte: self.tokens[pos].start as usize,
                        line: self.tokens[pos].line,
                        arity: NO_ARITY,
                    });
                    self.note()?;
                    pos += 1;
                    continue;
                }
                break;
            }
            if spec_bail(tw, prim, structs, kws) {
                return Err(());
            }
            pos = self.sig(pos);
            if pos >= close {
                return Err(());
            }
            if self.punct(pos, b';') {
                pos += 1;
                continue;
            }
            let mut candidate: Option<String> = None;
            loop {
                pos = self.sig(pos);
                if self.punct(pos, b':') {
                    // Anonymous bitfield: no declarator name.
                    pos = self.skip_field_width(pos + 1, close)?;
                } else {
                    let (name_idx, is_function, stars, parenthesized, array, param_bindings, after) =
                        self.declarator(pos, 0)?;
                    for binding in param_bindings {
                        self.bindings.push(binding);
                        self.note()?;
                    }
                    if after > close {
                        return Err(());
                    }
                    if !is_function
                        && !parenthesized
                        && !array
                        && stars <= 1
                        && let Some(name_idx) = name_idx
                    {
                        candidate = Some(self.text_at(name_idx).to_owned());
                    }
                    pos = self.sig(after);
                    if self.punct(pos, b':') {
                        pos = self.skip_field_width(pos + 1, close)?;
                    }
                }
                pos = self.sig(pos);
                if self.punct(pos, b',') {
                    pos += 1;
                    continue;
                }
                if self.punct(pos, b';') {
                    pos += 1;
                    break;
                }
                return Err(());
            }
            if let (Some(name), Some((type_start, type_end))) = (candidate, type_range) {
                self.raw_fields.push(RawField {
                    position: self.tokens[fstart].start as usize,
                    name,
                    type_name: engine::type_name(&self.src[type_start..type_end]),
                });
                self.note()?;
            }
        }
        Ok(())
    }

    /// Skips a bitfield width expression up to (not past) the `,` or `;` at depth zero.
    fn skip_field_width(&self, mut pos: usize, close: usize) -> Result<usize, ()> {
        let mut depth = 0i32;
        while pos < close {
            if self.punct(pos, b'(') || self.punct(pos, b'[') || self.punct(pos, b'{') {
                depth += 1;
            } else if self.punct(pos, b')') || self.punct(pos, b']') || self.punct(pos, b'}') {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
            } else if (self.punct(pos, b',') || self.punct(pos, b';')) && depth == 0 {
                return Ok(pos);
            }
            pos += 1;
        }
        Err(())
    }

    /// Emits one constant definition per enumerator between the braces at `open`/`close`.
    fn enumerators(&mut self, mut index: usize, close: usize) -> Bail {
        while index < close {
            index = self.sig(index);
            if index >= close {
                break;
            }
            if self.punct(index, b',') {
                index += 1;
                continue;
            }
            if self.tokens[index].kind != Tok::Word {
                return Err(());
            }
            let name_idx = index;
            let mut depth = 0i32;
            let mut last_end = self.tokens[name_idx].end as usize;
            let mut scan = name_idx + 1;
            while scan < close {
                if self.punct(scan, b'{') {
                    return Err(());
                }
                if self.punct(scan, b'(') || self.punct(scan, b'[') {
                    depth += 1;
                } else if self.punct(scan, b')') || self.punct(scan, b']') {
                    depth -= 1;
                    if depth < 0 {
                        return Err(());
                    }
                } else if self.punct(scan, b',') && depth == 0 {
                    break;
                }
                if !matches!(self.tokens[scan].kind, Tok::LineComment | Tok::BlockComment) {
                    last_end = self.tokens[scan].end as usize;
                }
                scan += 1;
            }
            self.defs.push(RawDef {
                name: self.text_at(name_idx).to_owned(),
                kind: SymKind::Const,
                start: self.tokens[name_idx].start as usize,
                end: last_end,
                name_start: self.tokens[name_idx].start as usize,
                body_brace: None,
                doc: self.def_doc(name_idx),
            });
            self.note()?;
            index = scan;
        }
        Ok(())
    }

    /// Previous non-comment token index before `index`.
    fn prev_sig(&self, index: usize) -> Option<usize> {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(self.tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    }

    /// The byte of a punctuation token (single-byte by lexer construction).
    fn punct_byte(&self, index: usize) -> u8 {
        self.src
            .as_bytes()
            .get(self.tokens[index].start as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Whether the token at `index` can end an operand (a word that is no keyword, a
    /// literal, or a closing bracket): the test that separates binary from unary operators.
    fn operand_end(&self, index: usize) -> bool {
        match self.tokens[index].kind {
            Tok::Word => {
                !is_keywordish(self.text_at(index)) || is_type_keyword(self.text_at(index))
            }
            Tok::Number | Tok::Str | Tok::Rune | Tok::RawStr => true,
            Tok::Punct => self.punct(index, b')') || self.punct(index, b']'),
            _ => false,
        }
    }

    fn push_ref(&mut self, kind: RefKind, index: usize) -> Bail {
        self.refs.push(RawRef {
            kind,
            name: self.text_at(index).to_owned(),
            qualifier: None,
            byte: self.tokens[index].start as usize,
            line: self.tokens[index].line,
            arity: NO_ARITY,
        });
        self.note()
    }

    /// The receiver text of a field call `recv.name(...)`: the argument of the enclosing
    /// field expression, scanned backwards over its postfix chain. A receiver longer
    /// than the engine's qualifier budget bails (the engine tags such chains instead).
    fn call_qualifier(&self, word_idx: usize) -> Result<Option<String>, ()> {
        let Some(dot) = self.prev_sig(word_idx) else {
            return Ok(None);
        };
        let recv_end = if self.punct(dot, b'.') {
            self.prev_sig(dot)
        } else if self.punct(dot, b'>') {
            match self.prev_sig(dot) {
                Some(minus) if self.punct(minus, b'-') => self.prev_sig(minus),
                _ => None,
            }
        } else {
            None
        };
        let Some(mut pos) = recv_end else {
            return Ok(None);
        };
        loop {
            if self.punct(pos, b']') || self.punct(pos, b')') {
                let (open_b, close_b) = if self.punct(pos, b']') {
                    (b'[', b']')
                } else {
                    (b'(', b')')
                };
                let Some(opener) = self.backward_match(pos, open_b, close_b) else {
                    return Ok(None);
                };
                pos = opener;
                match self.prev_sig(pos) {
                    Some(p) if self.tokens[p].kind == Tok::Word => {
                        pos = p;
                    }
                    _ => break,
                }
                continue;
            }
            if self.tokens[pos].kind == Tok::Word
                || matches!(self.tokens[pos].kind, Tok::Number | Tok::Str | Tok::Rune)
            {
                match self.prev_sig(pos) {
                    Some(p) if self.punct(p, b'.') => {
                        let Some(back) = self.prev_sig(p) else {
                            break;
                        };
                        pos = back;
                    }
                    Some(p) if self.punct(p, b'>') => match self.prev_sig(p) {
                        Some(m) if self.punct(m, b'-') => {
                            let Some(back) = self.prev_sig(m) else {
                                break;
                            };
                            pos = back;
                        }
                        _ => break,
                    },
                    _ => break,
                }
                continue;
            }
            break;
        }
        let start = self.tokens[pos].start as usize;
        let end = self.tokens[recv_end.unwrap_or_default()].end as usize;
        let text = &self.src[start..end];
        if text.len() > facts::QUALIFIER_TEXT_BUDGET {
            return Err(());
        }
        Ok(Some(facts::clip_space(text, facts::QUALIFIER_TEXT_BUDGET)))
    }

    /// Index of the opener matching the closer at `close_idx`, scanning backwards.
    fn backward_match(&self, close_idx: usize, open_b: u8, close_b: u8) -> Option<usize> {
        let mut depth = 0i32;
        let mut pos = close_idx;
        loop {
            if self.punct(pos, close_b) {
                depth += 1;
            } else if self.punct(pos, open_b) {
                depth -= 1;
                if depth == 0 {
                    return Some(pos);
                }
            }
            pos = self.prev_sig(pos)?;
        }
    }

    /// Whether a segment cannot be a grammar expression: empty beside siblings, or
    /// ending in a dangling operator (the `cast(Type*, x)` macro shape, and lone
    /// operators like `f(+)`, which the grammar rejects inside a call).
    fn seg_bad(&self, start: usize, end: usize, siblings: bool) -> bool {
        let mut last: Option<usize> = None;
        let mut all_keyword = true;
        let mut all_type_word = true;
        let mut words = 0usize;
        let mut any = false;
        for index in start..end {
            if !matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            ) {
                last = Some(index);
                any = true;
                if self.tokens[index].kind != Tok::Word || !is_keywordish(self.text_at(index)) {
                    all_keyword = false;
                }
                if self.tokens[index].kind == Tok::Word {
                    words += 1;
                    if !is_type_keyword(self.text_at(index)) {
                        all_type_word = false;
                    }
                }
            }
        }
        // A lone type word is a complete argument in the grammar (`f(int)` keeps a
        // value reference for `int`, measured); two or more keyword words, or one
        // non-type keyword, cannot be an expression.
        if any && all_keyword && (words > 1 || !all_type_word) {
            return true;
        }
        let Some(index) = last else {
            return siblings;
        };
        if self.tokens[index].kind != Tok::Punct {
            return false;
        }
        let byte = self.punct_byte(index);
        if !matches!(
            byte,
            b'+' | b'-'
                | b'*'
                | b'/'
                | b'%'
                | b'<'
                | b'>'
                | b'='
                | b'&'
                | b'|'
                | b'^'
                | b'~'
                | b'!'
                | b'?'
                | b':'
                | b'.'
        ) {
            return false;
        }
        // Postfix `++`/`--` ends a valid operand.
        if matches!(byte, b'+' | b'-')
            && self.prev_sig(index).is_some_and(|p| {
                self.punct(p, byte) && self.tokens[p].end == self.tokens[index].start
            })
        {
            return false;
        }
        true
    }

    /// Whether the word at `index` is a GNU label address (`&&label`): two `&` with no
    /// operand before them. The grammar has no such expression here.
    fn is_label_address(&self, index: usize) -> bool {
        let Some(first) = self.prev_sig(index) else {
            return false;
        };
        if !self.punct(first, b'&') {
            return false;
        }
        let Some(second) = self.prev_sig(first) else {
            return false;
        };
        if !self.punct(second, b'&') {
            return false;
        }
        self.prev_sig(second).is_none_or(|p| !self.operand_end(p))
    }

    /// Whether the word at `index` heads the operand of a cast: only unary operators
    /// between it and the cast's closing paren, or it is the sole token of a
    /// parenthesized cast operand (`(T)(x)`, `(T)((x))`).
    fn after_cast(&self, index: usize) -> bool {
        let mut pos = match self.prev_sig(index) {
            Some(p) => p,
            None => return false,
        };
        while self.tokens[pos].kind == Tok::Punct
            && matches!(
                self.punct_byte(pos),
                b'+' | b'-' | b'*' | b'&' | b'!' | b'~'
            )
        {
            let Some(prev) = self.prev_sig(pos) else {
                return false;
            };
            pos = prev;
        }
        if self.punct(pos, b')') {
            return self.cast_close(pos);
        }
        if !self.punct(pos, b'(') {
            return false;
        }
        let Ok(mut close) = self.matching(pos, b'(', b')') else {
            return false;
        };
        if self.sig(index + 1) != close {
            return false;
        }
        let mut inner_open = pos;
        loop {
            let Some(mut q) = self.prev_sig(inner_open) else {
                return false;
            };
            while self.tokens[q].kind == Tok::Punct
                && matches!(self.punct_byte(q), b'+' | b'-' | b'*' | b'&' | b'!' | b'~')
            {
                let Some(prev) = self.prev_sig(q) else {
                    return false;
                };
                q = prev;
            }
            if self.punct(q, b')') {
                return self.cast_close(q);
            }
            if !self.punct(q, b'(') {
                return false;
            }
            let Ok(outer_close) = self.matching(q, b'(', b')') else {
                return false;
            };
            if self.sig(q + 1) != inner_open || self.sig(close + 1) != outer_close {
                return false;
            }
            inner_open = q;
            close = outer_close;
        }
    }

    /// Whether the `)` at `index` closes a cast group.
    fn cast_close(&self, index: usize) -> bool {
        match self.backward_match(index, b'(', b')') {
            Some(open) => self.is_cast_paren(open, index),
            None => false,
        }
    }

    /// The reference kind a plain word carries in expression position, by the neighboring
    /// significant tokens (the `c.scm` value slots, token-wise): type after `struct` and
    /// friends, values as binary/assignment/conditional operands and after `return`/`case`,
    /// pointer-expression values after a plain `=`; field names and operands of unary,
    /// subscript, parenthesized and place expressions carry none.
    fn word_ref_kind(
        &self,
        index: usize,
        end: usize,
        ternary: bool,
        assign_ok: bool,
        init_eq: usize,
    ) -> Option<RefKind> {
        if is_keywordish(self.text_at(index)) && !is_type_keyword(self.text_at(index)) {
            return None;
        }
        if self.after_cast(index) {
            return None;
        }
        // A word heading a field, subscript or arrow expression is never itself the
        // identifier node a value slot captures.
        let head = self.sig(index + 1);
        if head < end && (self.punct(head, b'.') || self.punct(head, b'[')) {
            return None;
        }
        if head < end && self.punct(head, b'-') {
            let after = self.sig(head + 1);
            if after < self.tokens.len()
                && self.punct(after, b'>')
                && self.tokens[index].end == self.tokens[head].start
                && self.tokens[head].end == self.tokens[after].start
            {
                return None;
            }
        }
        let prev = self.prev_sig(index);
        let next = {
            let candidate = self.sig(index + 1);
            (candidate < end).then_some(candidate)
        };
        if let Some(p) = prev
            && self.tokens[p].kind == Tok::Word
            && matches!(self.text_at(p), "struct" | "union" | "enum")
        {
            return Some(RefKind::Type);
        }
        if let Some(p) = prev {
            if self.tokens[p].kind == Tok::Punct {
                let byte = self.punct_byte(p);
                if byte == b'.' {
                    return None;
                }
                if byte == b'>' && self.prev_sig(p).is_some_and(|pp| self.punct(pp, b'-')) {
                    return None;
                }
                if byte == b'&' && self.prev_sig(p).is_some_and(|pp| self.punct(pp, b'&')) {
                    return Some(RefKind::Value);
                }
                if byte == b'*' || byte == b'&' {
                    let unary = self.prev_sig(p).is_none_or(|pp| !self.operand_end(pp));
                    if unary {
                        if assign_ok
                            && let Some(eq) = self.prev_sig(p)
                            && self.punct(eq, b'=')
                        {
                            let equality = self.prev_sig(eq).is_some_and(|x| {
                                self.punct(x, b'=')
                                    || self.punct(x, b'!')
                                    || self.punct(x, b'<')
                                    || self.punct(x, b'>')
                            });
                            if !equality
                                && eq != init_eq
                                && !next.is_some_and(|n| self.punct(n, b'?'))
                            {
                                return Some(RefKind::Value);
                            }
                        }
                        return None;
                    }
                }
                if matches!(
                    byte,
                    b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'<' | b'>'
                ) {
                    let before = self.prev_sig(p);
                    let doubled = matches!(byte, b'<' | b'>' | b'&' | b'|')
                        && before.is_some_and(|x| self.punct(x, byte));
                    if doubled || before.is_some_and(|x| self.operand_end(x)) {
                        return Some(RefKind::Value);
                    }
                    return None;
                }
                if byte == b'=' {
                    let conditional = next.is_some_and(|n| self.punct(n, b'?'));
                    return (assign_ok && !conditional).then_some(RefKind::Value);
                }
                if byte == b'?' {
                    return Some(RefKind::Value);
                }
                if byte == b':' {
                    return ternary.then_some(RefKind::Value);
                }
            } else if self.tokens[p].kind == Tok::Word {
                let pw = self.text_at(p);
                if pw == "sizeof" || pw == "_Alignof" || pw == "__alignof__" {
                    return None;
                }
                if pw == "return" && next.is_some_and(|n| self.punct(n, b';')) {
                    return Some(RefKind::Value);
                }
                if pw == "case" && next.is_some_and(|n| self.punct(n, b':')) {
                    return Some(RefKind::Value);
                }
            }
        }
        if let Some(n) = next
            && self.tokens[n].kind == Tok::Punct
        {
            let byte = self.punct_byte(n);
            let after = {
                let candidate = self.sig(n + 1);
                (candidate < end).then_some(candidate)
            };
            let tight = |a: usize, b: usize| self.tokens[a].end == self.tokens[b].start;
            if byte == b'-'
                && let Some(a) = after
                && self.punct(a, b'>')
                && tight(index, n)
                && tight(n, a)
            {
                return None;
            }
            if byte == b'+' || byte == b'-' {
                if let Some(a) = after
                    && self.punct(a, byte)
                    && tight(index, n)
                    && tight(n, a)
                {
                    return None;
                }
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return None;
                }
                return Some(RefKind::Value);
            }
            if byte == b'=' {
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return Some(RefKind::Value);
                }
                return None;
            }
            if byte == b'!' {
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return Some(RefKind::Value);
                }
                return None;
            }
            if matches!(byte, b'*' | b'/' | b'%' | b'&' | b'|' | b'^') {
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return None;
                }
                return Some(RefKind::Value);
            }
            if matches!(byte, b'<' | b'>') {
                if let Some(a) = after
                    && self.punct(a, byte)
                {
                    let after2 = self.sig(a + 1);
                    if after2 < end && self.punct(after2, b'=') {
                        return None;
                    }
                }
                return Some(RefKind::Value);
            }
        }
        None
    }

    /// Whether the statement at `start` opens with declaration specifiers and a declarator:
    /// a type keyword, a struct/union/enum specifier, or a type word that a declarator must
    /// follow (the next token is a word or `*`).
    fn looks_like_declaration(&self, start: usize, end: usize) -> bool {
        let mut pos = start;
        let mut had_type = false;
        loop {
            pos = self.sig(pos);
            if pos >= end {
                return false;
            }
            if self.word_is(pos, "struct")
                || self.word_is(pos, "union")
                || self.word_is(pos, "enum")
            {
                let mut index = self.sig(pos + 1);
                if index < end && self.tokens[index].kind == Tok::Word {
                    index = self.sig(index + 1);
                }
                if index < end && self.punct(index, b'{') {
                    let Ok(close) = self.matching(index, b'{', b'}') else {
                        return false;
                    };
                    index = self.sig(close + 1);
                }
                had_type = true;
                pos = index;
                continue;
            }
            if self.tokens[pos].kind != Tok::Word {
                break;
            }
            let word = self.text_at(pos);
            if is_control_word(word) {
                return false;
            }
            if word == "typedef" {
                pos += 1;
                continue;
            }
            if is_type_keyword(word) {
                had_type = true;
                pos += 1;
                continue;
            }
            if is_qualifier_or_storage(word) {
                pos += 1;
                continue;
            }
            let next = self.sig(pos + 1);
            if next < end && (self.tokens[next].kind == Tok::Word || self.punct(next, b'*')) {
                had_type = true;
                pos += 1;
                continue;
            }
            break;
        }
        if !had_type {
            return false;
        }
        let mut pos = self.sig(pos);
        if pos < end && self.punct(pos, b'*') {
            // Pointer declarator: a name or parenthesized core must follow the
            // stars (`le *= 2` is an assignment, never a declaration).
            while pos < end && self.punct(pos, b'*') {
                pos = self.sig(pos + 1);
            }
            return pos < end && (self.tokens[pos].kind == Tok::Word || self.punct(pos, b'('));
        }
        pos < end
            && (self.tokens[pos].kind == Tok::Word
                || self.punct(pos, b'(')
                || self.punct(pos, b';'))
    }

    /// Walks a statement block's interior `[start, end)`: declarations at statement starts,
    /// blocks recursively, preprocessor lines, and expression statements by word slots.
    fn walk_body(&mut self, start: usize, end: usize) -> Bail {
        let mut index = start;
        let mut stmt_start = true;
        let mut ternary = false;
        let mut pending_else = false;
        while index < end {
            if pending_else
                && !matches!(
                    self.tokens[index].kind,
                    Tok::LineComment | Tok::BlockComment
                )
                && !self.punct(index, b'#')
            {
                pending_else = false;
            }
            match self.tokens[index].kind {
                Tok::LineComment | Tok::BlockComment => {
                    index += 1;
                }
                Tok::Punct if self.punct(index, b'#') => {
                    if pending_else || !self.first_on_line(index) {
                        return Err(());
                    }
                    index = self.preproc(index)?;
                }
                Tok::Punct if self.punct(index, b'{') => {
                    let close = self.matching(index, b'{', b'}')?;
                    self.walk_body(index + 1, close)?;
                    index = close + 1;
                    stmt_start = true;
                    ternary = false;
                }
                Tok::Punct if self.punct(index, b';') => {
                    index += 1;
                    stmt_start = true;
                    ternary = false;
                }
                Tok::Punct if self.punct(index, b':') => {
                    index += 1;
                    stmt_start = true;
                }
                Tok::Punct if self.punct(index, b'?') => {
                    ternary = true;
                    index += 1;
                    stmt_start = false;
                }
                Tok::Punct if self.punct(index, b'(') => {
                    let (next, control) = self.paren_walk(index)?;
                    index = next;
                    stmt_start = control;
                    if control {
                        ternary = false;
                    }
                }
                Tok::Punct => {
                    index += 1;
                    stmt_start = false;
                }
                Tok::Word => {
                    if stmt_start && self.looks_like_declaration(index, end) {
                        index = self.declaration(index, end, true)?;
                        stmt_start = true;
                        ternary = false;
                        continue;
                    }
                    let word = self.text_at(index).to_owned();
                    if is_control_word(&word) {
                        if matches!(word.as_str(), "else" | "do") {
                            stmt_start = true;
                            if word == "else" {
                                pending_else = true;
                            }
                        } else if word == "return" {
                            stmt_start = false;
                        }
                        index += 1;
                        continue;
                    }
                    if is_keywordish(&word) && !is_type_keyword(&word) {
                        return Err(());
                    }
                    if self.is_label_address(index) {
                        return Err(());
                    }
                    if let Some(p) = self.prev_sig(index)
                        && self.tokens[p].kind == Tok::Word
                        && !is_keywordish(self.text_at(p))
                        && !matches!(
                            self.text_at(p),
                            "elif" | "ifdef" | "ifndef" | "endif" | "undef" | "error" | "pragma"
                        )
                        && !is_keywordish(&word)
                    {
                        // Two plain identifiers in a row cannot be one expression.
                        return Err(());
                    }
                    let next = self.sig(index + 1);
                    if next < end && self.punct(next, b'(') && !is_keywordish(&word) {
                        index = self.handle_call(index, next)?;
                        stmt_start = false;
                        continue;
                    }
                    if let Some(kind) = self.word_ref_kind(index, end, ternary, true, usize::MAX) {
                        self.push_ref(kind, index)?;
                    }
                    index += 1;
                    stmt_start = false;
                }
                _ => {
                    index += 1;
                    stmt_start = false;
                }
            }
        }
        Ok(())
    }

    /// Walks an expression region `[start, end)` and stops at a `;` on its own level.
    fn walk_expr(&mut self, start: usize, end: usize) -> Result<usize, ()> {
        self.walk_expr_inner(start, end, true, usize::MAX)
    }

    fn walk_expr_inner(
        &mut self,
        start: usize,
        end: usize,
        assign_ok: bool,
        init_eq: usize,
    ) -> Result<usize, ()> {
        let mut index = start;
        let mut ternary = false;
        while index < end {
            match self.tokens[index].kind {
                Tok::LineComment | Tok::BlockComment => {
                    index += 1;
                }
                Tok::Punct if self.punct(index, b'#') && self.first_on_line(index) => {
                    index = self.preproc(index)?;
                }
                Tok::Punct if self.punct(index, b';') => return Ok(index),
                Tok::Punct if self.punct(index, b'{') => {
                    index = self.init_list(index)?;
                }
                Tok::Punct if self.punct(index, b'(') => {
                    let (next, _) = self.paren_walk(index)?;
                    index = next;
                }
                Tok::Punct if self.punct(index, b'?') => {
                    ternary = true;
                    index += 1;
                }
                Tok::Word => {
                    let word = self.text_at(index);
                    if is_control_word(word) {
                        index += 1;
                        continue;
                    }
                    if word == "defined" {
                        index += 1;
                        continue;
                    }
                    if is_keywordish(word) && !is_type_keyword(word) {
                        return Err(());
                    }
                    if self.is_label_address(index) {
                        return Err(());
                    }
                    if let Some(p) = self.prev_sig(index)
                        && self.tokens[p].kind == Tok::Word
                        && !is_keywordish(self.text_at(p))
                        && !matches!(
                            self.text_at(p),
                            "elif" | "ifdef" | "ifndef" | "endif" | "undef" | "error" | "pragma"
                        )
                        && !is_keywordish(word)
                    {
                        return Err(());
                    }
                    let next = self.sig(index + 1);
                    if next < end && self.punct(next, b'(') && !is_keywordish(word) {
                        index = self.handle_call(index, next)?;
                        continue;
                    }
                    if let Some(kind) = self.word_ref_kind(index, end, ternary, assign_ok, init_eq)
                    {
                        self.push_ref(kind, index)?;
                    }
                    index += 1;
                }
                _ => {
                    index += 1;
                }
            }
        }
        Ok(index)
    }

    /// Handles a `(...)` group in expression position: control conditions, the for header,
    /// `sizeof` and cast type lists, plain groups recursively. Returns the index after
    /// `)` and whether the group was a control header (a statement may follow).
    fn paren_walk(&mut self, open: usize) -> Result<(usize, bool), ()> {
        let close = self.matching(open, b'(', b')')?;
        if let Some(p) = self.prev_sig(open)
            && self.tokens[p].kind == Tok::Word
        {
            let pw = self.text_at(p).to_owned();
            if matches!(pw.as_str(), "if" | "while" | "switch") {
                self.walk_expr(open + 1, close)?;
                return Ok((close + 1, true));
            }
            if pw == "for" {
                return Ok((self.handle_for(open, close)?, true));
            }
            if pw == "sizeof" {
                self.sizeof_paren(open + 1, close)?;
                return Ok((close + 1, false));
            }
            if matches!(pw.as_str(), "_Alignof" | "__alignof__" | "__alignof") {
                self.type_paren(open + 1, close)?;
                return Ok((close + 1, false));
            }
        }
        if self.is_cast_paren(open, close) {
            self.type_paren(open + 1, close)?;
            return Ok((close + 1, false));
        }
        if let Some(p) = self.prev_sig(open)
            && self.punct(p, b')')
            && self.cast_close(p)
        {
            // The operand of a cast, parenthesized: plain expression inside.
            self.walk_expr(open + 1, close)?;
            return Ok((close + 1, false));
        }
        if let Some(p) = self.prev_sig(open)
            && (self.punct(p, b')') || self.punct(p, b']'))
        {
            // A call on a computed function: the parens hold an argument list.
            self.arg_list(open, close)?;
            return Ok((close + 1, false));
        }
        self.walk_expr(open + 1, close)?;
        Ok((close + 1, false))
    }

    /// Walks a for header between the parens at `open`/`close`: the init segment may be a
    /// declaration, the other two are plain expressions.
    fn handle_for(&mut self, open: usize, close: usize) -> Result<usize, ()> {
        let mut semis: Vec<usize> = Vec::new();
        let mut depth = 0i32;
        let mut index = open + 1;
        while index < close {
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
            } else if self.punct(index, b';') && depth == 0 {
                semis.push(index);
            }
            index += 1;
        }
        if semis.len() != 2 {
            self.walk_expr(open + 1, close)?;
            return Ok(close + 1);
        }
        let first = self.sig(open + 1);
        if first < semis[0] && self.looks_like_declaration(first, semis[0]) {
            self.declaration(first, semis[0], true)?;
        } else {
            self.walk_expr(open + 1, semis[0])?;
        }
        self.walk_expr(semis[0] + 1, semis[1])?;
        self.walk_expr(semis[1] + 1, close)?;
        Ok(close + 1)
    }

    /// Emits the call reference for the word at `word_idx` and walks its arguments:
    /// a segment that is one identifier (optionally pointer-prefixed) is a value
    /// reference, anything else recurses. `getenv` with a string first argument also
    /// records an environment read.
    fn handle_call(&mut self, word_idx: usize, open: usize) -> Result<usize, ()> {
        let name = self.text_at(word_idx).to_owned();
        let close = self.matching(open, b'(', b')')?;
        let segments = self.segments(open + 1, close);
        let argc = segments
            .iter()
            .filter(|&&(seg_start, seg_end)| {
                (seg_start..seg_end).any(|index| {
                    !matches!(
                        self.tokens[index].kind,
                        Tok::LineComment | Tok::BlockComment
                    )
                })
            })
            .count();
        let qualifier = self.call_qualifier(word_idx)?;
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name: name.clone(),
            qualifier,
            byte: self.tokens[word_idx].start as usize,
            line: self.tokens[word_idx].line,
            arity: u8::try_from(argc).unwrap_or(NO_ARITY - 1),
        });
        self.note()?;
        if matches!(name.as_str(), "getenv" | "secure_getenv")
            && let Some(&(seg_start, seg_end)) = segments.first()
        {
            let mut only: Option<usize> = None;
            let mut count = 0usize;
            for index in seg_start..seg_end {
                if !matches!(
                    self.tokens[index].kind,
                    Tok::LineComment | Tok::BlockComment
                ) {
                    only = Some(index);
                    count += 1;
                }
            }
            if count == 1 && only.is_some_and(|index| self.tokens[index].kind == Tok::Str) {
                let index = only.unwrap_or_default();
                self.raw_envs.push(RawEnv {
                    text: self.text_at(index).to_owned(),
                    byte: self.tokens[word_idx].start as usize,
                    line: self.tokens[word_idx].line,
                });
            }
        }
        self.arg_list(open, close)?;
        Ok(close + 1)
    }

    /// Walks a call argument list between the parens at `open`/`close`: plain segments
    /// are value slots, the rest recurse. Also used for calls on a computed function
    /// (`(*fp)(...)`, `f()(...)`), whose argument list carries the same slots.
    fn arg_list(&mut self, open: usize, close: usize) -> Bail {
        let segments = self.segments(open + 1, close);
        let many = segments.len() > 1;
        for (seg_start, seg_end) in segments {
            if self.seg_bad(seg_start, seg_end, many) {
                return Err(());
            }
            if let Some(word) = self.seg_value_word(seg_start, seg_end) {
                self.push_ref(RefKind::Value, word)?;
            } else {
                self.walk_expr(seg_start, seg_end)?;
            }
        }
        Ok(())
    }

    /// Splits `[start, end)` into segments at commas on the top bracket level.
    fn segments(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut seg_start = start;
        let mut depth = 0i32;
        for index in start..end {
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
            } else if self.punct(index, b',') && depth == 0 {
                out.push((seg_start, index));
                seg_start = index + 1;
            }
        }
        out.push((seg_start, end));
        out
    }

    /// The word of a segment that is a plain value slot: one identifier, optionally
    /// behind a single `*` or `&`.
    fn seg_value_word(&self, start: usize, end: usize) -> Option<usize> {
        let mut first: Option<usize> = None;
        let mut second: Option<usize> = None;
        for index in start..end {
            if matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            ) {
                continue;
            }
            if first.is_none() {
                first = Some(index);
            } else if second.is_none() {
                second = Some(index);
            } else {
                return None;
            }
        }
        match (first, second) {
            (Some(word), None) if self.tokens[word].kind == Tok::Word => Some(word),
            (Some(star), Some(word))
                if self.tokens[word].kind == Tok::Word
                    && (self.punct(star, b'*') || self.punct(star, b'&')) =>
            {
                Some(word)
            }
            _ => None,
        }
    }

    /// Whether a segment opens with a designator (`.field =` or `[index] =`): its value
    /// sits in an initializer pair, which carries no direct value slot for `=`-preceded
    /// identifiers.
    fn seg_designated(&self, start: usize, end: usize) -> bool {
        let mut depth = 0i32;
        for index in start..end {
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
            } else if self.punct(index, b'=') && depth == 0 {
                return self
                    .prev_sig(index)
                    .is_some_and(|p| self.punct(p, b'.') || self.punct(p, b']'));
            }
        }
        false
    }

    /// Walks an initializer list at the `{` token: segments are value slots when plain,
    /// recursed otherwise.
    fn init_list(&mut self, open: usize) -> Result<usize, ()> {
        let close = self.matching(open, b'{', b'}')?;
        let segments = self.segments(open + 1, close);
        let many = segments.len() > 1;
        for (seg_start, seg_end) in segments {
            if self.seg_bad(seg_start, seg_end, many) {
                return Err(());
            }
            if let Some(word) = self.seg_value_word(seg_start, seg_end) {
                self.push_ref(RefKind::Value, word)?;
            } else {
                let assign_ok = !self.seg_designated(seg_start, seg_end);
                self.walk_expr_inner(seg_start, seg_end, assign_ok, usize::MAX)?;
            }
        }
        Ok(close + 1)
    }

    /// Walks a `sizeof(...)` operand: a type descriptor (keyword-led, or a word with a
    /// pointer star after it) emits type references; a plain expression operand (one
    /// identifier, a subscript, a parenthesized value) walks as an expression.
    fn sizeof_paren(&mut self, start: usize, end: usize) -> Bail {
        let first = self.sig(start);
        if first >= end {
            return Ok(());
        }
        let mut type_form = false;
        if self.tokens[first].kind == Tok::Word {
            let word = self.text_at(first);
            type_form = is_type_keyword(word)
                || is_qualifier_or_storage(word)
                || matches!(word, "struct" | "union" | "enum");
        }
        if !type_form {
            let mut seen_word = false;
            for index in start..end {
                if self.tokens[index].kind == Tok::Word {
                    seen_word = true;
                } else if seen_word && self.punct(index, b'*') {
                    type_form = true;
                    break;
                }
            }
        }
        if type_form {
            self.type_paren(start, end)
        } else {
            self.walk_expr(start, end)?;
            Ok(())
        }
    }

    /// Emits type references for the non-keyword words of a type list between parens
    /// (cast type and `_Alignof` operand): typedef names and struct tags.
    fn type_paren(&mut self, start: usize, end: usize) -> Bail {
        for index in start..end {
            if self.tokens[index].kind == Tok::Word && !is_keywordish(self.text_at(index)) {
                self.push_ref(RefKind::Type, index)?;
            }
        }
        Ok(())
    }

    /// Whether the paren group at `open`/`close` reads as a cast: only type words and
    /// abstract-declarator punctuation inside, an operand-start token after `)`, and no
    /// operand before `(`.
    fn is_cast_paren(&self, open: usize, close: usize) -> bool {
        if let Some(p) = self.prev_sig(open)
            && self.tokens[p].kind == Tok::Word
            && self.text_at(p) == "defined"
        {
            return false;
        }
        if let Some(p) = self.prev_sig(open) {
            // A cast whose operand is itself a cast (`(T)(U)x`): the previous `)`
            // closes a group whose content reads as a type list, so it is no
            // operand barrier. The following-group check below decides the pair.
            let cast_close = self.punct(p, b')')
                && self
                    .backward_match(p, b'(', b')')
                    .is_some_and(|o| self.content_typeish(o, p));
            if !cast_close && self.operand_end(p) {
                return false;
            }
        }
        let mut typeish = false;
        let mut words = 0usize;
        let mut has_type_keyword = false;
        let mut forced = false;
        for index in open + 1..close {
            match self.tokens[index].kind {
                Tok::Word => {
                    words += 1;
                    let word = self.text_at(index);
                    if is_control_word(word) {
                        return false;
                    }
                    if is_type_keyword(word) {
                        has_type_keyword = true;
                        typeish = true;
                    } else if matches!(word, "struct" | "union" | "enum") {
                        forced = true;
                        typeish = true;
                    } else if !is_keywordish(word) {
                        typeish = true;
                    }
                }
                Tok::Number => {}
                Tok::LineComment | Tok::BlockComment => {}
                Tok::Punct => {
                    if matches!(self.punct_byte(index), b'*' | b'[') {
                        forced = true;
                    }
                    if !matches!(
                        self.punct_byte(index),
                        b'*' | b'(' | b')' | b'[' | b']' | b','
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        if !typeish {
            return false;
        }
        // Content that cannot be a plain expression (declarator punctuation, a
        // struct/union/enum specifier, two or more words, or a lone type keyword)
        // forces the cast reading before a following `(`; a lone plain word reads
        // as a call target unless the inner group is itself a cast.
        let forced = forced || words > 1 || (words == 1 && has_type_keyword);
        let after = self.sig(close + 1);
        if after >= self.tokens.len() {
            return false;
        }
        match self.tokens[after].kind {
            Tok::Word => !is_control_word(self.text_at(after)),
            Tok::Number | Tok::Str | Tok::Rune => true,
            // A following `(` opens the cast operand: with type-only content that
            // cannot be an expression (`(char *)(x)`) this group is a cast; with a
            // lone word (`(T)(x)`) the grammar reads a call unless the inner group
            // is itself a cast with an operand after it (`(T)(U)x`).
            Tok::Punct if self.punct_byte(after) == b'(' => {
                if forced {
                    return true;
                }
                match self.matching(after, b'(', b')') {
                    Ok(close2) => self.is_cast_paren(after, close2),
                    Err(()) => false,
                }
            }
            // `+`, `-`, `*`, `&` after `)` read as binary continuations of a
            // parenthesized expression, never as a cast operand.
            Tok::Punct => matches!(self.punct_byte(after), b'!' | b'~'),
            _ => false,
        }
    }

    /// Whether the group's content alone reads as a type list, ignoring context:
    /// used when the recursive verdict cycles back to a group already on the stack.
    fn content_typeish(&self, open: usize, close: usize) -> bool {
        let mut typeish = false;
        for index in open + 1..close {
            match self.tokens[index].kind {
                Tok::Word => {
                    let word = self.text_at(index);
                    if is_control_word(word) {
                        return false;
                    }
                    if is_type_keyword(word)
                        || matches!(word, "struct" | "union" | "enum")
                        || !is_keywordish(word)
                    {
                        typeish = true;
                    }
                }
                Tok::Number | Tok::LineComment | Tok::BlockComment => {}
                Tok::Punct => {
                    if !matches!(
                        self.punct_byte(index),
                        b'*' | b'(' | b')' | b'[' | b']' | b','
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        typeish
    }
}

/// Grows the declaration's type-token byte range (storage and `typedef` excluded).
fn extend_type(range: &mut Option<(usize, usize)>, start: usize, end: usize) {
    if let Some(existing) = range {
        existing.1 = end;
    } else {
        *range = Some((start, end));
    }
}

/// Statement keywords that never carry a reference and never open a call.
fn is_control_word(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "while"
            | "for"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "return"
            | "goto"
            | "sizeof"
            | "break"
            | "continue"
            | "_Alignof"
            | "__alignof__"
            | "__alignof"
            | "_Atomic"
            | "_Generic"
    )
}

/// Words that are never plain identifiers in expression position.
fn is_keywordish(word: &str) -> bool {
    is_type_keyword(word)
        || is_qualifier_or_storage(word)
        || is_control_word(word)
        || matches!(
            word,
            "struct"
                | "union"
                | "enum"
                | "asm"
                | "__asm__"
                | "__asm"
                | "__attribute__"
                | "__declspec"
                | "_Pragma"
                | "defined"
        )
}

fn is_qualifier(word: &str) -> bool {
    matches!(
        word,
        "const"
            | "volatile"
            | "restrict"
            | "_Restrict"
            | "__restrict"
            | "__restrict__"
            | "__const"
            | "__const__"
            | "__volatile__"
            | "__extension__"
    )
}

fn is_qualifier_or_storage(word: &str) -> bool {
    is_qualifier(word)
        || matches!(
            word,
            "static"
                | "extern"
                | "auto"
                | "register"
                | "inline"
                | "__inline"
                | "__inline__"
                | "_Noreturn"
                | "_Thread_local"
                | "thread_local"
                | "__thread"
        )
}

/// The grammar's single-token `primitive_type` words (minus the sizing words `signed`,
/// `unsigned`, `long`, `short`, which form `sized_type_specifier` around a type): a
/// specifier sequence holding one of these plus another type word or specifier cannot
/// parse in the grammar, so the skim bails to the engine there.
fn is_primitive_word(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "char"
            | "int"
            | "float"
            | "double"
            | "void"
            | "_Bool"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "charptr_t"
            | "nullptr_t"
            | "max_align_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "char64_t"
    )
}

/// All type-keyword words of a specifier sequence, sizing words included.
fn is_type_keyword(word: &str) -> bool {
    matches!(
        word,
        "void"
            | "char"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "signed"
            | "unsigned"
            | "__signed__"
            | "_Bool"
            | "_Complex"
            | "bool"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "charptr_t"
            | "nullptr_t"
            | "max_align_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "char64_t"
    )
}

/// Whether a specifier sequence the skim accepted would not parse in the grammar
/// (exactly one type specifier may appear, modifiers around it): two type words, a
/// type word beside a primitive word, two primitives, or a struct/union/enum specifier
/// beside any other type.
fn spec_bail(type_words: usize, prim_words: usize, struct_specs: usize, kw_types: usize) -> bool {
    type_words > 1
        || prim_words > 1
        || (type_words >= 1 && prim_words >= 1)
        || struct_specs > 1
        || (struct_specs >= 1 && (type_words + prim_words + kw_types) > 0)
}

impl<'a> Skim<'a> {
    /// The leading comment block of the file, mirroring the engine's file doc.
    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in &self.tokens {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let text = token_text(self.src, token);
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
    /// rules for C: sorted definitions with parents, folded and filtered references
    /// (definition names and builtins drop out), value-reference dedup per scope,
    /// declaration and return bindings, struct fields and environment reads.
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
                // A node ending on its terminating newline (macro definitions)
                // reports the following row as its end line.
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
        // References: fold by name byte under the engine priority, then filter.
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
        let local_functions: std::collections::HashSet<&str> = symbols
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
        let mut seen_values: std::collections::HashSet<(&str, Option<&str>, Option<u32>)> =
            std::collections::HashSet::new();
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
        self.raw_fields.sort_by_key(|field| field.position);
        for field in &self.raw_fields {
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
        for env in &self.raw_envs {
            if env.text.is_empty() {
                continue;
            }
            facts_envs.push(EnvRead {
                name: env
                    .text
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or(&env.text)
                    .into(),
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

#[cfg(all(test, feature = "lang-c"))]
#[allow(clippy::expect_used)]
mod tests {
    use super::super::support::first_difference;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a C file: platform-macro
    /// mask, grammar pack, SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::C, path, Some(&masked))
                .expect("C pack");
        let post_parse = Some(crate::extract::sql::post_parse as engine::PostParse);
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            &masked,
            false,
            post_parse,
        )
    }

    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::C, path, Some(&masked))
                .expect("C pack");
        let Some(fast) = super::extract(path, &masked, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(diff) => Err(diff),
        }
    }

    const MATCH_FIXTURES: &[&str] = &[
        "int add(void);\nint counter = 0;\nstatic unsigned long total;\n",
        "struct Empty {};\n",
        "enum Color { RED, GREEN = 2, BLUE };\n",
        "typedef int Count;\ntypedef char *Name;\n",
        "#include <stdio.h>\n#include \"local.h\"\n#define LIMIT 42\n#define MAX(a, b) ((a) > (b) ? (a) : (b))\n",
        "mytype make(void) {}\nint plain(void) {}\n",
        "struct Point {};\nstruct Point origin;\n",
        "extern int errno;\nconst char *label = \"x\";\n",
        "unsigned long hash(void);\n",
        "int add(int a, char *b);\nint sub(int a, int b) {}\n",
        "typedef struct {} Hidden;\n",
        "int f(void) { return 1; }\n",
        "int f(int x) { return x; }\n",
        "int calls(void) { sink(1); }\n",
        "struct S { int field; char *label; unsigned flags : 3; };\n",
        "int f(void) { int x = 1; return x + 2; }\n",
        "int g(int a) { if (a > 0) { return a; } return -a; }\n",
        "char *env(void) { return getenv(\"HOME\"); }\n",
        "struct S { int field; };\nint use(void) { struct S s; return s.field; }\n",
        "int arr(void) { int t[] = {1, 2}; return t[0]; }\n",
        "int a, b = 2, *p;\n",
        "static const int tbl[] = {1, 2};\n",
        "int f(void) { int x = 1, y = 2; return x + y; }\n",
        "typedef int A, *B;\n",
        "struct S { int a, b; };\n",
        "struct S { int f; };\nint h(struct S *s) { return s->f(); }\n",
        "// Doc sentence here. Second sentence.\nint documented;\n",
        "/* Multi\n   line doc. */\nint x;\n",
        "// Unrelated.\n\nint y;\n",
        "size_t f(void) {}\nsize_t counted;\n",
        "int f(void) { int get = 1; return get ? 2 : 3; }\n",
        "int f(void) { int mask = 0; mask <<= 1; return mask; }\n",
        "int f(int a) { return a > 0 && a < 9; }\n",
        "#define LONG_MACRO(a) \\\n  ((a) + 1)\nint after;\n",
        "#define TRAIL 1 /* trailing */\nint after;\n",
        "void f(void) { int x = sizeof(FOO); }\n",
        "void f(void) { int x = sizeof(struct S *); }\n",
        "void f(void) { int x = sizeof(FOO *); }\n",
        "int f(void) { return cast(FOO, 1); }\n",
        "void f(void) { int y = (T)(U)x; }\n",
        "void f(void) { int y = (T)(x); }\n",
        "void f(void) { g((char *)(blk + 1)); }\n",
        "void f(void) { g(D, int, X); }\n",
        "void f(void) { g(D, unsigned, X); }\n",
        "void f(void) { goto done; done: return; }\n",
        "void f(void) { return int; }\n",
        "void f(void) { int y = x + int; }\n",
        "typedef void (*Pfunc)(void);\n",
        "const char *(f) (lua_State *L, int idx);\n",
        "void f(void) { le *= 2; }\n",
    ];

    const BAIL_FIXTURES: &[&str] = &[
        "int café;\n",
        "FOO int f(void) {}\n",
        "int f(void) { return FOO BAR; }\n",
        "void f(void) { g(D, unsigned short, X); }\n",
        "void f(void) { g(D, const int, X); }\n",
        "lua_State *(f) (void) { return 0; }\n",
        "void (*f) (void);\n",
    ];

    #[test]
    fn differential_oracle_c_fixtures_match() {
        let mut diffs = Vec::new();
        for (index, source) in MATCH_FIXTURES.iter().enumerate() {
            match check("fixture.c", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => diffs.push(format!("fixture {index}: unexpected bail")),
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn differential_oracle_c_fixtures_bail() {
        let mut diffs = Vec::new();
        for (index, source) in BAIL_FIXTURES.iter().enumerate() {
            match check("fixture.c", source.as_bytes()) {
                Ok(true) => diffs.push(format!("fixture {index}: skim matched, expected bail")),
                Ok(false) => {}
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    fn corpus_c_files() -> Vec<PathBuf> {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let clone_root = manifest.join("research/corpora/lua");
        let root = if clone_root.is_dir() {
            Some(clone_root)
        } else {
            let snapshots = manifest.join(".cache/corpus-snapshots");
            std::fs::read_dir(&snapshots).ok().and_then(|entries| {
                let mut found = None;
                for entry in entries.flatten() {
                    let candidate = entry.path().join("source/source");
                    if candidate.join("lapi.c").is_file() || candidate.join("src/lapi.c").is_file()
                    {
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
                    walk(&path, out);
                } else if matches!(path.extension().and_then(|e| e.to_str()), Some("c" | "h")) {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&root, &mut files);
        files.sort();
        files
    }

    #[test]
    fn differential_oracle_c_corpus_sample() {
        let files: Vec<PathBuf> = corpus_c_files().into_iter().take(48).collect();
        let mut diffs = Vec::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            if let Err(diff) = check(&name, &source) {
                diffs.push(diff);
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    #[ignore = "full C corpus differential (68 files), run explicitly"]
    fn differential_oracle_c_corpus_full() {
        let files = corpus_c_files();
        let mut identical = 0usize;
        let mut diffs = Vec::new();
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let name = path.to_string_lossy().into_owned();
            match check(&name, &source) {
                Ok(true) => identical += 1,
                Ok(false) => {}
                Err(diff) => diffs.push(diff),
            }
        }
        let total = files.len();
        let bail = total - identical - diffs.len();
        eprintln!(
            "c differential: {total} files, {identical} identical, {bail} bail ({:.1}%), {} diffs shown",
            if total > 0 {
                bail as f64 * 100.0 / total as f64
            } else {
                0.0
            },
            diffs.len()
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }
}
