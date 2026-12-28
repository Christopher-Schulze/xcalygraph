//! PHP values without a native type: documented types (`@param`, `@return`, `@var`, `@property`),
//! results of calls (`$row = $this->load()`), elements of a collection (`foreach ($rows as $row)`,
//! `$rows[0]`), `catch`, `instanceof` and properties set in a constructor.

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, Ref, RefKind,
};
use crate::domain::hash::{FastMap, FastSet};

struct Words<'t>(TokenText<'t>);

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.0
    }
}

/// A documentation comment in front of the token `next`.
struct Doc<'t> {
    text: &'t str,
    next: usize,
}

/// Element types by what holds them: `$rows` of a function, `rows` of a class, `rows()`.
type Elements = FastMap<(Option<u32>, String), Option<String>>;

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let mut tokens: Vec<Token> = Vec::new();
    let mut docs: Vec<Doc<'_>> = Vec::new();
    for token in lex(source) {
        match token.kind {
            Tok::LineComment => {}
            Tok::BlockComment => {
                let text = &source[token.start as usize..token.end as usize];
                if text.starts_with("/**") {
                    docs.push(Doc {
                        text,
                        next: tokens.len(),
                    });
                }
            }
            _ => tokens.push(token),
        }
    }
    let words = Words(TokenText {
        text: source,
        tokens,
    });
    let scopes = Scopes::new(spans);
    let mut elements = Elements::default();
    let mut found = words.documented(&docs, &scopes, spans, facts, &mut elements);
    words.properties(&scopes, facts);
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "$" if words.is_word(at + 1) => found.extend(words.assignment(at, &scopes)),
            "foreach" if words.at(at + 1) == "(" => {
                found.extend(words.each(at + 2, &scopes, facts, &elements));
            }
            "catch" if words.at(at + 1) == "(" => {
                if let Some((written, end)) = words.written_type(at + 2)
                    && words.at(end) == "$"
                {
                    found.push(words.named(&scopes, end, written, true, None));
                }
            }
            "instanceof" => found.extend(words.tested(at, &scopes)),
            _ => {}
        }
    }
    words.indexed(&scopes, facts, &elements, &mut found);
    for binding in found {
        let known = facts.bindings.iter().any(|known| {
            known.name == binding.name && known.line == binding.line && known.scope == binding.scope
        });
        if !known {
            facts.bindings.push(binding);
        }
    }
}

/// The tokens of PHP: the lexer of C-like languages without the `# comments`, which it does not
/// know.
pub(super) fn lex(source: &str) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let (mut from, mut line) = (0, 0);
    'code: loop {
        for mut token in Lexer::new(&bytes[from..]) {
            let start = from + token.start as usize;
            token.start = start as u32;
            token.end += from as u32;
            token.line += line;
            if bytes[start] == b'#' && bytes.get(start + 1) != Some(&b'[') {
                let Some(end) = memchr::memchr(b'\n', &bytes[start..]) else {
                    break 'code;
                };
                from = start + end;
                line = token.line - 1;
                continue 'code;
            }
            tokens.push(token);
        }
        break;
    }
    tokens
}

/// Names that the code writes out: `\App\Row::MAX`, `Models\Row::all()` behind `use App\Models;`.
/// Each reference gets the full name, which starts with a backslash; one that ends with a
/// backslash is the namespace of the name of the reference.
pub(super) fn qualified(source: &str, spans: &Spans, facts: &mut Facts) {
    if !source.contains('\\') {
        return;
    }
    let tokens = lex(source)
        .into_iter()
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let words = Words(TokenText {
        text: source,
        tokens,
    });
    words.qualified(&Scopes::new(spans), facts);
}

