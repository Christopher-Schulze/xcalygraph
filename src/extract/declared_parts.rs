//! The further names of `const A = 1, B = 2` and `val (a, b) = pair()`, found in the words of the
//! declaration. Each name has its own value, line and signature.

use super::constant_reads::{Scopes, line_symbol};
use super::engine::Spans;
use super::fast::lexer::Tok;
#[cfg(feature = "lang-objc")]
use super::fast::lexer::{Lexer, Token};
use super::value_reads::Words;
use crate::domain::facts::{self, Facts, SymKind, Symbol};
use crate::domain::filetype::FileType;

/// The same for languages whose files are not read as words: only declarations are.
#[cfg(feature = "lang-objc")]
pub(super) fn add_from_declarations(
    file_type: FileType,
    text: &str,
    spans: &Spans,
    facts: &mut Facts,
) {
    let mut parts = Vec::new();
    for index in 0..facts.symbols.len().min(spans.len()) {
        let symbol = &facts.symbols[index];
        if !names_several(symbol.kind(), file_type) {
            continue;
        }
        let (start, end) = spans[index];
        let Some(declaration) = text.get(start..end).filter(|text| text.contains(',')) else {
            continue;
        };
        let line = symbol.line;
        let tokens: Vec<Token> = Lexer::new(declaration.as_bytes())
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect();
        let words = Words {
            text: declaration,
            tokens: &tokens,
            file_type,
            bound: Vec::new(),
        };
        let mut names = words.declared((0, declaration.len()));
        for name in &mut names {
            name.start += start as u32;
            name.end += start as u32;
            name.line += line - 1;
        }
        split(text, spans, index, &names, facts, &mut parts);
    }
    assign(&parts, facts);
    lift(facts);
}

/// `typedef struct row row, *rows;` names two types.
fn names_several(kind: SymKind, file_type: FileType) -> bool {
    matches!(kind, SymKind::Const | SymKind::Var) || kind == SymKind::Alias && c_family(file_type)
}

fn c_family(file_type: FileType) -> bool {
    matches!(file_type, FileType::C | FileType::Cpp | FileType::ObjC)
}

/// The type in `struct row { .. } first;` is no part of `first`, and what C has between the
/// methods of an Objective-C class is no part of the class.
fn lift(facts: &mut Facts) {
    for index in 0..facts.symbols.len() {
        let symbol = &facts.symbols[index];
        let Some(parent) = symbol.parent else {
            continue;
        };
        let around = &facts.symbols[parent as usize];
        let of_value = symbol.kind().is_type() && around.kind() == SymKind::Var;
        let between = symbol.kind() != SymKind::Method && around.signature.starts_with('@');
        if of_value || between {
            facts.symbols[index].parent = around.parent;
        }
    }
}

/// The bytes of a declared name with its value, and the symbols of the declaration and the name.
pub(super) struct Part {
    start: u32,
    end: u32,
    declaration: u32,
    symbol: u32,
}

/// Adds the symbols. The parts tell [`assign`] whose value a reference belongs to.
pub(super) fn add(words: &Words<'_>, spans: &Spans, facts: &mut Facts) -> Vec<Part> {
    let mut parts = Vec::new();
    for index in 0..facts.symbols.len().min(spans.len()) {
        if names_several(facts.symbols[index].kind(), words.file_type) {
            let names = words.declared(spans[index]);
            split(words.text, spans, index, &names, facts, &mut parts);
        }
    }
    let patterns = words.taken_apart(spans, facts);
    facts.symbols.extend(patterns);
    if c_family(words.file_type) {
        lift(facts);
    }
    parts
}

/// `Row first = null, last;`: the readers of Java and C# type the last name of a declaration; the
/// others have the same type.
pub(super) fn type_all_names(words: &Words<'_>, spans: &Spans, facts: &mut Facts) {
    if !matches!(words.file_type, FileType::Java | FileType::CSharp) {
        return;
    }
    let scopes = Scopes::new(spans);
    let mut index = 1;
    while index < words.tokens.len() {
        let Some((names, end)) = words.several_names(index) else {
            index += 1;
            continue;
        };
        index = end;
        let Some((last, others)) = names.split_last() else {
            continue;
        };
        let lines = words.tokens[names[0]].line..=words.tokens[*last].line;
        let scope = scopes.at(words.tokens[*last].start as usize);
        let bound = facts.bindings.iter().position(|binding| {
            binding.scope == scope
                && *binding.name == *words.at(*last)
                && lines.contains(&binding.line)
        });
        if let Some(bound) = bound {
            for &name in others {
                let named = facts::Binding {
                    name: words.at(name).into(),
                    ..facts.bindings[bound].clone()
                };
                if !facts.bindings.contains(&named) {
                    facts.bindings.push(named);
                }
            }
        }
        let field = |name: &facts::FieldName, at: usize| {
            *name == facts::FieldName::Text(words.at(at).to_owned())
        };
        let held = facts.fields.iter_mut().find(|fields| {
            Some(fields.owner) == scope && fields.names.iter().any(|name| field(name, *last))
        });
        if let Some(fields) = held
            && let Some(place) = fields.names.iter().position(|name| field(name, *last))
            && let Some(written) = fields.types.get(place).cloned()
        {
            for &name in others.iter().rev() {
                if !fields.names.iter().any(|known| field(known, name)) {
                    fields
                        .names
                        .insert(place, facts::FieldName::Text(words.at(name).to_owned()));
                    fields.types.insert(place, written.clone());
                }
            }
        }
    }
}

