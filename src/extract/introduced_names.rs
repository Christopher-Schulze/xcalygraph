//! Names that a function introduces and that no reader of types has seen: `var row = rows[0]`,
//! `row -> row.go()`, `case Fox(var row)`, `for (row in rows)`. Without a binding of its own such
//! a name would be read as the field or the outer variable that it hides, and a call on it would
//! reach the wrong class with full certainty. It gets the type or the value that stands beside it,
//! else one that only hides.

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::Lexer;
use super::paired::Paired;
use crate::domain::facts::{self, Binding, Facts};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastSet;

#[cfg(feature = "lang-swift")]
mod swift_patterns;

/// Words that a name can follow without being declared by them.
const NO_TYPE: [&str; 36] = [
    "and",
    "as",
    "assert",
    "await",
    "by",
    "case",
    "do",
    "else",
    "equals",
    "extends",
    "goto",
    "if",
    "implements",
    "in",
    "instanceof",
    "is",
    "nameof",
    "new",
    "not",
    "on",
    "or",
    "orderby",
    "out",
    "package",
    "ref",
    "return",
    "select",
    "sizeof",
    "super",
    "throw",
    "throws",
    "typeof",
    "when",
    "where",
    "while",
    "yield",
];

/// Tokens that one search passes, and brackets around a name that it leaves: longer code ends the
/// name where the search ends, so that no text makes a pass over it for each of its names.
const LONGEST_SEARCH: usize = 512;
const MOST_LEVELS: usize = 64;

pub(super) struct Names<'t> {
    pub(super) code: Paired<'t>,
    /// The bracket around each token; the own index outside of all.
    pub(super) inside: Vec<usize>,
    language: FileType,
}

/// Adds a binding for each introduced name that some code reads a member of and that no reader
/// has typed.
pub(super) fn add(language: FileType, text: &str, spans: &Spans, facts: &mut Facts) {
    let mut read: FastSet<&str> = FastSet::default();
    for reference in &facts.refs {
        if let Some(head) = reference.qualifier.as_deref().and_then(head) {
            read.insert(head);
        }
    }
    if read.is_empty() {
        return;
    }
    let bytes = text.as_bytes();
    let code = match language {
        #[cfg(feature = "lang-java")]
        FileType::Java => Paired::new(text, Lexer::new_java(bytes)),
        #[cfg(feature = "lang-kotlin")]
        FileType::Kotlin => Paired::new(text, Lexer::new_kt(bytes)),
        #[cfg(feature = "lang-swift")]
        FileType::Swift => Paired::new(text, Lexer::new_sw(bytes)),
        #[cfg(feature = "lang-csharp")]
        FileType::CSharp => Paired::new(text, Lexer::new_cs(bytes)),
        _ => Paired::new(text, Lexer::new(bytes)),
    };
    let names = Names::new(code, language);
    let known: FastSet<(&str, u32)> = facts
        .bindings
        .iter()
        // `for (var row : rows)`: the reader keeps the word alone.
        .filter(|binding| binding.type_name.as_str() != "var")
        .map(|binding| (binding.name.as_str(), binding.line))
        .collect();
    let scopes = Scopes::new(spans);
    let mut found: Vec<Binding> = Vec::new();
    let mut replaced: FastSet<(&str, u32)> = FastSet::default();
    for at in 0..names.code.count() {
        let name = names.code.at(at);
        if !names.code.is_word(at) || !read.contains(name) {
            continue;
        }
        let several = names.several_type(at);
        if several.is_none() && known.contains(&(name, names.code.line(at))) {
            continue;
        }
        let Some((from, to)) = names.introduced(at).filter(|(from, to)| from < to) else {
            continue;
        };
        let start = names.code.start(at);
        // What stands directly in a class is a field.
        let scope = scopes.at(start).filter(|&scope| {
            facts
                .symbols
                .get(scope as usize)
                .and_then(|symbol| symbol.kind)
                .is_some_and(|kind| kind.is_callable())
        });
        let (Some(scope), Ok(from), Ok(to), Ok(start)) = (
            scope,
            u32::try_from(from),
            u32::try_from(to),
            u32::try_from(start),
        ) else {
            continue;
        };
        let written = several.or_else(|| names.written_type(at).map(str::to_owned));
        replaced.insert((name, names.code.line(at)));
        found.push(Binding {
            scope: Some(scope),
            name: name.into(),
            declared: written.is_some(),
            type_name: written
                .or_else(|| names.value(at))
                .unwrap_or_else(|| facts::HIDING_BINDING.to_owned())
                .into(),
            line: names.code.line(at),
            visibility: Some(from..to),
            value_byte: start,
        });
    }
    if !found.is_empty() {
        let kept = |binding: &Binding| {
            !replaced.contains(&(binding.name.as_str(), binding.line)) || binding.scope.is_none()
        };
        facts.bindings.retain(kept);
        facts.bindings.extend(found);
        facts
            .bindings
            .sort_by_key(crate::extract::order::binding_line);
    }
}

