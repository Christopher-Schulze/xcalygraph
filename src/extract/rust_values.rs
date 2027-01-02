//! What `crate::resolve::rust_flow` follows in a Rust file: the text of the value behind each name
//! that a `let`, a pattern, a loop or a closure introduces. The bindings of the readers keep the
//! head of a call or a type; here stands what is written, with arguments and closures.
//!
//! A line is `line\tat\tfrom\tto\tkind\tpattern\tvalue`: where the pattern stands, where its names
//! hold, how the value is taken apart, and both texts. A value with an open bracket is the call
//! that takes the closure whose parameters the pattern lists.

use super::constant_reads::Scopes;
use super::engine::{Parsed, Spans};
use super::fast::lexer::{Tok, Token};
use super::paired::Paired;
use crate::domain::facts::{
    self, Binding, Facts, RefKind, RustValueKind, SourceIdentity, SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use std::ops::Range;

/// Characters of a value or pattern that is kept.
const LONGEST: usize = 400;
/// Tokens of a pattern, and of the path in front of a call.
const PATTERN: usize = 96;

struct Line {
    at: usize,
    holds: Range<usize>,
    kind: RustValueKind,
    pattern: Range<usize>,
    value: Range<usize>,
}

struct Reader<'t> {
    code: Paired<'t>,
    /// The bracket around each open one, by nesting; filled while the file is read.
    around: Vec<usize>,
    lines: Vec<Line>,
    /// Methods that the file declares more than once: the argument of a call tells them apart.
    repeated: FastSet<Name>,
}

/// Adds the lines of a file whose words are `tokens`: the fast reader has them at hand.
pub(super) fn add(text: &str, tokens: impl Iterator<Item = Token>, parsed: &mut Parsed) {
    let (spans, facts) = (&parsed.spans, &mut parsed.facts);
    let mut read: FastSet<&str> = FastSet::default();
    // Most calls of a file stand behind the same few receivers.
    let qualifiers: FastSet<_> = facts
        .refs
        .iter()
        .filter(|reference| reference.kind == RefKind::Call)
        .filter_map(|reference| reference.qualifier)
        .collect();
    for qualifier in &qualifiers {
        read.extend(words(qualifier.as_str()));
    }
    let code = Paired::new(text, tokens);
    local_items(&code, spans, facts);
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    let fields = written_fields(&code, spans, facts, &mut identities);
    let mut locals = String::new();
    if !read.is_empty() {
        macro_bindings(&code, spans, facts);
        let mut reader = Reader {
            code,
            around: Vec::new(),
            lines: Vec::new(),
            repeated: repeated_methods(facts),
        };
        reader.read();
        locals = reader.kept(read, facts);
    }
    for (kind, identity) in [
        (SourceIdentityKind::WrittenLocals, locals),
        (SourceIdentityKind::WrittenFields, fields),
    ] {
        if !identity.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity,
            });
        }
    }
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = (!identities.is_empty()).then(|| identities.into_boxed_slice());
}

/// A local item is visible even before its declaration, but only in the
/// innermost block that contains it. Advance once across the ordered spans.
fn local_items(code: &Paired<'_>, spans: &Spans, facts: &mut Facts) {
    let Some(identities) = facts.source_identities.as_deref_mut() else {
        return;
    };
    let mut at = 0;
    let mut blocks = Vec::new();
    for entry in identities {
        if entry.kind != SourceIdentityKind::Symbol {
            break;
        }
        let index = entry.index as usize;
        let symbol = &facts.symbols[index];
        if !matches!(symbol.kind(), SymKind::Const | SymKind::Var)
            || !symbol.owner.is_empty()
            || !symbol.parent.is_some_and(|parent| {
                matches!(
                    facts.symbols[parent as usize].kind(),
                    SymKind::Fn | SymKind::Method
                )
            })
        {
            continue;
        }
        let start = spans[index].0;
        while at < code.count() && code.start(at) < start {
            if code.opens(at) && code.start(code.partner[at] as usize) < start {
                at = code.behind(at);
                continue;
            }
            match code.at(at) {
                "{" => blocks.push(at),
                "}" => {
                    blocks.pop();
                }
                _ => {}
            }
            at += 1;
        }
        if let Some(&open) = blocks.last() {
            let close = code.partner[open] as usize;
            if code.at(close) == "}" {
                let mut attr = at;
                while code.before(attr, 1) == "]" {
                    let bracket = code.partner[attr - 1] as usize;
                    if code.at(bracket) != "[" || code.before(bracket, 1) != "#" {
                        break;
                    }
                    if matches!(code.at(bracket + 1), "cfg" | "cfg_attr") {
                        facts.symbols[index].flags |= facts::FLAG_RUST_CONDITIONAL_LOCAL;
                        break;
                    }
                    attr = bracket - 1;
                }
                entry.identity = format!(
                    "{}{}:{}",
                    facts::BLOCK_LOCAL,
                    code.start(open),
                    code.start(close)
                );
            }
        }
    }
}

/// A local, single-arm macro can bind a name supplied by its caller. Follow the
/// initializer only when the arm inserts the caller's code under that binding.
struct MacroBinding<'t> {
    after: usize,
    method: &'t str,
    literal_mut: bool,
    pattern: bool,
    statements: bool,
}

