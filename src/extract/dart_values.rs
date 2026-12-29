//! Dart values without a written type: `final row = await store.load()`, `for (final row in
//! rows)`, closures over a collection; the declared types of fields; and calls in a cascade
//! (`row..open()..sell(1)`), which the grammar query does not reach.

use super::constant_reads::Scopes;
use super::engine::{Spans, type_name};
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, Ref, RefKind, SourceIdentity,
    SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;

/// Methods of a collection that give their closure one element.
const EACH: &[&str] = &[
    "map",
    "forEach",
    "where",
    "any",
    "every",
    "expand",
    "firstWhere",
    "lastWhere",
    "singleWhere",
    "skipWhile",
    "takeWhile",
    "removeWhere",
    "retainWhere",
    "listen",
];

const MODIFIERS: &[&str] = &[
    "final",
    "late",
    "static",
    "const",
    "covariant",
    "external",
    "var",
];

struct Words<'t>(TokenText<'t>);

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.0
    }
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let tokens: Vec<Token> = Lexer::new_dart(source.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let words = Words(TokenText {
        text: source,
        tokens,
    });
    words.combinators(facts);
    words.named_constructors(facts);
    words.aliased_types(facts);
    words.local_functions(spans, facts);
    let scopes = Scopes::new(spans);
    let elements = words.elements();
    let mut bindings: Vec<Binding> = Vec::new();
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "final" | "var" if words.is_word(at + 1) && words.at(at + 2) == "=" => {
                if let Some((written, declared)) = words.value(at + 3, &elements) {
                    bindings.push(words.binding(&scopes, at + 1, written, declared, None));
                }
            }
            "final" | "var" if words.is_word(at + 1) && words.at(at + 2) == "in" => {
                if let Some((path, end)) = words.path(at + 3)
                    && words.at(end) == ")"
                    && let Some(element) = element_of(&path, &elements)
                {
                    bindings.push(words.binding(&scopes, at + 1, element, false, None));
                }
            }
            "(" if at > 1 && EACH.contains(&words.at(at - 1)) && words.at(at - 2) == "." => {
                bindings.extend(words.closure(at, &scopes, &elements));
            }
            _ => {}
        }
    }
    words.fields(&scopes, facts);
    words.indexed(&scopes, facts);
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
    let cascades = words.cascades(&scopes);
    facts.refs.extend(
        cascades
            .into_iter()
            .filter(|call| !known.contains(&call.byte)),
    );
}

impl<'t> Words<'t> {
    /// `void load() {}` in a block: each of two blocks can have a function of that name.
    fn local_functions(&self, spans: &Spans, facts: &mut Facts) {
        let mut locals = facts
            .symbols
            .iter()
            .zip(spans)
            .zip(0_u32..)
            .filter(|((symbol, _), _)| symbol.kind() == SymKind::Fn && symbol.parent.is_some())
            .map(|((_, &(start, _)), index)| (start, index))
            .peekable();
        if locals.peek().is_none() {
            return;
        }
        // Per open brace its place and the functions that stand directly behind it.
        let mut blocks: Vec<(u32, Vec<u32>)> = Vec::new();
        let mut found: Vec<SourceIdentity> = Vec::new();
        for (at, token) in self.tokens.iter().enumerate() {
            while let Some((_, index)) = locals.next_if(|local| local.0 <= token.start as usize) {
                if let Some((_, declared)) = blocks.last_mut() {
                    declared.push(index);
                }
            }
            match self.at(at) {
                "{" => blocks.push((token.start, Vec::new())),
                "}" => {
                    let Some((start, declared)) = blocks.pop() else {
                        continue;
                    };
                    let identity = format!("{}{start}:{}", facts::BLOCK_LOCAL, token.end);
                    found.extend(declared.into_iter().map(|index| SourceIdentity {
                        kind: SourceIdentityKind::Symbol,
                        index,
                        identity: identity.clone(),
                    }));
                }
                _ => {}
            }
        }
        found.extend(facts.source_identities.take().map_or(Vec::new(), Vec::from));
        found.sort_by_key(|identity| (identity.kind, identity.index));
        facts.source_identities = (!found.is_empty()).then(|| found.into_boxed_slice());
    }