impl Words<'_> {
    fn qualified(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let spaces = (0..self.tokens.len())
            .filter(|&at| self.at(at) == "namespace" && self.is_word(at + 1))
            .count();
        // What a path starts with that is not rooted; nothing in a file of several namespaces.
        let space_of = |first: &str| -> Option<String> {
            let import = facts
                .imports
                .iter()
                .find(|import| match import.alias.as_deref() {
                    Some(alias) => alias == first,
                    None => import.names.iter().any(|known| **known == *first),
                });
            let package = facts.package.as_deref().unwrap_or("");
            let (space, name) = match import {
                Some(import) => (
                    &*import.spec,
                    import.names.first().map_or(first, |name| name),
                ),
                None if spaces > 1 => return None,
                None if first == "namespace" => (package, ""),
                None => (package, first),
            };
            Some(
                [space, name]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\\"),
            )
        };
        // By the place of the name, and of the member behind its `::`.
        let mut names: FastMap<u32, String> = FastMap::default();
        let mut members: FastMap<u32, String> = FastMap::default();
        let mut written: FastMap<&str, String> = FastMap::default();
        let read: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        // `$x instanceof \App\Row`, `\App\Row::$count`: uses that no other reader states.
        let mut added: Vec<Ref> = Vec::new();
        let mut at = 0;
        while at < self.tokens.len() {
            let start = at;
            let rooted = self.at(at) == "\\";
            at += usize::from(rooted);
            if !self.is_word(at) {
                at = start + 1;
                continue;
            }
            let first = at;
            while self.at(at + 1) == "\\" && self.is_word(at + 2) && self.joined(at) {
                at += 2;
            }
            let last = at;
            at += 1;
            let declares = start.checked_sub(1).is_some_and(|before| {
                matches!(self.at(before), "namespace" | "use" | "function" | "const")
            });
            if last == first && !rooted || declares {
                continue;
            }
            let path =
                &self.text[self.tokens[first].start as usize..self.tokens[last].end as usize];
            let full = if rooted {
                format!("\\{path}")
            } else {
                let Some(space) = space_of(self.at(first)) else {
                    continue;
                };
                let full = format!("\\{space}{}", &path[self.at(first).len()..]);
                written.insert(path, full.clone());
                full
            };
            let name = self.at(last);
            names.insert(
                self.tokens[last].start,
                full[..full.len() - name.len()].to_owned(),
            );
            let known = self.at(last + 1) == "(" || read.contains(&self.tokens[last].start);
            let space = names[&self.tokens[last].start].clone();
            if self.at(last + 1) == ":" && self.at(last + 2) == ":" {
                let member = last + 3 + usize::from(self.at(last + 3) == "$");
                if let Some(member) = self.tokens.get(member) {
                    members.insert(member.start, full);
                }
            }
            if !known {
                added.push(Ref {
                    kind: RefKind::Type,
                    name: name.into(),
                    qualifier: Some(space.into()),
                    scope: scopes.at(self.tokens[last].start as usize),
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                    byte: self.tokens[last].start,
                });
            }
        }
        for reference in &mut facts.refs {
            let Some(qualifier) = reference.qualifier.as_deref() else {
                if let Some(space) = names.get(&reference.byte) {
                    reference.qualifier = Some(space.as_str().into());
                }
                continue;
            };
            let head = qualifier
                .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '\\')))
                .unwrap_or(qualifier.len());
            if let Some(full) = written.get(&qualifier[..head]) {
                reference.qualifier = Some(format!("{full}{}", &qualifier[head..]).into());
            } else if head == qualifier.len()
                && let Some(full) = members.get(&reference.byte)
            {
                reference.qualifier = Some(full.as_str().into());
            }
        }
        facts.refs.extend(added);
    }
}

