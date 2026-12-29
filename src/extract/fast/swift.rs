//! Swift without a syntax tree: a parser by recursive descent over the tokens. It states the
//! facts of the tree-sitter engine (`queries/swift.scm`) or gives up; where the grammar is wrong,
//! it follows the language. The oracle in this file proves both over fixtures, mutations and the
//! swift-argument-parser corpus.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts::{
    self, Coverage, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE, Ref, RefKind,
    SourceIdentity, SourceIdentityKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap as HashMap, FastSet as HashSet};
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// More facts than any source file of the size limit holds.
const MAX_MATCHES: usize = 4_000_000;

type Bail<T> = Result<T, ()>;

/// Extracts Swift facts without a syntax tree, or returns `None` (bail) for the engine path.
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
    let mut toks: Vec<Token> = Lexer::new_sw(source).collect();
    if let Some(bad) = toks.iter().find(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let sig: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter(|(_, token)| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .map(|(index, _)| index)
        .collect();
    if !valid_tokens(text, &toks, &sig) {
        return None;
    }
    toks.push(Token {
        kind: Tok::Punct,
        start: source.len() as u32,
        end: source.len() as u32,
        line: toks.last().map_or(1, |token| token.line),
        bad: false,
    });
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
        refs: HashMap::default(),
        bindings: Vec::new(),
        imports: Vec::new(),
        impl_owner: Vec::new(),
        fields: Vec::new(),
        emitted: Vec::new(),
        conditions: 0,
        no_closure: false,
        compared: false,
        depth: 0,
        param_labels: Vec::new(),
        param_defaulted: Vec::new(),
    };
    if skim.parse_file().is_err() {
        super::given_up(
            skim.sig
                .get(skim.pos)
                .map_or(u32::MAX, |&token| toks[token].start),
        );
        return None;
    }
    let total = skim.defs.len()
        + skim.refs.len()
        + skim.bindings.len()
        + skim.fields.len()
        + skim.imports.len();
    if total > MAX_MATCHES {
        return None;
    }
    let mut parsed = skim.assemble();
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

/// Whether the brackets close, and numbers, names and texts have a form that the language knows.
fn valid_tokens(text: &str, toks: &[Token], sig: &[usize]) -> bool {
    let mut stack: Vec<u8> = Vec::new();
    // The signs in front of the texts whose expressions are open.
    let mut texts: Vec<usize> = Vec::new();
    for &index in sig {
        let token = &toks[index];
        super::given_up(token.start);
        let slice = text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default();
        let valid = match token.kind {
            Tok::Number => swift_number_valid(slice),
            Tok::Word => {
                if slice.find('$').is_some_and(|at| at > 0) {
                    // `_$observationRegistrar` of a macro
                    super::beyond_grammar();
                }
                word_valid(slice)
            }
            Tok::Str => {
                let hashes = if slice.starts_with(')') {
                    texts.pop().unwrap_or(0)
                } else {
                    slice.bytes().take_while(|&byte| byte == b'#').count()
                };
                if opens_expression(slice) {
                    texts.push(hashes);
                }
                swift_string_escapes_valid(slice, hashes)
            }
            Tok::Punct => match slice.as_bytes() {
                [open @ (b'(' | b'[' | b'{')] => {
                    stack.push(*open);
                    true
                }
                b")" => stack.pop() == Some(b'('),
                b"]" => stack.pop() == Some(b'['),
                b"}" => stack.pop() == Some(b'{'),
                b"$" => false,
                _ => true,
            },
            _ => true,
        };
        if !valid {
            return false;
        }
    }
    stack.is_empty()
}

/// The expressions of a text go on behind this part of it.
fn opens_expression(text: &str) -> bool {
    text.strip_suffix('(')
        .is_some_and(|rest| rest.trim_end_matches('#').ends_with('\\'))
}

/// Whether each backslash with `hashes` signs behind it spells an escape, `\(` or `\u{hex}`.
fn swift_string_escapes_valid(text: &str, hashes: usize) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        let mut after = index + 1;
        let mut run = 0usize;
        while bytes.get(after) == Some(&b'#') {
            run += 1;
            after += 1;
        }
        if hashes > 0 && run != hashes {
            index += 1;
            continue;
        }
        // Blanks may stand between the backslash and the end of the line that it joins.
        let blanks = bytes[after..]
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        if matches!(bytes.get(after + blanks), Some(b'\n' | b'\r')) {
            after += blanks;
        }
        match bytes.get(after) {
            Some(b'0' | b'\\' | b't' | b'n' | b'r' | b'"' | b'\'' | b'(' | b'\n') => {
                index = after + 1;
            }
            Some(b'\r') if bytes.get(after + 1) == Some(&b'\n') => {
                index = after + 2;
            }
            Some(b'u') => {
                if bytes.get(after + 1) != Some(&b'{') {
                    return false;
                }
                let mut hex_end = after + 2;
                let hex_start = hex_end;
                while matches!(bytes.get(hex_end), Some(byte) if byte.is_ascii_hexdigit()) {
                    hex_end += 1;
                }
                if hex_end == hex_start || bytes.get(hex_end) != Some(&b'}') {
                    return false;
                }
                index = hex_end + 1;
            }
            _ => return false,
        }
    }
    true
}

/// `1_000`, `0xFF`, `0x1.8p3`, `2.5e3` or a version such as `10.15.4`; the sign and digits of
/// `1e-3` can be the next tokens.
fn swift_number_valid(text: &str) -> bool {
    let digits = |part: &str, radix: u32| {
        part.starts_with(|ch: char| ch.is_digit(radix))
            && part.ends_with(|ch: char| ch.is_digit(radix))
            && part.chars().all(|ch| ch == '_' || ch.is_digit(radix))
    };
    let real = |text: &str, radix: u32, exponent: [char; 2]| {
        let (mantissa, exponent) = text.split_once(exponent).unwrap_or((text, "0"));
        (exponent.is_empty() || digits(exponent, 10))
            && mantissa.split('.').all(|part| digits(part, radix))
    };
    match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => real(&text[2..], 16, ['p', 'P']),
        [b'0', b'o' | b'O', ..] => digits(&text[2..], 8),
        [b'0', b'b' | b'B', ..] => digits(&text[2..], 2),
        _ => real(text, 10, ['e', 'E']),
    }
}

/// A Swift identifier token: backtick-quoted (non-empty inside), or a Unicode
/// letter/underscore start followed by letters, digits and underscores.
fn word_valid(text: &str) -> bool {
    if let Some(inner) = text.strip_prefix('`') {
        return inner.len() > 1 && inner.ends_with('`') && !inner[..inner.len() - 1].contains('`');
    }
    if let Some(rest) = text.strip_prefix('$') {
        // `$0` and `$text`
        let numbered = rest.starts_with(|ch: char| ch.is_ascii_digit());
        return !rest.is_empty()
            && rest
                .chars()
                .all(|ch| ch.is_ascii_digit() || !numbered && (ch == '_' || ch.is_alphanumeric()));
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| matches!(ch, '_' | '$') || ch.is_alphanumeric())
}

#[derive(Clone)]
struct RawDef {
    start: usize,
    end: usize,
    name: String,
    kind: SymKind,
    name_byte: usize,
    body_start: Option<usize>,
    doc: String,
    /// Extension (`impl`) target when the definition sits inside one.
    owner: Option<String>,
    /// Direct `user_type` return type segment texts for the empty-name
    /// return bindings (one per path segment identifier).
    ret_types: Vec<String>,
    /// Labeled-call source identity (`name(label:...)`) for functions and
    /// initializers with parameters.
    identity: Option<String>,
}

struct RawRef {
    kind: RefKind,
    name: Name,
    qualifier: Option<Name>,
    arity: u8,
    identity: Option<String>,
}

struct RawBinding {
    position: usize,
    name: String,
    type_name: String,
    declared: bool,
    call: bool,
    ret: bool,
}

struct RawField {
    position: usize,
    name: String,
    type_name: String,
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
    imports: Vec<Import>,
    /// Stack of enclosing extension targets, innermost last.
    impl_owner: Vec<String>,
    fields: Vec<RawField>,
    /// References in reading order; `fold` keeps the best one of each place.
    emitted: Vec<(usize, RawRef)>,
    /// `#if` without its `#endif` in the current braces.
    conditions: usize,
    /// A `{` opens the body of a statement and no closure.
    no_closure: bool,
    /// The second operand of an operator is read.
    compared: bool,
    depth: usize,
    /// Labels and defaulted flags of the most recently parsed parameter
    /// list, for the labeled source identity of the enclosing declaration.
    param_labels: Vec<String>,
    param_defaulted: Vec<bool>,
}

impl<'a> Skim<'a> {
    fn tok(&self, index: usize) -> &'a Token {
        match self.sig.get(index) {
            Some(token_index) => &self.toks[*token_index],
            None => &self.toks[self.toks.len() - 1],
        }
    }

    fn text_of(&self, index: usize) -> &'a str {
        let token = self.tok(index);
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn byte_of(&self, index: usize) -> usize {
        self.tok(index).start as usize
    }

    fn end_of(&self, index: usize) -> usize {
        self.tok(index).end as usize
    }

    fn line_at(&self, byte: usize) -> u32 {
        self.line_starts.partition_point(|&start| start <= byte) as u32
    }

    /// Whether a newline separates token `index` from the previous one.
    fn gap_before(&self, index: usize) -> bool {
        index > 0
            && index < self.sig.len()
            && self.tok(index).line
                > self.line_at(
                    self.end_of(index - 1)
                        .saturating_sub(1)
                        .max(self.byte_of(index - 1)),
                )
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        index < self.sig.len() && self.tok(index).kind == Tok::Word && self.text_of(index) == word
    }

    fn punct_is(&self, index: usize, byte: u8) -> bool {
        index < self.sig.len()
            && self.tok(index).kind == Tok::Punct
            && self.text.as_bytes().get(self.byte_of(index)) == Some(&byte)
    }

    fn priority(kind: RefKind) -> u8 {
        match kind {
            RefKind::Inherit | RefKind::Implement => 3,
            RefKind::Call => 2,
            RefKind::Value => 0,
            _ => 1,
        }
    }

    fn emit_ref(
        &mut self,
        kind: RefKind,
        index: usize,
        qualifier: Option<String>,
        arity: u8,
        identity: Option<String>,
    ) {
        self.emitted.push((
            self.byte_of(index),
            RawRef {
                kind,
                name: self.text_of(index).into(),
                qualifier: qualifier.map(Into::into),
                arity,
                identity,
            },
        ));
    }

    /// The best reference of each place, as the engine folds them.
    fn fold(&mut self) {
        for (byte, reference) in std::mem::take(&mut self.emitted) {
            match self.refs.entry(byte) {
                std::collections::hash_map::Entry::Occupied(mut known) => {
                    if Self::priority(reference.kind) >= Self::priority(known.get().kind) {
                        known.insert(reference);
                    }
                }
                std::collections::hash_map::Entry::Vacant(place) => {
                    place.insert(reference);
                }
            }
        }
    }

    /// Engine `doc_comment` over tokens: comments directly above the
    /// definition, after the previous significant token, on contiguous lines.
    fn doc_for(&self, start: usize, sig_index: usize) -> String {
        let mut expected = self.line_at(start);
        let lo = if sig_index == 0 {
            0
        } else {
            self.sig[sig_index - 1] + 1
        };
        let hi = self.sig[sig_index.min(self.sig.len().saturating_sub(1))];
        let mut comments: Vec<String> = Vec::new();
        for token in self.toks[lo..hi].iter().rev() {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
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
            if !crate::extract::engine::trails_code(
                self.text.as_bytes(),
                cstart,
                end_line,
                expected,
            ) {
                comments.push(super::strip_comment(text));
            }
            expected = self.line_at(cstart);
        }
        comments.reverse();
        facts::first_sentence(&comments.join(" "))
    }

    /// Engine `file_doc`: leading comments before the first significant token.
    fn file_doc(&self) -> String {
        let hi = self.sig.first().copied().unwrap_or(self.toks.len());
        let mut lines: Vec<String> = Vec::new();
        for token in &self.toks[..hi] {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                continue;
            }
            let text = self
                .text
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

    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let ranges: Vec<(usize, usize)> =
            self.defs.iter().map(|def| (def.start, def.end)).collect();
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
        for (index, def) in self.defs.iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && (def.owner.is_some() || parent_is_type) && !parent_is_fn {
                kind = SymKind::Method;
            }
            kinds.push(kind);
            let owner = match &def.owner {
                // A type written in an extension has its members itself.
                Some(owner) if !parent_is_type => owner.clone(),
                _ => match (kind == SymKind::Method && parent_is_type, parent) {
                    (true, Some(p)) => self.defs[p].name.clone(),
                    _ => String::new(),
                },
            };
            let node_text = self.text.get(def.start..def.end).unwrap_or_default();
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
            let raw = match def.body_start {
                Some(body) => self.text.get(def.start..body).unwrap_or_default(),
                None => engine::first_header(self.text.get(def.start..def.end).unwrap_or_default()),
            };
            let raw = engine::without_comments(raw);
            let trimmed = engine::tidy_brackets(&facts::normalize_space(&raw))
                .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                .trim_end_matches(" =")
                .to_owned();
            let signature = facts::clip(
                &engine::compact_parameters(&format!("{prefix}{trimmed}"), &def.name, 160),
                160,
            );
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.clone().into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: if def.kind == SymKind::Alias {
                    self.line_at(def.name_byte)
                } else {
                    self.line_at(def.start)
                },
                end_line: self.line_at(def.end.saturating_sub(1).max(def.start)),
                signature: signature.into(),
                doc: def.doc.clone().into(),
                terms: String::new().into(),
                exported,
                flags,
            });
        }
        // Return bindings (empty name) for functions with a captured direct
        // user_type return type; scope is the function definition itself.
        for def in &self.defs {
            for ret in &def.ret_types {
                let type_name = engine::result_type(self.path, ret);
                if !type_name.is_empty() {
                    self.bindings.push(RawBinding {
                        position: def.start,
                        name: String::new(),
                        type_name,
                        declared: true,
                        call: false,
                        ret: true,
                    });
                }
            }
        }
        let def_name_bytes: HashSet<usize> = self.defs.iter().map(|def| def.name_byte).collect();
        let local_fns: HashSet<&str> = symbols
            .iter()
            // `struct Error {}` of a validator, `Error(names)` creates it.
            .filter(|symbol| symbol.kind == Some(SymKind::Fn) || symbol.kind().is_type())
            .map(|symbol| symbol.name.as_ref())
            .collect();
        // `fatalError(text, at: 1)` can be a method of the class.
        let own_methods: HashSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Method))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut refs: Vec<(Ref, Option<String>)> = Vec::new();
        for (byte, raw) in &self.refs {
            if def_name_bytes.contains(byte) {
                continue;
            }
            if raw.qualifier.is_none()
                && (self.hooks.builtin)(&raw.name)
                && !local_fns.contains(raw.name.as_str())
                && !(raw.kind == RefKind::Call && own_methods.contains(raw.name.as_str()))
            {
                continue;
            }
            refs.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope: scope_of(*byte),
                    line: self.line_at(*byte),
                    byte: u32::try_from(*byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                },
                raw.identity.clone(),
            ));
        }
        refs.sort_by(|a, b| {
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
        let mut source_identities: Vec<SourceIdentity> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            if let Some(identity) = &def.identity
                && let Ok(index) = u32::try_from(index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Symbol,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        for (index, (_, identity)) in refs.iter().enumerate() {
            if let Some(identity) = identity
                && let Ok(index) = u32::try_from(index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Reference,
                    index,
                    identity: identity.clone(),
                });
            }
        }
        source_identities.sort_unstable_by_key(|entry| (entry.kind, entry.index));
        let refs: Vec<Ref> = refs.into_iter().map(|(reference, _)| reference).collect();
        let mut bindings: Vec<crate::domain::facts::Binding> = Vec::new();
        for raw in &self.bindings {
            if raw.type_name.is_empty() {
                continue;
            }
            let scope = scope_of(raw.position);
            if raw.ret && scope.is_none() {
                continue;
            }
            bindings.push(crate::domain::facts::Binding {
                scope,
                name: raw.name.clone().into(),
                type_name: if raw.call {
                    format!("{}()", raw.type_name).into()
                } else {
                    raw.type_name.clone().into()
                },
                line: if raw.ret {
                    scope.map_or(0, |s| symbols[s as usize].line)
                } else {
                    self.line_at(raw.position)
                },
                visibility: None,
                value_byte: if raw.ret {
                    NO_BYTE
                } else {
                    u32::try_from(raw.position).unwrap_or(NO_BYTE)
                },
                declared: raw.declared,
            });
        }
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
        let mut raw_fields: Vec<&RawField> = self.fields.iter().collect();
        raw_fields.sort_by_key(|field| field.position);
        let mut grouped: Vec<Fields> = Vec::new();
        for field in raw_fields {
            let Some(mut owner) = scope_of(field.position) else {
                continue;
            };
            while !kinds[owner as usize].is_type() {
                match parents[owner as usize] {
                    Some(parent) => owner = u32::try_from(parent).unwrap_or(u32::MAX),
                    None => break,
                }
            }
            if !kinds[owner as usize].is_type() {
                continue;
            }
            match grouped.iter_mut().find(|group| group.owner == owner) {
                Some(group) => {
                    group.names.push(FieldName::Text(field.name.clone()));
                    group.types.push(field.type_name.clone());
                }
                None => grouped.push(Fields {
                    owner,
                    names: vec![FieldName::Text(field.name.clone())],
                    types: vec![field.type_name.clone()],
                }),
            }
        }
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
                fields: grouped,
                coverage: Coverage::Complete,
                source_identities: (!source_identities.is_empty())
                    .then(|| source_identities.into_boxed_slice()),
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

/// What a binding or an inheritance clause needs to know about a type.
struct TypeInfo {
    /// `Outer.Inner<T>`, also with `!` or `...` behind it: a plain path.
    direct: bool,
    start: usize,
    /// The token behind the path.
    end: usize,
    /// The names of the path with the count of their arguments.
    segments: Vec<(usize, u8)>,
}

/// Where a declaration stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    File,
    Type,
    Enum,
    Protocol,
    Local,
}