/// Keeps the fields of an anonymous class of Java apart from those of the class around it: with
/// `new Object() { Fox row; }` a `row` is a fox in that body alone.
#[cfg(feature = "lang-java")]
pub(super) fn end_with_body(text: &str, spans: &Spans, facts: &mut Facts) {
    let names = Names::new(
        Paired::new(text, Lexer::new_java(text.as_bytes())),
        FileType::Java,
    );
    let code = &names.code;
    let scopes = Scopes::new(spans);
    // The bodies behind `new Row(..)`.
    let mut bodies: FastSet<usize> = FastSet::default();
    for at in 1..code.count() {
        let made = code.at(at) == "{" && code.at(at - 1) == ")";
        let Some(open) = made
            .then(|| code.partner[at - 1] as usize)
            .filter(|open| *open < at)
        else {
            continue;
        };
        let mut name = open;
        for _ in 0..LONGEST_SEARCH {
            let Some(before) = name.checked_sub(1) else {
                break;
            };
            name = match code.at(before) {
                "." | "<" | ">" | "," | "?" | "@" | "[" | "]" => before,
                "new" => {
                    bodies.insert(at);
                    break;
                }
                _ if code.is_word(before) => before,
                _ => break,
            };
        }
    }
    if bodies.is_empty() {
        return;
    }
    let mut found = Vec::new();
    for at in 1..code.count() {
        if !code.is_word(at)
            || !matches!(code.at(at + 1), "=" | ";" | ",")
            || !bodies.contains(&names.inside[at])
        {
            continue;
        }
        let close = code.partner[names.inside[at]] as usize;
        let Some(written) = names.written_type(at) else {
            continue;
        };
        let start = code.start(at);
        let mut owner = scopes.at(start);
        while let Some(symbol) = owner.and_then(|owner| facts.symbols.get(owner as usize)) {
            if symbol.kind().is_type() {
                break;
            }
            owner = symbol.parent;
        }
        let plain = |written: &str| written.split('<').next().unwrap_or(written).to_owned();
        let group = facts
            .fields
            .iter_mut()
            .find(|group| Some(group.owner) == owner);
        if let Some(group) = group {
            let taken = (0..group.names.len()).rev().find(|&index| {
                matches!(&group.names[index], facts::FieldName::Text(name) if name == code.at(at))
                    && plain(&group.types[index]).ends_with(&plain(written))
            });
            if let Some(taken) = taken {
                group.names.remove(taken);
                group.types.remove(taken);
            }
        }
        let place = [code.start(names.inside[at]), code.start(close), start].map(u32::try_from);
        if let [Ok(from), Ok(to), Ok(byte)] = place {
            found.push(Binding {
                scope: scopes.at(start),
                name: code.at(at).into(),
                type_name: written.into(),
                line: code.line(at),
                visibility: Some(from..to),
                value_byte: byte,
                declared: true,
            });
        }
    }
    if !found.is_empty() {
        facts.fields.retain(|group| !group.names.is_empty());
        facts.bindings.extend(found);
        facts
            .bindings
            .sort_by_key(crate::extract::order::binding_line);
    }
}

/// Ends the variables of C, C++ and Objective-C with their block: behind `{ Dog pet; }` the `pet`
/// of the function is meant again, and the parameter of a lambda is known in its body only.
#[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
pub(super) fn end_with_block(text: &str, spans: &Spans, facts: &mut Facts) {
    // Only a name with two bindings in one function can be mistaken.
    let mut seen: FastSet<(Option<u32>, crate::domain::name::Name)> = FastSet::default();
    let twice: FastSet<(Option<u32>, crate::domain::name::Name)> = facts
        .bindings
        .iter()
        .filter(|binding| !binding.name.is_empty() && binding.scope.is_some())
        .map(|binding| (binding.scope, binding.name))
        .filter(|key| !seen.insert(*key))
        .collect();
    if twice.is_empty() {
        return;
    }
    let code = Paired::new(text, Lexer::new_c(text.as_bytes()));
    let names = Names::new(code, FileType::Cpp);
    for binding in &mut facts.bindings {
        let Some(scope) = binding.scope else { continue };
        if binding.visibility.is_some()
            || binding.value_byte == facts::NO_BYTE
            || !twice.contains(&(binding.scope, binding.name))
        {
            continue;
        }
        let at = names
            .code
            .tokens
            .partition_point(|token| token.start < binding.value_byte);
        let end = names.block_end(at);
        if spans
            .get(scope as usize)
            .is_some_and(|&(start, last)| start < end && end + 1 < last)
            && let Ok(end) = u32::try_from(end)
        {
            binding.visibility = Some(binding.value_byte..end);
        }
    }
}

/// `row` of `row.cells[0]`; nothing for a call or a type of a package.
fn head(qualifier: &str) -> Option<&str> {
    let end = qualifier
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(qualifier.len());
    let name = &qualifier[..end];
    (!qualifier[end..].starts_with('(')
        && name.starts_with(|ch: char| ch.is_lowercase() || ch == '_')
        && !matches!(name, "this" | "super" | "self" | "base"))
    .then_some(name)
}

impl<'t> Names<'t> {
    pub(super) fn new(code: Paired<'t>, language: FileType) -> Self {
        let mut open: Vec<usize> = Vec::new();
        let mut inside = Vec::with_capacity(code.count());
        for at in 0..code.count() {
            while open.last().is_some_and(|&open| at + 1 >= code.behind(open)) {
                open.pop();
            }
            inside.push(open.last().copied().unwrap_or(at));
            if code.opens(at) {
                open.push(at);
            }
        }
        Self {
            code,
            inside,
            language,
        }
    }

