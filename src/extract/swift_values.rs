//! Swift values without a written type: `let row = store.first()`, `for row in rows`, the
//! parameters of a closure over a collection, and members named without their type
//! (`self = .long(name)`, `show(.short)`), recorded with the place that tells the type.

use super::constant_reads::Scopes;
use super::engine::{Spans, type_name};
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{self, Binding, Facts, FieldName, Fields, NO_ARITY, Ref, RefKind};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;

/// Methods of a collection that give their closure one element.
const EACH: &[&str] = &[
    "map",
    "forEach",
    "filter",
    "compactMap",
    "flatMap",
    "contains",
    "first",
    "last",
    "allSatisfy",
    "firstIndex",
    "lastIndex",
    "prefix",
    "drop",
    "removeAll",
    "min",
    "max",
    "sorted",
    "sort",
];

struct Words<'t>(TokenText<'t>);

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.0
    }
}

/// An open bracket: the call it belongs to, or the value of a `switch`.
struct Open {
    callee: Option<String>,
    argument: usize,
    subject: Option<String>,
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let tokens: Vec<Token> = Lexer::new_sw(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let words = Words(TokenText {
        text: source,
        tokens,
    });
    // "`operator`" is declared and `.operator` used.
    for symbol in &mut facts.symbols {
        if symbol.name.starts_with('`') {
            symbol.name = symbol.name.trim_matches('`').into();
        }
    }
    for reference in &mut facts.refs {
        if reference.name.starts_with('`') {
            reference.name = reference.name.trim_matches('`').into();
        }
    }
    let scopes = Scopes::new(spans);
    let elements = words.elements();
    let mut bindings: Vec<Binding> = Vec::new();
    let mut members: Vec<Ref> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut subject = None;
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "(" | "[" => open.push(Open {
                callee: (words.at(at) == "(").then(|| words.callee(at)).flatten(),
                argument: 0,
                subject: None,
            }),
            // `if a.load() {` opens a body, `rows.map() {` a closure.
            "{" => {
                if let Some((from, element)) = words.closure_element(at, &elements) {
                    let body = words.closure(at);
                    match from {
                        Some(name) => {
                            bindings.push(words.binding(&scopes, name, element, false, Some(body)));
                        }
                        None => bindings.push(Binding {
                            name: "$0".into(),
                            ..words.binding(&scopes, at, element, false, Some(body))
                        }),
                    }
                } else if !words.opens_body(at) {
                    bindings.extend(words.closure_parameters(at, &scopes, &open));
                }
                open.push(Open {
                    callee: None,
                    argument: 0,
                    subject: subject.take(),
                });
            }
            ")" | "]" | "}" => {
                open.pop();
            }
            "," => {
                if let Some(call) = open.last_mut() {
                    call.argument += 1;
                }
            }
            "switch" => {
                subject = words.path(at + 1).map(|(path, _)| path);
            }
            "let" | "var" if words.is_word(at + 1) && words.assigns(at + 2) => {
                if let Some((type_name, declared)) = words.value(at + 3, &elements) {
                    bindings.push(words.binding(&scopes, at + 1, type_name, declared, None));
                }
            }
            "for" => {
                let name = at
                    + 1
                    + usize::from(words.at(at + 1) == "try")
                    + usize::from(words.at(at + 1) == "await");
                if words.is_word(name)
                    && words.at(name + 1) == "in"
                    && let Some((path, end)) = words.path(name + 2)
                    && words.at(end) == "{"
                    && let Some(element) = element_of(&path, &elements)
                {
                    bindings.push(words.binding(&scopes, name, element, false, None));
                }
            }
            // `_ body: (Int, Token) -> Void`
            ":" if at > 0 && words.is_word(at - 1) => {
                if let Some(types) = words.closure_types(at + 1) {
                    let types = format!("{}{types}", facts::CLOSURE_TYPES);
                    bindings.push(words.binding(&scopes, at - 1, types, true, None));
                }
            }
            // `split: inout Split`, which no query captures.
            "inout" if at > 1 && words.at(at - 1) == ":" && words.is_word(at - 2) => {
                if let Some(written) = words.written_type(at + 1) {
                    bindings.push(words.binding(&scopes, at - 2, type_name(written), true, None));
                }
            }
            "." if words.is_word(at + 1) && words.joined(at) && words.stands_alone(at) => {
                members.push(words.member(at, &scopes, &open));
            }
            _ => {}
        }
    }
    words.properties(&scopes, facts);
    for binding in bindings {
        let known = facts.bindings.iter().any(|known| {
            known.name == binding.name
                && known.line == binding.line
                && known.scope == binding.scope
                && known.visibility == binding.visibility
        });
        if !known {
            facts.bindings.push(binding);
        }
    }
    let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
    let mut seen: FastSet<(Option<u32>, Name, Option<Name>)> = FastSet::default();
    members.retain(|member| {
        !known.contains(&member.byte)
            && (member.kind == RefKind::Call
                || seen.insert((member.scope, member.name, member.qualifier)))
    });
    facts.refs.extend(members);
}