/// `Row` of `?\Shop\Row`, `Row|null` and `Row<int>`; nothing for a union, an array or a scalar.
fn class_of(written: &str) -> Option<String> {
    let mut classes = parts(written, '|')
        .into_iter()
        .filter(|part| *part != "null");
    let one = classes.next()?;
    if classes.next().is_some() {
        return None;
    }
    let one = one.trim_start_matches('?');
    let name = one.split('<').next()?;
    if name.ends_with(']') || name.contains(['(', '{', '&', '$']) && name != "$this" {
        return None;
    }
    let last = name.rsplit('\\').next()?;
    let known = matches!(
        last,
        "" | "array"
            | "list"
            | "iterable"
            | "int"
            | "string"
            | "bool"
            | "float"
            | "mixed"
            | "callable"
            | "object"
            | "void"
            | "never"
            | "true"
            | "false"
            | "null"
            | "resource"
            | "scalar"
            | "T"
            | "class-string"
    );
    // `\Shop\Row` says which `Row`.
    (!known).then(|| if name.starts_with('\\') { name } else { last }.to_owned())
}

/// `Row` of `Row[]`, `array<string, Row>`, `list<Row>` and `Collection<int, Row>`.
fn element_of(written: &str) -> Option<String> {
    let mut found = parts(written, '|').into_iter().filter_map(|part| {
        let part = part.trim_start_matches('?');
        if let Some(element) = part.strip_suffix("[]") {
            return class_of(element.trim_start_matches('(').trim_end_matches(')'));
        }
        let (_, arguments) = part.strip_suffix('>')?.split_once('<')?;
        class_of(parts(arguments, ',').last()?.trim())
    });
    let element = found.next()?;
    found.all(|other| other == element).then_some(element)
}