impl<'t> MacroBinding<'t> {
    fn read(code: &Paired<'t>, start: usize, end: usize) -> Option<Self> {
        let at = code
            .tokens
            .binary_search_by_key(&(start as u32), |token| token.start)
            .ok()?;
        let open = at + 3;
        let matcher = open + 1;
        let arrow = code.behind(matcher);
        let close = *code.partner.get(open)? as usize;
        let expansion = arrow + 2;
        let after = code.behind(expansion);
        if code.at(at) != "macro_rules"
            || code.at(open) != "{"
            || code.at(matcher) != "("
            || code.before(arrow, 1) != ")"
            || arrow - matcher > 24
            || code.at(arrow) != "="
            || code.at(arrow + 1) != ">"
            || code.at(expansion) != "{"
            || code.before(after, 1) != "}"
            || after + usize::from(code.at(after) == ";") != close
            || code.at(close) != "}"
        {
            return None;
        }
        let parts: smallvec::SmallVec<[&str; 24]> =
            (matcher + 1..arrow - 1).map(|i| code.at(i)).collect();
        let ["$", source, ":", "ident", ",", rest @ ..] = parts.as_slice() else {
            return None;
        };
        let literal_mut = rest.first() == Some(&"mut");
        let ["$", name, ":", fragment, "=", ">", body @ ..] = &rest[usize::from(literal_mut)..]
        else {
            return None;
        };
        let pattern = matches!(*fragment, "pat" | "pat_param");
        if !pattern && *fragment != "ident" {
            return None;
        }
        let (payload, statements) = match body {
            ["$", value, ":", "expr"] => (*value, false),
            ["{", "$", "(", "$", value, ":", "stmt", ")", "*", "}"] => (*value, true),
            _ => return None,
        };

        let method = Self::initializer(
            code,
            expansion + 1..after,
            source,
            name,
            payload,
            statements,
        )?;
        Some(Self {
            after: end,
            method,
            literal_mut,
            pattern,
            statements,
        })
    }

    fn initializer(
        code: &Paired<'t>,
        expansion: Range<usize>,
        source: &str,
        name: &str,
        payload: &str,
        statements: bool,
    ) -> Option<&'t str> {
        let mut first = expansion.start;
        while code.at(first) == "#" && code.at(first + 1) == "[" && code.at(first + 2) == "allow" {
            first = code.behind(first + 1);
        }
        if code.at(first) == "{" && code.behind(first) + 1 == expansion.end {
            first += 1;
        }
        if code.at(first) != "let" {
            return None;
        }
        let bind = first + 1 + usize::from(code.at(first + 1) == "mut");
        let ["$", bound, "=", "$", from, ".", method, "(", ")", ";"] =
            std::array::from_fn(|i| code.at(bind + i))
        else {
            return None;
        };
        if bound != name || from != source || !code.is_word(bind + 6) {
            return None;
        }
        // Stop at a rebinding, the end of the block or another substitution.
        let insert = (bind + 10..expansion.end)
            .find(|&i| matches!(code.at(i), "$" | "let" | "}" | "|" | ";" | "!"))?;
        let used = if statements {
            std::array::from_fn(|i| code.at(insert + i)) == ["$", "(", "$", payload, ")", "*"]
        } else {
            code.at(insert) == "$" && code.at(insert + 1) == payload
        };
        // A second insertion can see another binding of the same name.
        let next = insert + if statements { 6 } else { 2 };
        (used && !(next..expansion.end).any(|i| code.at(i) == "$" && code.at(i + 1) == payload))
            .then_some(method)
    }

    fn at(&self, code: &Paired<'_>, call: &facts::Ref) -> Option<Binding> {
        if (call.byte as usize) < self.after {
            return None;
        }
        let at = code
            .tokens
            .binary_search_by_key(&call.byte, |token| token.start)
            .ok()?;
        let open = at + 2;
        let close = *code.partner.get(open)? as usize;
        let source = open + 1;
        let mutable = code.at(source + 2) == "mut";
        let name = source + 2 + usize::from(mutable);
        let payload = name + 3;
        if code.at(at + 1) != "!"
            || !matches!(
                (code.at(open), code.at(close)),
                ("(", ")") | ("[", "]") | ("{", "}")
            )
            || !code.is_word(source)
            || code.at(source + 1) != ","
            || self.literal_mut && !mutable
            || mutable && !self.literal_mut && !self.pattern
            || !code.is_word(name)
            || matches!(code.at(name), "_" | "self" | "Self")
            || code.at(name + 1) != "="
            || code.at(name + 2) != ">"
            || payload >= close
            || self.statements && (code.at(payload) != "{" || code.behind(payload) != close)
        {
            return None;
        }
        Some(Binding {
            scope: call.scope,
            name: Name::new(code.at(name)),
            type_name: Name::new(&format!(
                "{}{},{}()",
                facts::CHAIN_QUALIFIER_PREFIX,
                code.at(source),
                self.method
            )),
            line: code.line(name),
            visibility: Some(code.start(payload) as u32..code.start(close) as u32),
            value_byte: code.start(name) as u32,
            declared: false,
        })
    }
}

fn macro_bindings(code: &Paired<'_>, spans: &Spans, facts: &mut Facts) {
    let mut rules = FastMap::default();
    for (symbol, &(start, end)) in facts.symbols.iter().zip(spans) {
        if symbol.kind() == SymKind::Macro {
            rules
                .entry(symbol.name)
                .and_modify(|rule| *rule = None)
                .or_insert_with(|| {
                    symbol
                        .parent
                        .is_none()
                        .then(|| MacroBinding::read(code, start, end))
                        .flatten()
                });
        }
    }
    if rules.values().any(Option::is_some) {
        for call in &facts.refs {
            if call.kind == RefKind::Call
                && call.qualifier.is_none()
                && call.arity == facts::NO_ARITY
                && let Some(Some(rule)) = rules.get(&call.name)
                && let Some(binding) = rule.at(code, call)
            {
                facts.bindings.push(binding);
            }
        }
    }
}