impl<'t> Words<'t> {
    /// Stored and computed properties with their type: `var split: Split`, `let tree = Tree()`.
    fn properties(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "var" | "let") || !self.is_word(at + 1) {
                continue;
            }
            let start = self.tokens[at].start as usize;
            let Some(owner) = scopes
                .at(start)
                .filter(|&owner| facts.symbols[owner as usize].kind().is_type())
            else {
                continue;
            };
            let name = self.at(at + 1);
            let written = if self.at(at + 2) == ":" {
                self.written_type(at + 3)
            } else if self.assigns(at + 2)
                && self.is_word(at + 3)
                && self
                    .at(at + 3)
                    .starts_with(|ch: char| ch.is_ascii_uppercase())
            {
                let mut end = at + 4;
                while self.at(end) == "." && self.is_word(end + 1) {
                    end += 2;
                }
                // `Row(1)` or `Row<Cell>()`, no `Row.shared`.
                let made = self.at(end) == "("
                    || self.at(end) == "<"
                        && self
                            .behind_types(end)
                            .is_some_and(|end| self.at(end) == "(");
                made.then(|| self.spelled(at + 3, end)).flatten()
            } else {
                None
            };
            let Some(written) = written.map(type_name).filter(|name| !name.is_empty()) else {
                continue;
            };
            let group = match facts.fields.iter_mut().find(|group| group.owner == owner) {
                Some(group) => group,
                None => {
                    facts.fields.push(Fields {
                        owner,
                        names: Vec::new(),
                        types: Vec::new(),
                    });
                    let last = facts.fields.len() - 1;
                    &mut facts.fields[last]
                }
            };
            if !group.names.iter().any(|known| known.text() == Some(name)) {
                group.names.push(FieldName::Text(name.to_owned()));
                group.types.push(written);
            }
        }
    }

    /// The type that starts at `start`; nothing for a list, tuple or function.
    fn written_type(&self, start: usize) -> Option<&'t str> {
        let start = start + usize::from(matches!(self.at(start), "any" | "some"));
        let mut end = start;
        while self.is_word(end) {
            end += 1;
            if self.at(end) == "<" {
                end = self.behind_types(end)?;
            }
            if self.at(end) != "." {
                break;
            }
            end += 1;
        }
        self.spelled(start, end)
    }

    fn spelled(&self, start: usize, end: usize) -> Option<&'t str> {
        let (first, last) = (
            self.tokens.get(start)?,
            self.tokens.get(end.checked_sub(1)?)?,
        );
        (end > start).then(|| &self.text[first.start as usize..last.end as usize])
    }

    /// `=` of a value, no `==`.
    fn assigns(&self, index: usize) -> bool {
        self.at(index) == "=" && !(self.joined(index) && self.at(index + 1) == "=")
    }

    /// Whether the next token stands on a later line.
    fn ends_line(&self, index: usize) -> bool {
        match (self.tokens.get(index), self.tokens.get(index + 1)) {
            (Some(one), Some(next)) => next.line > one.line,
            _ => true,
        }
    }

    /// Whether no value stands in front of the `.`: `return .short`, `(.long`, `= .none`.
    fn stands_alone(&self, dot: usize) -> bool {
        let Some(before) = dot.checked_sub(1) else {
            return false;
        };
        match self.at(before) {
            "(" | "[" | "{" | "," | ":" | "=" | "&" | "|" | ";" => true,
            // `a ?? .none`, `a ? .b : .c`; `a?.b` has no space.
            "?" => !self.joined(before),
            ">" => false,
            "return" | "case" | "in" | "else" | "try" | "await" | "throw" | "yield" => true,
            // The first member of a chain that begins a line goes on from the line above.
            _ => false,
        }
    }

    /// The member at the lone `.` and what tells its type.
    fn member(&self, dot: usize, scopes: &Scopes<'_>, open: &[Open]) -> Ref {
        let token = self.tokens[dot + 1];
        let call = self.at(dot + 2) == "(" && self.joined(dot + 1);
        let pattern = self.at(dot - 1) == "case"
            || self.at(dot - 1) == "," && open.last().is_some_and(|open| open.subject.is_some());
        let place = self.place(dot, open);
        Ref {
            kind: if call && !pattern {
                RefKind::Call
            } else {
                RefKind::Value
            },
            name: self.at(dot + 1).into(),
            qualifier: Some(format!("{}{place}", facts::IMPLICIT_MEMBER).into()),
            scope: scopes.at(token.start as usize),
            line: token.line,
            byte: token.start,
            arity: if call && !pattern {
                self.arity(dot + 2)
            } else {
                NO_ARITY
            },
        }
    }

    /// `type:Row`, `of:self.name`, `argument:show#label` or `result`.
    fn place(&self, dot: usize, open: &[Open]) -> String {
        let before = dot - 1;
        let last = open.last();
        match self.at(before) {
            "case" => {
                return last
                    .and_then(|open| open.subject.as_ref())
                    .map_or_else(String::new, |subject| format!("of:{subject}"));
            }
            "return" | "{" | "in" => return "result".to_owned(),
            "=" => {
                // `a == .b`, `a != .b`
                let compared = before > 0
                    && matches!(self.at(before - 1), "=" | "!")
                    && self.joined(before - 1);
                return before
                    .checked_sub(if compared { 2 } else { 1 })
                    .map_or_else(String::new, |left| self.left(left, compared));
            }
            _ => {}
        }
        if let Some(Open {
            callee: Some(callee),
            argument,
            ..
        }) = last
        {
            let label = if self.at(before) == ":" && before > 0 && self.is_word(before - 1) {
                self.at(before - 1).to_owned()
            } else {
                argument.to_string()
            };
            return format!("argument:{callee}#{label}");
        }
        if self.at(before) == ","
            && let Some(subject) = last.and_then(|open| open.subject.as_ref())
        {
            return format!("of:{subject}");
        }
        String::new()
    }

    /// What stands left of an `=`: a declared type, or a value.
    fn left(&self, end: usize, compared: bool) -> String {
        let mut start = end;
        while start > 0
            && !self.ends_line(start - 1)
            && !matches!(
                self.at(start - 1),
                "(" | "{" | "[" | "," | ";" | "=" | "&" | "|" | "!" | "?" | ":"
            )
            && !matches!(
                self.at(start - 1),
                "let" | "var" | "if" | "guard" | "return" | "where" | "while" | "else" | "in"
            )
        {
            start -= 1;
        }
        let (Some(first), Some(last)) = (self.tokens.get(start), self.tokens.get(end)) else {
            return String::new();
        };
        let written = &self.text[first.start as usize..last.end as usize];
        if start > 0 && self.at(start - 1) == ":" && !compared {
            return format!("type:{}", type_name(written));
        }
        let path = written
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'));
        if path && !written.starts_with('.') {
            format!("of:{written}")
        } else {
            String::new()
        }
    }

    fn arity(&self, open: usize) -> u8 {
        let Some(end) = self.behind(open) else {
            return NO_ARITY;
        };
        if end == open + 2 {
            return 0;
        }
        let mut depth = 0_i32;
        let mut count = 1_u8;
        for index in open + 1..end - 1 {
            match self.at(index) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                "," if depth == 0 => count = count.saturating_add(1),
                _ => {}
            }
        }
        count
    }

    /// The path of names and calls at `start` without arguments, and the index behind it.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        let mut index = start;
        while matches!(self.at(index), "try" | "await")
            || matches!(self.at(index), "?" | "!") && self.at(index.wrapping_sub(1)) == "try"
        {
            index += 1;
        }
        let mut path = String::new();
        loop {
            if !self.is_word(index) {
                return None;
            }
            path.push_str(self.at(index));
            index += 1;
            if self.at(index) == "<"
                && let Some(end) = self.behind_types(index)
                && self.at(end) == "("
            {
                index = end;
            }
            let mut call = false;
            if self.at(index) == "(" && self.joined(index - 1) {
                index = self.behind(index)?;
                call = true;
            }
            // `rows.first { $0.ok }`, no body of an `if` or `for`.
            if self.at(index) == "{"
                && EACH.contains(&self.at(index - 1))
                && !self.ends_line(index - 1)
            {
                index = self.behind(index)?;
                call = true;
            }
            if call {
                path.push_str("()");
            }
            while matches!(self.at(index), "?" | "!") && self.joined(index - 1) {
                index += 1;
            }
            if self.at(index) != "." || !self.is_word(index + 1) {
                return Some((path, index));
            }
            path.push('.');
            index += 1;
        }
    }

    /// The type of a value or the call that gives it, and whether the text states the type.
    fn value(
        &self,
        start: usize,
        elements: &FastMap<&str, Option<String>>,
    ) -> Option<(String, bool)> {
        let (path, end) = self.path(start)?;
        if self.at(end) == "as" {
            let from = end + 1 + usize::from(matches!(self.at(end + 1), "?" | "!"));
            let mut to = from;
            while self.is_word(to) || matches!(self.at(to), "." | "<" | ">") {
                to += 1;
                if self.ends_line(to - 1) || self.at(to) == "else" {
                    break;
                }
            }
            let (first, last) = (self.tokens.get(from)?, self.tokens.get(to.checked_sub(1)?)?);
            return (to > from).then(|| {
                let written = &self.text[first.start as usize..last.end as usize];
                (type_name(written), true)
            });
        }
        let done = matches!(self.at(end), "" | "," | ";" | ")" | "}" | "else")
            || self.at(end) == "{"
            || self.ends_line(end - 1);
        if !done || !path.contains('.') {
            return None;
        }
        let (collection, last) = path.rsplit_once('.')?;
        if matches!(
            last,
            "first"
                | "last"
                | "first()"
                | "last()"
                | "randomElement()"
                | "removeFirst()"
                | "removeLast()"
                | "popLast()"
                | "min()"
                | "max()"
        ) && let Some(element) = element_of(collection, elements)
        {
            return Some((element, false));
        }
        if last.ends_with("()") {
            return Some((path, false));
        }
        Some((format!("{}{path}", facts::TYPEOF_PREFIX), false))
    }

    /// The element type of every name the file declares with one: `rows: [Row]`, `Set<Row>`,
    /// `func load() -> [Row]`.
    fn elements(&self) -> FastMap<&'t str, Option<String>> {
        let mut elements: FastMap<&str, Option<String>> = FastMap::default();
        for index in 1..self.tokens.len() {
            let (name, from) = if self.at(index) == ":" && self.is_word(index - 1) {
                (self.at(index - 1), index + 1)
            } else if self.at(index) == "-" && self.at(index + 1) == ">" {
                let mut before = index - 1;
                while matches!(self.at(before), "throws" | "async" | "rethrows") && before > 0 {
                    before -= 1;
                }
                let Some(name) = (self.at(before) == ")")
                    .then(|| self.before(before))
                    .flatten()
                    .and_then(|open| open.checked_sub(1))
                    .filter(|&name| self.is_word(name))
                else {
                    continue;
                };
                (self.at(name), index + 2)
            } else {
                continue;
            };
            let element = match self.at(from) {
                "[" => self.behind(from).and_then(|end| {
                    let inner = from + 1..end - 1;
                    let list = !inner.clone().any(|inner| self.at(inner) == ":");
                    let (first, last) = (self.tokens.get(from)?, self.tokens.get(end - 1)?);
                    (list && !inner.is_empty())
                        .then(|| self.text[first.end as usize..last.start as usize].trim())
                }),
                "Array" | "Set" | "ArraySlice" if self.at(from + 1) == "<" => self
                    .behind_types(from + 1)
                    .and_then(|end| self.single(from + 1, end)),
                _ => continue,
            };
            let element = element.map(type_name);
            elements
                .entry(name)
                .and_modify(|known| {
                    if *known != element {
                        *known = None;
                    }
                })
                .or_insert(element);
        }
        elements
    }

    /// `rows.map { row in` and `rows.filter({ $0.ok })`: the parameter (nothing for `$0`) and
    /// the element type.
    fn closure_element(
        &self,
        brace: usize,
        elements: &FastMap<&str, Option<String>>,
    ) -> Option<(Option<usize>, String)> {
        let mut method = brace.checked_sub(1)?;
        if self.at(method) == "(" {
            method = method.checked_sub(1)?;
        } else if self.at(method) == ":" {
            // `first(where: { ... })`
            method = method.checked_sub(3)?;
        } else if self.at(method) == ")" {
            method = self.before(method)?.checked_sub(1)?;
        }
        if !EACH.contains(&self.at(method)) || self.at(method.checked_sub(1)?) != "." {
            return None;
        }
        let mut before = method.checked_sub(2)?;
        while matches!(self.at(before), "?" | "!") && before > 0 {
            before -= 1;
        }
        if self.at(before) == ")" {
            before = self.before(before)?.checked_sub(1)?;
        }
        let element = elements.get(self.at(before)).cloned().flatten()?;
        let named = self.is_word(brace + 1) && self.at(brace + 2) == "in";
        let first = matches!(self.at(brace + 1), "(")
            && self.is_word(brace + 2)
            && self.at(brace + 3) == ")"
            && self.at(brace + 4) == "in";
        Some((
            if named {
                Some(brace + 1)
            } else if first {
                Some(brace + 2)
            } else {
                None
            },
            element,
        ))
    }

    /// `Int,Token` of the function type `(Int, Token) -> Void` at `start`, `?` where a type has no
    /// single name.
    fn closure_types(&self, start: usize) -> Option<String> {
        let mut open = start;
        while self.at(open) == "@" {
            open += 2;
        }
        // `((Row) -> Void)?`
        if self.at(open) == "(" && self.at(open + 1) == "(" {
            open += 1;
        }
        if self.at(open) != "(" {
            return None;
        }
        let close = self.behind(open)?;
        let mut arrow = close;
        while matches!(self.at(arrow), "async" | "throws" | "rethrows") {
            arrow += 1;
        }
        if self.at(arrow) != "-" || self.at(arrow + 1) != ">" {
            return None;
        }
        let mut types = Vec::new();
        let mut from = open + 1;
        let mut depth = 0_i32;
        for index in open + 1..close {
            match self.at(index) {
                "(" | "[" | "<" => depth += 1,
                ")" | "]" | ">" if depth > 0 => depth -= 1,
                "," | ")" if depth == 0 => {
                    // `_ row: inout Row`
                    let mut first = (from..index)
                        .find(|&at| self.at(at) == ":")
                        .map_or(from, |colon| colon + 1);
                    while matches!(self.at(first), "inout" | "any" | "some") {
                        first += 1;
                    }
                    types.push(
                        self.written_type(first)
                            .map_or_else(|| "?".to_owned(), type_name),
                    );
                    from = index + 1;
                }
                _ => {}
            }
        }
        (types.iter().any(|name| name != "?")).then(|| types.join(","))
    }

    /// Whether the `{` at `brace` begins the body of a statement or declaration: a word of one
    /// stands in front of it on its line.
    fn opens_body(&self, brace: usize) -> bool {
        let line = self.tokens[brace].line;
        let (mut depth, mut assigned) = (0_i32, false);
        let mut index = brace;
        while index > 0 {
            index -= 1;
            match self.at(index) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                "if" | "guard" | "while" | "for" | "switch" | "func" | "init" | "catch" | "var"
                | "subscript" | "struct" | "class" | "enum" | "extension" | "protocol"
                | "actor"
                    if depth == 0 =>
                {
                    // `let rows = load().map {` has no such word; `x.init {` is a call.
                    let value = assigned && self.at(index) == "var";
                    return !value && self.at(index.wrapping_sub(1)) != ".";
                }
                "=" if depth == 0 => assigned = true,
                "return" | ";" if depth == 0 => return false,
                _ => {}
            }
            if depth == 0 && self.tokens[index].line < line {
                return false;
            }
        }
        false
    }

    /// `FormatRule(help: x) { formatter in` and `rows.each(body: { row, _ in`: parameters whose
    /// type the callee states.
    fn closure_parameters(&self, brace: usize, scopes: &Scopes<'_>, open: &[Open]) -> Vec<Binding> {
        let mut names = Vec::new();
        let grouped = self.at(brace + 1) == "(";
        let mut at = brace + 1 + usize::from(grouped);
        while self.is_word(at) && names.len() < 6 {
            names.push(at);
            at += 1;
            if self.at(at) != "," {
                break;
            }
            at += 1;
        }
        at += usize::from(grouped && self.at(at) == ")");
        // `{ [weak self] row in` stays unread; `$0` needs no names.
        let implicit = self.at(at) != "in";
        let Some(before) = brace.checked_sub(1) else {
            return Vec::new();
        };
        let (callee, label) = match self.at(before) {
            ")" => {
                let Some(open) = self.before(before) else {
                    return Vec::new();
                };
                (self.callee(open), "last".to_owned())
            }
            "(" | "," => {
                let call = open.last();
                (
                    call.and_then(|call| call.callee.clone()),
                    call.map_or_else(String::new, |call| call.argument.to_string()),
                )
            }
            ":" if before > 0 && self.is_word(before - 1) => {
                let call = open.last();
                (
                    call.and_then(|call| call.callee.clone()),
                    self.at(before - 1).to_owned(),
                )
            }
            _ if self.is_word(before)
                && before > 0
                && self.at(before - 1) == "."
                && !self.ends_line(before) =>
            {
                (self.callee(brace), "last".to_owned())
            }
            _ => return Vec::new(),
        };
        let Some(callee) = callee else {
            return Vec::new();
        };
        let body = self.closure(brace);
        let chain = |position: usize| {
            format!(
                "{}{},{}{label}x{position}",
                facts::CHAIN_QUALIFIER_PREFIX,
                callee.replace('.', ","),
                facts::STEP_CLOSURE_PARAMETER
            )
        };
        if implicit {
            return vec![Binding {
                name: "$0".into(),
                ..self.binding(scopes, brace, chain(0), false, Some(body))
            }];
        }
        names
            .into_iter()
            .enumerate()
            .filter(|&(_, name)| self.at(name) != "_")
            .map(|(position, name)| {
                self.binding(scopes, name, chain(position), false, Some(body.clone()))
            })
            .collect()
    }

    /// The bytes of the closure that starts at `brace`.
    fn closure(&self, brace: usize) -> std::ops::Range<u32> {
        let end = self
            .behind(brace)
            .and_then(|end| self.tokens.get(end - 1))
            .map_or(self.text.len(), |token| token.end as usize);
        self.tokens[brace].start..u32::try_from(end).unwrap_or(u32::MAX)
    }

    /// `row.show` in front of the `(` at `open`; `.init` and the like have no callee.
    fn callee(&self, open: usize) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut end = open;
        loop {
            let mut name = end.checked_sub(1)?;
            let mut call = false;
            while end != open && matches!(self.at(name), "?" | "!") {
                name = name.checked_sub(1)?;
            }
            if end != open && self.at(name) == ")" {
                name = self.before(name)?.checked_sub(1)?;
                call = true;
            }
            if self.at(name) == ">" {
                name = (name.saturating_sub(64)..name)
                    .rev()
                    .find(|&start| {
                        self.at(start) == "<" && self.behind_types(start) == Some(name + 1)
                    })?
                    .checked_sub(1)?;
            }
            if !self.is_word(name)
                || matches!(
                    self.at(name),
                    "if" | "while" | "for" | "switch" | "return" | "guard" | "case" | "in" | "func"
                )
            {
                return None;
            }
            parts.push(format!("{}{}", self.at(name), if call { "()" } else { "" }));
            match name.checked_sub(1) {
                Some(before) if self.at(before) == "func" => return None,
                Some(before) if self.at(before) == "." => end = before,
                _ => break,
            }
        }
        parts.reverse();
        Some(parts.join("."))
    }
}