/// The text between the separators outside of brackets.
fn parts(written: &str, separator: char) -> Vec<&str> {
    let (mut depth, mut start, mut found) = (0_i32, 0, Vec::new());
    for (at, ch) in written.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            _ if ch == separator && depth == 0 => {
                found.push(written[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    found.push(written[start..].trim());
    found
}

/// The type at the start of a documentation line: spaces inside of brackets belong to it.
fn documented_type(line: &str) -> (&str, &str) {
    let mut depth = 0_i32;
    for (at, ch) in line.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            _ if ch.is_whitespace() && depth <= 0 => return (&line[..at], line[at..].trim_start()),
            _ => {}
        }
    }
    (line, "")
}

/// The type or call that a path stands for.
fn type_of(path: &str) -> Option<String> {
    if path == "$this" {
        return None;
    }
    if path.ends_with("()") {
        return Some(path.to_owned());
    }
    Some(format!("{}{path}", facts::TYPEOF_PREFIX))
}

impl Words<'_> {
    /// What the comments state, as bindings, fields and element types.
    fn documented(
        &self,
        docs: &[Doc<'_>],
        scopes: &Scopes<'_>,
        spans: &Spans,
        facts: &mut Facts,
        elements: &mut Elements,
    ) -> Vec<Binding> {
        let mut found = Vec::new();
        for doc in docs {
            let Some(next) = self.tokens.get(doc.next) else {
                continue;
            };
            // The function, class or property behind the comment, its attributes aside.
            let mut at = doc.next;
            while self.at(at) == "#" && self.at(at + 1) == "[" {
                let Some(end) = self.behind(at + 1) else {
                    break;
                };
                at = end;
            }
            let start = self.tokens.get(at).map_or(next.start, |token| token.start) as usize;
            let mut head = at;
            while matches!(
                self.at(head),
                "public"
                    | "protected"
                    | "private"
                    | "static"
                    | "final"
                    | "abstract"
                    | "readonly"
                    | "var"
            ) {
                head += 1;
            }
            let declared = spans
                .iter()
                .position(|&(first, _)| first == start || first == next.start as usize)
                .and_then(|symbol| u32::try_from(symbol).ok());
            let around = scopes.at(start);
            let class = around.filter(|&scope| facts.symbols[scope as usize].kind().is_type());
            for line in doc.text.lines() {
                let line = line
                    .trim_start_matches(|ch: char| ch.is_whitespace() || ch == '*' || ch == '/');
                let line = line.trim_end_matches("*/").trim_end();
                let Some((tag, rest)) = line.split_once(char::is_whitespace) else {
                    continue;
                };
                let tag = tag
                    .trim_start_matches("@phpstan-")
                    .trim_start_matches("@psalm-");
                let (written, rest) = documented_type(rest.trim_start());
                let variable = rest.split_whitespace().next().unwrap_or_default();
                let variable = variable.trim_start_matches(['&', '.']);
                let is_variable = variable.starts_with('$');
                match tag.trim_start_matches('@') {
                    "param" if is_variable && self.at(head) == "function" => {
                        let Some(function) = declared else {
                            continue;
                        };
                        if let Some(element) = element_of(written) {
                            elements.insert((declared, variable.to_owned()), Some(element));
                        }
                        let line = facts.symbols[function as usize].line;
                        let native = facts.bindings.iter().any(|known| {
                            known.scope == declared
                                && known.name == variable
                                && known.line <= line + 40
                                && !matches!(
                                    known.type_name.as_str(),
                                    "array" | "iterable" | "mixed" | "object" | "static"
                                )
                        });
                        if !native && let Some(class) = class_of(written) {
                            found.push(Binding {
                                scope: declared,
                                name: variable.into(),
                                type_name: class.into(),
                                line,
                                visibility: None,
                                value_byte: NO_BYTE,
                                declared: false,
                            });
                        }
                    }
                    "return" if self.at(head) == "function" => {
                        let Some(function) = declared else {
                            continue;
                        };
                        let symbol = &facts.symbols[function as usize];
                        if let Some(element) = element_of(written) {
                            elements
                                .entry((symbol.parent, format!("{}()", symbol.name)))
                                .or_insert(Some(element));
                        }
                        let native = facts.bindings.iter().any(|known| {
                            known.scope == declared
                                && known.name.is_empty()
                                && !matches!(
                                    known.type_name.as_str(),
                                    "array" | "iterable" | "mixed" | "object"
                                )
                        });
                        if !native && let Some(class) = class_of(written) {
                            let line = symbol.line;
                            facts
                                .bindings
                                .retain(|known| known.scope != declared || !known.name.is_empty());
                            facts.bindings.push(Binding {
                                scope: declared,
                                name: String::new().into(),
                                type_name: if class == "$this" {
                                    "static".into()
                                } else {
                                    class.into()
                                },
                                line,
                                visibility: None,
                                value_byte: NO_BYTE,
                                declared: true,
                            });
                        }
                    }
                    "var" => {
                        // `/** @var Row $row */` in code, or the type of the property behind it.
                        let property = (head..head + 8)
                            .take_while(|&index| !matches!(self.at(index), ";" | "=" | "("))
                            .find(|&index| self.at(index) == "$");
                        if let Some(class) = class {
                            let Some(property) = property else {
                                continue;
                            };
                            let name = self.at(property + 1);
                            if let Some(element) = element_of(written) {
                                elements.insert((Some(class), name.to_owned()), Some(element));
                            }
                            if let Some(written) = class_of(written) {
                                set_field(facts, class, name, written);
                            }
                        } else {
                            let name = if is_variable {
                                variable.to_owned()
                            } else if property == Some(head) {
                                format!("${}", self.at(head + 1))
                            } else {
                                continue;
                            };
                            if let Some(element) = element_of(written) {
                                elements.insert((around, name.clone()), Some(element));
                            }
                            if let Some(written) = class_of(written) {
                                found.push(Binding {
                                    scope: around,
                                    name: name.into(),
                                    type_name: written.into(),
                                    line: next.line,
                                    visibility: None,
                                    // Behind the value that the statement gives it.
                                    value_byte: next.end,
                                    declared: false,
                                });
                            }
                        }
                    }
                    "property" | "property-read" | "property-write" if is_variable => {
                        let Some(class) = declared else {
                            continue;
                        };
                        if let Some(element) = element_of(written) {
                            elements.insert((Some(class), variable[1..].to_owned()), Some(element));
                        }
                        if let Some(written) = class_of(written) {
                            set_field(facts, class, &variable[1..], written);
                        }
                    }
                    _ => {}
                }
            }
        }
        found
    }

    /// `$this->rows = new Rows()` and `$this->rows = $rows` with a typed parameter, for a property
    /// that states no type.
    fn properties(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if self.at(at) != "$"
                || self.at(at + 1) != "this"
                || self.at(at + 2) != "-"
                || self.at(at + 3) != ">"
                || !self.is_word(at + 4)
                || self.at(at + 5) != "="
                || matches!(self.at(at + 6), "=" | ">")
            {
                continue;
            }
            let Some(method) = scopes.at(self.tokens[at].start as usize) else {
                continue;
            };
            let Some(class) = facts.symbols[method as usize].parent else {
                continue;
            };
            let written = if self.at(at + 6) == "new" {
                self.path(at + 6)
                    .filter(|(path, end)| self.at(*end) == ";" && !path.contains(['.', '(']))
                    .map(|(path, _)| path)
            } else if self.at(at + 6) == "$" && self.at(at + 8) == ";" {
                let name = format!("${}", self.at(at + 7));
                facts
                    .bindings
                    .iter()
                    .find(|known| known.scope == Some(method) && known.name == name.as_str())
                    .map(|known| known.type_name.to_string())
                    .filter(|written| class_of(written).is_some() && !written.contains([':', '(']))
            } else {
                None
            };
            if let Some(written) = written {
                set_field(facts, class, self.at(at + 4), written);
            }
        }
    }

    /// `$row = $this->load(1);`
    fn assignment(&self, at: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        let starts = at == 0
            || matches!(
                self.at(at - 1),
                ";" | "{" | "}" | "(" | "," | ")" | ":" | "=" | "php"
            );
        if !starts || self.at(at + 2) != "=" || matches!(self.at(at + 3), "=" | ">" | "&") {
            return None;
        }
        // `$row = (new Row($id));`
        let grouped = self.at(at + 3) == "("
            && self.at(at + 4) == "new"
            && self
                .behind(at + 3)
                .is_some_and(|end| matches!(self.at(end), ";" | "," | ")" | "]"));
        let (path, end) = self.path(at + 3 + usize::from(grouped))?;
        let end = end + usize::from(grouped);
        if !matches!(self.at(end), ";" | "," | ")" | "]" | "?") {
            return None;
        }
        let made =
            matches!(self.at(at + 3 + usize::from(grouped)), "new") && !path.contains(['.', '(']);
        let written = if made { path } else { type_of(&path)? };
        Some(self.named(scopes, at, written, false, None))
    }

    /// `foreach ($this->rows as $key => $row)`
    fn each(
        &self,
        start: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        elements: &Elements,
    ) -> Option<Binding> {
        let (path, end) = self.path(start)?;
        if self.at(end) != "as" {
            return None;
        }
        let mut name = end + 1;
        if self.at(name) == "$" && self.at(name + 2) == "=" && self.at(name + 3) == ">" {
            name += 4;
        }
        name += usize::from(self.at(name) == "&");
        if self.at(name) != "$" {
            return None;
        }
        let scope = scopes.at(self.tokens[start].start as usize);
        let element = element(&path, scope, facts, elements)?;
        Some(self.named(scopes, name, element, false, None))
    }

    /// `if ($row instanceof Row) { .. }`; behind the block after `if (!$row instanceof Row) return;`
    fn tested(&self, at: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        if at < 3 || !self.is_word(at - 1) || self.at(at - 2) != "$" {
            return None;
        }
        let (written, _) = self.written_type(at + 1)?;
        let (mut open, mut depth) = (at, 0_usize);
        while open > 0 {
            open -= 1;
            match self.at(open) {
                ")" => depth += 1,
                "(" if depth > 0 => depth -= 1,
                "(" if matches!(self.at(open.saturating_sub(1)), "if" | "elseif" | "while") => {
                    break;
                }
                "(" => {}
                ";" | "{" | "}" => return None,
                _ => {}
            }
        }
        let behind = self.behind(open)?;
        let block = (self.at(behind) == "{")
            .then(|| self.behind(behind))
            .flatten();
        let negated =
            self.at(at - 3) == "!" || at > 3 && self.at(at - 3) == "(" && self.at(at - 4) == "!";
        let visible = if negated {
            // The block has to leave.
            let end = block?;
            let last = (behind..end - 1)
                .rev()
                .find(|&index| matches!(self.at(index), ";" | "{" | "}") && index < end - 2)?;
            if !matches!(self.at(last + 1), "return" | "throw" | "continue" | "break") {
                return None;
            }
            let from = self.tokens[end - 1].end;
            from..u32::MAX
        } else {
            let end = block.map_or(self.tokens[behind - 1].end, |end| self.tokens[end - 1].end);
            self.tokens[at].start..end
        };
        let mut binding = self.named(scopes, at - 2, written, true, Some(visible));
        binding.line = self.tokens[at].line;
        Some(binding)
    }

    /// `$rows[0]->sell()`: the receiver becomes a name of its own with the type of an element.
    fn indexed(
        &self,
        scopes: &Scopes<'_>,
        facts: &mut Facts,
        elements: &Elements,
        found: &mut Vec<Binding>,
    ) {
        let mut renamed = Vec::new();
        for (index, reference) in facts.refs.iter().enumerate() {
            let Some(receiver) = reference.qualifier.as_deref() else {
                continue;
            };
            if let Some(name) = receiver
                .strip_prefix("static::$")
                .or_else(|| receiver.strip_prefix("self::$"))
            {
                renamed.push((index, format!("self->{name}")));
                continue;
            }
            // `(new Row)->sell()` makes a row like `(new Row())`.
            if let Some(class) = receiver
                .strip_prefix("(new ")
                .and_then(|rest| rest.strip_suffix(')'))
                && class
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '\\'))
            {
                renamed.push((index, format!("(new {class}())")));
                continue;
            }
            if !receiver.ends_with(']') {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            // Back over the arrow and the index.
            let arrow = if at > 2 && self.at(at - 3) == "?" {
                4
            } else {
                3
            };
            let Some(open) = at
                .checked_sub(arrow)
                .filter(|&close| self.at(close) == "]")
                .and_then(|close| self.opening(close))
            else {
                continue;
            };
            let from = self.tokens[open].start as usize;
            let Some(start) = self.receiver_start(open) else {
                continue;
            };
            let Some((path, end)) = self.path(start) else {
                continue;
            };
            if end != open {
                continue;
            }
            let scope = scopes.at(from);
            let Some(element) = element(&path, scope, facts, elements) else {
                continue;
            };
            let name = format!("${}_element", path.replace(['$', '.', '(', ')', ':'], "_"));
            found.push(Binding {
                scope,
                name: name.as_str().into(),
                type_name: element.into(),
                line: reference.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: false,
            });
            renamed.push((index, name));
        }
        for (index, name) in renamed {
            facts.refs[index].qualifier = Some(name.into());
        }
    }

    /// The bracket that the one at `close` closes.
    fn opening(&self, close: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for at in (0..=close).rev() {
            match self.at(at) {
                "]" | ")" | "}" => depth += 1,
                "[" | "(" | "{" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The first token of the path that ends in front of `end`.
    fn receiver_start(&self, end: usize) -> Option<usize> {
        let mut at = end.checked_sub(1)?;
        loop {
            if self.at(at) == ")" {
                at = self.opening(at)?.checked_sub(1)?;
            }
            if !self.is_word(at) {
                return None;
            }
            if at > 0 && self.at(at - 1) == "$" {
                at -= 1;
            }
            let before = at.checked_sub(2)?;
            match (self.at(before), self.at(before + 1)) {
                ("-", ">") | (":", ":") => {
                    at = before.checked_sub(1)?;
                    at -= usize::from(self.at(at) == "?" && at > 0);
                }
                _ => return Some(at),
            }
        }
    }

    fn named(
        &self,
        scopes: &Scopes<'_>,
        dollar: usize,
        type_name: String,
        declared: bool,
        visibility: Option<std::ops::Range<u32>>,
    ) -> Binding {
        let mut binding = self.binding(scopes, dollar + 1, type_name, declared, visibility);
        binding.name = format!("${}", self.at(dollar + 1)).into();
        binding.value_byte = self.tokens[dollar].start;
        binding
    }

    /// `Row` of `?\Shop\Row` at `start` and the index behind it; nothing for a union.
    fn written_type(&self, start: usize) -> Option<(String, usize)> {
        let mut at = start + usize::from(self.at(start) == "?");
        let mut name;
        loop {
            if self.at(at) == "\\" {
                at += 1;
            } else if self.is_word(at) {
                name = Some(self.at(at));
                at += 1;
                if self.at(at) != "\\" {
                    break;
                }
            } else {
                return None;
            }
        }
        if self.at(at) == "|" {
            return None;
        }
        let class = class_of(name?)?;
        let first = start + usize::from(self.at(start) == "?");
        if self.at(first) != "\\" {
            return Some((class, at));
        }
        let full = self.tokens[first].start as usize..self.tokens[at - 1].end as usize;
        Some((self.text[full].to_owned(), at))
    }

    /// The names and calls of the expression at `start` without arguments, joined by dots, and the
    /// index behind it: `$this.load()` of `$this->load(1)`, `Row` of `new Row(1)`.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        self.path_within(start, 20)
    }

    fn path_within(&self, start: usize, brackets: usize) -> Option<(String, usize)> {
        let mut at = start;
        if self.at(at) == "clone" {
            at += 1;
        }
        let mut path;
        if self.at(at) == "(" {
            let close = self.behind(at)?;
            let (inner, end) = self.path_within(at + 1, brackets.checked_sub(1)?)?;
            if end + 1 != close {
                return None;
            }
            path = inner;
            at = close;
        } else if self.at(at) == "new" {
            let (written, end) = self.written_type(at + 1)?;
            path = written;
            at = if self.at(end) == "(" {
                self.behind(end)?
            } else {
                end
            };
        } else if self.at(at) == "$" && self.is_word(at + 1) {
            path = format!("${}", self.at(at + 1));
            at += 2;
        } else {
            let mut name = "";
            while self.at(at) == "\\" || self.is_word(at) {
                if self.is_word(at) {
                    name = self.at(at);
                    if self.at(at + 1) != "\\" {
                        at += 1;
                        break;
                    }
                }
                at += 1;
            }
            // `\App\Row::all()` says which `Row`; `\count()` is what `count()` is.
            let full = if at > start {
                &self.text[self.tokens[start].start as usize..self.tokens[at - 1].end as usize]
            } else {
                ""
            };
            if full.starts_with('\\') && (self.at(at) != "(" || full[1..].contains('\\')) {
                name = full;
            }
            if name.is_empty()
                || matches!(
                    name,
                    "function" | "fn" | "match" | "array" | "static" | "throw" | "yield"
                ) && !(name == "static" && self.at(at) == ":")
            {
                return None;
            }
            path = name.to_owned();
            if self.at(at) == "(" {
                at = self.behind(at)?;
                path.push_str("()");
            } else if self.at(at) != ":" || self.at(at + 1) != ":" {
                return None;
            }
        }
        loop {
            let mut next = at + usize::from(self.at(at) == "?" && self.at(at + 1) == "-");
            if self.at(next) == "-" && self.at(next + 1) == ">" && self.is_word(next + 2)
                || self.at(next) == ":" && self.at(next + 1) == ":" && self.is_word(next + 2)
            {
                path.push('.');
                path.push_str(self.at(next + 2));
                next += 3;
            } else if self.at(next) == ":" && self.at(next + 1) == ":" && self.at(next + 2) == "$" {
                path.push('.');
                path.push_str(self.at(next + 3));
                next += 4;
            } else {
                return Some((path, at));
            }
            at = next;
            if self.at(at) == "(" {
                at = self.behind(at)?;
                path.push_str("()");
            }
        }
    }
}

/// The element type of `$rows`, `$this.rows` or `$this.rows()`.
fn element(path: &str, scope: Option<u32>, facts: &Facts, elements: &Elements) -> Option<String> {
    let key = match path.strip_prefix("$this.") {
        Some(member) if !member.contains('.') => {
            let class = facts.symbols[scope? as usize].parent;
            (class, member.to_owned())
        }
        Some(_) => return None,
        None if !path.contains('.') => (scope, path.to_owned()),
        None => return None,
    };
    elements.get(&key).cloned().flatten()
}

/// Adds the type of a property, unless a native type states it.
fn set_field(facts: &mut Facts, owner: u32, name: &str, written: String) {
    let at = match facts.fields.iter().position(|group| group.owner == owner) {
        Some(at) => at,
        None => {
            facts.fields.push(Fields {
                owner,
                names: Vec::new(),
                types: Vec::new(),
            });
            facts.fields.len() - 1
        }
    };
    let group = &mut facts.fields[at];
    match group
        .names
        .iter()
        .position(|known| known.text() == Some(name))
    {
        Some(known) => {
            if matches!(
                group.types[known].as_str(),
                "" | "array" | "mixed" | "object" | "iterable"
            ) {
                group.types[known] = written;
            }
        }
        None => {
            group.names.push(FieldName::Text(name.to_owned()));
            group.types.push(written);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add(code, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| format!("{} {}", binding.name, binding.type_name))
            .collect()
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        for (code, expected) in [
            ("$a = new \\Shop\\Row(1);", &["$a \\Shop\\Row"][..]),
            ("$a = (new Row(1))->load();", &["$a Row.load()"]),
            (
                "$a = $this->load(1)->next;",
                &["$a typeof:$this.load().next"],
            ),
            ("$a = Store::make()?->load();", &["$a Store.make().load()"]),
            ("$a = static::$one ?? new Row();", &["$a typeof:static.one"]),
            ("$a = clone $b;", &["$a typeof:$b"]),
            ("$a = $b + 1;", &[]),
            ("$a = $b[0];", &[]),
            ("$a = 5;", &[]),
            ("catch (\\Err $a) {}", &["$a \\Err"]),
            ("catch (Err | Other $a) {}", &[]),
            ("if ($a instanceof Row) { $a->b(); }", &["$a Row"]),
            ("if (!$a instanceof Row) { return; }", &["$a Row"]),
            ("if (!$a instanceof Row) { $b = 1; }", &[]),
            (
                "/** @var Row[] $rows */\nforeach ($rows as $k => $a) {}",
                &["$a Row"],
            ),
            (
                "/** @var array<string, \\Shop\\Row|null> $rows */\nforeach ($rows as $a) {}",
                &["$a \\Shop\\Row"],
            ),
            ("/** @var Row|null $a */\n$a = make();", &["$a Row"]),
        ] {
            assert_eq!(read(&format!("<?php\n{code}")), expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let code = "<?php class A { /** @var B[] */ private $b = []; /** @param C<int, D> $c\n * @return static */ public function e($c) { foreach ($this->b as $f => $g) { $h = (clone $g)?->i($c[0]->j())::$k; } if (!($h instanceof \\L\\M)) { throw new N; } $this->o[1]->p(); $this->q = new R; } }";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