/// Keeps the header of each function whose signature had to do without the types of its parameters.
pub(super) fn add_headers(text: &str, spans: &Spans, facts: &mut Facts) {
    const SIGNATURE: usize = 160;
    const LONGEST_HEADER: usize = 2048;
    let mut added = Vec::new();
    for (index, (symbol, &(start, end))) in facts.symbols.iter().zip(spans).enumerate() {
        let Some(source) = text
            .get(start..end)
            .filter(|source| source.len() > SIGNATURE && symbol.kind().is_callable())
        else {
            continue;
        };
        let Some(length) =
            header_length(source).filter(|&at| (SIGNATURE..LONGEST_HEADER).contains(&at))
        else {
            continue;
        };
        let header = facts::normalize_space(&source[..length]);
        // Comments and attributes between the parameters are no part of a type.
        if header.contains("//") || header.contains("/*") || header.contains("#[") {
            continue;
        }
        let header = super::engine::tidy_rust_brackets(&header);
        if header.trim_end() != symbol.signature.trim_end()
            && let Ok(index) = u32::try_from(index)
        {
            added.push(SourceIdentity {
                kind: SourceIdentityKind::Parameters,
                index,
                identity: header.trim_end().to_owned(),
            });
        }
    }
    if added.is_empty() {
        return;
    }
    let known = facts.source_identities.take();
    let mut identities = known.unwrap_or_default().into_vec();
    identities.extend(added);
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

/// The place of the `{` or `;` behind the header of a function.
fn header_length(source: &str) -> Option<usize> {
    let mut depth = 0_i32;
    for (at, byte) in source.bytes().enumerate() {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'{' | b';' if depth == 0 => return Some(at),
            b'"' => return None,
            _ => {}
        }
    }
    None
}

fn repeated_methods(facts: &Facts) -> FastSet<Name> {
    let methods = facts.symbols.iter();
    let methods = methods.filter(|symbol| symbol.kind() == SymKind::Method);
    let mut names: Vec<Name> = methods.map(|symbol| symbol.name).collect();
    names.sort_unstable();
    names
        .windows(2)
        .filter(|pair| pair[0] == pair[1])
        .map(|pair| pair[0])
        .collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .filter(|word| !word.is_empty())
}

/// Only direct derives on the type count. A cfg_attr may never apply.
fn derives(code: &Paired<'_>, mut at: usize, start: usize) -> String {
    if code.before(at, 1) == ")" {
        let open = code.partner[at - 1] as usize;
        if code.at(open) == "(" && code.before(open, 1) == "pub" {
            at = open;
        }
    }
    if code.before(at, 1) == "pub" {
        at -= 1;
    }
    // A macro in the type's body can contain another declaration as tokens.
    if code.start(at) != start {
        return String::new();
    }
    let mut names = String::new();
    while code.before(at, 1) == "]" {
        let open = code.partner[at - 1] as usize;
        if code.at(open) != "[" || code.before(open, 1) != "#" {
            break;
        }
        if code.at(open + 1) == "derive"
            && code.at(open + 2) == "("
            && code.behind(open + 2) == at - 1
        {
            for path in code.arguments(open + 2) {
                if path.len() == 1 && code.is_word(path.start) {
                    if !names.is_empty() {
                        names.push(' ');
                    }
                    names.push_str(code.at(path.start));
                }
            }
        }
        at = open - 1;
    }
    names
}

/// The fields of the variants of enums, `symbol\tname\ttype`, and the ones of structs whose type
/// has brackets of its own: a tuple or a function.
fn written_fields(
    code: &Paired<'_>,
    spans: &Spans,
    facts: &mut Facts,
    identities: &mut Vec<SourceIdentity>,
) -> String {
    let mut lines = String::new();
    let scopes = Scopes::new(spans);
    let projects = facts.imports.iter().any(|import| {
        matches!(import.spec.as_str(), "pin_project_lite" | "pin_project")
            && import.names.iter().any(|name| name == "pin_project")
    });
    for at in 0..code.count() {
        let kind = code.at(at);
        if !code.is_word(at) || !matches!(kind, "struct" | "enum") || !code.is_word(at + 1) {
            continue;
        }
        let Some(owner) = scopes.at(code.start(at + 1)) else {
            continue;
        };
        let symbol = &facts.symbols[owner as usize];
        // A generic derive can require bounds the field's arguments do not meet.
        if code.at(at + 2) != "<"
            && matches!(symbol.kind(), SymKind::Struct | SymKind::Enum)
            && symbol.name == code.at(at + 1)
        {
            let names = derives(code, at, spans[owner as usize].0);
            if !names.is_empty() {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::RustDerives,
                    index: owner,
                    identity: names,
                });
            }
        }
        let Some(body) = (at + 2..code.count().min(at + PATTERN))
            .find(|&open| matches!(code.at(open), "{" | ";" | "("))
            .filter(|&open| code.at(open) != ";")
        else {
            continue;
        };
        if kind == "struct" {
            for (place, field) in code.arguments(body).into_iter().enumerate() {
                if projects
                    && code.at(field.start) == "#"
                    && code.at(field.start + 1) == "["
                    && code.at(field.start + 2) == "pin"
                    && code.at(field.start + 3) == "]"
                {
                    facts.symbols[owner as usize].flags |= facts::FLAG_RUST_PIN_PROJECT;
                }
                let place = place.to_string();
                let found = if code.at(body) == "(" {
                    Some((place.as_str(), behind_visibility(code, field)))
                } else {
                    named_field(code, field)
                };
                if let Some((name, written)) = found
                    && written.clone().any(|at| code.at(at) == "(")
                {
                    push_field(code, owner, name, written, &mut lines);
                }
            }
            continue;
        }
        if code.at(body) != "{" {
            continue;
        }
        let mut variants: FastMap<&str, u32> = FastMap::default();
        for (index, symbol) in facts.symbols.iter().enumerate().skip(owner as usize + 1) {
            if symbol.parent != Some(owner) {
                break;
            }
            if symbol.kind() == SymKind::Const {
                variants.insert(symbol.name.as_str(), index as u32);
            }
        }
        for variant in code.arguments(body) {
            let variant = behind_visibility(code, variant);
            if code.at(variant.start + 1) != "{" {
                continue;
            }
            let Some(&symbol) = variants.get(code.at(variant.start)) else {
                continue;
            };
            for field in code.arguments(variant.start + 1) {
                if let Some((name, written)) = named_field(code, field) {
                    push_field(code, symbol, name, written, &mut lines);
                }
            }
        }
    }
    lines
}

fn push_field(
    code: &Paired<'_>,
    owner: u32,
    name: &str,
    written: Range<usize>,
    lines: &mut String,
) {
    let mut text = String::new();
    push_text(code, written, false, &mut text);
    if text.len() <= LONGEST {
        lines.push_str(&format!("{owner}\t{name}\t{text}\n"));
    }
}