    /// `http.Response`: the alias of an import stays with the type.
    fn aliased_types(&self, facts: &mut Facts) {
        let aliases: FastSet<Name> = facts
            .imports
            .iter()
            .filter_map(|import| import.alias)
            .collect();
        for reference in &mut facts.refs {
            if reference.qualifier.is_some()
                || !matches!(
                    reference.kind,
                    RefKind::Type | RefKind::Inherit | RefKind::Implement | RefKind::Call
                )
            {
                continue;
            }
            let index = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            if index > 1
                && self
                    .tokens
                    .get(index)
                    .is_some_and(|token| token.start == reference.byte)
                && self.at(index - 1) == "."
                && aliases.contains(&Name::from(self.at(index - 2)))
            {
                reference.qualifier = Some(self.at(index - 2).into());
            }
        }
    }

    /// `import 'x.dart' show a, b hide c;` keeps `a`, `b` and `-c` with the import.
    fn combinators(&self, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if self.at(at) != "import" || self.tokens[at + 1..].is_empty() {
                continue;
            }
            let line = self.tokens[at].line;
            let Some(import) = facts
                .imports
                .iter_mut()
                .find(|import| import.line == line && import.names.is_empty())
            else {
                continue;
            };
            let mut mark = None;
            for index in at + 1..self.tokens.len() {
                match self.at(index) {
                    ";" => break,
                    "show" => mark = Some(""),
                    "hide" => mark = Some("-"),
                    word if self.is_word(index) => {
                        if let Some(mark) = mark {
                            import.names.push(format!("{mark}{word}").into());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// The path of names and calls at `start` without arguments, and the index behind it.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        let mut index = start;
        while matches!(self.at(index), "await" | "const" | "new") {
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
            if self.at(index) == "(" {
                index = self.behind(index)?;
                path.push_str("()");
            }
            while self.at(index) == "!" && self.at(index + 1) != "="
                || self.at(index) == "?" && self.at(index + 1) == "."
            {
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
        // `(await store.load()).first`
        let (path, end) = self.path(start)?;
        if self.at(end) == "as" {
            let (written, _) = self.written_type(end + 1)?;
            return Some((type_name(written), true));
        }
        // `Row()..open()` is the row.
        let cascade = self.at(end) == "." && self.at(end + 1) == ".";
        if !matches!(self.at(end), ";" | "," | ")") && !cascade || !path.contains(['.', '(']) {
            return None;
        }
        let made = path.strip_suffix("()").filter(|name| {
            !name.contains(['.', '('])
                && name
                    .trim_start_matches('_')
                    .starts_with(|ch: char| ch.is_ascii_uppercase())
        });
        if let Some(name) = made {
            return Some((name.to_owned(), false));
        }
        if let Some((collection, last)) = path.rsplit_once('.')
            && matches!(
                last,
                "first"
                    | "last"
                    | "single"
                    | "firstOrNull"
                    | "lastOrNull"
                    | "singleOrNull"
                    | "firstWhere()"
                    | "lastWhere()"
                    | "singleWhere()"
                    | "elementAt()"
                    | "removeLast()"
                    | "removeAt()"
                    | "removeFirst()"
            )
            && let Some(element) = element_of(collection, elements)
        {
            return Some((element, false));
        }
        if path.ends_with("()") {
            return Some((path, false));
        }
        Some((format!("{}{path}", facts::TYPEOF_PREFIX), false))
    }

    /// `rows[0].sell()`, `stores[id]!.sell()`: the receiver states the type of an element, written
    /// as the cast `(rows[] as Row)`. A name counts in the class that declares it, a path
    /// (`shop.rows[0]`) by its last name when the whole file agrees on it.
    fn indexed(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        const ANYWHERE: Option<u32> = Some(u32::MAX);
        if !facts.refs.iter().any(|call| indexed_path(call).is_some()) {
            return;
        }
        let symbols = &facts.symbols;
        let class_of = |mut scope: Option<u32>| {
            while let Some(symbol) = scope.and_then(|index| symbols.get(index as usize)) {
                if symbol.kind().is_type() {
                    break;
                }
                scope = symbol.parent;
            }
            scope
        };
        let mut held: FastMap<(Option<u32>, &str), Option<String>> = FastMap::default();
        for at in 1..self.tokens.len() {
            let (name, element) = match self.at(at) {
                "<" if matches!(self.at(at - 1), "List" | "Map") => {
                    let Some(end) = self.behind_types(at) else {
                        continue;
                    };
                    let name = end + usize::from(self.at(end) == "?");
                    let name = name + usize::from(self.at(name) == "get");
                    (name, self.last_type(at, end).map(type_name))
                }
                // A variable of unknown type hides one of that name.
                "final" | "var" if self.at(at + 2) == "=" => (at + 1, None),
                _ => continue,
            };
            if !self.is_word(name) {
                continue;
            }
            let class = class_of(scopes.at(self.tokens[name].start as usize));
            for place in [class, ANYWHERE] {
                held.entry((place, self.at(name)))
                    .and_modify(|known| {
                        if *known != element {
                            *known = None;
                        }
                    })
                    .or_insert_with(|| element.clone());
            }
        }
        for call in &mut facts.refs {
            let Some(path) = indexed_path(call) else {
                continue;
            };
            let path = path.strip_prefix("this.").unwrap_or(path);
            let element = match path.rsplit_once('.') {
                Some((_, last)) => held.get(&(ANYWHERE, last)),
                None => held
                    .get(&(class_of(call.scope), path))
                    .or_else(|| held.get(&(None, path))),
            };
            let stated = element
                .and_then(Option::as_ref)
                .map(|element| format!("({path}[] as {element})"));
            if let Some(stated) = stated {
                call.qualifier = Some(stated.into());
            }
        }
    }

    /// The last type argument of the group `open..end`: the value of a map, the element of a list.
    fn last_type(&self, open: usize, end: usize) -> Option<&'t str> {
        let mut depth = 0_i32;
        let mut from = open + 1;
        for index in open + 1..end - 1 {
            match self.at(index) {
                "<" | "(" | "[" => depth += 1,
                ">" | ")" | "]" => depth -= 1,
                "," if depth == 0 => from = index + 1,
                _ => {}
            }
        }
        let (first, last) = (self.tokens.get(from)?, self.tokens.get(end - 2)?);
        self.text.get(first.start as usize..last.end as usize)
    }

    /// The type at `start` and the index behind it.
    fn written_type(&self, start: usize) -> Option<(&'t str, usize)> {
        let mut end = start;
        loop {
            if !self.is_word(end) {
                return None;
            }
            end += 1;
            if self.at(end) == "<" {
                end = self.behind_types(end)?;
            }
            if self.at(end) != "." {
                break;
            }
            end += 1;
        }
        let (first, last) = (self.tokens.get(start)?, self.tokens.get(end - 1)?);
        let written = &self.text[first.start as usize..last.end as usize];
        Some((written, end + usize::from(self.at(end) == "?")))
    }

    /// The element type of every name declared with one: `List<Row> rows`, `Set<Row> load()`.
    fn elements(&self) -> FastMap<&'t str, Option<String>> {
        let mut elements: FastMap<&str, Option<String>> = FastMap::default();
        for index in 1..self.tokens.len() {
            if self.at(index) != "<"
                || !matches!(
                    self.at(index - 1),
                    "List" | "Set" | "Iterable" | "Stream" | "Queue"
                )
            {
                continue;
            }
            let Some(mut end) = self.behind_types(index) else {
                continue;
            };
            let element = self.single(index, end).map(type_name);
            // `Future<List<Row>> load()`
            while matches!(self.at(end), ">" | "?") {
                end += 1;
            }
            let name = if self.at(end) == "get" { end + 1 } else { end };
            if self.is_word(name) {
                elements
                    .entry(self.at(name))
                    .and_modify(|known| {
                        if *known != element {
                            *known = None;
                        }
                    })
                    .or_insert(element);
            }
        }
        elements
    }

    /// `rows.map((row) => ...)`: the parameter has the type of an element.
    fn closure(
        &self,
        open: usize,
        scopes: &Scopes<'_>,
        elements: &FastMap<&str, Option<String>>,
    ) -> Option<Binding> {
        let named = self.at(open + 1) == "("
            && self.is_word(open + 2)
            && self.at(open + 3) == ")"
            && (matches!(self.at(open + 4), "{" | "async") || self.at(open + 4) == "=");
        let mut before = open.checked_sub(3)?;
        while matches!(self.at(before), "?" | "!") && before > 0 {
            before -= 1;
        }
        if self.at(before) == ")" {
            before = self.before(before)?.checked_sub(1)?;
        }
        let element = elements.get(self.at(before)).cloned().flatten()?;
        let end = self.behind(open)?;
        let body = self.tokens[open].start..self.tokens[end - 1].end;
        named.then(|| self.binding(scopes, open + 2, element, false, Some(body)))
    }

    /// `final Store store;`, `List<Row> rows = [];`, `final store = Store();` of a class.
    fn fields(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        for at in 1..self.tokens.len() {
            if !matches!(self.at(at - 1), ";" | "{" | "}" | ")") && !self.is_word(at - 1)
                || !self.is_word(at)
            {
                continue;
            }
            let start = self.tokens[at].start as usize;
            let Some(owner) = scopes
                .at(start)
                .filter(|&owner| facts.symbols[owner as usize].kind().is_type())
            else {
                continue;
            };
            // The first word of the member only.
            if self.is_word(at - 1) {
                continue;
            }
            let mut from = at;
            while MODIFIERS.contains(&self.at(from)) {
                from += 1;
            }
            let (name, written) = if from > at && self.is_word(from) && self.at(from + 1) == "=" {
                let made = self
                    .path(from + 2)
                    .filter(|(_, end)| self.at(*end) == ";")
                    .and_then(|(path, _)| Some(path.strip_suffix("()")?.to_owned()))
                    .filter(|name| {
                        !name.contains(['.', '(']) && name.starts_with(char::is_uppercase)
                    });
                let Some(made) = made else { continue };
                (from, made)
            } else {
                let Some((written, name)) = self.written_type(from) else {
                    continue;
                };
                if !self.is_word(name) || !matches!(self.at(name + 1), "=" | ";" | ",") {
                    continue;
                }
                (name, type_name(written))
            };
            if matches!(self.at(from), "return" | "import" | "part" | "export") {
                continue;
            }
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
            let name = self.at(name);
            if !group.names.iter().any(|known| known.text() == Some(name)) {
                group.names.push(FieldName::Text(name.to_owned()));
                group.types.push(written);
            }
        }
    }

    /// `const Row.named(1)` and `new Row<int>.named(1)` run the constructor `named`, like the same
    /// call without the word.
    fn named_constructors(&self, facts: &mut Facts) {
        let mut named: FastMap<u32, usize> = FastMap::default();
        for at in 0..self.tokens.len() {
            let class = at + 1;
            let upper = |ch: char| ch.is_uppercase() || ch == '_' || ch == '$';
            if !matches!(self.at(at), "const" | "new")
                || !self.is_word(class)
                || !self.at(class).starts_with(upper)
            {
                continue;
            }
            let end = match self.at(class + 1) {
                "<" => self.behind_types(class + 1),
                _ => Some(class + 1),
            };
            let Some(dot) = end.filter(|&dot| self.at(dot) == ".") else {
                continue;
            };
            if self.is_word(dot + 1) && self.at(dot + 1) != "new" && self.at(dot + 2) == "(" {
                named.insert(self.tokens[class].start, dot + 1);
            }
        }
        for reference in &mut facts.refs {
            if reference.kind == RefKind::Call
                && reference.qualifier.is_none()
                && let Some(&name) = named.get(&reference.byte)
            {
                let token = self.tokens[name];
                reference.qualifier = Some(reference.name);
                reference.name = self.at(name).into();
                reference.byte = token.start;
                reference.line = token.line;
            }
        }
    }

    /// `row..open()..sell(1)`: calls on the value in front of the first `..`.
    fn cascades(&self, scopes: &Scopes<'_>) -> Vec<Ref> {
        let mut calls = Vec::new();
        for at in 1..self.tokens.len() {
            let cascade = self.at(at) == "."
                && self.at(at + 1) == "."
                && self.joined(at)
                && self.is_word(at + 2)
                && self.at(at + 3) == "("
                && self.at(at - 1) != ".";
            if !cascade {
                continue;
            }
            let Some(receiver) = self.cascade_receiver(at) else {
                continue;
            };
            let token = self.tokens[at + 2];
            calls.push(Ref {
                kind: RefKind::Call,
                name: self.at(at + 2).into(),
                qualifier: Some(
                    facts::clip_receiver(receiver, facts::QUALIFIER_TEXT_BUDGET).into(),
                ),
                scope: scopes.at(token.start as usize),
                line: token.line,
                byte: token.start,
                arity: self.arity(at + 3),
            });
        }
        calls
    }

    fn cascade_receiver(&self, dots: usize) -> Option<&'t str> {
        let mut first = dots;
        let mut index = dots;
        while index > 0 {
            let before = index - 1;
            match self.at(before) {
                ")" | "]" | "}" => {
                    index = self.before(before)?;
                    continue;
                }
                ";" | "{" | "(" | "[" | "," | "=" | ">" | ":" | "?" => break,
                "return" | "await" => break,
                "." if before > 0 && self.at(before - 1) == "." && self.joined(before - 1) => {
                    first = before - 1;
                }
                _ => {}
            }
            index = before;
        }
        let (start, end) = (
            self.tokens.get(index)?,
            self.tokens.get(first.checked_sub(1)?)?,
        );
        (index < first).then(|| self.text[start.start as usize..end.end as usize].trim())
    }

    fn arity(&self, open: usize) -> u8 {
        let Some(end) = self.behind(open) else {
            return NO_ARITY;
        };
        let mut depth = 0_i32;
        let mut count = 0_u8;
        let mut pending = false;
        for index in open + 1..end - 1 {
            match self.at(index) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                "," if depth == 0 => {
                    count = count.saturating_add(1);
                    pending = false;
                    continue;
                }
                _ => {}
            }
            pending = true;
        }
        count.saturating_add(u8::from(pending))
    }
}

/// The element of the collection that a path ends with.
fn element_of(path: &str, elements: &FastMap<&str, Option<String>>) -> Option<String> {
    let name = path.rsplit('.').next()?.trim_end_matches("()");
    elements.get(name).cloned().flatten()
}

/// `rows` of the call `rows[0]!.sell()`: names with one index behind them.
fn indexed_path(call: &Ref) -> Option<&str> {
    if call.kind != RefKind::Call {
        return None;
    }
    let receiver = call.qualifier.as_deref()?.trim_end_matches(['!', '?']);
    let (path, index) = receiver.strip_suffix(']')?.split_once('[')?;
    let mut depth = 0_i32;
    let single = index.chars().all(|ch| {
        depth += i32::from(ch == '[') - i32::from(ch == ']');
        depth >= 0
    });
    let plain = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '.');
    (single && !path.is_empty() && path.chars().all(plain)).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> (Vec<String>, Vec<String>) {
        let mut facts = Facts::default();
        add(code, &Vec::new(), &mut facts);
        (
            facts
                .bindings
                .iter()
                .map(|binding| format!("{} {}", binding.name, binding.type_name))
                .collect(),
            facts
                .refs
                .iter()
                .map(|call| {
                    let receiver = call.qualifier.as_deref().unwrap_or("-");
                    format!("{receiver} {} {}", call.name, call.arity)
                })
                .collect(),
        )
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        for (code, expected) in [
            ("var a = await load(1);", &["a load()"][..]),
            (
                "final a = const Pipe().add(1).build();",
                &["a Pipe().add().build()"],
            ),
            ("final a = Row()..open();", &["a Row"]),
            ("final a = b.c;", &["a typeof:b.c"]),
            ("final a = b.c as Row;", &["a Row"]),
            ("final a = b.c + 1;", &[]),
            ("List<Row> rows; for (final a in x.rows) {}", &["a Row"]),
            ("List<Row> rows; final a = rows.first;", &["a Row"]),
            ("Set<Row> get rows => b; rows.map((a) => a.b);", &["a Row"]),
            ("Map<String, Row> rows; for (final a in rows) {}", &[]),
        ] {
            assert_eq!(read(code).0, expected, "{code}");
        }
    }

    #[test]
    fn cascades_call_the_value_in_front() {
        for (code, expected) in [
            ("a.b..c(1)..d();", &["a.b c 1", "a.b d 0"][..]),
            ("var x = Row(1)..c(2, 3);", &["Row(1) c 2"]),
            ("f(a..b(), [...c]);", &["a b 0"]),
        ] {
            assert_eq!(read(code).1, expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let code = "class A { final List<Row> rows = []; f() { for (final a in rows.where((b) => b.c)) { a..d(1)..e<F>(); final g = (await h)?.i as J<K>; } } }";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