    /// `Fox` of `Fox row` and `row: Fox`; `None` for lists and types with arguments.
    fn written_type(&self, at: usize) -> Option<&'t str> {
        let (first, last) = match self.language {
            FileType::Kotlin | FileType::Swift => {
                if self.code.at(at + 1) != ":" {
                    return None;
                }
                let mut last = at + 2;
                while self.code.at(last + 1) == "." {
                    last += 2;
                }
                let next = self
                    .code
                    .at(last + 1 + usize::from(self.code.at(last + 1) == "?"));
                if !matches!(next, "," | ")" | "-" | "in" | "=") {
                    return None;
                }
                (at + 2, last)
            }
            _ => {
                let last = at.checked_sub(1)?;
                let mut first = last;
                while first >= 2 && self.code.at(first - 1) == "." {
                    first -= 2;
                }
                (first, last)
            }
        };
        let text = self
            .code
            .text
            .get(self.code.start(first)..self.behind(last))?;
        (self.code.is_word(first)
            && text.split('.').all(|part| {
                part.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
                    && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
            })
            && text
                .rsplit('.')
                .next()
                .is_some_and(|name| name.starts_with(char::is_uppercase)))
        .then_some(text)
    }

    /// `typeof:builder(name).tag(1)` for `val row = builder(name).tag(1)`.
    fn value(&self, at: usize) -> Option<String> {
        const LONGEST: usize = 160;
        #[cfg(feature = "lang-swift")]
        if self.language == FileType::Swift
            && let Some(value) = self.pattern_value(at)
        {
            return Some(value);
        }
        if self.language == FileType::CSharp
            && let Some(value) = self.item(at)
        {
            return Some(value);
        }
        if matches!(self.language, FileType::Java | FileType::CSharp)
            && let Some(value) = self.taken_apart(at)
        {
            return Some(value);
        }
        if self.code.at(at + 1) != "=" {
            return None;
        }
        if let Some(value) = self.expression(at + 2) {
            return Some(value);
        }
        if !self.code.is_word(at + 2) {
            return None;
        }
        let from = self.code.start(at + 2);
        let end = match self.language {
            FileType::Kotlin | FileType::Swift => self.line_end(at + 1),
            _ => self.value_end(at + 1),
        };
        // `if let row = load() { .. }`, `guard let row = load() else { .. }`
        let tested = self.language == FileType::Swift
            && matches!(self.code.before(at, 2), "if" | "guard" | "while" | ",");
        let end = if tested {
            end.min(self.code.start(self.body(at + 1)))
        } else {
            end
        };
        if end - from.min(end) > 2 * LONGEST {
            return None;
        }
        let text = facts::normalize_space(self.code.text.get(from..end)?);
        let text = text.trim_end();
        let text = text.strip_suffix(" else").unwrap_or(text);
        let word = self.code.at(at + 2);
        let plain = !matches!(
            word,
            "if" | "when"
                | "try"
                | "object"
                | "switch"
                | "new"
                | "await"
                | "from"
                | "null"
                | "nil"
                | "true"
                | "false"
                | "default"
                | "typeof"
                | "throw"
                | "return"
        ) && !word.starts_with(|ch: char| ch.is_ascii_digit());
        (plain && text.len() <= LONGEST && !text.contains(['"', '\'', '{']))
            .then(|| format!("{}{text}", facts::TYPEOF_PREFIX))
    }

    /// `typeof:(open ? row : other)` for a value that is no path; texts are left empty.
    fn expression(&self, first: usize) -> Option<String> {
        const LONGEST: usize = 240;
        if self.language == FileType::Swift {
            return None;
        }
        let end = match self.language {
            FileType::Kotlin => self.line_end(first - 1),
            _ => self.value_end(first - 1),
        };
        if end.saturating_sub(self.code.start(first)) > 2 * LONGEST {
            return None;
        }
        let mut text = String::new();
        let mut at = first;
        let mut path = true;
        while at < self.code.count() && self.code.start(at) < end {
            let word = self.code.at(at);
            let gap = at > first && self.behind(at - 1) < self.code.start(at);
            if gap {
                text.push(' ');
            }
            path &= self.code.is_word(at) && !gap
                || matches!(
                    word,
                    "." | "(" | ")" | "[" | "]" | "!" | "?" | "," | "<" | ">" | ":"
                );
            if word.starts_with(['"', '\'']) {
                text.push_str("\"\"");
            } else {
                text.push_str(word);
            }
            at += 1;
        }
        let word = self.code.at(first);
        let read = !path
            || matches!(
                word,
                "(" | "[" | "new" | "if" | "when" | "switch" | "try" | "await" | "from"
            );
        let empty = matches!(
            word,
            "null" | "true" | "false" | "default" | "throw" | "typeof"
        ) || word
            .starts_with(|ch: char| ch.is_ascii_digit() || matches!(ch, '"' | '\'' | '-' | '{'));
        (read && !empty && text.len() <= LONGEST).then(|| format!("{}{text}", facts::TYPEOF_PREFIX))
    }

    /// The place of a `var row` in the pattern around it: `((Square)null).#part0` in `case
    /// Square(var row, _)`, `shape.Row` in `shape is { Row: var row }`; and an item of a list in
    /// `for (var row : rows)`.
    fn taken_apart(&self, at: usize) -> Option<String> {
        let mut first = at.checked_sub(1)?;
        let around = self.inside[at];
        // `var (row, page) = load()`
        if around < at && self.code.at(around) == "(" && self.outer_word(around) == "var" {
            let sign = self.code.behind(around);
            if self.code.at(sign) != "=" || self.inside[around] == around {
                return None;
            }
            let value = self.expression(sign + 1).or_else(|| {
                let text = self
                    .code
                    .text
                    .get(self.code.start(sign + 1)..self.value_end(sign))?;
                let text = plain_source(text)?;
                Some(format!("{}{}", facts::TYPEOF_PREFIX, text.trim_end()))
            })?;
            let place = (around + 1..at)
                .filter(|&at| self.inside[at] == around && self.code.at(at) == ",")
                .take(16)
                .count();
            return Some(format!("{value}.{}{place}", facts::STEP_PART));
        }
        // `from row in rows let page = row.Page select page`
        if self.code.at(first) == "let" && self.language == FileType::CSharp {
            let from = self.code.start(at + 2);
            let mut last = at + 2;
            while self.code.is_word(last) && self.code.at(last + 1) == "." {
                last += 2;
            }
            let path = self.code.text.get(from..self.behind(last))?;
            let whole = matches!(
                self.code.at(last + 1),
                "from" | "where" | "select" | "orderby" | "let" | "join" | "group"
            );
            return whole.then(|| format!("{}{path}", facts::TYPEOF_PREFIX));
        }
        if self.code.at(first) != "var" {
            return None;
        }
        let mut open = self.inside[at];
        if self.code.at(at + 1) == ":" && self.code.before(open, 1) == "for" {
            let end = self.code.behind(open).checked_sub(1)?;
            let text = self
                .code
                .text
                .get(self.code.start(at + 2)..self.code.start(end))?;
            let text = plain_source(text)?;
            return Some(format!(
                "{}{}.{}",
                facts::TYPEOF_PREFIX,
                text.trim_end(),
                facts::STEP_ITEM
            ));
        }
        let mut steps = String::new();
        for _ in 0..8 {
            if open >= first {
                return None;
            }
            let named = self.code.before(first, 1) == ":";
            let step = match self.code.at(open) {
                "{" | "(" if named => {
                    let last = first.checked_sub(2)?;
                    let mut name = last;
                    while name >= 2 && self.code.at(name - 1) == "." {
                        name -= 2;
                    }
                    format!(
                        ".{}",
                        self.code
                            .text
                            .get(self.code.start(name)..self.behind(last))?
                    )
                }
                "(" => {
                    let place = (open + 1..first)
                        .filter(|&at| self.inside[at] == open && self.code.at(at) == ",")
                        .take(16)
                        .count();
                    format!(".{}{place}", facts::STEP_PART)
                }
                "[" => "[0]".to_owned(),
                _ => return None,
            };
            steps.insert_str(0, &step);
            let mut start = open;
            let class = open.checked_sub(1)?;
            let typed = self.code.is_word(class)
                && self.code.at(class).starts_with(char::is_uppercase)
                && self.code.at(open) != "[";
            if typed {
                start = class;
                while start >= 2 && self.code.at(start - 1) == "." {
                    start -= 2;
                }
                let written = self
                    .code
                    .text
                    .get(self.code.start(start)..self.behind(class))?;
                let pattern = matches!(
                    self.code.before(start, 1),
                    "is" | "instanceof"
                        | "case"
                        | ","
                        | "("
                        | "{"
                        | "["
                        | ":"
                        | "and"
                        | "or"
                        | "not"
                );
                return pattern
                    .then(|| format!("{}(({written})null){steps}", facts::TYPEOF_PREFIX));
            }
            if self.code.before(start, 1) == "is" {
                let last = start.checked_sub(2)?;
                let mut name = last;
                while name >= 2 && self.code.at(name - 1) == "." && self.code.is_word(name - 2) {
                    name -= 2;
                }
                let path = self
                    .code
                    .text
                    .get(self.code.start(name)..self.behind(last))?;
                let whole =
                    self.code.is_word(name) && !matches!(self.code.before(name, 1), "." | ")");
                return whole.then(|| format!("{}{path}{steps}", facts::TYPEOF_PREFIX));
            }
            first = start;
            open = self.inside[start];
        }
        None
    }

    /// An item of a list of C#: `from row in rows`, `rows.TryGetValue(key, out var row)`.
    fn item(&self, at: usize) -> Option<String> {
        let item = |path: &str, part: &str| {
            let (prefix, item) = (facts::TYPEOF_PREFIX, facts::STEP_ITEM);
            format!("{prefix}{path}.{item}{part}")
        };
        if self.code.before(at, 1) == "from" && self.code.at(at + 1) == "in" {
            let first = at + 2;
            let mut last = first;
            while self.code.is_word(last) && self.code.at(last + 1) == "." {
                last += 2;
            }
            let path = self
                .code
                .text
                .get(self.code.start(first)..self.behind(last))?;
            let plain = self.code.is_word(last)
                && matches!(
                    self.code.at(last + 1),
                    "from" | "group" | "join" | "let" | "orderby" | "select" | "where"
                );
            return plain.then(|| item(path, ""));
        }
        if self.code.before(at, 1) != "var" || self.code.before(at, 2) != "out" {
            return None;
        }
        let open = self.inside[at];
        let name = open.checked_sub(1)?;
        // The values of a dictionary, the items of a queue.
        let part = match self.code.at(name) {
            "TryGetValue" | "TryRemove" => format!(".{}1", facts::STEP_PART),
            "TryDequeue" | "TryPeek" | "TryPop" | "TryTake" => String::new(),
            _ => return None,
        };
        let mut first = name;
        while first >= 2 && self.code.at(first - 1) == "." && self.code.is_word(first - 2) {
            first -= 2;
        }
        let list = self
            .code
            .text
            .get(self.code.start(first)..self.code.start(name))?
            .strip_suffix('.')?;
        let whole = !matches!(self.code.before(first, 1), "." | ")" | "]" | "?");
        whole.then(|| item(list, &part))
    }

    /// The bytes between which the name at `at` stands for a new value.
    pub(super) fn introduced(&self, at: usize) -> Option<(usize, usize)> {
        if self.several_type(at).is_some() {
            return Some((self.value_end(at + 1), self.block_end(at)));
        }
        if matches!(self.code.before(at, 1), "." | "::" | "@" | "?.") {
            return None;
        }
        match self.language {
            FileType::Kotlin => self.kotlin(at),
            FileType::Swift => self.swift(at),
            _ => self.typed(at),
        }
    }

    /// The type of a name that the readers of types leave out: `Row[]` of `Row... rows` in Java,
    /// `(Row row, int)` in front of a name of C#.
    fn several_type(&self, at: usize) -> Option<String> {
        let last = at.checked_sub(1)?;
        let next = self.code.at(at + 1);
        match self.language {
            FileType::Java if self.code.at(last) == "." && next == ")" => {
                let dots = at >= 4 && (at - 3..at).all(|at| self.code.at(at) == ".");
                let class = dots.then(|| at - 4)?;
                let plain =
                    self.code.is_word(class) && self.code.at(class).starts_with(char::is_uppercase);
                plain.then(|| format!("{}[]", self.code.at(class)))
            }
            FileType::CSharp if self.code.at(last) == ")" => {
                if !matches!(next, "," | ")" | "=" | ";") || self.code.at(at + 2) == ">" {
                    return None;
                }
                let open = self.code.partner[last] as usize;
                let parts = (open < last).then(|| self.code.arguments(open))?;
                let typed = |part: &std::ops::Range<usize>| {
                    self.code.is_word(part.start)
                        && part.clone().all(|at| {
                            self.code.is_word(at)
                                || matches!(
                                    self.code.at(at),
                                    "." | "<" | ">" | "?" | "[" | "]" | ","
                                )
                        })
                };
                let declares = matches!(
                    self.code.before(open, 1),
                    "(" | ","
                        | "{"
                        | "}"
                        | ";"
                        | "in"
                        | "readonly"
                        | "private"
                        | "public"
                        | "static"
                );
                let whole = declares && (2..=8).contains(&parts.len()) && parts.iter().all(typed);
                let text = whole
                    .then(|| self.code.text.get(self.code.start(open)..self.behind(last)))
                    .flatten()?;
                (text.len() <= 160).then(|| facts::normalize_space(text))
            }
            _ => None,
        }
    }

    /// Java and C#.
    fn typed(&self, at: usize) -> Option<(usize, usize)> {
        let (before, next) = (self.code.before(at, 1), self.code.at(at + 1));
        let arrow = |at: usize| {
            matches!(
                (self.code.at(at), self.code.at(at + 1)),
                ("-" | "=", ">") if self.joined(at)
            )
        };
        // `row -> ..`, `(row, at) -> ..`, `(Fox row) -> ..`
        if arrow(at + 1) && !(at > 0 && self.code.is_word(at - 1) && !is_plain_word(before)) {
            return Some(self.lambda(at + 3));
        }
        let open = self.inside[at];
        if open < at
            && self.code.at(open) == "("
            && matches!(next, "," | ")")
            && arrow(self.code.behind(open))
        {
            return Some(self.lambda(self.code.behind(open) + 2));
        }
        // `var (row, at) = ..`
        if open < at && self.code.at(open) == "(" && self.outer_word(open) == "var" {
            let last = self.code.behind(open);
            return Some((self.value_end(last), self.block_end(open)));
        }
        let query = self.language == FileType::CSharp
            && (matches!(before, "let" | "into")
                || matches!(before, "from" | "join") && next == "in");
        let declared = self.code.is_word(at.checked_sub(1)?)
            && !NO_TYPE.contains(&before)
            && !before.starts_with(|ch: char| ch.is_ascii_digit())
            && (matches!(next, "," | ")" | ";" | ":" | "}" | "]" | "in" | "when")
                || next == "=" && self.code.at(at + 2) != "="
                || matches!((next, self.code.at(at + 2)), ("&", "&") | ("|", "|")));
        if query {
            return Some((self.behind(at), self.block_end(at)));
        }
        declared.then(|| (self.value_end(at + 1), self.block_end(at)))
    }

    fn kotlin(&self, at: usize) -> Option<(usize, usize)> {
        let (before, next) = (self.code.before(at, 1), self.code.at(at + 1));
        if matches!(before, "val" | "var") {
            return Some((self.line_end(at + 1), self.block_end(at)));
        }
        let open = self.inside[at];
        let named = matches!(next, "," | ")" | ":");
        let part = matches!(before, "(" | ",");
        if open < at && self.code.at(open) == "(" && part {
            let outer = self.code.before(open, 1);
            // `val (row, at) = ..`
            if named && matches!(outer, "val" | "var") {
                let last = self.code.behind(open);
                return Some((self.line_end(last), self.block_end(open)));
            }
            // `for (row in rows)`, `for ((row, at) in rows)`, `catch (row: Fox)`
            if matches!(outer, "for" | "catch") && matches!(next, "in" | ":")
                || outer == "(" && named && self.code.before(open, 2) == "for"
            {
                return Some((self.behind(at), self.block_end(at)));
            }
        }
        self.closure(at, "->")
    }

    fn swift(&self, at: usize) -> Option<(usize, usize)> {
        let (before, next) = (self.code.before(at, 1), self.code.at(at + 1));
        if matches!(before, "let" | "var") {
            // `guard let row else { .. }` is the same row.
            return (!matches!(next, "else" | "{" | ",")).then(|| self.bound(at, at + 1));
        }
        if matches!(before, "for" | "case") && next == "in" {
            return Some(self.bound(at, at + 1));
        }
        // `let (row, at) = ..`, `case let .two(_, row)`, `for (row, at) in rows`
        let mut open = self.inside[at];
        let mut last = at;
        let mut levels = 0;
        while open < last
            && self.code.at(open) == "("
            && matches!(next, "," | ")")
            && levels < MOST_LEVELS
        {
            levels += 1;
            let word = self.pattern_word(open);
            if matches!(word, "let" | "var" | "for") && matches!(before, "(" | "," | ":") {
                return Some(self.bound(open, self.code.behind(open)));
            }
            last = open;
            open = self.inside[open];
        }
        self.closure(at, "in")
    }

    /// The word in front of a pattern: `let` for the bracket of `let .some(..)`.
    fn pattern_word(&self, open: usize) -> &'t str {
        let mut at = open;
        while let Some(before) = at.checked_sub(1).filter(|_| open - at < MOST_LEVELS) {
            let word = self.code.at(before);
            if matches!(word, "let" | "var" | "for") {
                return word;
            }
            if word != "." && !(self.code.is_word(before) && self.code.at(at) == ".") {
                let joined = self.code.is_word(before)
                    && (at == open || self.code.at(before - usize::from(before > 0)) == ".");
                if !joined {
                    return "";
                }
            }
            at = before;
        }
        ""
    }

    /// Where a name of a Swift pattern holds, whose value starts at `value`.
    fn bound(&self, at: usize, value: usize) -> (usize, usize) {
        // The statement of the pattern: `if case let row? = ..`, `guard let row`, `while let row`.
        let line = self.inside[at];
        let mut first = at;
        let mut head = "";
        let furthest = at.saturating_sub(LONGEST_SEARCH);
        while let Some(before) = first.checked_sub(1).filter(|&before| before >= furthest) {
            if self.inside[before] != line && self.inside[before] < before && !self.group(before) {
                break;
            }
            let word = self.code.at(before);
            if matches!(
                word,
                "if" | "guard" | "while" | "for" | "switch" | "case" | "catch"
            ) {
                head = word;
                if word != "case"
                    || !matches!(
                        self.code.before(before, 1),
                        "if" | "guard" | "," | "while" | "for"
                    )
                {
                    break;
                }
            }
            if matches!(word, ";" | "{" | "}") {
                break;
            }
            first = before;
        }
        match head {
            // `case let row:` holds up to the next case.
            "case" => (self.behind(at), self.case_end(at)),
            "if" | "while" | "for" | "catch" => {
                let open = self.body(value);
                (
                    self.line_end(value).min(self.code.start(open)),
                    self.code.start(self.code.behind(open).saturating_sub(1)),
                )
            }
            "guard" => {
                let open = self.body(value);
                (
                    self.code.start(self.code.behind(open).saturating_sub(1)),
                    self.block_end(at),
                )
            }
            _ => (self.line_end(value), self.block_end(at)),
        }
    }

    fn group(&self, at: usize) -> bool {
        matches!(self.code.at(at), ")" | "]" | "}")
    }

    /// The `{` of the statement behind `at`.
    fn body(&self, mut at: usize) -> usize {
        let limit = at + LONGEST_SEARCH;
        while at < self.code.count() && at < limit && self.code.at(at) != "{" {
            at = if self.code.opens(at) {
                self.code.behind(at)
            } else {
                at + 1
            };
        }
        at
    }

    fn case_end(&self, at: usize) -> usize {
        let limit = at + LONGEST_SEARCH;
        let close = self.block_end(at);
        let mut next = at + 1;
        while next < self.code.count() && next < limit && self.code.start(next) < close {
            if matches!(self.code.at(next), "case" | "default") {
                return self.code.start(next);
            }
            next = if self.code.opens(next) {
                self.code.behind(next)
            } else {
                next + 1
            };
        }
        close
    }

    /// A parameter of `{ row, at -> .. }` or `{ (row, at) in .. }`.
    fn closure(&self, at: usize, sign: &str) -> Option<(usize, usize)> {
        const LONGEST: usize = 48;
        let mut open = self.inside[at];
        if open == at || !matches!(self.code.before(at, 1), "{" | "(" | "," | "]") {
            return None;
        }
        if self.code.at(open) == "(" && self.inside[open] < open {
            let list = open;
            open = self.inside[open];
            if !matches!(self.code.before(list, 1), "{" | "," | "]") {
                return None;
            }
        }
        if self.code.at(open) != "{"
            || !matches!(self.code.at(at + 1), "," | ":" | ")" | "-" | "in")
        {
            return None;
        }
        let mut next = at + 1;
        while next < at + LONGEST {
            let found = match sign {
                "->" => self.code.at(next) == "-" && self.code.at(next + 1) == ">",
                _ => self.code.at(next) == sign,
            };
            if found && self.inside[next] == open {
                let close = self.code.behind(open).saturating_sub(1);
                let sign = next + usize::from(sign == "->");
                return Some((self.behind(sign), self.code.start(close)));
            }
            if matches!(self.code.at(next), "{" | "}" | ";" | "=" | "") {
                return None;
            }
            next += 1;
        }
        None
    }

    fn joined(&self, at: usize) -> bool {
        match (self.code.tokens.get(at), self.code.tokens.get(at + 1)) {
            (Some(one), Some(next)) => one.end == next.start,
            _ => false,
        }
    }

    /// The byte behind a token.
    pub(super) fn behind(&self, at: usize) -> usize {
        self.code
            .tokens
            .get(at)
            .map_or(self.code.text.len(), |token| token.end as usize)
    }

    /// The word in front of a bracket, that of the outermost one for `var ((a, b), c)`.
    fn outer_word(&self, open: usize) -> &'t str {
        let mut open = open;
        for _ in 0..MOST_LEVELS {
            if !matches!(self.code.before(open, 1), "(" | ",") {
                break;
            }
            let outer = self.inside[open];
            if outer == open || self.code.at(outer) != "(" {
                return "";
            }
            open = outer;
        }
        self.code.before(open, 1)
    }

    /// The body of a lambda that starts at `body`.
    pub(super) fn lambda(&self, body: usize) -> (usize, usize) {
        let from = self.code.start(body);
        if self.code.at(body) == "{" {
            let close = self.code.behind(body).saturating_sub(1);
            return (from, self.code.start(close));
        }
        (from, self.expression_end(body))
    }

    /// Behind the value of `= rows[0];`, or behind the name.
    fn value_end(&self, sign: usize) -> usize {
        if self.code.at(sign) != "=" {
            return self.code.start(sign);
        }
        self.expression_end(sign + 1)
    }

    /// Behind the expression at `from`.
    fn expression_end(&self, from: usize) -> usize {
        self.code.start(self.expression_limit(from, false))
    }

    /// Behind the value of a declaration that a line break ends.
    pub(super) fn line_end(&self, sign: usize) -> usize {
        let end = self.expression_limit(sign, true);
        if end >= self.code.count() {
            self.code.text.len()
        } else {
            self.code.start(end)
        }
    }

    /// Scan single-byte delimiters and jump over paired groups. Only a line
    /// break needs the spelling of the surrounding tokens.
    fn expression_limit(&self, from: usize, stop_at_line: bool) -> usize {
        let tokens = self.code.tokens.as_ref();
        let partner = self.code.partner.as_ref();
        let bytes = self.code.text.as_bytes();
        let limit = tokens.len().min(from + LONGEST_SEARCH);
        let mut at = from;
        while at < limit {
            let token = &tokens[at];
            if token.end == token.start + 1
                && matches!(
                    bytes[token.start as usize],
                    b';' | b',' | b')' | b']' | b'}'
                )
            {
                break;
            }
            if stop_at_line && at > from && token.line > tokens[at - 1].line {
                let goes_on = matches!(
                    self.code.at(at),
                    "." | "?" | ":" | "&" | "|" | "+" | "-" | "*" | "/"
                ) || matches!(
                    self.code.at(at - 1),
                    "=" | "+" | "-" | "&" | "|" | "?" | ":" | "." | "("
                );
                if !goes_on {
                    break;
                }
            }
            let close = partner[at] as usize;
            at = close.max(at) + 1;
        }
        at.min(tokens.len())
    }

    /// Where the block around a name ends: that of the statement whose bracket holds it.
    pub(super) fn block_end(&self, at: usize) -> usize {
        let tokens = self.code.tokens.as_ref();
        let bytes = self.code.text.as_bytes();
        let mut current = at;
        for _ in 0..MOST_LEVELS {
            let open = self.inside[current];
            if open == current {
                return bytes.len();
            }
            current = open;
            let token = &tokens[open];
            if token.end != token.start + 1 {
                continue;
            }
            match bytes[token.start as usize] {
                b'{' if self.language != FileType::CSharp || !self.is_pattern(open) => {
                    return self.code.start(self.code.behind(open).saturating_sub(1));
                }
                b'(' if open > 0 => {}
                _ => continue,
            }
            let previous = &tokens[open - 1];
            if previous.end == previous.start + 1
                && (self.language != FileType::Cpp || bytes[previous.start as usize] != b']')
            {
                continue;
            }
            let word = self.code.at(open - 1);
            if matches!(
                word,
                "catch"
                    | "fixed"
                    | "for"
                    | "foreach"
                    | "lock"
                    | "switch"
                    | "try"
                    | "using"
                    | "while"
                    | "await"
            ) || self.language == FileType::Java
                && word == "if"
                && !(open..at).any(|at| self.code.at(at) == "!")
            {
                return self.statement_end(self.code.behind(open));
            }
            if self.language == FileType::Cpp {
                // `if (Dog* pet = find()) { .. } else { .. }`, `[](Dog& pet) { .. }`
                if word == "if" {
                    let mut end = self.statement_last(self.code.behind(open));
                    while self.code.at(end + 1) == "else" {
                        end = self.statement_last(end + 2);
                    }
                    return self.code.start(end);
                }
                if word == "]" {
                    let close = self.code.behind(open).saturating_sub(1);
                    return self
                        .code
                        .start(self.code.behind(self.body(close)).saturating_sub(1));
                }
            }
        }
        self.code.start(current)
    }

    /// The bracket in `shape is Square { Fox: var row }`, whose names hold around it.
    fn is_pattern(&self, open: usize) -> bool {
        let tests = |word: &str| matches!(word, "is" | "case" | "and" | "or" | "not" | ":");
        // `Square { Row: var row } => row.Open()` in a `switch`
        if tests(self.code.before(open, 1))
            || self.code.is_word(open.saturating_sub(1)) && tests(self.code.before(open, 2))
        {
            return true;
        }
        let last = self.code.behind(open);
        self.code.at(last) == "=" && self.code.at(last + 1) == ">" || self.code.at(last) == "when"
    }

    /// The end of the block or statement at `at`.
    fn statement_end(&self, at: usize) -> usize {
        let last = self.statement_last(at);
        if last < self.code.count() {
            self.code.start(last)
        } else {
            self.code.text.len()
        }
    }

    /// The last token of the block or statement at `at`.
    fn statement_last(&self, at: usize) -> usize {
        let limit = at + LONGEST_SEARCH;
        let mut at = at;
        while at < self.code.count() && at < limit {
            match self.code.at(at) {
                "{" => return self.code.behind(at).saturating_sub(1),
                ";" | "}" => return at,
                _ if self.code.opens(at) => at = self.code.behind(at),
                _ => at += 1,
            }
        }
        at
    }
}