/// Behind the attributes and the `pub(crate)` of a field.
fn behind_visibility(code: &Paired<'_>, mut field: Range<usize>) -> Range<usize> {
    while field.start < field.end && code.at(field.start) == "#" {
        field.start = code.behind(field.start + 1);
    }
    if code.at(field.start) == "pub" {
        field.start += 1;
        if code.at(field.start) == "(" && !field.is_empty() {
            let inside = code.at(field.start + 1);
            if matches!(inside, "crate" | "super" | "self" | "in") {
                field.start = code.behind(field.start);
            }
        }
    }
    field.start = field.start.min(field.end);
    field
}

fn named_field<'t>(code: &Paired<'t>, field: Range<usize>) -> Option<(&'t str, Range<usize>)> {
    let field = behind_visibility(code, field);
    (code.is_word(field.start) && code.at(field.start + 1) == ":" && field.start + 2 < field.end)
        .then(|| (code.at(field.start), field.start + 2..field.end))
}

/// The code of a range without comments, literals as their quotes. A block that is `short`ened
/// keeps its last expression.
fn push_text(code: &Paired<'_>, range: Range<usize>, short: bool, text: &mut String) {
    let mut at = range.start;
    let mut behind_word = false;
    while at < range.end.min(code.count()) && text.len() <= LONGEST {
        if short && code.at(at) == "{" && code.opens(at) {
            let inner = at + 1..code.behind(at).saturating_sub(1).max(at + 1);
            text.push('{');
            push_text(code, last_expression(code, inner), true, text);
            text.push('}');
            at = code.behind(at);
            behind_word = false;
            continue;
        }
        let word = matches!(code.tokens[at].kind, Tok::Word | Tok::Number);
        if word && behind_word {
            text.push(' ');
        }
        match code.tokens[at].kind {
            Tok::Str | Tok::RawStr if code.at(at).starts_with('b') => text.push_str("b\"\""),
            Tok::Str | Tok::RawStr => text.push_str("\"\""),
            Tok::Rune if code.at(at).ends_with('\'') && code.at(at).len() > 1 => {
                if code.at(at).starts_with('b') {
                    text.push('b');
                }
                text.push_str("' '");
            }
            _ => text.push_str(code.at(at)),
        }
        // A lifetime takes the blank behind it along.
        behind_word = word;
        at += 1;
    }
}

/// What a block gives back; a `match` keeps its arms.
fn last_expression(code: &Paired<'_>, block: Range<usize>) -> Range<usize> {
    let (mut start, mut at) = (block.start, block.start);
    while at < block.end {
        if code.opens(at) {
            at = code.behind(at);
            continue;
        }
        if code.at(at) == ";" {
            start = at + 1;
        } else if code.at(at) == ">" && code.before(at, 1) == "=" {
            return block;
        }
        at += 1;
    }
    start.min(block.end)..block.end
}