/// Gives every name of a declaration its own symbol with its own value.
fn split(
    text: &str,
    spans: &Spans,
    index: usize,
    names: &[Name],
    facts: &mut Facts,
    parts: &mut Vec<Part>,
) {
    let symbol = facts.symbols[index].clone();
    // `using Row = Pick<Key, std::string>;` names one type.
    let single = symbol.kind() == SymKind::Alias && !text[spans[index].0..].starts_with("typedef");
    if single || names.len() < 2 || !names.iter().any(|name| name.word == symbol.name.as_str()) {
        return;
    }
    // Each name has its own stars: `char *first, **second`.
    let marks = |text: &'_ str| text.trim_end_matches(['*', '&', ' ', '\n', '\t']).len();
    let first = names[0].start as usize;
    let head = &text[spans[index].0..first];
    let head = &head[..marks(head)];
    let mut from = spans[index].0 + head.len();
    for name in names {
        let value = text[from..name.end as usize].trim_end();
        let written = format!("{head} {}", value.trim_end_matches(';').trim_start());
        from = name.end as usize + 1;
        let lines = value.bytes().filter(|&byte| byte == b'\n').count() as u32;
        let named = Symbol {
            name: name.word.into(),
            line: name.line,
            end_line: name.line + lines,
            signature: facts::clip_space(&written, 160).into(),
            ..symbol.clone()
        };
        if name.word == symbol.name.as_str() {
            facts.symbols[index] = named;
            continue;
        }
        parts.push(Part {
            start: name.start,
            end: name.end,
            declaration: index as u32,
            symbol: facts.symbols.len() as u32,
        });
        facts.symbols.push(named);
    }
}

/// `a = f(), b = g()`: `f` belongs to `a`.
pub(super) fn assign(parts: &[Part], facts: &mut Facts) {
    for reference in &mut facts.refs {
        let behind = parts.partition_point(|part| part.start <= reference.byte);
        let owner = behind
            .checked_sub(1)
            .map(|part| &parts[part])
            .filter(|part| reference.scope == Some(part.declaration) && reference.byte < part.end);
        if let Some(part) = owner {
            reference.scope = Some(part.symbol);
        }
    }
}

struct Name<'s> {
    word: &'s str,
    start: u32,
    end: u32,
    line: u32,
}