/// A missing closing bracket can leave the rest of the file here. Every
/// non-whitespace character costs at least one byte after normalization.
fn plain_source(text: &str) -> Option<String> {
    const LIMIT: usize = 160;
    if text.len() > LIMIT
        && text
            .chars()
            .filter(|c| !c.is_whitespace())
            .nth(LIMIT)
            .is_some()
    {
        return None;
    }
    let text = facts::normalize_space(text);
    (text.len() <= LIMIT && !text.contains(['"', '\'', '{'])).then_some(text)
}

/// Whether a lambda can follow the word: `return row -> ..`.
fn is_plain_word(word: &str) -> bool {
    matches!(
        word,
        "return" | "async" | "static" | "await" | "yield" | "in" | "case"
    )
}

#[cfg(all(
    test,
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-kotlin",
    feature = "lang-swift",
    feature = "lang-cpp"
))]
mod tests {
    use super::*;

    fn names(language: FileType, text: &str) -> Names<'_> {
        let bytes = text.as_bytes();
        let lexer = match language {
            FileType::Java => Lexer::new_java(bytes),
            FileType::Kotlin => Lexer::new_kt(bytes),
            FileType::Swift => Lexer::new_sw(bytes),
            FileType::Cpp => Lexer::new_c(bytes),
            #[cfg(feature = "lang-csharp")]
            FileType::CSharp => Lexer::new_cs(bytes),
            _ => Lexer::new(bytes),
        };
        Names::new(Paired::new(text, lexer), language)
    }

    /// What each new `row` is and the text that means it.
    fn found(language: FileType, text: &str) -> Vec<String> {
        let names = names(language, text);
        (0..names.code.count())
            .filter(|&at| names.code.at(at) == "row")
            .filter_map(|at| {
                let (from, to) = names.introduced(at)?;
                let what = names.written_type(at).map(str::to_owned);
                let what = what.or_else(|| names.value(at)).unwrap_or_default();
                Some(format!("{what}|{}", text.get(from..to)?.trim()))
            })
            .collect()
    }

    #[test]
    fn new_names_hold_where_the_language_lets_them() {
        use FileType::{CSharp, Java, Kotlin, Swift};
        let mut wrong: Vec<String> = Vec::new();
        for (language, text, expected) in [
            (
                Java,
                "{ var row = rows[0]; row.go(); } row.go();",
                &["typeof:rows[0]|; row.go();"][..],
            ),
            (Java, "{ return row -> row.go(); }", &["|row.go()"]),
            (
                Java,
                "{ f((row, at) -> { row.go(); }, row); }",
                &["|{ row.go();"],
            ),
            (
                Java,
                "{ if (o instanceof Fox row) { row.go(); } row.go(); }",
                &["Fox|) { row.go();"],
            ),
            (
                Java,
                "{ if (!(o instanceof Fox row)) return; row.go(); }",
                &["Fox|)) return; row.go();"],
            ),
            (
                Java,
                "{ for (var row : rows) row.go(); row.go(); }",
                &["typeof:rows.#item|: rows) row.go()"],
            ),
            (
                Java,
                "{ switch (o) { case Pair(Fox row, var at) -> row.go(); } }",
                &["Fox|row.go()"],
            ),
            (
                Java,
                "{ return row; } { throw row; } { a = row; f(row, 1); }",
                &[],
            ),
            (
                CSharp,
                "{ if (f(out var row)) { } row.Go(); }",
                &["|)) { } row.Go();"],
            ),
            (
                CSharp,
                "{ return o is Pair { Left: var row } ? row.Go() : 0; }",
                &["typeof:((Pair)null).Left|} ? row.Go() : 0;"],
            ),
            (
                CSharp,
                "{ var (row, at) = f(); row.Go(); }",
                &["typeof:f().#part0|; row.Go();"],
            ),
            (
                CSharp,
                "{ var q = from row in rows select row.Go(); }",
                &["typeof:rows.#item|in rows select row.Go();"],
            ),
            (
                CSharp,
                "{ F(ref row); G(in row, 1); var x = y is row; }",
                &[],
            ),
            (
                Kotlin,
                "{ val row = rows[0]\n row.go()\n}",
                &["typeof:rows[0]|row.go()"],
            ),
            (
                Kotlin,
                "{ rows.map { row: Fox -> row.go() } }",
                &["Fox|row.go()"],
            ),
            (
                Kotlin,
                "{ rows.map { (row, at) -> row.go() } }",
                &["|row.go()"],
            ),
            (
                Kotlin,
                "{ for (row in rows) { row.go() }\n row.go() }",
                &["|in rows) { row.go()"],
            ),
            (Kotlin, "{ val (row, at) = f()\n row.go() }", &["|row.go()"]),
            (Kotlin, "{ f(row, 1)\n return row }", &[]),
            (
                Swift,
                "{ let row = f() ?? g()\n row.go() }",
                &["typeof:f() ?? g()|row.go()"],
            ),
            (
                Swift,
                "{ if let row = f() { row.go() }\n row.go() }",
                &["typeof:f()|{ row.go()"],
            ),
            (
                Swift,
                "{ guard let row = f() else { return }\n row.go() }",
                &["typeof:f()|}\n row.go()"],
            ),
            (Swift, "{ guard let row else { return }\n row.go() }", &[]),
            (
                Swift,
                "{ switch o { case let .two(_, row): row.go()\n default: row.go() } }",
                &["typeof:o.#case:two:1|_, row): row.go()"],
            ),
            (
                Swift,
                "{ for (_, row) in rows { row.go() }\n row.go() }",
                &["typeof:rows.#item.#part1|{ row.go()"],
            ),
            (Swift, "{ rows.map { row in row.go() } }", &["|row.go()"]),
        ] {
            let found = found(language, text);
            if found != expected {
                wrong.push(format!("{text}: {found:?}, not {expected:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn variables_of_c_end_with_their_block() {
        for (text, expected) in [
            ("{ { Dog pet; pet.go(); } pet.go(); }", "; pet.go(); "),
            (
                "{ for (Dog pet : pets) pet.go(); pet.go(); }",
                " : pets) pet.go()",
            ),
            (
                "{ if (Dog* pet = f()) { a(); } else { b(); } pet.go(); }",
                " = f()) { a(); } else { b(); ",
            ),
            (
                "{ g([](Dog& pet) { pet.go(); }); pet.go(); }",
                ") { pet.go(); ",
            ),
        ] {
            let names = names(FileType::Cpp, text);
            let at = (0..names.code.count()).find(|&at| names.code.at(at) == "pet");
            let at = at.unwrap_or_default();
            assert_eq!(
                &text[names.behind(at)..names.block_end(at)],
                expected,
                "{text}"
            );
        }
    }

    /// Cut, nested and repeated text ends, and no name makes a pass over the whole file.
    #[test]
    fn repeated_text_is_read_once() {
        let proof = crate::extract::proven::Proof::for_gate_stress();
        if proof.holds() {
            return;
        }
        let started = std::time::Instant::now();
        for part in [
            "row -> ",
            "(row, ",
            "{ row, ",
            "{ row in ",
            "{ (row) -> ",
            "var row = ",
            "let row = ",
            "case let .a(row, ",
            "if (Dog row = ",
            "for (row in ",
            "{ Dog row; ",
            "f(out var row, ",
            "from row in rows let row = ",
            "guard let row = f() else { ",
            "is A { B: var row ",
            "(((",
            "val (row, ",
            "row.a = row; ",
            "case .a(let row), ",
            "var (row, b) = (",
            "for (var row : ",
            "Row... row, ",
            "(Row row, int b) row, ",
            "is A { B: { C: var row ",
            "let row = a.b select ",
            "object : Row() { ",
            "var row: Row = Dog(); row = ",
            "var row = (Row) ",
            "val row = if (a) ",
            "let (row, b) = (A(), ",
            "for (row, b) in a.",
        ] {
            let text = part.repeat(2_000);
            for language in [
                FileType::Java,
                FileType::CSharp,
                FileType::Kotlin,
                FileType::Swift,
                FileType::Cpp,
            ] {
                let names = names(language, &text);
                for at in 0..names.code.count() {
                    let _ = (names.introduced(at), names.value(at), names.block_end(at));
                }
            }
        }
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
        proof.keep();
    }
}