/// The element of the collection that a path ends with.
fn element_of(path: &str, elements: &FastMap<&str, Option<String>>) -> Option<String> {
    let name = path.rsplit('.').next()?.trim_end_matches("()");
    elements.get(name).cloned().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> (Vec<String>, Vec<String>) {
        let mut facts = Facts::default();
        add(code, &Vec::new(), &mut facts);
        let types = facts
            .bindings
            .iter()
            .map(|binding| format!("{} {}", binding.name, binding.type_name))
            .collect();
        let members = facts
            .refs
            .iter()
            .map(|member| {
                let place = member.qualifier.as_deref().unwrap_or_default();
                let place = place.trim_start_matches(facts::IMPLICIT_MEMBER);
                format!("{:?} {} {place}", member.kind, member.name)
            })
            .collect();
        (types, members)
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        for (code, expected) in [
            ("let a = store.first(1)", &["a store.first()"][..]),
            (
                "if let a = try? store.rows.load() { }",
                &["a store.rows.load()"],
            ),
            ("let a = store.name", &["a typeof:store.name"]),
            (
                "rows.run(1) { a, _ in }",
                &["a silphscope:chain:rows,run,#arglastx0"],
            ),
            (
                "Rule(help: { $0.a })",
                &["$0 silphscope:chain:Rule,#arghelpx0"],
            ),
            (
                "func f(_ a: @escaping (Int, inout Row) throws -> Void) {}",
                &["a silphscope:closure:Int,Row"],
            ),
            ("guard let a = b.c as? Row else { }", &["a Row"]),
            ("let a = b.c + 1", &[]),
            ("let a = load()", &[]),
            ("var rows: [Row]\nfor a in rows { }", &["a Row"]),
            ("func rows() -> [Row]\nlet a = x.rows().first", &["a Row"]),
            ("var rows: [Row]\nrows.map { a in a.b }", &["a Row"]),
            (
                "var rows: Set<Row>\nx.rows.first(where: { $0.b })",
                &["$0 Row"],
            ),
            ("var rows: [String: Row]\nfor a in rows { }", &[]),
            ("var rows: [Row]\nvar rows: [Cell]\nfor a in rows { }", &[]),
        ] {
            assert_eq!(read(code).0, expected, "{code}");
        }
    }

    #[test]
    fn members_without_a_type_name_their_place() {
        for (code, expected) in [
            ("self = .long(a, b)", &["Call long of:self"][..]),
            ("let a: Name = .short", &["Value short type:Name"]),
            ("if a.b == .none { }", &["Value none of:a.b"]),
            ("return .init(a: 1)", &["Call init result"]),
            (
                "show(.long(1), at: .top)",
                &["Call long argument:show#0", "Value top argument:show#at"],
            ),
            (
                "switch a.b { case .long(let c): x; case .d, .e: y }",
                &["Value long of:a.b", "Value d of:a.b", "Value e of:a.b"],
            ),
            ("a?.b; a.b; 1.5; x\n  .c()", &[]),
        ] {
            assert_eq!(read(code).1, expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let code = "func f(a: Name = .b) -> [Row] { switch try? a?.b(<c>) { case .d(let e), .f: rows.map({ (x) in .init(y: .z) }) } guard let g = h.i as? J<K> else { } }";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