impl<'s> Words<'s> {
    /// The token behind the type arguments that open at `index`, if `<` opens some.
    fn behind_arguments(&self, index: usize) -> Option<usize> {
        let mut depth = 0usize;
        for next in index..self.tokens.len() {
            match self.at(next) {
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(next + 1);
                    }
                }
                "," | "." | "?" | "[" | "]" | "&" | "*" | ":" => {}
                _ if self.tokens[next].kind == Tok::Word => {}
                _ => return None,
            }
        }
        None
    }

    /// The names of `Row first = null, last;` whose first one stands at `index`, and the place of
    /// the `;`. Nothing for a declaration of one name.
    fn several_names(&self, index: usize) -> Option<(Vec<usize>, usize)> {
        let is_name = |at: usize| {
            self.tokens
                .get(at)
                .is_some_and(|token| token.kind == Tok::Word)
                && (matches!(self.at(at + 1), "," | ";") || self.assigns(at + 1))
        };
        let typed = self.tokens[index - 1].kind == Tok::Word
            && !matches!(
                self.at(index - 1),
                "return" | "throw" | "else" | "case" | "goto" | "yield"
            )
            || matches!(self.at(index - 1), ">" | "]" | "?");
        if !typed || !is_name(index) {
            return None;
        }
        let mut names = vec![index];
        let mut depth = 0_usize;
        for at in index + 1..self.tokens.len() {
            match self.at(at) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.checked_sub(1)?,
                "," if depth == 0 => {
                    if !is_name(at + 1) {
                        return None;
                    }
                    names.push(at + 1);
                }
                ";" if depth == 0 => return (names.len() > 1).then_some((names, at)),
                _ => {}
            }
        }
        None
    }

    /// The names of the declaration at these bytes, which holds one name per `,` outside brackets.
    fn declared(&self, (start, end): (usize, usize)) -> Vec<Name<'s>> {
        let first = self
            .tokens
            .partition_point(|token| (token.start as usize) < start);
        let last = self
            .tokens
            .partition_point(|token| (token.start as usize) < end);
        let mut names: Vec<Name<'s>> = Vec::new();
        let mut depth = 0usize;
        let mut named = false;
        let mut index = first;
        while index < last {
            match self.at(index) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                "<" => {
                    if let Some(next) = self.behind_arguments(index) {
                        index = next;
                        continue;
                    }
                    // In front of the name `<` compares nothing: `typedef Pick<(A < 3), B> row;`
                    if !named {
                        return Vec::new();
                    }
                }
                "," if depth == 0 => {
                    if !named {
                        return Vec::new();
                    }
                    if let Some(name) = names.last_mut() {
                        name.end = self.tokens[index].start;
                    }
                    named = false;
                }
                word if depth == 0
                    && !named
                    && index > first
                    && self.tokens[index].kind == Tok::Word
                    && (index + 1 == last
                        || self.assigns(index + 1)
                        || matches!(self.at(index + 1), "," | ";" | "[" | ":")
                            && !self.operator(index + 1, "::")
                        // `case long(String), short(Character)`
                        || self.file_type == FileType::Swift && self.at(index + 1) == "(") =>
                {
                    named = true;
                    names.push(Name {
                        word,
                        start: self.tokens[index].start,
                        end: end as u32,
                        line: self.tokens[index].line,
                    });
                }
                _ => {}
            }
            index += 1;
        }
        names
    }

    /// Variables of a file or of a Scala object that a pattern names: no capture knows them.
    fn taken_apart(&self, spans: &Spans, facts: &Facts) -> Vec<Symbol> {
        let mut found = Vec::new();
        if !matches!(
            self.file_type,
            FileType::Kotlin | FileType::Scala | FileType::Swift
        ) {
            return found;
        }
        let scala = self.file_type == FileType::Scala;
        let scopes = Scopes::new(spans);
        let mut depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate() {
            match self.at(index) {
                "{" => depth += 1,
                "}" => depth = depth.saturating_sub(1),
                "val" | "var" | "let" => {}
                _ => continue,
            }
            if token.kind != Tok::Word {
                continue;
            }
            let scope = scopes.at(token.start as usize);
            let object = scope.is_some_and(|scope| {
                let symbol = &facts.symbols[scope as usize];
                scala && symbol.signature.contains("object ")
            });
            if scope.is_some() && !object {
                continue;
            }
            let names = self.pattern_names(index + 1);
            let outer = match scope {
                Some(scope) if !names.is_empty() => self.depth_at(spans[scope as usize].0) + 1,
                _ => 0,
            };
            if depth > outer {
                continue;
            }
            let kind = if object { SymKind::Const } else { SymKind::Var };
            for name in names {
                let start = self.tokens[name].start as usize;
                let line = self.tokens[name].line;
                let symbol = line_symbol(self.text, kind, self.at(name), start, line, '/');
                found.push(Symbol {
                    parent: scope,
                    exported: !symbol.signature.contains("private "),
                    ..symbol
                });
            }
        }
        found
    }

    fn depth_at(&self, byte: usize) -> usize {
        let before = self
            .tokens
            .partition_point(|token| (token.start as usize) < byte);
        (0..before).fold(0, |depth: usize, index| match self.at(index) {
            "{" => depth + 1,
            "}" => depth.saturating_sub(1),
            _ => depth,
        })
    }

    /// `(a, b) =`, `Row(a, b) =` and `a, b =` behind `val`.
    fn pattern_names(&self, first: usize) -> Vec<usize> {
        let mut names = Vec::new();
        let mut depth = 0usize;
        for index in first..self.tokens.len() {
            let word = self.at(index);
            if depth == 0 && !self.continues(index) {
                return Vec::new();
            }
            match word {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                "=" if depth == 0 => break,
                "," | ":" | "." | "_" | "[" | "]" => {}
                _ if self.tokens[index].kind != Tok::Word => return Vec::new(),
                _ => {
                    let opens = index == first || matches!(self.before(index), "(" | ",");
                    let closes = matches!(self.at(index + 1), "," | ")" | ":")
                        || depth == 0 && self.at(index + 1) == "=";
                    // A capital name in a Scala pattern is a value to compare with.
                    let binds = word.starts_with(|ch: char| ch.is_lowercase());
                    if opens && closes && (binds || self.file_type != FileType::Scala) {
                        names.push(index);
                    }
                }
            }
        }
        // `val a = 1` is a declaration that the parsers know.
        if names.len() == 1 && names[0] == first {
            names.clear();
        }
        names
    }
}