/// What an expression is, as far as the places that read it need to know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Name(usize),
    /// `object.name` or `object?.name` of a plain name.
    Part(usize, usize),
    /// `make(..)`, `make[..]` or `make { .. }` of a plain name.
    Call(usize),
    Other,
}

const MAX_DEPTH: usize = 200;

/// Everything after an attempt that did not fit is taken back.
struct Mark {
    pos: usize,
    defs: usize,
    bindings: usize,
    emitted: usize,
}

/// `object.part.name` while it is read.
struct Chain {
    /// The byte where the text of the receiver starts.
    start: usize,
    /// The byte of the last dot.
    dot: Option<usize>,
    /// The name that a call calls.
    called: Option<usize>,
    /// The names of `Outer.Inner`, as long as nothing else was read.
    names: Vec<usize>,
    /// A `{` can be a closure for it.
    closes: bool,
    /// `.big.row`: the type in front is unknown, so nothing says what a call calls.
    implied: bool,
}

/// Declaration modifiers in front of a declaration.
const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "fileprivate",
    "internal",
    "open",
    "package",
    "final",
    "static",
    "class",
    "override",
    "mutating",
    "nonmutating",
    "convenience",
    "required",
    "weak",
    "unowned",
    "lazy",
    "optional",
    "indirect",
    "prefix",
    "postfix",
    "infix",
    "nonisolated",
    "isolated",
    "consuming",
    "borrowing",
    "sending",
    "dynamic",
    "distributed",
    "async",
    "__consuming",
];

/// Words in front of a type.
const TYPE_WORDS: &[&str] = &[
    "some",
    "any",
    "inout",
    "borrowing",
    "consuming",
    "sending",
    "isolated",
    "nonisolated",
    "repeat",
    "each",
    "__owned",
    "__shared",
    "_const",
];

/// Words that no expression, pattern or name can start with.
fn is_keyword(text: &str) -> bool {
    matches!(
        text,
        "as" | "associatedtype"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "continue"
            | "default"
            | "defer"
            | "deinit"
            | "do"
            | "else"
            | "enum"
            | "extension"
            | "fallthrough"
            | "fileprivate"
            | "for"
            | "func"
            | "guard"
            | "if"
            | "import"
            | "in"
            | "init"
            | "inout"
            | "internal"
            | "is"
            | "let"
            | "private"
            | "protocol"
            | "public"
            | "repeat"
            | "rethrows"
            | "return"
            | "static"
            | "struct"
            | "subscript"
            | "switch"
            | "throw"
            | "throws"
            | "try"
            | "typealias"
            | "var"
            | "where"
            | "while"
    )
}

fn is_operator_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'/' | b'='
            | b'-'
            | b'+'
            | b'!'
            | b'*'
            | b'%'
            | b'<'
            | b'>'
            | b'&'
            | b'|'
            | b'^'
            | b'?'
            | b'~'
    )
}