impl<'t> Reader<'t> {
    fn read(&mut self) {
        for at in 0..self.code.count() {
            let word = self.code.at(at);
            if self.code.tokens[at].kind == Tok::Punct {
                match word {
                    "(" | "[" | "{" => {
                        if word == "(" {
                            self.given(at);
                        }
                        self.around.push(at);
                    }
                    ")" | "]" | "}" => {
                        self.around.pop();
                    }
                    "|" => self.closure(at),
                    "=" => self.assigned(at),
                    _ => {}
                }
            } else if self.code.is_word(at) {
                match word {
                    "let" => self.bound(at),
                    "for" => self.looped(at),
                    "match" => self.matched(at),
                    "matches" if self.code.at(at + 1) == "!" => self.tested(at),
                    "fn" => self.parameters(at),
                    "push" | "push_back" | "push_front" | "insert" | "entry"
                        if self.code.before(at, 1) == "." && self.code.at(at + 1) == "(" =>
                    {
                        self.filled(at);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Whether the signs `=>`, `==` and the like do not hold the `=` at `at`.
    fn assigns(&self, at: usize) -> bool {
        self.code.at(at) == "="
            && !(matches!(self.code.at(at + 1), "=" | ">") && self.joined(at))
            && !(at > 0
                && matches!(
                    self.code.at(at - 1),
                    "=" | "!" | "<" | ">" | "+" | "-" | "*" | "/" | "|" | "&" | "%" | "^" | "."
                )
                && self.joined(at - 1))
    }

    /// Whether the next token stands directly behind the one at `at`.
    fn joined(&self, at: usize) -> bool {
        let end = self.code.tokens[at].end;
        self.code
            .tokens
            .get(at + 1)
            .is_some_and(|next| next.start == end)
    }

    /// The first token of `range` outside of brackets that `stops`; its end for none.
    fn until(&self, range: Range<usize>, stops: impl Fn(usize) -> bool) -> usize {
        let mut at = range.start;
        while at < range.end {
            if stops(at) {
                return at;
            }
            at = if self.code.opens(at) {
                self.code.behind(at)
            } else {
                at + 1
            };
        }
        range.end
    }

    /// In `match read! { input }.field { ... }` the first braces belong to
    /// the expression. A leading unary `!` has no macro name before it.
    fn body_brace(&self, from: usize, at: usize) -> bool {
        self.code.at(at) == "{"
            && !(at >= from + 2 && self.code.before(at, 1) == "!" && self.code.is_word(at - 2))
    }

    /// The end of the innermost block around the place that is read.
    fn block_end(&self) -> usize {
        let block = self
            .around
            .iter()
            .rev()
            .find(|&&open| self.code.at(open) == "{");
        block.map_or(self.code.count(), |&open| {
            self.code.behind(open).saturating_sub(1)
        })
    }

    /// The `=` of a `let`: behind a type its arguments can hold one, `Iterator<Item = Row>`.
    fn sign(&self, from: usize) -> Option<usize> {
        let mut angles = 0_i32;
        let end = (from + PATTERN).min(self.code.count());
        let mut at = from;
        while at < end {
            match self.code.at(at) {
                "<" => angles += 1,
                ">" if self.code.before(at, 1) != "-" => angles -= 1,
                ";" => return None,
                "=" if angles <= 0 && self.assigns(at) => return Some(at),
                _ => {}
            }
            at = if self.code.opens(at) {
                self.code.behind(at)
            } else {
                at + 1
            };
        }
        None
    }

    fn keep(
        &mut self,
        kind: RustValueKind,
        pattern: Range<usize>,
        value: Range<usize>,
        holds: Range<usize>,
    ) {
        if !pattern.is_empty() && holds.start < holds.end {
            self.lines.push(Line {
                at: self.code.start(pattern.start),
                holds,
                kind,
                pattern,
                value,
            });
        }
    }

    fn bound(&mut self, at: usize) {
        let Some(sign) = self.sign(at + 1) else {
            return;
        };
        let count = self.code.count();
        let condition = matches!(self.code.before(at, 1), "if" | "while" | "&");
        if condition {
            let end = self.until(sign + 1..count, |at| {
                self.body_brace(sign + 1, at)
                    || matches!(self.code.at(at), "&" | "|")
                        && self.code.at(at + 1) == self.code.at(at)
                        && self.joined(at)
                        && at > sign + 1
            });
            let body = self.until(end..count, |at| self.body_brace(sign + 1, at));
            self.keep(
                RustValueKind::Value,
                at + 1..sign,
                sign + 1..end,
                end..self.code.behind(body),
            );
            return;
        }
        let branches = matches!(
            self.code.at(sign + 1),
            "if" | "match" | "unsafe" | "loop" | "while" | "for"
        );
        let end = self.until(sign + 1..count, |at| {
            matches!(self.code.at(at), ";" | "}") || !branches && self.code.at(at) == "else"
        });
        let behind = self.until(end..count, |at| matches!(self.code.at(at), ";" | "}"));
        self.keep(
            RustValueKind::Value,
            at + 1..sign,
            sign + 1..end,
            behind..self.block_end(),
        );
    }

    /// `best = Some(row);`: more of what a name can hold.
    fn assigned(&mut self, at: usize) {
        if at == 0
            || !self.code.is_word(at - 1)
            || !self.assigns(at)
            || !matches!(self.code.before(at, 2), ";" | "{" | "}")
        {
            return;
        }
        let end = self.until(at + 1..self.code.count(), |at| {
            matches!(self.code.at(at), ";" | "}" | ",")
        });
        let holds = at..self.block_end().max(at + 1);
        self.keep(RustValueKind::Held, at - 1..at, at + 1..end, holds);
    }

    /// `rows.push(row)`: what a list holds.
    fn filled(&mut self, at: usize) {
        if at < 2
            || !self.code.is_word(at - 2)
            || matches!(self.code.before(at, 3), "." | ":")
            || !self.code.opens(at + 1)
        {
            return;
        }
        let mut value = at + 2..self.code.behind(at + 1).saturating_sub(1);
        let holds = at..self.block_end().max(at + 1);
        // `rows.entry(key).or_insert(row)`: the key and the value
        if self.code.at(at) == "entry" {
            let behind = value.end + 1;
            if self.code.at(behind) != "."
                || !self.code.at(behind + 1).starts_with("or_")
                || !self.code.opens(behind + 2)
            {
                return;
            }
            value.end = self.code.behind(behind + 2).saturating_sub(1);
        }
        self.keep(RustValueKind::Item, at - 2..at - 1, value, holds);
    }

    /// `Shape::area(&row)`, `u16::from(port)`: which `impl` runs follows from the argument. The
    /// most frequent names that have one meaning per type cost no line.
    fn given(&mut self, open: usize) {
        const LONGEST_ARGUMENT: usize = 24;
        let name = self.code.before(open, 1);
        if open < 4 || !self.code.is_word(open - 1) {
            return;
        }
        let member = self.code.before(open, 2) == "." && self.repeated.contains(&Name::new(name));
        let path = self.code.before(open, 2) == ":" && self.code.before(open, 3) == ":";
        if !member && !path || matches!(name, "clone" | "with_capacity" | "drop") {
            return;
        }
        let head = self.code.before(open, 4);
        // A trait factory in the tail position of a function takes Self from
        // the return type. No such conclusion inside an argument or assignment.
        let returned = path
            && matches!(self.code.before(open, 5), "{" | ";" | "}")
            && self.code.at(self.code.behind(open)) == "}"
            && self
                .wanted(open - 1)
                .is_some_and(|(pattern, _)| pattern.start == open - 1);
        if name == "new" && !returned {
            return;
        }
        let at = open - 1;
        if name == "default" && head == "Default" {
            if let Some((pattern, value)) = self.wanted(at) {
                self.lines.push(Line {
                    at: self.code.start(at),
                    holds: at..at,
                    kind: RustValueKind::Given,
                    pattern,
                    value,
                });
            }
            return;
        }
        if !(member || head == ">" || head.starts_with(|ch: char| ch.is_ascii_alphabetic())) {
            return;
        }
        let first = self.code.arguments(open).into_iter().next();
        let first = match first {
            Some(range) if !range.is_empty() && range.len() <= LONGEST_ARGUMENT => range,
            _ if returned => open..open,
            _ => return,
        };
        self.lines.push(Line {
            at: self.code.start(at),
            holds: at..at,
            kind: RustValueKind::Given,
            // A dot marks a member, a double colon a directly returned call.
            pattern: if member {
                at - 1..at
            } else if returned {
                at - 2..at
            } else {
                at..at
            },
            value: first,
        });
    }

    /// What `Default::default()` with its name at `at` is for: the type behind `let row:`; the
    /// field and the path of `Row { page: Default::default() }`; its own name for the result of
    /// the function.
    fn wanted(&self, at: usize) -> Option<(Range<usize>, Range<usize>)> {
        // `Default::`
        let start = at.checked_sub(3)?;
        if self.code.before(start, 1) == "=" {
            let sign = start - 1;
            let word = (sign.saturating_sub(PATTERN)..sign)
                .rev()
                .find(|&at| matches!(self.code.at(at), "let" | ";" | "{" | "}"))
                .filter(|&at| self.code.at(at) == "let")?;
            let colon = self.until(word + 1..sign, |at| self.code.at(at) == ":");
            return (colon + 1 < sign).then_some((colon + 1..sign, at..at));
        }
        let &open = self.around.last()?;
        if self.code.at(open) != "{" {
            return None;
        }
        if self.code.before(start, 1) == ":"
            && self.code.is_word(start - 2)
            && matches!(self.code.before(start, 3), "{" | ",")
        {
            let mut path = open;
            while path > 0 && (self.code.is_word(path - 1) || self.code.at(path - 1) == ":") {
                path -= 1;
            }
            return (path < open).then_some((start - 2..start - 1, path..open));
        }
        if self.code.behind(at + 1) + 1 != self.code.behind(open) {
            return None;
        }
        // A closure parameter can itself have a function pointer type.
        let function = (open.saturating_sub(PATTERN)..open)
            .rev()
            .find(|&at| matches!(self.code.at(at), "fn" | ";" | "{" | "}"))?;
        (self.code.at(function) == "fn" && self.code.is_word(function + 1))
            .then_some((at..at + 1, at..at))
    }

    fn looped(&mut self, at: usize) {
        let count = self.code.count();
        if self.code.at(at + 1) == "<" {
            return;
        }
        let word = self.until(at + 1..(at + PATTERN).min(count), |at| {
            matches!(self.code.at(at), "in" | "{" | ";")
        });
        if self.code.at(word) != "in" {
            return;
        }
        let body = self.until(word + 1..count, |at| self.body_brace(word + 1, at));
        self.keep(
            RustValueKind::Loop,
            at + 1..word,
            word + 1..body,
            body..self.code.behind(body),
        );
    }

    fn matched(&mut self, at: usize) {
        let count = self.code.count();
        let body = self.until(at + 1..count, |i| {
            self.body_brace(at + 1, i) || self.code.at(i) == ";"
        });
        if self.code.at(body) != "{" || !self.code.opens(body) {
            return;
        }
        let close = self.code.behind(body).saturating_sub(1);
        let mut arm = body + 1;
        while arm < close {
            while self.code.at(arm) == "#" {
                arm = self.code.behind(arm + 1);
            }
            let arrow = self.until(arm..close, |at| {
                self.code.at(at) == "=" && self.code.at(at + 1) == ">"
            });
            if arrow >= close {
                return;
            }
            let guard = self.until(arm..arrow, |at| self.code.at(at) == "if");
            let mut end = self.until(arrow + 2..close, |at| self.code.at(at) == ",");
            if self.code.at(arrow + 2) == "{" && self.code.opens(arrow + 2) {
                end = self.code.behind(arrow + 2);
            }
            self.keep(RustValueKind::Value, arm..guard, at + 1..body, guard..end);
            arm = end + usize::from(self.code.at(end) == ",");
        }
    }

    /// `matches!(event, Event::Row(row) if row.is_open())`.
    fn tested(&mut self, at: usize) {
        if self.code.at(at + 2) != "(" || !self.code.opens(at + 2) {
            return;
        }
        let close = self.code.behind(at + 2).saturating_sub(1);
        let comma = self.until(at + 3..close, |at| self.code.at(at) == ",");
        let guard = self.until(comma..close, |at| self.code.at(at) == "if");
        if guard < close {
            self.keep(
                RustValueKind::Value,
                comma + 1..guard,
                at + 3..comma,
                guard..close,
            );
        }
    }

    /// Parameters that are functions or patterns; the readers bind the others with their type.
    fn parameters(&mut self, at: usize) {
        let count = self.code.count();
        let open = self.until(at + 1..(at + PATTERN).min(count), |at| {
            matches!(self.code.at(at), "(" | "{" | ";")
        });
        // `fn apply<F: Fn(Row)>(run: F)`: the brackets of the bound come first.
        let open = if self.code.at(at + 2) == "<" {
            self.behind_types(at + 2)
        } else {
            open
        };
        if self.code.at(open) != "(" || !self.code.opens(open) {
            return;
        }
        let behind = self.code.behind(open);
        let body = self.until(behind..count, |at| matches!(self.code.at(at), "{" | ";"));
        if self.code.at(body) != "{" {
            return;
        }
        for parameter in self.code.arguments(open) {
            let function = parameter.clone().any(|at| {
                matches!(
                    self.code.at(at),
                    "Fn" | "FnMut" | "FnOnce" | "fn" | "(" | "{"
                )
            });
            if function {
                self.keep(
                    RustValueKind::Value,
                    parameter,
                    0..0,
                    body..self.code.behind(body),
                );
            }
        }
    }

    /// Behind the `>` for the `<` at `open`.
    fn behind_types(&self, open: usize) -> usize {
        let (mut depth, mut at) = (0_i32, open);
        let end = (open + PATTERN * 2).min(self.code.count());
        while at < end {
            match self.code.at(at) {
                "<" => depth += 1,
                ">" if self.code.before(at, 1) != "-" => {
                    depth -= 1;
                    if depth == 0 {
                        return at + 1;
                    }
                }
                "{" | ";" => break,
                _ => {}
            }
            at = if self.code.opens(at) {
                self.code.behind(at)
            } else {
                at + 1
            };
        }
        end
    }

    fn closure(&mut self, at: usize) {
        let starts = at == 0
            || matches!(
                self.code.at(at - 1),
                "(" | ","
                    | "="
                    | "{"
                    | "}"
                    | ";"
                    | "move"
                    | "return"
                    | ":"
                    | ">"
                    | "["
                    | "&"
                    | "else"
            );
        // `||` takes nothing.
        if !starts || self.code.at(at + 1) == "|" {
            return;
        }
        let limit = (at + PATTERN).min(self.code.count());
        let close = self.until(at + 1..limit, |at| {
            matches!(self.code.at(at), "|" | ";" | "}")
        });
        if self.code.at(close) != "|" {
            return;
        }
        let around = self.around.last().copied();
        let end = around.map_or(self.code.count(), |open| {
            self.code.behind(open).saturating_sub(1)
        });
        let body = self.until(close + 1..end, |at| self.code.at(at) == "{");
        let holds = if body == close + 1 || self.code.at(close + 1) == "-" {
            close..self.code.behind(body)
        } else {
            close..self.until(close + 1..end, |at| matches!(self.code.at(at), "," | ";"))
        };
        let first = if self.code.before(at, 1) == "move" {
            at - 1
        } else {
            at
        };
        let value = around
            .filter(|&open| self.code.at(open) == "(")
            .and_then(|open| self.callee(open))
            .map_or(at..at, |from| from..first);
        self.keep(RustValueKind::Closure, at + 1..close, value, holds);
    }

    /// Where the expression starts that is called at `open`.
    fn callee(&self, open: usize) -> Option<usize> {
        let mut start = open;
        for _ in 0..PATTERN {
            let before = start.checked_sub(1)?;
            let word = self.code.at(before);
            // What starts a value and what goes on with one.
            let part = match word {
                ")" | "]" | "}" => {
                    let open = self.code.partner[before] as usize;
                    if open >= before || word == "}" && self.code.at(start) != "." {
                        break;
                    }
                    open
                }
                ">" => {
                    // `make::<Row>()`, not the `=>` of an arm.
                    match self.type_start(before) {
                        Some(from) if self.code.before(from, 1) == ":" => from,
                        _ => break,
                    }
                }
                "." | "?" => before,
                ":" if self.code.before(before, 1) == ":" => before - 1,
                "!" => return None,
                _ if self.code.tokens[before].kind == Tok::Punct => break,
                _ if matches!(
                    word,
                    "return"
                        | "in"
                        | "if"
                        | "match"
                        | "else"
                        | "move"
                        | "let"
                        | "while"
                        | "as"
                        | "mut"
                        | "ref"
                        | "break"
                ) =>
                {
                    break;
                }
                // Two words in a row are no path.
                _ if start < open
                    && !matches!(self.code.at(start), "." | "?" | ":" | "(" | "[") =>
                {
                    break;
                }
                _ => before,
            };
            start = part;
        }
        (start < open).then_some(start)
    }

    /// The `<` for the `>` at `close`.
    fn type_start(&self, close: usize) -> Option<usize> {
        let (mut depth, mut at) = (0_i32, close);
        for _ in 0..PATTERN {
            match self.code.at(at) {
                ">" if self.code.before(at, 1) != "-" => depth += 1,
                "<" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                ";" | "{" | "}" => return None,
                _ => {}
            }
            at = at.checked_sub(1)?;
        }
        None
    }

    /// The names of a pattern: `row` of `Some(Row { row, id: _ })`, none of a type behind `:`.
    fn names(&self, pattern: Range<usize>) -> Vec<&'t str> {
        let mut names = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut at = pattern.start;
        while at < pattern.end {
            let word = self.code.at(at);
            match word {
                "(" | "[" | "{" => open.push(at),
                ")" | "]" | "}" => {
                    open.pop();
                }
                ":" if self.code.at(at + 1) == ":" => at += 1,
                ":" if open.last().is_none_or(|&open| self.code.at(open) != "{") => {
                    at = self.until(at..pattern.end, |at| self.code.at(at) == ",");
                    continue;
                }
                _ if self.code.is_word(at)
                    && !word.starts_with(|ch: char| ch.is_ascii_uppercase())
                    && !matches!(self.code.at(at + 1), "(" | "{" | "!" | ":") =>
                {
                    names.push(word);
                }
                // `row: Row`: the name of a parameter.
                _ if self.code.is_word(at)
                    && self.code.at(at + 1) == ":"
                    && self.code.at(at + 2) != ":"
                    && open.is_empty() =>
                {
                    names.push(word);
                }
                _ => {}
            }
            at += 1;
        }
        names
    }

    /// The lines whose names are read in front of a call or in a value that is kept.
    fn kept(&self, mut read: FastSet<&'t str>, facts: &Facts) -> String {
        let mut known: Vec<&Binding> = facts.bindings.iter().collect();
        known.sort_by_key(|binding| binding.line);
        let mut order: Vec<usize> = (0..self.lines.len()).collect();
        order.sort_by_key(|&index| std::cmp::Reverse(self.lines[index].at));
        let mut kept: Vec<(usize, String)> = Vec::new();
        for index in order {
            let line = &self.lines[index];
            let wanted = line.kind == RustValueKind::Given
                || self
                    .names(line.pattern.clone())
                    .iter()
                    .any(|name| read.contains(name));
            if !wanted || self.is_told(line, &known) {
                continue;
            }
            let (mut pattern, mut value) = (String::new(), String::new());
            push_text(&self.code, line.pattern.clone(), false, &mut pattern);
            push_text(&self.code, line.value.clone(), false, &mut value);
            if value.len() > LONGEST {
                value.clear();
                push_text(&self.code, line.value.clone(), true, &mut value);
            }
            if pattern.len() > LONGEST {
                continue;
            }
            if value.len() > LONGEST {
                // The name still hides an outer one.
                value = "?".to_owned();
            } else {
                read.extend(
                    line.value
                        .clone()
                        .filter(|&at| self.code.is_word(at))
                        .map(|at| self.code.at(at)),
                );
            }
            let text = format!(
                "{}\t{}\t{}\t{}\t{}\t{pattern}\t{value}\n",
                self.code.line(line.pattern.start),
                line.at,
                self.code.start(line.holds.start),
                self.code.start(line.holds.end),
                line.kind.sign(),
            );
            kept.push((index, text));
        }
        kept.sort_by_key(|&(index, _)| (self.lines[index].at, index));
        kept.into_iter().map(|(_, text)| text).collect()
    }

    /// Whether the binding of the reader says as much: `let row = rows.first();`.
    fn is_told(&self, line: &Line, known: &[&Binding]) -> bool {
        if line.kind != RustValueKind::Value || line.pattern.len() > 2 || line.value.is_empty() {
            return false;
        }
        // What an empty list holds is told by what is put into it.
        let last = |back: usize| self.code.before(line.value.end, back);
        if matches!(last(1), "None") || last(1) == ")" && matches!(last(3), "new" | "default") {
            return false;
        }
        let plain = line.value.clone().all(|at| {
            matches!(self.code.at(at), "." | ":" | "?" | "&" | "*")
                || self.code.is_word(at)
                || self.code.at(at) == "(" && self.code.at(at + 1) == ")"
                || self.code.at(at) == ")" && self.code.before(at, 1) == "("
        });
        if !plain {
            return false;
        }
        let last = line.pattern.end - 1;
        let (name, number) = (self.code.at(last), self.code.line(last));
        known[known.partition_point(|binding| binding.line < number)..]
            .iter()
            .take_while(|binding| binding.line == number)
            .filter(|binding| binding.name.as_str() == name)
            .any(|binding| {
                let recorded = binding.type_name.as_str();
                !recorded.is_empty() && !recorded.starts_with(facts::PATTERN_BINDING)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::fast::lexer::Lexer;

    fn read(text: &str) -> Vec<(String, String)> {
        let mut reader = Reader {
            code: Paired::new(text, Lexer::new_rs(text.as_bytes())),
            around: Vec::new(),
            lines: Vec::new(),
            repeated: FastSet::default(),
        };
        reader.read();
        let read = words(text).collect();
        let lines = reader.kept(read, &Facts::default());
        let parts = lines.lines().map(|line| {
            let mut parts = line.split('\t').skip(5);
            let mut part = || parts.next().unwrap_or("").to_owned();
            (part(), part())
        });
        parts.collect()
    }

    #[test]
    fn names_get_the_text_of_their_values() {
        for (text, pattern, value) in [
            (
                "{ let row = Rc::new(Row { id: 1 }); }",
                "row",
                "Rc::new(Row{id:1})",
            ),
            (
                "{ let rows: Vec<_> = a.iter().map(|x| x.b(\"}\")).collect(); }",
                "rows:Vec<_>",
                "a.iter().map(|x|x.b(\"\")).collect()",
            ),
            (
                "{ let Some(row) = rows.get(1) else { return }; }",
                "Some(row)",
                "rows.get(1)",
            ),
            (
                "{ while let Some(row) = next(1) && row.ok() { } }",
                "Some(row)",
                "next(1)",
            ),
            (
                "{ for (at, row) in rows.iter().rev() { } }",
                "(at,row)",
                "rows.iter().rev()",
            ),
            (
                "{ match event { Event::Row { row: own, .. } if own.ok() => 1, _ => 2 } }",
                "Event::Row{row:own,..}",
                "event",
            ),
            (
                "{ assert!(matches!(event, Event::Row(row) if row.ok())); }",
                "Event::Row(row)",
                "event",
            ),
            (
                "{ stack.change::<u8>(1, move |row, _| row.page()) }",
                "row,_",
                "stack.change::<u8>(1,",
            ),
            ("{ best = Some(row); }", "best", "Some(row)"),
            (
                "match fetch! { x }.kind { Kind::A(v) => v.go() }",
                "Kind::A(v)",
                "fetch!{x}.kind",
            ),
            ("match !flag { v => v }", "v", "!flag"),
            (
                "if let Some(row) = fetch! { x } { row.go(); }",
                "Some(row)",
                "fetch!{x}",
            ),
            (
                "for row in rows! { a, b } { row.go(); }",
                "row",
                "rows!{a,b}",
            ),
            ("{ rows.push(Row::new()); }", "rows", "Row::new()"),
            (
                "fn a(run: impl Fn(&Row) -> Page) { }",
                "run:impl Fn(&Row)->Page",
                "",
            ),
        ] {
            let found = read(text);
            let expected = (pattern.to_owned(), value.to_owned());
            assert!(found.contains(&expected), "{text}: {found:?}");
        }
        // Comparisons, bit operations and the names of a type are none.
        for text in [
            "{ a == b; a |= b; a | b; a <= b; }",
            "impl<T> A for B<T> { }",
            "{ let row: str; }",
        ] {
            assert_eq!(read(text), Vec::new(), "{text}");
        }
    }

    #[test]
    fn long_values_keep_what_they_give() {
        let text = format!(
            "{{ let row = {{ {} Row::new(1) }}; }}",
            "work(1, 2);".repeat(200)
        );
        assert_eq!(
            read(&text).last(),
            Some(&("row".to_owned(), "{Row::new(1)}".to_owned()))
        );
    }

    #[test]
    fn cut_code_ends() {
        let proof = crate::extract::proven::Proof::for_gate_stress();
        if proof.holds() {
            return;
        }
        let started = std::time::Instant::now();
        for piece in [
            "let a = ",
            "let (a, ",
            "let a: Vec<",
            "match a { ",
            "match a { b => ",
            "match fetch! { ",
            "a(|b| ",
            "|a, ",
            "for a in ",
            "if let Some(a) = b && ",
            "matches!(a, ",
            "fn a(b: fn(",
            "a.push(",
            "a = b; ",
            "enum A { B { c: ",
            "struct A { b: (",
            "a::<",
            "a.b(|c| c)",
            "{ let a = { ",
            "=> ",
        ] {
            read(&piece.repeat(5_000));
        }
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
        let text = "#[derive(Debug, Clone)] pub(crate) enum E { A { b: (C, D) } } fn f(g: Fn(H)) { let I { j, k: l }: M<N = O> = match p { Q(r) if s => { t(|u, (v, w)| x) } }; Make::build() }";
        for end in 0..text.len() {
            for part in [&text[..end], &text[end..]] {
                read(part);
                let code = Paired::new(part, Lexer::new_rs(part.as_bytes()));
                for at in 0..code.count() {
                    if code.at(at) == "enum" {
                        let start = part.find("pub").unwrap_or_else(|| code.start(at));
                        assert!(matches!(
                            derives(&code, at, start).as_str(),
                            "" | "Debug Clone"
                        ));
                    }
                }
                written_fields(&code, &Vec::new(), &mut Facts::default(), &mut Vec::new());
            }
        }
        proof.keep();
    }
}