impl<'a> Skim<'a> {
    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            defs: self.defs.len(),
            bindings: self.bindings.len(),
            emitted: self.emitted.len(),
        }
    }

    fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.defs.truncate(mark.defs);
        self.bindings.truncate(mark.bindings);
        self.emitted.truncate(mark.emitted);
    }

    fn at(&self, byte: u8) -> bool {
        self.punct_is(self.pos, byte)
    }

    fn at_word(&self, word: &str) -> bool {
        self.word_is(self.pos, word)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.at(byte);
        self.pos += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.at_word(word);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Bail<()> {
        self.eat(byte).then_some(()).ok_or(())
    }

    fn is_word(&self, index: usize) -> bool {
        index < self.sig.len() && self.tok(index).kind == Tok::Word
    }

    fn is_name(&self, index: usize) -> bool {
        self.is_word(index) && !is_keyword(self.text_of(index))
    }

    fn name(&mut self) -> Bail<usize> {
        let index = self.pos;
        self.is_name(index).then_some(()).ok_or(())?;
        self.pos += 1;
        Ok(index)
    }

    /// No blank stands in front of token `index`.
    fn adjacent(&self, index: usize) -> bool {
        index > 0 && index < self.sig.len() && self.end_of(index - 1) == self.byte_of(index)
    }

    /// The operator of these bytes stands at `index` without a gap.
    fn glued(&self, index: usize, operator: &str) -> bool {
        operator.bytes().enumerate().all(|(offset, byte)| {
            self.punct_is(index + offset, byte) && (offset == 0 || self.adjacent(index + offset))
        })
    }

    fn eat_glued(&mut self, operator: &str) -> bool {
        let found = self.glued(self.pos, operator);
        self.pos += if found { operator.len() } else { 0 };
        found
    }

    /// `=` alone.
    fn eat_equals(&mut self) -> bool {
        self.at(b'=')
            && self.operator_end(self.pos) == self.pos + 1
            && self.adjacent(self.pos) == self.adjacent(self.pos + 1)
            && self.eat(b'=')
    }

    /// The token behind the operator that starts at `index`; `index` when none starts there.
    fn operator_end(&self, index: usize) -> usize {
        let dotted = self.punct_is(index, b'.') && self.glued(index, "..");
        let mut end = index;
        while end < self.sig.len()
            && self.tok(end).kind == Tok::Punct
            && (end == index || self.adjacent(end))
        {
            let byte = self.text.as_bytes()[self.byte_of(end)];
            if !is_operator_byte(byte) && !(dotted && byte == b'.') {
                break;
            }
            end += 1;
        }
        end
    }

    /// Nothing that an operator could work on follows at `index`.
    fn closes(&self, index: usize) -> bool {
        index >= self.sig.len()
            || self.tok(index).kind == Tok::Str && self.text_of(index).starts_with(')')
            || b")]},;:".iter().any(|&byte| self.punct_is(index, byte))
    }

    /// The operator from `index` to `end` stands between two operands.
    fn is_binary(&self, index: usize, end: usize) -> bool {
        let left = self.adjacent(index);
        let right = self.adjacent(end) && !self.closes(end);
        // `start...` at the end of a line has no upper bound.
        let open = self.operator(index, end) == "..." && self.gap_before(end);
        left == right || left && !self.closes(end) && !open
    }

    fn operator(&self, index: usize, end: usize) -> &'a str {
        &self.text[self.byte_of(index)..self.end_of(end - 1)]
    }

    /// `1...`, `row!` or an operator of a library, and none that needs a second operand.
    fn is_postfix(&self, index: usize, end: usize) -> bool {
        let operator = self.operator(index, end);
        operator == "!"
            || operator.len() > 1
                && ![
                    "==", "!=", "<=", ">=", "&&", "||", "??", "===", "!==", "+=", "-=", "*=", "/=",
                    "%=", "->", "..<",
                ]
                .contains(&operator)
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

    /// Reads with `{` as a closure, or as the start of the body of `if`, `for` and the like.
    fn with_closures<T>(
        &mut self,
        closures: bool,
        read: impl FnOnce(&mut Self) -> Bail<T>,
    ) -> Bail<T> {
        let outer = std::mem::replace(&mut self.no_closure, !closures);
        let result = read(self);
        self.no_closure = outer;
        result
    }

    /// Index just past the bracket matching the opener at `index`.
    fn balance_end(&self, index: usize) -> Option<usize> {
        let mut depth = 0usize;
        for at in index..self.sig.len() {
            if self.tok(at).kind != Tok::Punct {
                continue;
            }
            match self.text.as_bytes()[self.byte_of(at)] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                _ if depth == 0 => return None,
                _ => {}
            }
        }
        None
    }

    fn skip_balanced(&mut self) -> Bail<()> {
        self.pos = self.balance_end(self.pos).ok_or(())?;
        Ok(())
    }

    /// Whether a statement can end in front of the current token: a line break that the next
    /// token does not continue.
    fn broken(&self) -> bool {
        let index = self.pos;
        if index >= self.sig.len() {
            return true;
        }
        if !self.gap_before(index) {
            return false;
        }
        match self.tok(index).kind {
            Tok::Punct => match self.text.as_bytes()[self.byte_of(index)] {
                b'.' => self.glued(index, "..") && self.adjacent(self.operator_end(index)),
                b'{' | b',' | b':' | b'?' | b'=' => false,
                byte if is_operator_byte(byte) => self.adjacent(self.operator_end(index)),
                _ => true,
            },
            Tok::Word => !matches!(
                self.text_of(index),
                "as" | "is" | "where" | "else" | "catch" | "throws" | "rethrows"
            ),
            _ => true,
        }
    }

    /// The end of a statement: `;`, a line break or the closing brace.
    fn end_statement(&mut self) -> Bail<()> {
        if self.at(b';') && (!self.adjacent(self.pos) || self.punct_is(self.pos + 1, b'(')) {
            super::beyond_grammar();
        }
        if self.eat(b';') || self.at(b'}') || self.broken() || self.punct_is(self.pos - 1, b';') {
            return Ok(());
        }
        Err(())
    }

    // ---- types ----

    fn a_type(&mut self) -> Bail<TypeInfo> {
        self.deeper(Self::one_type)
    }

    fn starts_type(&self, index: usize) -> bool {
        self.is_name(index)
            || self.word_is(index, "repeat")
            || self.word_is(index, "inout")
            || b"([@~".iter().any(|&byte| self.punct_is(index, byte))
    }

    fn one_type(&mut self) -> Bail<TypeInfo> {
        let mut direct = true;
        loop {
            if self.at(b'@') {
                self.attribute(true)?;
                direct = false;
            } else if self.is_word(self.pos)
                && TYPE_WORDS.contains(&self.text_of(self.pos))
                && self.starts_type(self.pos + 1)
            {
                self.pos += 1;
                direct = false;
            } else if self.at_word("nonisolated") && self.punct_is(self.pos + 1, b'(') {
                self.pos += 1;
                self.skip_balanced()?;
                direct = false;
            } else if self.eat(b'~') {
                direct = false;
            } else {
                break;
            }
        }
        let start = self.pos;
        let mut segments = Vec::new();
        if self.eat(b'[') {
            direct = false;
            if self.tok(self.pos).kind == Tok::Number && self.word_is(self.pos + 1, "of") {
                self.pos += 2;
            }
            self.a_type()?;
            if self.eat(b':') {
                self.a_type()?;
            }
            self.expect(b']')?;
        } else if self.eat(b'(') {
            direct = false;
            while !self.eat(b')') {
                self.type_item()?;
                if !self.eat(b',') {
                    self.expect(b')')?;
                    break;
                }
            }
        } else {
            self.type_path(&mut segments, false)?;
        }
        let end = self.pos;
        loop {
            if self.at(b'?') && self.adjacent(self.pos) {
                direct = false;
                self.pos += 1;
            } else if self.at(b'!') && self.adjacent(self.pos) && !self.glued(self.pos, "!=") {
                self.pos += 1;
            } else if self.at(b'.')
                && self.adjacent(self.pos)
                && self.is_word(self.pos + 1)
                && (segments.is_empty()
                    || matches!(self.text_of(self.pos + 1), "Type" | "Protocol"))
            {
                // `(any Face).Type`, `Row?.Type`, `[Row].Index`
                direct = false;
                self.pos += 1;
                if !matches!(
                    self.text_of(self.pos),
                    "Type" | "Protocol" | "self" | "init"
                ) {
                    self.emit_ref(RefKind::Type, self.pos, None, NO_ARITY, None);
                } else if matches!(self.text_of(self.pos), "self" | "init") {
                    self.pos -= 1;
                    break;
                }
                self.pos += 1;
            } else if self.eat_glued("...") {
            } else if self.at(b'&') && self.operator_end(self.pos) == self.pos + 1 {
                direct = false;
                self.pos += 1;
                self.a_type()?;
            } else if self.arrow_ahead() {
                direct = false;
                self.effects()?;
                self.eat_glued("->").then_some(()).ok_or(())?;
                self.a_type()?;
            } else {
                break;
            }
        }
        Ok(TypeInfo {
            direct,
            start,
            end,
            segments,
        })
    }

    /// `Outer.Inner<Row>`
    ///
    /// Only behind a declaration can the path go on in the next line.
    fn type_path(&mut self, segments: &mut Vec<(usize, u8)>, declared: bool) -> Bail<()> {
        let mut last = self.name()?;
        self.emit_ref(RefKind::Type, last, None, NO_ARITY, None);
        let mut count = 0;
        loop {
            if self.at(b'<') && self.adjacent(self.pos) {
                count = self.type_arguments()?;
            } else if self.at(b'.')
                && self.is_word(self.pos + 1)
                && (declared
                    || self.adjacent(self.pos)
                    || matches!(self.text_of(self.pos + 1), "Type" | "Protocol"))
            {
                let part = self.pos + 1;
                if matches!(self.text_of(part), "self" | "init") {
                    break;
                }
                self.pos += 2;
                self.emit_ref(RefKind::Type, part, None, NO_ARITY, None);
                segments.push((last, count));
                (last, count) = (part, 0);
            } else {
                break;
            }
        }
        segments.push((last, count));
        Ok(())
    }

    /// `Row`, `row: Row`, `_ row: Row` in parentheses.
    fn type_item(&mut self) -> Bail<()> {
        if self.is_word(self.pos) && self.punct_is(self.pos + 1, b':') {
            self.pos += 2;
        } else if self.at_word("_")
            && self.is_word(self.pos + 1)
            && self.punct_is(self.pos + 2, b':')
        {
            self.pos += 3;
        }
        self.a_type().map(|_| ())
    }

    /// `->`, `async ->` or `throws(Problem) ->` follows.
    fn arrow_ahead(&self) -> bool {
        let mut index = self.pos;
        while self.is_word(index)
            && matches!(
                self.text_of(index),
                "async" | "throws" | "rethrows" | "reasync"
            )
        {
            index += 1;
            if self.punct_is(index, b'(') {
                match self.balance_end(index) {
                    Some(end) => index = end,
                    None => return false,
                }
            }
        }
        self.glued(index, "->")
    }

    /// `async`, `throws(Problem)` and `rethrows`
    fn effects(&mut self) -> Bail<()> {
        while self.is_word(self.pos)
            && matches!(
                self.text_of(self.pos),
                "async" | "throws" | "rethrows" | "reasync"
            )
        {
            // The grammar takes the word for a type behind `@Sendable ()`.
            super::beyond_grammar_at(self.byte_of(self.pos));
            self.pos += 1;
            if !self.at(b'(') {
                continue;
            }
            self.pos += 1;
            self.a_type()?;
            self.expect(b')')?;
        }
        Ok(())
    }

    fn type_arguments(&mut self) -> Bail<u8> {
        self.expect(b'<')?;
        if self.at(b'>') {
            return Err(());
        }
        let mut count = 0u8;
        while !self.eat(b'>') {
            self.eat(b'-');
            if self.pos < self.sig.len() && self.tok(self.pos).kind == Tok::Number {
                self.pos += 1;
            } else {
                self.a_type()?;
            }
            count = count.saturating_add(1).min(254);
            if !self.eat(b',') {
                self.expect(b'>')?;
                break;
            }
        }
        Ok(count)
    }

    /// `<T: Face, each U, let n: Int>` of a declaration.
    fn type_names(&mut self) -> Bail<()> {
        if !self.eat(b'<') {
            return Ok(());
        }
        if self.at(b'>') {
            return Err(());
        }
        while !self.eat(b'>') {
            while self.at(b'@') {
                self.attribute(true)?;
            }
            if self.is_word(self.pos + 1) && (self.at_word("each") || self.at_word("let")) {
                self.pos += 1;
            }
            self.name()?;
            if self.eat(b':') || self.eat_glued("==") {
                self.a_type()?;
            }
            if self.at_word("where") {
                self.constraints()?;
            }
            if !self.eat(b',') {
                self.expect(b'>')?;
                break;
            }
        }
        Ok(())
    }

    /// `where T: Face, T.Element == Row`
    fn constraints(&mut self) -> Bail<()> {
        if !self.eat_word("where") {
            return Ok(());
        }
        loop {
            while self.at(b'@') {
                self.attribute(true)?;
            }
            self.eat_word("repeat");
            if self.is_word(self.pos + 1) {
                self.eat_word("each");
            }
            if self.is_name(self.pos) {
                self.pos += 1;
                loop {
                    if self.at(b'<') {
                        self.type_arguments()?;
                    } else if self.at(b'.') && self.is_word(self.pos + 1) {
                        self.pos += 2;
                    } else if !self.eat(b'?') {
                        break;
                    }
                }
            } else {
                self.a_type()?;
            }
            if !self.eat(b':') && !self.eat_glued("==") {
                return Err(());
            }
            self.a_type()?;
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }

    /// `: Base<Row>, Face & Other, ~Copyable`
    fn inheritance(&mut self) -> Bail<()> {
        if !self.eat(b':') {
            return Ok(());
        }
        loop {
            // `protocol Store: class` is the old form of `AnyObject`, no type.
            if self.eat_word("class") {
                super::beyond_grammar();
                if !self.eat(b',') && !self.eat(b'&') {
                    return Ok(());
                }
                continue;
            }
            while self.at(b'@') || self.at_word("nonisolated") {
                if !self.eat_word("nonisolated") {
                    self.attribute(true)?;
                }
            }
            if self.at(b'(') || self.at(b'~') || self.at(b'[') {
                self.a_type()?;
            } else {
                let mut segments = Vec::new();
                self.type_path(&mut segments, true)?;
                // `Outer.Base<Row>` counts for the whole path.
                let count = segments.iter().map(|(_, count)| *count).max().unwrap_or(0);
                for (name, _) in segments {
                    self.emit_ref(RefKind::Implement, name, None, count, None);
                }
            }
            if !self.eat(b',') && !self.eat(b'&') {
                return Ok(());
            }
        }
    }

    fn bind(&mut self, position: usize, name: usize, info: &TypeInfo) {
        if info.direct {
            let text = self
                .text
                .get(self.byte_of(info.start)..self.end_of(info.end - 1))
                .unwrap_or_default();
            self.bindings.push(RawBinding {
                position,
                name: self.text_of(name).to_owned(),
                type_name: engine::declared_type(self.path, text)
                    .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned()),
                declared: true,
                call: false,
                ret: false,
            });
        }
    }

    fn field(&mut self, position: usize, name: usize, info: &TypeInfo) {
        if info.direct {
            let text = self
                .text
                .get(self.byte_of(info.start)..self.end_of(info.end - 1))
                .unwrap_or_default();
            self.fields.push(RawField {
                position,
                name: self.text_of(name).to_owned(),
                type_name: engine::declared_type(self.path, text).unwrap_or_default(),
            });
        }
    }

    // ---- attributes and modifiers ----

    /// `@Name`, `@Name(help: "..")`, `@available(iOS 13, *)`
    fn attribute(&mut self, in_type: bool) -> Bail<()> {
        self.expect(b'@')?;
        if !self.is_word(self.pos) || !self.adjacent(self.pos) || self.at_word("inout") {
            return Err(());
        }
        let passing = matches!(
            self.text_of(self.pos),
            "escaping" | "autoclosure" | "noescape"
        );
        if in_type && passing {
            // Behind `@Sendable` the grammar takes it for the name of an attribute.
            super::beyond_grammar_at(self.byte_of(self.pos));
        } else {
            self.emit_ref(RefKind::Type, self.pos, None, NO_ARITY, None);
        }
        self.pos += 1;
        loop {
            if self.at(b'.') && self.is_word(self.pos + 1) {
                self.pos += 1;
                self.emit_ref(RefKind::Type, self.pos, None, NO_ARITY, None);
                self.pos += 1;
            } else if self.at(b'<') && self.adjacent(self.pos) {
                self.type_arguments()?;
            } else {
                break;
            }
        }
        if !self.at(b'(') || in_type && passing {
            return Ok(());
        }
        // `@Sendable (Row) -> Void` marks a function type.
        if self.adjacent(self.pos) || !in_type && self.word_is(self.pos - 1, "available") {
            let mark = self.mark();
            if self.with_closures(true, Self::attribute_arguments).is_err() {
                // `@_lifetime(borrow self)`: words of the compiler.
                super::beyond_grammar();
                self.back(&mark);
                self.skip_balanced()?;
            }
            return Ok(());
        }
        Ok(())
    }

    fn attribute_arguments(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        while !self.eat(b')') {
            while self.is_word(self.pos) && self.punct_is(self.pos + 1, b':') {
                // `@objc(load:from:)`
                self.pos += 2;
            }
            if self.at_word("where") {
                self.constraints()?;
            } else if self.at(b'*') {
                self.pos += 1;
            } else if !self.at(b')') {
                // `iOS 13.0`
                let mut version = self.pos;
                while self.is_word(version) {
                    version += 1;
                }
                if version > self.pos
                    && version < self.sig.len()
                    && self.tok(version).kind == Tok::Number
                {
                    self.pos = version + 1;
                } else {
                    self.expression()?;
                }
            }
            if !self.eat(b',') {
                return self.expect(b')');
            }
        }
        Ok(())
    }

    /// The word that says what is declared behind the attributes and modifiers at `index`.
    fn declared_word(&self, mut index: usize, place: Place) -> Option<usize> {
        loop {
            if self.punct_is(index, b'@') {
                if !self.is_word(index + 1) {
                    return None;
                }
                index += 2;
                while self.punct_is(index, b'.') && self.is_word(index + 1) {
                    index += 2;
                }
                if self.punct_is(index, b'<') && self.adjacent(index) {
                    let mut depth = 0usize;
                    while index < self.sig.len() {
                        depth += usize::from(self.punct_is(index, b'<'));
                        if self.punct_is(index, b'>') {
                            depth -= 1;
                        }
                        index += 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                if self.punct_is(index, b'(')
                    && (self.adjacent(index) || self.word_is(index - 1, "available"))
                {
                    index = self.balance_end(index)?;
                }
                continue;
            }
            if !self.is_word(index) {
                return None;
            }
            let inside = matches!(place, Place::Type | Place::Enum | Place::Protocol);
            let found = match self.text_of(index) {
                "func" | "var" | "let" | "typealias" | "struct" | "enum" | "protocol"
                | "extension" => true,
                "import" => self.is_word(index + 1),
                "class" => {
                    let next = self.text_of(index + 1);
                    let modifies = matches!(next, "func" | "var" | "let" | "subscript")
                        || MODIFIERS.contains(&next) && self.is_word(index + 2);
                    !modifies
                }
                "actor" => {
                    self.is_name(index + 1)
                        && (b"{:<".iter().any(|&byte| self.punct_is(index + 2, byte))
                            || self.word_is(index + 2, "where"))
                }
                "init" => inside && b"(?!<".iter().any(|&byte| self.punct_is(index + 1, byte)),
                "subscript" => inside && b"(<".iter().any(|&byte| self.punct_is(index + 1, byte)),
                "deinit" => inside && self.punct_is(index + 1, b'{'),
                "case" => place == Place::Enum,
                "associatedtype" => inside,
                "macro" => {
                    self.is_name(index + 1)
                        && b"(<".iter().any(|&byte| self.punct_is(index + 2, byte))
                }
                "precedencegroup" => self.is_name(index + 1),
                "operator" => self.operator_end(index + 1) > index + 1,
                _ => false,
            };
            if found {
                return Some(index);
            }
            if !MODIFIERS.contains(&self.text_of(index)) {
                return None;
            }
            index += 1;
            // `private(set)`, `unowned(safe)`
            if self.punct_is(index, b'(') {
                index = self.balance_end(index)?;
            }
        }
    }

    /// Reads up to the declaring word; returns whether the member belongs to the type itself.
    fn modifiers(&mut self, word: usize, place: Place) -> Bail<bool> {
        let mut shared = false;
        while self.pos < word {
            if self.at(b'@') {
                self.attribute(false)?;
            } else if self.eat(b'(') {
                // `private(set)`, `unowned(unsafe)`
                matches!(
                    self.text_of(self.pos),
                    "set" | "safe" | "unsafe" | "nonsending"
                )
                .then_some(())
                .ok_or(())?;
                self.pos += 1;
                self.expect(b')')?;
            } else {
                if place == Place::Local
                    && !["weak", "unowned", "final", "lazy", "async", "indirect"]
                        .contains(&self.text_of(self.pos))
                {
                    super::beyond_grammar();
                }
                shared |= self.at_word("static") || self.at_word("class");
                self.pos += 1;
            }
        }
        (self.pos == word).then_some(shared).ok_or(())
    }

    // ---- declarations ----

    fn parse_file(&mut self) -> Bail<()> {
        self.statements(Place::File, false)?;
        if self.pos < self.sig.len() || self.conditions != 0 {
            return Err(());
        }
        self.fold();
        Ok(())
    }

    /// Statements or members up to the closing brace, `case` of a `switch` or the end.
    fn statements(&mut self, place: Place, in_case: bool) -> Bail<()> {
        self.with_closures(true, |skim| {
            while skim.pos < skim.sig.len() && !skim.at(b'}') {
                if skim.eat(b';') {
                    super::beyond_grammar();
                    continue;
                }
                if in_case && skim.at_case() {
                    return Ok(());
                }
                skim.statement(place)?;
                skim.end_statement()?;
                if matches!(place, Place::Enum | Place::Protocol)
                    && skim.punct_is(skim.pos - 1, b';')
                {
                    super::beyond_grammar();
                }
            }
            Ok(())
        })
    }

    fn at_case(&self) -> bool {
        self.at_word("case")
            || self.at_word("default")
            || self.at(b'@') && self.word_is(self.pos + 2, "default")
    }

    /// `{ .. }`
    fn block(&mut self, place: Place) -> Bail<()> {
        self.deeper(|skim| {
            skim.expect(b'{')?;
            let conditions = std::mem::replace(&mut skim.conditions, 0);
            skim.statements(place, false)?;
            let open = std::mem::replace(&mut skim.conditions, conditions);
            (open == 0).then_some(()).ok_or(())?;
            skim.expect(b'}')
        })
    }

    fn declaration(&mut self, place: Place, word: usize) -> Bail<()> {
        let start = self.pos;
        let shared = self.modifiers(word, place)?;
        match self.text_of(word) {
            "import" => self.import(start),
            "class" | "struct" | "enum" | "actor" | "protocol" => self.a_type_declaration(start),
            "extension" => self.extension(),
            "case" => self.cases(start),
            "typealias" => {
                self.pos += 1;
                let name = self.name()?;
                self.type_names()?;
                self.eat_equals().then_some(()).ok_or(())?;
                self.a_type()?;
                self.constraints()?;
                self.define(start, name, SymKind::Alias, None);
                Ok(())
            }
            "associatedtype" => {
                self.pos += 1;
                self.name()?;
                if self.eat(b':') {
                    self.a_type()?;
                    while self.eat(b',') {
                        self.a_type()?;
                    }
                }
                if self.eat_equals() {
                    self.a_type()?;
                }
                self.constraints()
            }
            "func" => self.function(start, place),
            "init" => self.initializer(start, place),
            "subscript" => {
                self.pos += 1;
                self.type_names()?;
                self.parameters()?;
                self.effects()?;
                self.eat_glued("->").then_some(()).ok_or(())?;
                self.a_type()?;
                self.constraints()?;
                self.accessors()
            }
            "deinit" => {
                self.pos += 1;
                self.block(Place::Local)
            }
            "var" | "let" => self.property(start, place, shared),
            "macro" => {
                self.pos += 1;
                self.name()?;
                self.type_names()?;
                self.parameters()?;
                if self.eat_glued("->") {
                    self.a_type()?;
                }
                if self.eat_equals() {
                    self.expression()?;
                }
                self.constraints()
            }
            "operator" => {
                self.pos = self.operator_end(self.pos + 1);
                if self.eat(b':') {
                    self.name()?;
                    while self.eat(b',') {
                        self.name()?;
                    }
                }
                if self.at(b'{') {
                    self.skip_balanced()?;
                }
                Ok(())
            }
            "precedencegroup" => {
                self.pos += 2;
                self.skip_balanced()
            }
            _ => Err(()),
        }
    }

    /// Adds the definition that ends in front of the current token.
    fn define(&mut self, start: usize, name: usize, kind: SymKind, body: Option<usize>) {
        let from = self.byte_of(start);
        self.defs.push(RawDef {
            start: from,
            end: self.end_of(self.pos - 1),
            name: self.text_of(name).to_owned(),
            kind,
            name_byte: self.byte_of(name),
            body_start: body.map(|body| self.byte_of(body)),
            doc: self.doc_for(from, start),
            owner: self.impl_owner.last().cloned(),
            ret_types: Vec::new(),
            identity: None,
        });
    }

    fn import(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        if self.is_word(self.pos + 1)
            && !self.gap_before(self.pos + 1)
            && matches!(
                self.text_of(self.pos),
                "class" | "struct" | "enum" | "protocol" | "typealias" | "let" | "var" | "func"
            )
        {
            self.pos += 1;
        }
        let first = self.pos;
        self.is_name(first).then_some(()).ok_or(())?;
        self.pos += 1;
        while self.at(b'.') && self.is_word(self.pos + 1) {
            self.pos += 2;
        }
        let spec = &self.text[self.byte_of(first)..self.end_of(self.pos - 1)];
        self.imports.push(Import {
            spec: spec.into(),
            line: self.line_at(self.byte_of(start)),
            ..Import::default()
        });
        Ok(())
    }

    fn a_type_declaration(&mut self, start: usize) -> Bail<()> {
        let (kind, place) = match self.text_of(self.pos) {
            "struct" => (SymKind::Struct, Place::Type),
            "enum" => (SymKind::Enum, Place::Enum),
            "protocol" => (SymKind::Iface, Place::Protocol),
            _ => (SymKind::Class, Place::Type),
        };
        self.pos += 1;
        let name = self.name()?;
        self.type_names()?;
        self.inheritance()?;
        self.constraints()?;
        let body = self.pos;
        self.block(place)?;
        self.define(start, name, kind, Some(body));
        Ok(())
    }

    fn extension(&mut self) -> Bail<()> {
        self.pos += 1;
        let list = self.at(b'[');
        let info = self.a_type()?;
        let head = &self.text[self.byte_of(info.start)..self.end_of(info.end - 1)];
        // `extension [Row]` and `extension Row?`
        let written = if self.punct_is(self.pos - 1, b'?') {
            Some("Optional")
        } else if list && head.contains(':') {
            Some("Dictionary")
        } else {
            list.then_some("Array")
        };
        if written.is_some() {
            super::beyond_grammar();
        }
        // `Row.Cell` of `extension Row<Int>.Cell`
        let names: Vec<&str> = info
            .segments
            .iter()
            .map(|(name, _)| self.text_of(*name))
            .collect();
        let owner = written.map_or_else(|| names.join("."), str::to_owned);
        self.inheritance()?;
        self.constraints()?;
        self.impl_owner.push(owner);
        // A type written in an extension can hold cases only as an `enum` of its own.
        let read = self.block(Place::Type);
        self.impl_owner.pop();
        read
    }

    /// `case red, blue(Int), green = 3`; `declared_parts` adds the names in front of the last one.
    fn cases(&mut self, start: usize) -> Bail<()> {
        self.pos += 1;
        loop {
            let name = self.pos;
            self.is_word(name).then_some(()).ok_or(())?;
            self.pos += 1;
            if self.eat(b'(') {
                while !self.eat(b')') {
                    self.type_item()?;
                    if self.eat_equals() {
                        self.with_closures(true, Self::expression)?;
                    }
                    if !self.eat(b',') {
                        self.expect(b')')?;
                        break;
                    }
                }
            }
            if self.eat_equals() {
                self.expression()?;
            }
            if !self.eat(b',') {
                self.eat(b';');
                self.define(start, name, SymKind::Const, None);
                return Ok(());
            }
        }
    }

    fn function(&mut self, start: usize, place: Place) -> Bail<()> {
        self.pos += 1;
        let mut name = None;
        if self.is_word(self.pos) {
            name = Some(self.pos);
            self.pos += 1;
        } else {
            let end = self.operator_end(self.pos);
            // `static func <(lhs: Row, rhs: Row)` and `func <<T>(..)`
            (end > self.pos).then_some(()).ok_or(())?;
            self.pos = end;
            if !self.at(b'(') && !self.at(b'<') && self.punct_is(end - 1, b'<') {
                self.pos -= 1;
            }
        }
        self.type_names()?;
        self.parameters()?;
        let labels = std::mem::take(&mut self.param_labels);
        let defaulted = std::mem::take(&mut self.param_defaulted);
        self.effects()?;
        let mut ret_types = Vec::new();
        if self.eat_glued("->") {
            let info = self.a_type()?;
            if info.direct && place != Place::Protocol {
                ret_types = info
                    .segments
                    .iter()
                    .map(|(name, _)| self.text_of(*name).to_owned())
                    .collect();
            }
        }
        self.constraints()?;
        let body = self.body(place)?;
        if let Some(name) = name {
            let kind = if place == Place::Protocol {
                SymKind::Method
            } else {
                SymKind::Fn
            };
            self.define(start, name, kind, body);
            let identity = swift_labeled_identity(self.text_of(name), &labels, Some(&defaulted));
            if let Some(def) = self.defs.last_mut() {
                def.ret_types = ret_types;
                def.identity = identity;
            }
        }
        Ok(())
    }

    fn body(&mut self, place: Place) -> Bail<Option<usize>> {
        let body = self.pos;
        if self.at(b'{') {
            self.block(Place::Local)?;
            return Ok(Some(body));
        }
        if place != Place::Protocol {
            // `@_silgen_name("x") func load()` and interface files.
            super::beyond_grammar();
        }
        Ok(None)
    }

    fn initializer(&mut self, start: usize, place: Place) -> Bail<()> {
        let name = self.pos;
        self.pos += 1;
        if !self.eat(b'?') {
            self.eat(b'!');
        }
        self.type_names()?;
        self.parameters()?;
        let labels = std::mem::take(&mut self.param_labels);
        let defaulted = std::mem::take(&mut self.param_defaulted);
        self.effects()?;
        self.constraints()?;
        let body = self.body(place)?;
        self.define(start, name, SymKind::Method, body);
        let identity = swift_labeled_identity("init", &labels, Some(&defaulted));
        if let Some(def) = self.defs.last_mut() {
            def.identity = identity;
        }
        Ok(())
    }

    /// `(from id: Int, _ row: Row = made, rest: Row...)`
    fn parameters(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        let mut labels = Vec::new();
        let mut defaulted = Vec::new();
        while !self.eat(b')') {
            while self.at(b'@') {
                self.attribute(false)?;
            }
            let first = self.pos;
            self.is_word(first).then_some(()).ok_or(())?;
            self.pos += 1;
            let name = self.pos - usize::from(!self.is_word(self.pos));
            self.pos = name + 1;
            self.expect(b':')?;
            let info = self.a_type()?;
            self.bind(self.byte_of(first), name, &info);
            let given = self.eat_equals();
            if given {
                self.with_closures(true, Self::expression)?;
            }
            labels.push(self.text_of(first).to_owned());
            defaulted.push(given);
            if !self.eat(b',') {
                self.expect(b')')?;
                break;
            }
        }
        self.param_labels = labels;
        self.param_defaulted = defaulted;
        Ok(())
    }

    fn property(&mut self, start: usize, place: Place, shared: bool) -> Bail<()> {
        let constant = shared && self.at_word("let");

        self.pos += 1;
        let mut last = None;
        loop {
            let mut name = None;
            if self.is_word(self.pos) && !self.punct_is(self.pos + 1, b'.') {
                if !self.at_word("_") {
                    name = Some(self.name()?);
                } else {
                    self.pos += 1;
                }
            } else if self.at(b'(') {
                self.pattern_items()?;
            } else {
                return Err(());
            }
            let mut info = None;
            if self.eat(b':') {
                info = Some(self.a_type()?);
            }
            let mut shape = Shape::Other;
            if self.eat_equals() {
                shape = self.with_closures(true, Self::expression)?;
                if self.punct_is(self.pos - 1, b'}') {
                    // `a_closure_behind_a_value_is_an_argument`
                    super::beyond_grammar();
                }
            }
            if self.at(b'{') {
                if place == Place::Protocol && self.accessor(self.pos + 1).is_none() {
                    return Err(());
                }
                self.accessors()?;
            }
            if let Some(name) = name {
                let position = self.byte_of(start);
                // `let row: Base = Row()` holds a `Row`, `let row: Row = load()` a `Row`.
                let typed = info.as_ref().is_some_and(|info| info.direct);
                let made = match shape {
                    Shape::Call(callee) => self.bind_call(position, name, callee, typed),
                    _ => false,
                };
                if let Some(info) = &info {
                    if !made {
                        self.bind(position, name, info);
                    }
                    if place == Place::Type {
                        self.field(position, name, info);
                    }
                }
            }
            last = name.or(last);
            if !self.eat(b',') {
                break;
            }
        }
        // `declared_parts` adds the names in front of the last one.
        if let Some(name) = last
            && (shared && place != Place::Protocol || place == Place::File)
        {
            let kind = if constant {
                SymKind::Const
            } else {
                SymKind::Var
            };
            self.define(start, name, kind, None);
        }
        Ok(())
    }

    /// `let row = Row()` or `let row = load()`: what the name holds.
    fn bind_call(&mut self, position: usize, name: usize, callee: usize, typed: bool) -> bool {
        let callee = self.text_of(callee);
        let first = callee.as_bytes().first().copied().unwrap_or_default();
        let class = first.is_ascii_uppercase();
        if !class && (typed || !first.is_ascii_lowercase() && first != b'_') {
            return false;
        }
        self.bindings.push(RawBinding {
            position,
            name: self.text_of(name).to_owned(),
            type_name: if class {
                engine::type_name(callee)
            } else {
                callee.to_owned()
            },
            declared: class,
            call: !class,
            ret: false,
        });
        class
    }

    /// The word of an accessor (`get`, `didSet`) behind its attributes and modifiers.
    fn accessor(&self, mut index: usize) -> Option<usize> {
        while self.punct_is(index, b'@') && self.is_word(index + 1) {
            index += 2;
            if self.punct_is(index, b'(') {
                index = self.balance_end(index)?;
            }
        }
        while self.is_word(index)
            && self.is_word(index + 1)
            && matches!(
                self.text_of(index),
                "mutating" | "nonmutating" | "__consuming" | "consuming" | "borrowing"
            )
        {
            index += 1;
        }
        if !self.is_word(index) {
            return None;
        }
        let named = match self.text_of(index) {
            "get"
            | "_read"
            | "_modify"
            | "borrow"
            | "mutate"
            | "_borrow"
            | "_mutate"
            | "unsafeAddress"
            | "unsafeMutableAddress" => false,
            "set" | "willSet" | "didSet" | "init" => true,
            _ => return None,
        };
        let mut next = index + 1;
        if named && self.punct_is(next, b'(') {
            next = self.balance_end(next)?;
        }
        let opens = self.punct_is(next, b'{')
            || next == index + 1
                && (self.punct_is(next, b'}')
                    || self.punct_is(next, b';')
                    || self.is_word(next)
                        && (matches!(self.text_of(next), "async" | "throws")
                            || self.accessor(next).is_some()));
        opens.then_some(index)
    }

    /// `{ get set }`, `{ didSet { .. } }` or the statements of a computed property.
    fn accessors(&mut self) -> Bail<()> {
        if !self.at(b'{') {
            return Err(());
        }
        if self.accessor(self.pos + 1).is_none() {
            return self.block(Place::Local);
        }
        self.pos += 1;
        while !self.eat(b'}') {
            if self.directive()? {
                continue;
            }
            if self.eat(b';') {
                super::beyond_grammar();
                continue;
            }
            let word = self.accessor(self.pos).ok_or(())?;
            self.modifiers(word, Place::Type)?;
            self.pos += 1;
            if self.at(b'(') {
                self.skip_balanced()?;
            }
            self.effects()?;
            if self.at(b'{') {
                self.block(Place::Local)?;
            }
        }
        Ok(())
    }

    // ---- statements ----

    /// `#if DEBUG`, `#else` or `#endif`; what stands between them is read as if it were there.
    fn directive(&mut self) -> Bail<bool> {
        if !self.at_directive(self.pos) {
            return Ok(false);
        }
        match self.text_of(self.pos + 1) {
            "if" => self.conditions += 1,
            "endif" => self.conditions = self.conditions.checked_sub(1).ok_or(())?,
            _ if self.conditions == 0 => return Err(()),
            _ => {}
        }
        self.pos = self.next_line(self.pos).ok_or(())?;
        Ok(true)
    }

    fn at_directive(&self, index: usize) -> bool {
        self.punct_is(index, b'#')
            && self.adjacent(index + 1)
            && matches!(self.text_of(index + 1), "if" | "elseif" | "else" | "endif")
            && self.is_word(index + 1)
    }

    /// The first token behind the directive at `index`; `None` when its condition is none.
    fn next_line(&self, index: usize) -> Option<usize> {
        let end = if matches!(self.text_of(index + 1), "if" | "elseif") {
            self.condition_end(index + 2)?
        } else {
            index + 2
        };
        (end >= self.sig.len() || self.gap_before(end)).then_some(end)
    }

    /// `DEBUG && !os(iOS) || (swift(>=6) && canImport(UIKit))`
    fn condition_end(&self, mut index: usize) -> Option<usize> {
        loop {
            while self.punct_is(index, b'!') {
                index += 1;
            }
            if self.punct_is(index, b'(') {
                index = self.condition_end(index + 1)?;
                self.punct_is(index, b')').then_some(())?;
                index += 1;
            } else {
                let value = self.is_name(index)
                    || index < self.sig.len() && self.tok(index).kind == Tok::Number;
                value.then_some(())?;
                index += 1;
                if self.punct_is(index, b'(') && !self.gap_before(index) {
                    if !matches!(
                        self.text_of(index - 1),
                        "os" | "arch" | "swift" | "compiler" | "canImport" | "targetEnvironment"
                    ) {
                        // `hasFeature(Macros)` is a call for the grammar.
                        super::beyond_grammar();
                    }
                    let end = self.balance_end(index)?;
                    let mut at = index + 1;
                    if self.glued(at, ">=") {
                        at += 2;
                    } else if self.punct_is(at, b'<')
                        && matches!(self.text_of(index - 1), "swift" | "compiler")
                    {
                        at += 1;
                    }
                    loop {
                        matches!(self.tok(at).kind, Tok::Word | Tok::Number | Tok::Str)
                            .then_some(())?;
                        at += 1;
                        if at + 1 == end {
                            break;
                        }
                        if self.punct_is(at, b':') {
                            // `canImport(UIKit, _version: 6)`
                            super::beyond_grammar();
                        }
                        let joined = b".,".iter().any(|&byte| self.punct_is(at, byte))
                            || self.punct_is(at, b':') && self.word_is(at - 1, "_version");
                        joined.then_some(())?;
                        at += 1;
                        if self.glued(at, ">=") {
                            at += 2;
                        }
                    }
                    index = end;
                }
            }
            if !self.glued(index, "&&") && !self.glued(index, "||") {
                return Some(index);
            }
            index += 2;
        }
    }

    fn statement(&mut self, place: Place) -> Bail<()> {
        if self.directive()? {
            return Ok(());
        }
        if let Some(word) = self.declared_word(self.pos, place) {
            return self.declaration(place, word);
        }
        if self.at(b'@') {
            // Attributes in front of `#endif`: the declaration follows behind it.
            while self.at(b'@') {
                self.attribute(false)?;
            }
            super::beyond_grammar();
            return self.at_directive(self.pos).then_some(()).ok_or(());
        }
        if matches!(place, Place::Type | Place::Enum | Place::Protocol) && !self.at(b'#') {
            return Err(());
        }
        // `outer: for ..`
        if self.is_name(self.pos)
            && !self.text_of(self.pos).starts_with('$')
            && self.punct_is(self.pos + 1, b':')
            && matches!(
                self.text_of(self.pos + 2),
                "for" | "while" | "repeat" | "do" | "if" | "switch" | "guard"
            )
        {
            self.pos += 2;
        }
        if self.is_word(self.pos) {
            match self.text_of(self.pos) {
                "for" => return self.for_loop(),
                "while" => {
                    self.pos += 1;
                    self.conditions_of(false)?;
                    return self.block(Place::Local);
                }
                "repeat" if self.punct_is(self.pos + 1, b'{') => {
                    self.pos += 1;
                    self.block(Place::Local)?;
                    self.eat_word("while").then_some(()).ok_or(())?;
                    return self.expression().map(|_| ());
                }
                "guard" => {
                    self.pos += 1;
                    self.conditions_of(true)?;
                    self.eat_word("else").then_some(()).ok_or(())?;
                    return self.block(Place::Local);
                }
                "defer" => {
                    self.pos += 1;
                    return self.block(Place::Local);
                }
                "return" | "throw" => {
                    let throws = self.at_word("throw");
                    self.pos += 1;
                    if self.ends_here() {
                        return (!throws).then_some(()).ok_or(());
                    }
                    return self.expression().map(|_| ());
                }
                "break" | "continue" => {
                    self.pos += 1;
                    if !self.ends_here() {
                        self.name()?;
                    }
                    return Ok(());
                }
                "fallthrough" => {
                    self.pos += 1;
                    return Ok(());
                }
                "yield" if self.punct_is(self.pos + 1, b'&') || self.is_name(self.pos + 1) => {
                    self.pos += 1;
                }
                _ => {}
            }
        }
        if self.at_word("actor") {
            // A name, or a declaration that is not finished.
            super::beyond_grammar();
        }
        self.expression()?;
        if self.eat_equals() {
            self.expression()?;
        }
        Ok(())
    }

    fn ends_here(&self) -> bool {
        self.pos >= self.sig.len()
            || self.gap_before(self.pos)
            || self.at(b';') && self.adjacent(self.pos)
            || self.at(b'}')
    }

    fn for_loop(&mut self) -> Bail<()> {
        self.pos += 1;
        while ["try", "await", "unsafe"]
            .iter()
            .any(|word| self.at_word(word))
        {
            self.pos += 1;
        }
        self.eat_word("case");
        self.pattern()?;
        if self.eat(b':') {
            self.a_type()?;
        }
        self.eat_word("in").then_some(()).ok_or(())?;
        self.with_closures(false, |skim| {
            skim.expression()?;
            if skim.eat_word("where") {
                skim.expression()?;
            }
            Ok(())
        })?;
        self.block(Place::Local)
    }

    /// `let row = first, case .big(let size) = row.kind, size > 1`
    fn conditions_of(&mut self, guard: bool) -> Bail<()> {
        self.with_closures(guard, |skim| {
            loop {
                if skim.eat_word("case") {
                    skim.pattern()?;
                    if skim.eat(b':') {
                        skim.a_type()?;
                    }
                    skim.eat_equals().then_some(()).ok_or(())?;
                    skim.expression()?;
                } else if skim.eat_word("let") || skim.eat_word("var") {
                    if skim.at(b'(') {
                        skim.pattern_items()?;
                    } else {
                        skim.name()?;
                    }
                    if skim.eat(b':') {
                        skim.a_type()?;
                    }
                    if skim.eat_equals() {
                        skim.expression()?;
                    }
                } else {
                    skim.expression()?;
                }
                if !skim.eat(b',') {
                    return Ok(());
                }
            }
        })
    }

    fn if_expression(&mut self) -> Bail<()> {
        loop {
            self.eat_word("if").then_some(()).ok_or(())?;
            self.conditions_of(false)?;
            self.block(Place::Local)?;
            if !self.eat_word("else") {
                return Ok(());
            }
            if !self.at_word("if") {
                return self.block(Place::Local);
            }
        }
    }

    fn switch(&mut self) -> Bail<()> {
        self.pos += 1;
        self.with_closures(false, Self::expression)?;
        self.expect(b'{')?;
        while !self.eat(b'}') {
            if self.directive()? {
                continue;
            }
            while self.at(b'@') {
                self.attribute(false)?;
            }
            if !self.eat_word("default") {
                self.eat_word("case").then_some(()).ok_or(())?;
                loop {
                    self.with_closures(true, |skim| {
                        skim.pattern()?;
                        if skim.eat_word("where") {
                            skim.expression()?;
                        }
                        Ok(())
                    })?;
                    if !self.eat(b',') {
                        break;
                    }
                }
            }
            self.expect(b':')?;
            self.deeper(|skim| skim.statements(Place::Local, true))?;
        }
        Ok(())
    }

    fn do_block(&mut self) -> Bail<()> {
        self.pos += 1;
        self.effects()?;
        self.block(Place::Local)?;
        while self.eat_word("catch") {
            self.with_closures(false, |skim| {
                while !skim.at(b'{') {
                    if !skim.at_word("where") {
                        skim.pattern()?;
                    }
                    if skim.eat_word("where") {
                        skim.expression()?;
                    }
                    if !skim.eat(b',') {
                        break;
                    }
                }
                Ok(())
            })?;
            self.block(Place::Local)?;
        }
        Ok(())
    }

    // ---- patterns ----

    /// `let row`, `.big(let size)`, `(a, _)`, `is Row`, `1...3`
    fn pattern(&mut self) -> Bail<()> {
        self.deeper(|skim| skim.one_pattern(false))
    }

    /// A pattern that `binds` stands behind `let` and is no value to compare with.
    fn one_pattern(&mut self, binds: bool) -> Bail<()> {
        if self.eat_word("let") || self.eat_word("var") {
            return self.deeper(|skim| skim.one_pattern(true));
        }
        if self.eat_word("is") {
            return self.a_type().map(|_| ());
        }
        let mark = self.mark();
        if self.case_pattern().is_err() || !self.pattern_ends() {
            if binds {
                return Err(());
            }
            self.back(&mark);
            if self.at(b'.') {
                // `case .row.first`
                super::beyond_grammar();
            }
            self.expression()?;
        }
        while self.at(b'?') && self.adjacent(self.pos) {
            if !binds {
                // `case row?` without `let`
                super::beyond_grammar();
            }
            self.pos += 1;
        }
        if self.eat_word("as") {
            self.a_type()?;
        }
        Ok(())
    }

    fn pattern_ends(&self) -> bool {
        self.closes(self.pos)
            || b"={?".iter().any(|&byte| self.punct_is(self.pos, byte))
                && !self.glued(self.pos, "==")
            || ["in", "where", "as"].iter().any(|word| self.at_word(word))
            || self.gap_before(self.pos)
    }

    /// `(..)`, `.name(..)` or `Type.name(..)`
    fn case_pattern(&mut self) -> Bail<()> {
        if self.at(b'(') {
            return self.pattern_items();
        }
        let path = b".<".iter().any(|&byte| self.punct_is(self.pos + 1, byte));
        if self.is_name(self.pos) && !path {
            // A plain name: a binding, or a value to compare with.
            self.pos += 1;
            return Ok(());
        }
        if self.is_name(self.pos) {
            let first = self.pos;
            let mut last = first;
            if self.punct_is(first + 1, b'<') {
                // `Tree<Row>.Problem.cycle(let row)`
                let mut segments = Vec::new();
                self.type_path(&mut segments, true)?;
                super::beyond_grammar();
                if !self.at(b'(') {
                    return Ok(());
                }
                let before = self.pos;
                self.pattern_items()?;
                if let [.., (outer, _), (name, 0)] = segments[..] {
                    let end = if self.punct_is(name - 2, b'>') {
                        name - 2
                    } else {
                        outer
                    };
                    let qualifier = self.text[self.byte_of(first)..self.end_of(end)].to_owned();
                    let count = self.item_count(before);
                    self.emit_ref(RefKind::Call, name, Some(qualifier), count, None);
                }
                return Ok(());
            }
            while self.punct_is(last + 1, b'.') && self.is_word(last + 2) {
                last += 2;
            }
            if last == first {
                return Err(());
            }
            self.pos = last + 1;
            // `Kind.big` is a case of `Kind`, `limits.big` a value.
            if self.text_of(first).starts_with(char::is_uppercase) {
                for name in (first..last).step_by(2) {
                    // In a `switch` the grammar takes the path for a value.
                    super::beyond_grammar_at(self.byte_of(name));
                    self.emit_ref(RefKind::Type, name, None, NO_ARITY, None);
                }
            } else {
                // The grammar takes `limits` for a type.
                super::beyond_grammar();
            }
            if !self.at(b'(') {
                return Ok(());
            }
            let qualifier = self.text[self.byte_of(first)..self.end_of(last - 2)].to_owned();
            let before = self.pos;
            self.pattern_items()?;
            let count = self.item_count(before);
            self.emit_ref(RefKind::Call, last, Some(qualifier), count, None);
            return Ok(());
        }
        self.expect(b'.')?;
        let named = self.is_word(self.pos) && self.adjacent(self.pos);
        named.then_some(()).ok_or(())?;
        self.pos += 1;
        if self.at(b'(') {
            self.pattern_items()?;
        }
        Ok(())
    }

    /// How many items stand in the parentheses at `open`, which are read already.
    fn item_count(&self, open: usize) -> u8 {
        let mut depth = 0usize;
        let mut count = u8::from(self.pos > open + 2);
        for index in open..self.pos {
            if b"([{".iter().any(|&byte| self.punct_is(index, byte)) {
                depth += 1;
            } else if b")]}".iter().any(|&byte| self.punct_is(index, byte)) {
                depth -= 1;
            } else if depth == 1 && self.punct_is(index, b',') {
                count = count.saturating_add(1).min(254);
            }
        }
        count
    }

    fn pattern_items(&mut self) -> Bail<()> {
        self.expect(b'(')?;
        while !self.eat(b')') {
            if self.is_word(self.pos)
                && !self.at_word("let")
                && !self.at_word("var")
                && self.punct_is(self.pos + 1, b':')
            {
                self.pos += 2;
            }
            self.pattern()?;
            if !self.eat(b',') {
                return self.expect(b')');
            }
        }
        Ok(())
    }

    // ---- expressions ----

    fn expression(&mut self) -> Bail<Shape> {
        self.deeper(Self::one_expression)
    }

    fn one_expression(&mut self) -> Bail<Shape> {
        let mut shape = self.operand()?;
        while self.pos < self.sig.len() && !self.broken() {
            if self.eat_word("as") {
                if self.adjacent(self.pos) && (self.at(b'?') || self.at(b'!')) {
                    self.pos += 1;
                }
                self.a_type()?;
                shape = Shape::Other;
                continue;
            }
            if self.eat_word("is") {
                self.a_type()?;
                shape = Shape::Other;
                continue;
            }
            let end = self.operator_end(self.pos);
            if end == self.pos || self.glued(self.pos, "->") {
                break;
            }
            let single = end == self.pos + 1;
            match self.operator(self.pos, end) {
                ".." => return Err(()),
                "==" | "===" => {}
                operator if operator.starts_with('=') && !single => super::beyond_grammar(),
                _ => {}
            }
            if single && self.at(b'=') {
                break;
            }
            if single && self.at(b'?') {
                self.pos = end;
                self.expression()?;
                self.expect(b':')?;
                self.expression()?;
                return Ok(Shape::Other);
            }
            let binary = self.is_binary(self.pos, end);
            if !binary && !self.adjacent(self.pos) {
                break;
            }
            let body = self.punct_is(end, b'{') && self.no_closure;
            if (self.closes(end) || body) && !self.is_postfix(self.pos, end) {
                return Err(());
            }
            if self.closes(end) && !["...", "!"].contains(&self.operator(self.pos, end)) {
                super::beyond_grammar();
            }
            self.pos = end;
            shape = Shape::Other;
            // `1...` ends in front of a brace or a line break.
            if binary && !self.closes(end) && !body {
                let outer = std::mem::replace(&mut self.compared, true);
                self.operand()?;
                self.compared = outer;
            }
        }
        Ok(shape)
    }

    /// `try`, `await` and the like in front of an operand.
    fn leads(&self) -> bool {
        let next = self.pos + 1;
        if !self.is_word(self.pos) || self.gap_before(next) && !self.at_word("try") {
            return false;
        }
        let operand = next < self.sig.len()
            && (self.is_word(next)
                && !["as", "is", "in", "else", "where"]
                    .iter()
                    .any(|word| self.word_is(next, word))
                || matches!(self.tok(next).kind, Tok::Str | Tok::Number | Tok::Regex)
                || self.punct_is(next, b'#')
                || b"([.{\\-!&".iter().any(|&byte| self.punct_is(next, byte))
                    && !self.adjacent(next));
        match self.text_of(self.pos) {
            "try" => true,
            "await" | "unsafe" => operand,
            "consume" | "copy" | "discard" | "each" => operand && self.is_word(next),
            "repeat" => self.is_word(next),
            _ => false,
        }
    }

    fn operand(&mut self) -> Bail<Shape> {
        let mut signed = false;
        let mut waits = false;
        loop {
            let end = self.operator_end(self.pos);
            if end > self.pos {
                if self.closes(end) {
                    // `reduce(0, +)`, `rows[...]`
                    let given = self.pos > 0
                        && b"([,:"
                            .iter()
                            .any(|&byte| self.punct_is(self.pos - 1, byte));
                    self.pos = end;
                    return given.then_some(Shape::Other).ok_or(());
                }
                self.adjacent(end).then_some(()).ok_or(())?;
                match self.operator(self.pos, end) {
                    "=" | "<" | ">" | "?" | ".." => return Err(()),
                    // `/Child.row` of a library
                    "/" | "*" | "%" | "|" | "^" => super::beyond_grammar(),
                    _ => {}
                }
                signed = true;
                self.pos = end;
            } else if self.leads() {
                let tries = self.at_word("try");
                self.pos += 1;
                if tries && self.adjacent(self.pos) && (self.at(b'?') || self.at(b'!')) {
                    self.pos += 1;
                }
                waits = true;
            } else {
                break;
            }
        }
        if signed && self.at(b'.') {
            // `!.none` is a part of `!` for the grammar.
            super::beyond_grammar();
        }
        let outer = self.compared;
        self.compared |= signed;
        let shape = self.chain()?;
        self.compared = outer;
        Ok(match shape {
            // `let row = try load()` holds what `load()` returns.
            Shape::Call(_) if !signed => shape,
            _ if signed || waits => Shape::Other,
            _ => shape,
        })
    }

    /// A name, literal, closure or bracket with everything that hangs on it.
    fn chain(&mut self) -> Bail<Shape> {
        let first = self.pos;
        if first >= self.sig.len() {
            return Err(());
        }
        let mut chain = Chain {
            start: self.byte_of(first),
            dot: None,
            called: None,
            names: Vec::new(),
            closes: false,
            implied: false,
        };
        let mut shape = Shape::Other;
        match self.tok(first).kind {
            Tok::Number | Tok::Regex => self.pos += 1,
            Tok::Str => self.text_parts()?,
            Tok::Word => match self.text_of(first) {
                "if" => {
                    self.if_expression()?;
                    return Ok(Shape::Other);
                }
                "switch" => {
                    self.switch()?;
                    return Ok(Shape::Other);
                }
                "do" => {
                    self.do_block()?;
                    return Ok(Shape::Other);
                }
                "self" | "super" | "true" | "false" | "nil" | "_" => self.pos += 1,
                "any" | "some" if self.is_name(first + 1) && !self.gap_before(first + 1) => {
                    self.a_type()?;
                }
                word => {
                    if word == "await" {
                        // A name in front of concurrency, a keyword for the grammar.
                        super::beyond_grammar();
                    }
                    self.name()?;
                    chain.called = Some(first);
                    chain.names.push(first);
                    chain.closes = true;
                    shape = Shape::Name(first);
                }
            },
            Tok::Punct => match self.text.as_bytes()[self.byte_of(first)] {
                b'(' => self.tuple()?,
                b'[' => self.list()?,
                b'{' => {
                    if self.compared {
                        super::beyond_grammar();
                    }
                    self.closure()?;
                }
                b'\\' => self.key_path()?,
                b'#' => {
                    if self.hashed()? {
                        return Ok(Shape::Other);
                    }
                }
                b'.' => {
                    // `.big(1)`: a member of the expected type.
                    // Which one is unknown, so a call of it names nothing.
                    self.pos += 1;
                    let named = self.is_word(self.pos) && self.adjacent(self.pos);
                    named.then_some(()).ok_or(())?;
                    chain.implied = true;
                    chain.names.push(self.pos);
                    chain.closes = true;
                    self.pos += 1;
                }
                _ => return Err(()),
            },
            _ => return Err(()),
        }
        self.suffixes(chain, shape)
    }

    fn suffixes(&mut self, mut chain: Chain, mut shape: Shape) -> Bail<Shape> {
        let mut open = 0usize;
        loop {
            if self.pos >= self.sig.len() {
                return Ok(shape);
            }
            let near = self.adjacent(self.pos);
            // `#if` around members: `view\n#if DEBUG\n.border()\n#endif`
            if self.at_directive(self.pos) {
                let next = self.next_line(self.pos).ok_or(())?;
                let word = self.text_of(self.pos + 1);
                let mut line = next;
                while self.at_directive(line) && self.word_is(line + 1, "if") {
                    line = self.next_line(line).ok_or(())?;
                }
                if word == "if" && self.punct_is(line, b'.') && !self.glued(line, "..") {
                    open += 1;
                } else if word == "if" || open == 0 {
                    return Ok(shape);
                } else if word == "endif" {
                    open -= 1;
                }
                super::beyond_grammar();
                self.pos = next;
                continue;
            }
            if self.at(b'<') && near && !chain.names.is_empty() {
                let mark = self.mark();
                let compared = self.compared;
                if let (Ok(count), true) = (self.type_arguments(), self.ends_generic()) {
                    // `Box<Int>(1)` makes one, `Box<Int>.self` names it.
                    if chain.names.len() > 1 && count > 0 || !self.at(b'(') || compared {
                        // `generic_types_name_themselves`
                        super::beyond_grammar();
                    }
                    for name in std::mem::take(&mut chain.names) {
                        self.emit_ref(RefKind::Type, name, None, NO_ARITY, None);
                    }
                    chain.called = None;
                    shape = Shape::Other;
                    continue;
                }
                self.back(&mark);
                if chain.implied {
                    super::beyond_grammar();
                }
                return Ok(shape);
            }
            if self.at(b'?') && near && self.operator_end(self.pos) == self.pos + 1 {
                let next = self.pos + 1;
                if b".[(!".iter().any(|&byte| self.punct_is(next, byte)) && self.adjacent(next) {
                    if !self.punct_is(next, b'.') {
                        shape = Shape::Other;
                        self.pos = next;
                        continue;
                    }
                    chain.dot = Some(self.byte_of(self.pos));
                    self.pos = next;
                    self.member(&mut chain, &mut shape, false)?;
                    continue;
                }
                if self.adjacent(next) && !self.closes(next) {
                    return Ok(shape);
                }
                // `rows[1]? += 1`, or `first?` in front of `.name` in the next line
                let dot = self.byte_of(self.pos);
                self.pos = next;
                chain.names.clear();
                if self.at(b'.') && !self.glued(self.pos, "..") {
                    chain.dot = Some(dot);
                    self.member(&mut chain, &mut shape, false)?;
                } else {
                    shape = Shape::Other;
                }
                continue;
            }
            if self.at(b'.') && !self.glued(self.pos, "..") {
                chain.dot = Some(self.byte_of(self.pos));
                self.member(&mut chain, &mut shape, true)?;
                continue;
            }
            if self.at(b'!') && near && !self.glued(self.pos, "!=") {
                self.pos += 1;
                chain.names.clear();
                chain.implied = false;
                shape = Shape::Other;
                continue;
            }
            if (self.at(b'(') || self.at(b'[')) && !self.gap_before(self.pos) {
                let labels = self.arguments()?;
                let arguments = u8::try_from(labels.len()).unwrap_or(254).min(254);
                let closures = self.closures()?;
                self.call(&mut chain, arguments, closures, &labels);
                shape = Self::called(shape);
                continue;
            }
            if chain.closes && self.at(b'{') {
                let closures = self.closures()?;
                if closures == 0 {
                    return Ok(shape);
                }
                if self.compared {
                    // `first ?? make { 1 }` is no call for the grammar.
                    super::beyond_grammar();
                }
                self.call(&mut chain, 0, closures, &[]);
                shape = Self::called(shape);
                continue;
            }
            return Ok(shape);
        }
    }

    fn called(shape: Shape) -> Shape {
        match shape {
            Shape::Name(name) => Shape::Call(name),
            _ => Shape::Other,
        }
    }

    /// `.name`, `.0`, `.self` at the dot.
    fn member(&mut self, chain: &mut Chain, shape: &mut Shape, plain: bool) -> Bail<()> {
        self.expect(b'.')?;
        if self.pos >= self.sig.len() {
            return Err(());
        }
        let name = self.pos;
        self.pos += 1;
        chain.closes = true;
        if self.tok(name).kind == Tok::Number {
            chain.names.clear();
            chain.called = None;
            *shape = Shape::Other;
            return Ok(());
        }
        self.is_word(name).then_some(()).ok_or(())?;
        chain.called = (!chain.implied || !plain).then_some(name);
        if plain && !chain.names.is_empty() && !self.word_is(name, "self") {
            chain.names.push(name);
        } else {
            chain.names.clear();
        }
        *shape = match *shape {
            Shape::Name(object) => Shape::Part(object, name),
            _ => Shape::Other,
        };
        Ok(())
    }

    /// `Row<Int>` is a type when nothing follows that a comparison could go on with.
    fn ends_generic(&self) -> bool {
        self.closes(self.pos)
            || self.gap_before(self.pos)
            || b"(.?![{".iter().any(|&byte| self.punct_is(self.pos, byte))
    }

    fn call(&mut self, chain: &mut Chain, arguments: u8, closures: u8, labels: &[String]) {
        chain.names.clear();
        chain.closes = true;
        chain.implied = false;
        let Some(name) = chain.called.take() else {
            return;
        };
        if self.compared {
            // `"_" + rows.joined()`: the grammar calls the sum.
            super::beyond_grammar_at(self.byte_of(name));
        }
        let arity = arguments.saturating_add(closures).min(254);
        let qualifier = chain.dot.map(|dot| {
            facts::clip_receiver(
                self.text
                    .get(chain.start..dot)
                    .unwrap_or_default()
                    .trim_end(),
                facts::QUALIFIER_TEXT_BUDGET,
            )
        });
        let identity = (labels.len() == arity as usize)
            .then(|| swift_labeled_identity(self.text_of(name), labels, None))
            .flatten();
        self.emit_ref(RefKind::Call, name, qualifier, arity, identity);
    }

    /// `{ .. } failure: { .. }` behind a call; returns how many.
    fn closures(&mut self) -> Bail<u8> {
        let mut count = 0u8;
        while self.at(b'{') && count == 0 && self.closure_ahead()
            || count > 0
                && self.is_word(self.pos)
                && !self.at_word("default")
                && self.punct_is(self.pos + 1, b':')
                && self.punct_is(self.pos + 2, b'{')
        {
            if !self.at(b'{') {
                if self.gap_before(self.pos) {
                    // `failure: { .. }` in a line of its own
                    super::beyond_grammar();
                }
                self.pos += 2;
            }
            self.closure()?;
            count = count.saturating_add(1).min(254);
        }
        Ok(count)
    }

    /// The `{` at the current token opens a closure and no body or accessor.
    fn closure_ahead(&self) -> bool {
        if let Some(word) = self.accessor(self.pos + 1)
            && matches!(self.text_of(word), "didSet" | "willSet")
        {
            return false;
        }
        if !self.no_closure {
            return true;
        }
        // `if rows.contains { $0.big } {`: a body follows behind the closure.
        let Some(end) = self.balance_end(self.pos) else {
            return false;
        };
        if end >= self.sig.len() || self.gap_before(end) {
            return false;
        }
        let operator = self.operator_end(end);
        b"{,.(".iter().any(|&byte| self.punct_is(end, byte))
            || self.word_is(end, "where")
            || operator > end && self.is_binary(end, operator)
    }

    /// `(1, by: row)` or `[1]`; returns the labels, `_` for none.
    fn arguments(&mut self) -> Bail<Vec<String>> {
        let close = if self.at(b'[') { b']' } else { b')' };
        self.pos += 1;
        self.with_closures(true, |skim| {
            let mut labels = Vec::new();
            while !skim.eat(close) {
                let mut label = "_".to_owned();
                if skim.is_word(skim.pos) && skim.punct_is(skim.pos + 1, b':') {
                    // `load(_:from:)` names a function.
                    let mut index = skim.pos;
                    while skim.is_word(index) && skim.punct_is(index + 1, b':') {
                        if matches!(
                            skim.text_of(index),
                            "self" | "super" | "true" | "false" | "nil"
                        ) {
                            super::beyond_grammar();
                        }
                        index += 2;
                    }
                    if skim.punct_is(index, close) {
                        skim.pos = index + 1;
                        labels.push(label);
                        return Ok(labels);
                    }
                    label = skim.text_of(skim.pos).to_owned();
                    skim.pos += 2;
                }
                let shape = skim.expression()?;
                if skim.eat_equals() {
                    // `check(row = try load())`
                    skim.expression()?;
                    labels.push(label);
                    if !skim.eat(b',') {
                        skim.expect(close)?;
                        break;
                    }
                    continue;
                }
                labels.push(label);
                match shape {
                    Shape::Name(name) => {
                        skim.emit_ref(RefKind::Value, name, None, NO_ARITY, None);
                    }
                    Shape::Part(object, name) => {
                        let object = skim.text_of(object).to_owned();
                        skim.emit_ref(RefKind::Value, name, Some(object), NO_ARITY, None);
                    }
                    _ => {}
                }
                if !skim.eat(b',') {
                    skim.expect(close)?;
                    break;
                }
            }
            Ok(labels)
        })
    }

    /// `(a, by: b)`, or a function type such as `(Row) -> Void`.
    fn tuple(&mut self) -> Bail<()> {
        let mark = self.mark();
        let read = self.with_closures(true, |skim| {
            skim.pos += 1;
            while !skim.eat(b')') {
                if skim.is_word(skim.pos) && skim.punct_is(skim.pos + 1, b':') {
                    skim.pos += 2;
                }
                skim.expression()?;
                if !skim.eat(b',') {
                    return skim.expect(b')');
                }
            }
            Ok(())
        });
        if self.punct_is(mark.pos + 1, b')') && !self.arrow_ahead() {
            // `()` is a value of the language and none of the grammar.
            super::beyond_grammar();
        }
        if read.is_err() || self.arrow_ahead() {
            super::beyond_grammar();
            self.back(&mark);
            self.a_type()?;
        }
        Ok(())
    }

    /// `[a, b]`, `[key: value]`, or a type such as `[Row]()`.
    fn list(&mut self) -> Bail<()> {
        let mark = self.mark();
        if self.a_type().is_ok()
            && (self.at(b'(') && self.adjacent(self.pos)
                || self.at(b'.')
                    && (self.word_is(self.pos + 1, "self") || self.word_is(self.pos + 1, "init")))
        {
            return Ok(());
        }
        self.back(&mark);
        if let Some(end) = self.balance_end(self.pos)
            && self.punct_is(end, b'.')
        {
            // The grammar takes `[Limits.small].first` for a member of an array type.
            for index in (self.pos + 1..end).filter(|&index| self.is_word(index)) {
                super::beyond_grammar_at(self.byte_of(index));
            }
        }
        self.with_closures(true, |skim| {
            skim.pos += 1;
            if skim.eat(b':') {
                return skim.expect(b']');
            }
            let mut keyed = None;
            while !skim.eat(b']') {
                if let Shape::Part(object, part) = skim.expression()?
                    && skim.word_is(part, "self")
                {
                    // `[Row.self, Cell.self]`
                    skim.emit_ref(RefKind::Type, object, None, NO_ARITY, None);
                    super::beyond_grammar_at(skim.byte_of(object));
                }
                let key = skim.eat(b':');
                if keyed.replace(key).is_some_and(|before| before != key) {
                    return Err(());
                }
                if key {
                    skim.expression()?;
                }
                if !skim.eat(b',') {
                    return skim.expect(b']');
                }
            }
            Ok(())
        })
    }

    fn closure(&mut self) -> Bail<()> {
        self.deeper(|skim| {
            skim.expect(b'{')?;
            let mark = skim.mark();
            if skim.signature().is_err() {
                skim.back(&mark);
            }
            let conditions = std::mem::replace(&mut skim.conditions, 0);
            skim.statements(Place::Local, false)?;
            let open = std::mem::replace(&mut skim.conditions, conditions);
            (open == 0).then_some(()).ok_or(())?;
            skim.expect(b'}')
        })
    }

    /// `@MainActor [weak self, id = row.id] (row: Row) async throws -> Int in`
    fn signature(&mut self) -> Bail<()> {
        while self.at(b'@') {
            self.attribute(true)?;
        }
        if self.eat(b'[') {
            while !self.eat(b']') {
                if self.is_word(self.pos + 1) || self.punct_is(self.pos + 1, b'(') {
                    // `weak`, `unowned(safe)`
                    if !self.eat_word("weak") {
                        self.eat_word("unowned").then_some(()).ok_or(())?;
                    }
                    if self.at(b'(') {
                        self.skip_balanced()?;
                    }
                }
                self.is_word(self.pos).then_some(()).ok_or(())?;
                self.pos += 1;
                if self.eat_equals() {
                    self.with_closures(true, Self::expression)?;
                }
                if !self.eat(b',') {
                    self.expect(b']')?;
                    break;
                }
            }
        }
        if self.eat(b'(') {
            while !self.eat(b')') {
                while self.at(b'@') {
                    self.attribute(true)?;
                }
                self.is_word(self.pos).then_some(()).ok_or(())?;
                self.pos += 1;
                if self.is_word(self.pos) {
                    self.pos += 1;
                }
                if self.eat(b':') {
                    self.a_type()?;
                }
                if !self.eat(b',') {
                    self.expect(b')')?;
                    break;
                }
            }
        } else if self.is_name(self.pos) && !self.arrow_ahead() {
            self.pos += 1;
            while self.eat(b',') {
                self.name()?;
            }
        }
        self.effects()?;
        if self.eat_glued("->") {
            self.a_type()?;
        }
        self.eat_word("in").then_some(()).ok_or(())
    }

    /// `\Row.name`, `\.rows[0]?.id`
    fn key_path(&mut self) -> Bail<()> {
        self.pos += 1;
        if self.at(b'[') || self.at(b'(') {
            self.a_type()?;
        } else if self.is_word(self.pos) {
            self.pos += 1;
            if self.at(b'<') && self.adjacent(self.pos) {
                self.type_arguments()?;
            }
        }
        while self.adjacent(self.pos) {
            if self.at(b'.')
                && self.pos + 1 < self.sig.len()
                && matches!(self.tok(self.pos + 1).kind, Tok::Word | Tok::Number)
            {
                self.pos += 2;
            } else if self.at(b'.') && b"[!?".iter().any(|&byte| self.punct_is(self.pos + 1, byte))
                || self.at(b'?') && self.operator_end(self.pos) == self.pos + 1
                || self.at(b'!') && !self.glued(self.pos, "!=")
            {
                self.pos += 1;
            } else if self.at(b'[') || self.at(b'(') {
                self.arguments()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    /// `#selector(load)`, `#available(iOS 13, *)`, `#Preview { .. }`; returns whether nothing can
    /// hang on it.
    fn hashed(&mut self) -> Bail<bool> {
        self.pos += 1;
        if !self.is_word(self.pos) || !self.adjacent(self.pos) || self.at_directive(self.pos - 1) {
            return Err(());
        }
        let word = self.text_of(self.pos);
        if self.pos > 1 && self.is_word(self.pos - 2) && self.adjacent(self.pos - 1) {
            // `if#available(..)`
            super::beyond_grammar();
        }
        self.pos += 1;
        match word {
            "available" | "unavailable" => {
                self.expect(b'(')?;
                loop {
                    if !self.eat(b'*') {
                        let platform = self.name()?;
                        while self.is_name(self.pos) && !self.text_of(self.pos).starts_with('$') {
                            self.pos += 1;
                        }
                        if self.tok(self.pos).kind == Tok::Number {
                            self.pos += 1;
                        } else if self
                            .text_of(platform)
                            .contains(|ch: char| ch.is_ascii_digit())
                        {
                            return Err(());
                        }
                    }
                    if !self.eat(b',') {
                        break;
                    }
                }
                self.expect(b')')?;
                return Ok(true);
            }
            "_hasSymbol" | "error" | "warning" | "sourceLocation" => {
                self.skip_balanced()?;
                return Ok(true);
            }
            "selector" | "keyPath" | "colorLiteral" | "fileLiteral" | "imageLiteral" => {
                self.tuple()?;
                return Ok(false);
            }
            _ => {}
        }
        if self.at(b'<') && self.adjacent(self.pos) {
            self.type_arguments()?;
        }
        if self.at(b'(') && !self.gap_before(self.pos) {
            self.arguments()?;
        }
        self.closures()?;
        Ok(false)
    }

    /// A text with the expressions in it.
    fn text_parts(&mut self) -> Bail<()> {
        self.with_closures(true, |skim| {
            loop {
                let text = skim.text_of(skim.pos);
                skim.pos += 1;
                if !opens_expression(text) {
                    return Ok(());
                }
                loop {
                    if skim.is_word(skim.pos) && skim.punct_is(skim.pos + 1, b':') {
                        skim.pos += 2;
                    }
                    skim.expression()?;
                    if !skim.eat(b',') {
                        break;
                    }
                }
                if skim.pos >= skim.sig.len() || !skim.text_of(skim.pos).starts_with(')') {
                    return Err(());
                }
            }
        })
    }
}

/// The engine's labeled identity (`name(label:...)`, `?` marking defaulted
/// parameters) for Swift declarations and calls.
fn swift_labeled_identity(
    name: &str,
    labels: &[String],
    defaulted: Option<&[bool]>,
) -> Option<String> {
    if labels.is_empty()
        || labels.iter().any(String::is_empty)
        || defaulted.is_some_and(|parameters| parameters.len() != labels.len())
    {
        return None;
    }
    let mut identity = String::with_capacity(name.len() + labels.len() * 2 + 2);
    identity.push_str(name);
    identity.push('(');
    for (index, label) in labels.iter().enumerate() {
        identity.push_str(label);
        if defaulted.is_some_and(|parameters| parameters[index]) {
            identity.push('?');
        }
        identity.push(':');
    }
    identity.push(')');
    Some(identity)
}

#[cfg(all(test, feature = "lang-swift"))]
#[allow(clippy::expect_used)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree};
    use crate::domain::facts::RefKind;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// The engine side of the oracle, mirroring the dispatch for a Swift file:
    /// grammar pack plus the SQL post-parse, before the shared tails both
    /// paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Swift, path, Some(source))
                .expect("Swift pack");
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
            crate::extract::lang::lookup_for_source(FileType::Swift, path, Some(source))
                .expect("Swift pack");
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
            "forms.swift",
            "import Foundation\n\n/// Kinds of rows.\npublic enum Kind: String {\n    case big = \"big\"\n    indirect case nested(Kind, by: Int)\n}\n\n@MainActor\npublic final class Store<Row: Face>: Base<Row>, Listener {\n    @Published private(set) var rows: [Row] = []\n    weak var owner: Owner?\n    lazy var cache: Cache = Cache(size: 1_000)\n    static let shared: Store = make()\n    var size: Int {\n        get { rows.count }\n        set { limit = newValue }\n    }\n    var name: String = \"a\" {\n        didSet { changed(from: oldValue) }\n    }\n\n    init(_ rows: [Row] = [], onLoad handler: @escaping (Row) -> Void) throws {\n        self.rows = rows\n        try super.init(handler)\n    }\n\n    func load<T>(id: Int, as type: T.Type) async throws -> Row? where T: Face {\n        guard let row = rows.first(where: { $0.id == id }), case .big(let size) = row.kind else {\n            throw Missing.row(id)\n        }\n        let made = try await Loader(size: size).load(id)\n        for case let entry? in entries where entry.id > 1 {\n            entry.close()\n        }\n        outer: while size < 3, let next = queue.pop() {\n            if next.done { continue outer } else if !next.open { break }\n        }\n        switch row.kind {\n        case .big(let size) where size > 1, .small:\n            handle(size)\n        case is Row:\n            return nil\n        default:\n            break\n        }\n        let label = made.isEmpty ? \"none\" : \"\\(made.count) of \\(size, by: 2)\"\n        defer { lock.unlock() }\n        do {\n            try close()\n        } catch let error as Missing {\n            report(error)\n        } catch {\n            print(label)\n        }\n        repeat { size += 1 } while size < limit\n        queue.async(group: nil) { [weak self] in self?.reload() }\n        let sorted = rows.map(\\.id).sorted(by: >).reduce(0, +)\n        return Row(id: sorted, names: [\"a\": 1, \"b\": 2])\n    }\n\n    subscript(index: Int) -> Row { rows[index] }\n}\n",
        ),
        ("x.swift", ""),
        (
            "x.swift",
            "import Foundation\nimport ArgumentParser\n\npublic struct Config: ParsableArguments {\n    public var verbose: Bool = false\n    var name: String\n    let count: Int = 3\n    var computed: String { \"x\" }\n    public init() {}\n    func run() -> String { return name }\n}\n",
        ),
        (
            "x.swift",
            "protocol P {\n    func act() -> Int\n    var id: Int { get }\n}\n\nenum Color {\n    case red, green\n    case blue(Int)\n}\n\nextension Config {\n    func extra(label x: Int, _ y: String) -> Bool { return true }\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = compute(1, other)\n    let b = obj.method(\"x\", flag: yes)\n    let c = obj.items[0]\n    let d = make(Self.Thing.self)\n    sink(a)\n    sink(obj.field)\n    print(a)\n}\nfunc compute(_ x: Int, _ y: Bool) -> Bool { return true }\n",
        ),
        (
            "x.swift",
            "func f() {\n    var a: Int = 1\n    let b = Maker()\n    let c = build()\n    var d: Config? = nil\n    let e: [String] = []\n}\nstruct Maker {}\nfunc build() -> Int { return 0 }\n",
        ),
        (
            "x.swift",
            "@main\nstruct App: AppProtocol, Base {\n    @Published var title: String = \"\"\n}\nclass Sub: SuperClass, P1, P2 {}\nactor Worker {}\ntypealias Handler = (Int) -> String\n",
        ),
        (
            "x.swift",
            "func f(name: String) {\n    let s = \"hello \\(name) world\"\n    let t = \"\"\"\n        multi \\(name.uppercased())\n        \"\"\"\n    let u = #\"raw \\(name)\"#\n    let v = items.map { $0 + 1 }\n    let w = items.map { item in item + 1 }\n}\n",
        ),
        (
            "x.swift",
            "func f(xs: [Int]) -> Int {\n    var total = 0\n    for x in xs {\n        if let y = transform(x) {\n            total += y\n        }\n    }\n    guard total > 0 else { return 0 }\n    defer { cleanup() }\n    return total\n}\n",
        ),
        (
            "x.swift",
            "import XCTest\n\nclass FeatureTests: XCTestCase {\n    func testThing() { XCTAssertTrue(ok) }\n    func helper() {}\n}\n@Test func sampleTest() {}\nvar ok = true\n",
        ),
        (
            "x.swift",
            "struct Box<T: Equatable> {\n    var value: T\n    func unwrap() -> T? { return nil }\n}\nfunc id<T>(_ v: T) -> T where T: Sendable { return v }\nlet xs: Dictionary<String, Array<Int>> = [:]\n",
        ),
        (
            "x.swift",
            "struct Outer {\n    struct Inner { var x: Int = 0 }\n    enum Kind { case a }\n    static let shared = Outer()\n    private(set) var state: Int = 0\n    subscript(i: Int) -> Int { return i }\n    deinit {}\n}\n",
        ),
        (
            "x.swift",
            "// File doc line.\n// Second line.\n\n/// Doc for Thing.\n/// More detail here.\npublic class Thing {\n    /// Doc for field.\n    var field: Int = 0\n    // plain comment\n    var other = 1\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = Foo<Int>(x: 1)\n    let b = Array(repeating: 0, count: 3)\n    let c = try? risky()\n    let d = a?.name ?? fallback\n    result = obj?.run()\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    print(obj.field)\n    assert(ok)\n    sink(print)\n    sink(print(1))\n}\nfunc sink(_ x: Any) {}\nvar ok = true\n",
        ),
        (
            "x.swift",
            "func print(_ x: Int) {}\nfunc f() { print(3) }\n",
        ),
        (
            "x.swift",
            "@objc enum E: Int {\n    case a = 1\n    case b, c\n    indirect case rec\n}\nenum S: String {\n    case x = \"x\"\n}\n",
        ),
        (
            "x.swift",
            "class C {\n    var a: Int = 1\n    var b: String\n    var c = 2\n    private var d: Bool { true }\n}\nstruct S {\n    var e: Int = 3\n}\nactor A {\n    var f: Int = 4\n}\nenum En {\n    case a\n    var g: Int { 1 }\n}\n",
        ),
        (
            "x.swift",
            "import Foundation\nimport A.B.C\n@_exported import X\nimport class Foundation.NSObject\n",
        ),
        (
            "x.swift",
            "func f(a: Int?, b: (Int, String), c: Int = 3, d: Dictionary<String, Int>) -> (Int, String)? { return nil }\n",
        ),
        (
            "x.swift",
            "func f() {\n    defer { cleanup() }\n    guard ready else { return }\n}\n",
        ),
        (
            "x.swift",
            "struct S {\n    var a: Int = 1\n    let b: String\n    var c: Bool { true }\n}\n",
        ),
        (
            "x.swift",
            "protocol P {\n    var id: Int { get }\n    associatedtype Item\n}\n",
        ),
        (
            "x.swift",
            "enum E {\n    case a\n    case b, c, d\n    case e(Int)\n    case f(Int), g(String)\n    case h = \"x\"\n}\n",
        ),
        (
            "x.swift",
            "enum E {\n    case f(Maker), g(String), h\n    case x(Maker)\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "protocol P {\n    init(value: Int)\n    subscript(i: Int) -> String { get }\n}\n",
        ),
        (
            "x.swift",
            "struct V {\n    static func == (lhs: V, rhs: V) -> Bool { return true }\n    static prefix func ! (x: V) -> V { return x }\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = arr[idx]\n    let b = obj.items[key]\n    let c = arr[0]\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    a(1) { one() }\n    b { two() }\n    c(1, { three() })\n    d(1) { four() } e: { five() }\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    a.b.c()\n    a.b.c.d()\n    self.method()\n    sink(self.field)\n    sink(self)\n}\n",
        ),
        (
            "x.swift",
            "public var pubTop = 1\n@available(iOS 13, *)\ntypealias H = (Int) -> Maker\npublic typealias P = Maker\n",
        ),
        (
            "x.swift",
            "func f(a: Maker<Int>, b: Outer.Inner, c: Maker?, d: Maker!, e: Int..., f: inout Maker, g: (Maker) -> Maker) -> Maker? { return nil }\nstruct Maker<T> {}\nstruct Outer { struct Inner {} }\n",
        ),
        (
            "x.swift",
            "func outer() {\n    func inner() { sink() }\n    struct Local { var x: Maker = Maker() }\n    inner()\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f(x: Int) {\n    switch x {\n    case 1: one()\n    case 2: two()\n    default: break\n    }\n}\n",
        ),
        (
            "x.swift",
            "#if DEBUG\nstruct DebugOnly {}\n#endif\n#if canImport(Foo)\nstruct WithFoo {}\n#endif\n",
        ),
        (
            "x.swift",
            "struct S {\n    init?(value: Int) { self.v = value }\n    required init() {}\n    convenience init(other: S) { self.init() }\n    var v: Int = 0\n}\n",
        ),
        (
            "x.swift",
            "extension Array where Element == Maker {\n    func firstMaker() -> Maker? { return nil }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let a = Maker.self\n    let b = \\Maker.prop\n    let c = id<Int>(3)\n    let d = Maker.make()\n}\nstruct Maker { var prop: Int = 0; static func make() -> Maker { return Maker() } }\n",
        ),
        (
            "x.swift",
            "func f() {\n    x!.method()\n    obj!.run()\n    let y = maybe!\n}\n",
        ),
        (
            "x.swift",
            "func f(handler: @escaping (Int) -> Maker, plain: () -> Void) {}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "@available(macOS 12, *)\npublic func modern() {}\n@discardableResult func maybe() -> Maker { return Maker() }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    sink(Self.x)\n    sink(Self)\n    sink(a?.b)\n    sink(super.x)\n}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let g = { (x: Maker) in sink(x) }\n    let h = { (y: Maker, z: Int) -> Maker in return y }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "extension Outer {\n    struct Inner {}\n    func meth() {}\n}\nstruct Outer {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    let xs = [a, b]\n    let ys = [Maker(), build()]\n    let d = [\"k\": v]\n}\nstruct Maker {}\nfunc build() -> Int { return 0 }\n",
        ),
        (
            "x.swift",
            "func f(x: Any) {\n    let a = x as? Maker\n    let b = x as! Maker\n    if x is Maker { sink() }\n    if #available(iOS 13, *) { modern() }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    items.map\n    { $0 + 1 }\n    items.map { $0 }\n}\n",
        ),
        (
            "x.swift",
            "func f(a: (Maker), b: Maker) -> Maker! { return a }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f(p: (x: Maker, y: Int), q: (Maker, Int)) { sink() }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() {\n    obj.foo<Int>(1)\n    obj.foo(2)\n}\n",
        ),
        (
            "x.swift",
            "func f() throws(Maker) -> Maker { throw Maker() }\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "func f() async {\n    for await x in stream { sink(x) }\n    do { try risky() } catch let e as Maker { handle(e) }\n}\nstruct Maker {}\n",
        ),
        (
            "x.swift",
            "@Foo<Maker> func f() {}\n@Bar(Maker.self) func g() {}\nstruct Maker {}\n",
        ),
    ];

    const BAIL_FIXTURES: &[(&str, &str)] = &[
        ("x.swift", "struct {\n"),
        ("x.swift", "func f() { let s = \"open\n}\n"),
        ("x.swift", "class C: {\n}\n"),
        ("x.swift", "func f(a: ) {}\n"),
        ("x.swift", "struct S<T> {\n"),
        ("x.swift", "func f() { let x = arr[\n}\n"),
    ];

    /// The grammar takes the closure in `let row = load(1) { .. }` for the accessors of `row`, so
    /// it counts one argument less and, for `(..) {`, binds nothing.
    #[test]
    fn a_closure_behind_a_value_is_an_argument() {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Swift, "a.swift", None)
                .expect("Swift pack");
        let source = "func f() {\n    let a = map[key] { 1 }\n    let b = Store(1) { 2 }\n}\n";
        let parsed = super::extract("a.swift", source.as_bytes(), false, true, &pack.hooks)
            .expect("a parsed file");
        let calls: Vec<_> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| (reference.name.as_ref(), reference.arity))
            .collect();
        assert_eq!(calls, [("map", 2), ("Store", 2)]);
        let bound: Vec<_> = parsed
            .facts
            .bindings
            .iter()
            .map(|binding| (binding.name.as_ref(), binding.type_name.as_ref()))
            .collect();
        assert_eq!(bound, [("a", "map()"), ("b", "Store")]);
    }

    /// The grammar takes `Box<Row>.make` for two comparisons and loses both types.
    #[test]
    fn generic_types_name_themselves() {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Swift, "a.swift", None)
                .expect("Swift pack");
        let source = "func f() {\n    use(Box<Row>.make(1))\n    let less = a<b\n}\n";
        let parsed = super::extract("a.swift", source.as_bytes(), false, true, &pack.hooks)
            .expect("a parsed file");
        let named: Vec<_> = parsed
            .facts
            .refs
            .iter()
            .map(|reference| {
                let qualifier = reference.qualifier.as_ref().map(|name| name.as_ref());
                (reference.name.as_ref(), reference.kind, qualifier)
            })
            .collect();
        assert_eq!(
            named,
            [
                ("Box", RefKind::Type, None),
                ("Row", RefKind::Type, None),
                ("make", RefKind::Call, Some("Box<Row>")),
                ("use", RefKind::Call, None),
            ]
        );
    }

    /// Valid forms that the grammar rejects or joins with the next line.
    #[test]
    fn old_and_broken_lines_are_read() {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Swift, "a.swift", None)
                .expect("Swift pack");
        let source = concat!(
            "protocol Store: class, Base {\n    func load(_ row: Row\n        .Type)\n}\n",
            "func f() {\n    let rest = row.start...\n    check(rest)\n",
            "    let text = \"\"\"\n        a \\ \n        b\n        \"\"\"\n    use(text)\n}\n",
        );
        let parsed = super::extract("a.swift", source.as_bytes(), false, true, &pack.hooks)
            .expect("a parsed file");
        let named: Vec<_> = parsed
            .facts
            .refs
            .iter()
            .filter(|reference| reference.kind != RefKind::Value)
            .map(|reference| (reference.name.as_ref(), reference.kind, reference.line))
            .collect();
        assert_eq!(
            named,
            [
                ("Base", RefKind::Implement, 1),
                ("Row", RefKind::Type, 2),
                ("Type", RefKind::Type, 3),
                ("check", RefKind::Call, 7),
                ("use", RefKind::Call, 12),
            ]
        );
    }

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        let mut failures = Vec::new();
        for (path, source) in MATCH_FIXTURES {
            match check(path, source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => failures.push(format!("given up:\n{source}")),
                Err(difference) => failures.push(format!("{difference}\n{source}")),
            }
        }
        if !failures.is_empty() {
            return Err(failures.join("\n"));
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
        crate::extract::fast::support::probe("swift", check);
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(MATCH_FIXTURES, b"{}[]()'\";=<.`$@:", check)
    }

    const SWIFT_AP_ROOT: &str = ".cache/corpus-snapshots/852915178368b536a6cd246c8f58e382659a7d238e0d11d2ed736cb689b143c2/source/source";

    fn corpus_swift_files() -> Vec<PathBuf> {
        fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "swift") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(SWIFT_AP_ROOT);
        let mut files = Vec::new();
        collect(&root, &mut files);
        files.sort();
        files
    }

    /// Every file is read, with the facts of the engine wherever the grammar takes it.
    fn corpus_matches(limit: usize) -> Result<(), String> {
        let files = corpus_swift_files();
        if files.is_empty() {
            return Err(format!("no Swift corpus files under {SWIFT_AP_ROOT}"));
        }
        let (mut identical, mut rejected) = (0usize, 0usize);
        let mut failures = Vec::new();
        for path in files.iter().take(limit) {
            let display = path.to_string_lossy().replace('\\', "/");
            let source = std::fs::read(path).map_err(|err| err.to_string())?;
            match check(&display, &source) {
                Ok(true) => identical += 1,
                Ok(false) => failures.push(format!("given up: {display}")),
                Err(diff) if diff.starts_with("coverage: fast Complete != engine ParseErrors") => {
                    rejected += 1;
                }
                Err(diff) => failures.push(format!("{display}: {diff}")),
            }
        }
        eprintln!("corpus identical={identical} rejected by the grammar={rejected}");
        if failures.is_empty() {
            return Ok(());
        }
        Err(failures.join("\n"))
    }

    #[test]
    #[ignore = "needs the local corpus snapshot; the gate runs it where snapshots exist"]
    fn corpus_sample_matches_engine() -> Result<(), String> {
        corpus_matches(48)
    }

    #[test]
    #[ignore = "full-corpus oracle; run with --ignored"]
    fn corpus_full_matches_engine() -> Result<(), String> {
        corpus_matches(usize::MAX)
    }
}
