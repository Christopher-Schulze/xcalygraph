//! Dart values without a written type: `final row = await store.load()`, `for (final row in
//! rows)`, closures over a collection; the declared types of fields; and calls in a cascade
//! (`row..open()..sell(1)`), which the grammar query does not reach.

use super::code_tokens::{Reading, code_tokens};
use super::constant_reads::Scopes;
use super::engine::{Spans, type_name};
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
    let tokens = code_tokens(source.as_bytes(), Reading::Dart);
    let words = Words(TokenText::new(source, tokens));
    words.combinators(facts);
    words.named_constructors(facts);
    words.mixin_bases(facts);
    words.aliased_types(facts);
    words.local_functions(spans, facts);
    whole_aliases(source, spans, facts);
    let scopes = Scopes::new(spans);
    words.stated_types(&scopes, facts);
    let elements = words.elements();
    let mut bindings: Vec<Binding> = Vec::new();
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "is" => bindings.extend(words.checked(at, &scopes)),
            "case" | "final" => {
                if let Some(held) = words.matched(at, &scopes) {
                    bindings.push(held);
                } else if words.is_word(at + 1)
                    && words.at(at + 2) == "="
                    && let Some((written, declared)) = words.value(at + 3, &elements)
                {
                    bindings.push(words.binding(&scopes, at + 1, written, declared, None));
                } else if words.is_word(at + 1)
                    && words.at(at + 2) == "in"
                    && let Some(item) = words.item(at + 1, &scopes)
                {
                    bindings.push(item);
                }
            }
            "const" | "var" if words.is_word(at + 1) && words.at(at + 2) == "=" => {
                if let Some((written, declared)) = words.value(at + 3, &elements) {
                    bindings.push(words.binding(&scopes, at + 1, written, declared, None));
                }
            }
            "var" if words.is_word(at + 1) && words.at(at + 2) == "in" => {
                bindings.extend(words.item(at + 1, &scopes));
            }
            "(" if at > 1 && EACH.contains(&words.at(at - 1)) && words.at(at - 2) == "." => {
                bindings.extend(words.closure(at, &scopes, &elements));
            }
            _ => {}
        }
    }
    words.lambdas(&scopes, &mut bindings);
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
            // `(await store.load()).first`
            if path.is_empty() && self.at(index) == "(" {
                let (inner, end) = self.path(index + 1)?;
                if self.at(end) != ")" {
                    return None;
                }
                path.push_str(&inner);
                index = end;
            } else if !self.is_word(index) {
                return None;
            } else {
                path.push_str(self.at(index));
            }
            index += 1;
            // `load<Row>()`, `Rows<Row>.of(1)`
            if self.at(index) == "<"
                && let Some(end) = self.behind_types(index)
                && matches!(self.at(end), "(" | ".")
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
        if let Some(written) = self.literal(start) {
            return Some((written, true));
        }
        if let Some(count) = self.record(start) {
            let parts = vec!["Object"; count].join(",");
            return Some((format!("{}({parts})", facts::FULL_TYPE_PREFIX), true));
        }
        // `(await store.load()).first`
        let Some((path, end)) = self
            .path(start)
            .filter(|&(_, end)| matches!(self.at(end), ";" | "," | ")" | "as" | "."))
        else {
            return self
                .choice(start)
                .map(|text| (format!("{}{text}", facts::TYPEOF_PREFIX), false));
        };
        if self.at(end) == "as" {
            let (written, _) = self.written_type(end + 1)?;
            return Some((type_name(written), true));
        }
        // `Row()..open()` is the row.
        let cascade = self.at(end) == "." && self.at(end + 1) == ".";
        if !matches!(self.at(end), ";" | "," | ")") && !cascade
            || matches!(path.as_str(), "null" | "true" | "false" | "this")
        {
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

    /// `row` of `for (final row in rows)`: the declaration that the place sees tells the type, no
    /// other `rows` of the file.
    fn item(&self, name: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        let (path, end) = self.path(name + 2)?;
        let element = format!("{}{path}.{}", facts::TYPEOF_PREFIX, facts::STEP_ITEM);
        (self.at(end) == ")").then(|| self.binding(scopes, name, element, false, None))
    }

    /// The name of `value is Row` where the check holds: behind it in the condition, in the
    /// statement of an `if` or `while` and in the first branch of `value is Row ? a : b`; behind
    /// `if (value is! Row) return;` in the rest of the block.
    fn checked(&self, at: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        let name = at.checked_sub(1).filter(|&name| self.is_word(name))?;
        if name > 0 && matches!(self.at(name - 1), "." | "!" | "as") {
            return None;
        }
        let negated = self.at(at + 1) == "!" && self.joined(at);
        let (written, end) = self.written_type(at + 1 + usize::from(negated))?;
        let written = type_name(written);
        let range = if negated {
            let (close, _) = self.condition(end)?;
            let leaves =
                |at: usize| matches!(self.at(at), "return" | "throw" | "continue" | "break");
            let inner = close + 1 + usize::from(self.at(close + 1) == "{");
            if self.at(end) != ")" || !leaves(inner) {
                return None;
            }
            let behind = self.statement_end(close + 1)?;
            // Up to the end of the block around the statement.
            let mut last = behind;
            while last < self.tokens.len() && self.at(last) != "}" {
                last = match self.at(last) {
                    "(" | "[" | "{" => self.behind(last)?,
                    _ => last + 1,
                };
            }
            self.tokens.get(behind)?.start..self.tokens.get(last)?.start
        } else {
            let from = self.tokens.get(end)?.start;
            let until = match self.condition(end) {
                Some((close, true)) => self.statement_end(close + 1)?.checked_sub(1)?,
                _ => self.expression_end(end),
            };
            from..self.tokens.get(until)?.end
        };
        Some(self.binding(scopes, name, written, true, Some(range)))
    }

    /// The bracket that closes the condition of an `if` or `while` around the place behind a
    /// check, and whether nothing in between makes the check optional.
    fn condition(&self, start: usize) -> Option<(usize, bool)> {
        let (mut at, mut holds) = (start, true);
        while at < self.tokens.len() {
            match self.at(at) {
                "(" | "[" | "{" => {
                    at = self.behind(at)?;
                    continue;
                }
                ")" => break,
                "|" | "?" => holds = false,
                "]" | "}" | ";" | "," | ":" => return None,
                "=" if self.at(at + 1) == ">" => return None,
                _ => {}
            }
            at += 1;
        }
        let open = self.before(at)?;
        let word = open.checked_sub(1).map(|word| self.at(word))?;
        // `a || value is Row` proves nothing for the statement.
        let mut before = open + 1;
        while before < start {
            match self.at(before) {
                "(" | "[" | "{" => {
                    before = self.behind(before)?;
                    continue;
                }
                "|" => holds = false,
                _ => {}
            }
            before += 1;
        }
        matches!(word, "if" | "while").then_some((at, holds))
    }

    /// Where the expression behind a check ends for it: at `||`, `:`, a comma or a closing bracket.
    fn expression_end(&self, start: usize) -> usize {
        let mut at = start;
        while at < self.tokens.len() {
            match self.at(at) {
                "(" | "[" | "{" => match self.behind(at) {
                    Some(end) => {
                        at = end;
                        continue;
                    }
                    None => break,
                },
                ")" | "]" | "}" | ";" | "," | ":" | "|" => break,
                _ => at += 1,
            }
        }
        at.min(self.tokens.len() - 1)
    }

    /// Index behind the statement at `start`: a block or everything up to its `;`.
    fn statement_end(&self, start: usize) -> Option<usize> {
        if self.at(start) == "{" {
            return self.behind(start);
        }
        let mut at = start;
        while at < self.tokens.len() {
            match self.at(at) {
                "(" | "[" | "{" => at = self.behind(at)?,
                ";" => return Some(at + 1),
                ")" | "]" | "}" => return None,
                _ => at += 1,
            }
        }
        None
    }

    /// The name of a pattern that states its type: `case Row row`, `final Row row => row.open()`,
    /// `if (value case Row row)`.
    fn matched(&self, at: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        let start = at + 1 + usize::from(self.at(at + 1) == "final");
        if self.at(at) == "final" && at > 0 && self.at(at - 1) == "case" {
            return None;
        }
        let (written, name) = self.written_type(start)?;
        if !self.is_word(name) || matches!(self.at(name), "in" | "get" | "when" | "as" | "is") {
            return None;
        }
        let behind = name + 1;
        let arrow = self.at(behind) == "=" && self.at(behind + 1) == ">";
        let start = self.tokens[behind.min(self.tokens.len() - 1)].start;
        let until = match self.at(behind) {
            _ if arrow => self.expression_end(behind + 2),
            "when" | "&" | ")" => match self.condition(behind) {
                Some((close, _)) => self.statement_end(close + 1)?.checked_sub(1)?,
                None => self.expression_end(behind),
            },
            ":" if self.at(at) == "case" => {
                let mut last = behind + 1;
                while last < self.tokens.len() && !matches!(self.at(last), "case" | "default" | "}")
                {
                    last = match self.at(last) {
                        "(" | "[" | "{" => self.behind(last)?,
                        _ => last + 1,
                    };
                }
                last
            }
            _ => return None,
        };
        let range = start..self.tokens.get(until)?.end;
        Some(self.binding(scopes, name, type_name(written), true, Some(range)))
    }

    /// The text of `open ? row : other` and `row ?? other` in front of a `;`.
    fn choice(&self, start: usize) -> Option<String> {
        const LONGEST: usize = 200;
        let mut asked = false;
        let mut at = start;
        while !matches!(self.at(at), ";" | "") {
            asked |= self.at(at) == "?" && self.at(at + 1) != ".";
            at = match self.at(at) {
                "(" | "[" | "{" => self.behind(at)?,
                ")" | "]" | "}" => return None,
                _ => at + 1,
            };
        }
        let (first, last) = (self.tokens.get(start)?, self.tokens.get(at)?);
        let text = &self.text[first.start as usize..last.start as usize];
        (asked && text.len() <= LONGEST).then(|| facts::normalize_space(text))
    }

    /// The number of values of a record at `start`: 2 of `('a', 1);`.
    fn record(&self, start: usize) -> Option<usize> {
        let end = (self.at(start) == "(")
            .then(|| self.behind(start))
            .flatten()?;
        let count = usize::from(self.arity(start));
        (count > 1 && self.at(end) == ";").then_some(count)
    }

    /// `List<Row>` of `<Row>[]`, `Set<Row>` of `<Row>{}`, `Map<int, Row>` of `<int, Row>{}`.
    fn literal(&self, start: usize) -> Option<String> {
        let start = start + usize::from(self.at(start) == "const");
        if self.at(start) != "<" {
            return None;
        }
        let end = self.behind_types(start)?;
        let single = self.single(start, end).is_some();
        let kind = match self.at(end) {
            "[" => "List",
            "{" if single => "Set",
            "{" => "Map",
            _ => return None,
        };
        let (first, last) = (self.tokens.get(start)?, self.tokens.get(end - 1)?);
        let written = &self.text[first.start as usize..last.end as usize];
        let prefix = facts::FULL_TYPE_PREFIX;
        Some(format!("{prefix}{kind}{}", facts::normalize_space(written)))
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

    /// The parameters without a type of a closure that a call takes, bound to their place in the
    /// call: `each((row) => row.open())`, `load(onDone: (row) { row.open(); })`.
    fn lambdas(&self, scopes: &Scopes<'_>, bindings: &mut Vec<Binding>) {
        /// A bracket in work.
        struct Open<'t> {
            callee: &'t str,
            argument: usize,
            name: &'t str,
        }
        let mut open: Vec<Open<'t>> = Vec::new();
        for at in 0..self.tokens.len() {
            match self.at(at) {
                "(" => {
                    let before = at.checked_sub(1).map_or("", |at| self.at(at));
                    if matches!(before, "(" | "," | ":")
                        && let Some(call) = open.last().filter(|call| !call.callee.is_empty())
                        && let Some(end) = self.behind(at)
                        && let Some(body) = self.closure_body(end)
                    {
                        let argument = if call.name.is_empty() {
                            call.argument.to_string()
                        } else {
                            format!("@{}", call.name)
                        };
                        for (place, name) in self.untyped(at, end) {
                            let type_name = format!(
                                "{}{},{}{argument}x{place}",
                                facts::CHAIN_QUALIFIER_PREFIX,
                                call.callee,
                                facts::STEP_CLOSURE_PARAMETER,
                            );
                            let start = self.tokens[name].start;
                            if bindings.iter().all(|known| known.value_byte != start) {
                                let body = Some(body.clone());
                                bindings.push(self.binding(scopes, name, type_name, false, body));
                            }
                        }
                    }
                    open.push(Open {
                        callee: self.callee(at),
                        argument: 0,
                        name: "",
                    });
                }
                "[" | "{" => open.push(Open {
                    callee: "",
                    argument: 0,
                    name: "",
                }),
                ")" | "]" | "}" => {
                    open.pop();
                }
                "," => {
                    if let Some(call) = open.last_mut() {
                        call.argument += usize::from(call.name.is_empty());
                        call.name = "";
                    }
                }
                ":" if at > 1 && self.is_word(at - 1) && matches!(self.at(at - 2), "(" | ",") => {
                    if let Some(call) = open.last_mut() {
                        call.name = self.at(at - 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// The name of the call that opens at `open`: `each` of `rows.each<int>(`.
    fn callee(&self, open: usize) -> &'t str {
        let mut name = open;
        if name > 0 && self.at(name - 1) == ">" {
            let start = (name.saturating_sub(64)..name - 1)
                .rev()
                .find(|&at| self.at(at) == "<" && self.behind_types(at) == Some(name));
            name = start.unwrap_or(0);
        }
        let Some(name) = name.checked_sub(1).filter(|&name| self.is_word(name)) else {
            return "";
        };
        match self.at(name) {
            "if" | "for" | "while" | "switch" | "catch" | "assert" | "return" | "await" => "",
            name => name,
        }
    }

    /// The bytes of the body of a closure whose parameters end in front of `end`.
    fn closure_body(&self, end: usize) -> Option<std::ops::Range<u32>> {
        let mut at = end;
        if matches!(self.at(at), "async" | "sync") {
            at += 1 + usize::from(self.at(at + 1) == "*");
        }
        let start = self.tokens.get(at)?.start;
        if self.at(at) == "{" {
            let end = self.behind(at)?;
            return Some(start..self.tokens[end - 1].end);
        }
        if self.at(at) != "=" || self.at(at + 1) != ">" || !self.joined(at) {
            return None;
        }
        let mut at = at + 2;
        while at < self.tokens.len() {
            match self.at(at) {
                "(" | "[" | "{" => at = self.behind(at)?,
                ")" | "]" | "}" | "," | ";" => return Some(start..self.tokens[at].start),
                _ => at += 1,
            }
        }
        None
    }

    /// The parameters without a type between the brackets at `open` and in front of `end`, with
    /// their places.
    fn untyped(&self, open: usize, end: usize) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let (mut place, mut at) = (0, open + 1);
        while at + 1 < end {
            let start = at;
            while at + 1 < end && self.at(at) != "," {
                at = match self.at(at) {
                    "(" | "[" | "{" => self.behind(at).unwrap_or(end),
                    "<" => self.behind_types(at).unwrap_or(at + 1),
                    _ => at + 1,
                };
            }
            if at == start + 1 && self.is_word(start) && self.at(start) != "_" {
                found.push((place, start));
            }
            place += 1;
            at += 1;
        }
        found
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
            // A static field is a symbol that holds its own declaration.
            let owner = scopes.at(start).and_then(|owner| {
                let symbol = &facts.symbols[owner as usize];
                match symbol.kind() {
                    SymKind::Var | SymKind::Const => symbol.parent,
                    _ => Some(owner),
                }
            });
            let Some(owner) = owner.filter(|&owner| facts.symbols[owner as usize].kind().is_type())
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
                    })
                    .or_else(|| self.literal(from + 2))
                    .or_else(|| {
                        // `final log = Log.root;`
                        let (path, _) = self
                            .path(from + 2)
                            .filter(|(_, end)| self.at(*end) == ";")?;
                        path.contains('.')
                            .then(|| format!("{}{path}", facts::TYPEOF_PREFIX))
                    });
                let Some(made) = made else { continue };
                (from, made)
            } else {
                if let Some((written, name)) = self.function_field(from) {
                    push_field(
                        facts,
                        owner,
                        self.at(name),
                        format!("{}{written}", facts::FULL_TYPE_PREFIX),
                    );
                    continue;
                }
                let Some((written, name)) = self.written_type(from) else {
                    continue;
                };
                // `Row get row;` of an abstract class
                let getter = self.at(name) == "get" && self.at(name + 2) == ";";
                let name = name + usize::from(getter);
                if !self.is_word(name) || !matches!(self.at(name + 1), "=" | ";" | ",") {
                    continue;
                }
                (name, type_name(written))
            };
            if matches!(self.at(from), "return" | "import" | "part" | "export") {
                continue;
            }
            push_field(facts, owner, self.at(name), written);
        }
    }

    /// `void Function(Row row)` of a field `final void Function(Row row)? onTap;` and its name.
    fn function_field(&self, start: usize) -> Option<(String, usize)> {
        let mut end = start;
        if self.at(end) != "Function" {
            end = self.written_type(start)?.1;
        }
        if self.at(end) != "Function" {
            return None;
        }
        while self.at(end) == "Function" {
            end += 1;
            if self.at(end) == "<" {
                end = self.behind_types(end)?;
            }
            end = self.behind(end)?;
            end += usize::from(self.at(end) == "?");
        }
        let (first, last) = (self.tokens.get(start)?, self.tokens.get(end - 1)?);
        let ends = self.is_word(end) && matches!(self.at(end + 1), "=" | ";" | ",");
        let written = &self.text[first.start as usize..last.end as usize];
        ends.then(|| (facts::normalize_space(written), end))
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

    /// `mixin Loud on Row, Cell`: the mixin has the members of the types that it asks for.
    fn mixin_bases(&self, facts: &mut Facts) {
        let mut asked: FastSet<u32> = FastSet::default();
        for at in 0..self.tokens.len() {
            if self.at(at) != "mixin" || !self.is_word(at + 1) || self.at(at + 1) == "class" {
                continue;
            }
            let mut from = at + 2;
            if self.at(from) == "<" {
                from = self.behind_types(from).unwrap_or(from);
            }
            while matches!(self.at(from), "on" | ",")
                && let Some((_, end)) = self.written_type(from + 1)
            {
                asked.insert(self.tokens[from + 1].start);
                from = end;
            }
        }
        for reference in &mut facts.refs {
            if reference.kind == RefKind::Type && asked.contains(&reference.byte) {
                reference.kind = RefKind::Implement;
            }
        }
    }

    /// Adds the types that a call states, `load<Row, int>()`, and takes them out of the receivers:
    /// `Rows<Row>.of(1)` is asked for its members as `Rows.of()`.
    fn stated_types(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        for at in 0..self.tokens.len() {
            // `Rows<Row>.of(1);` as a statement, which the readers leave out
            if self.at(at) == "<"
                && at > 0
                && self.at(at - 1).starts_with(char::is_uppercase)
                && let Some(dot) = self.behind_types(at)
                && self.at(dot) == "."
                && self.is_word(dot + 1)
                && self.at(dot + 2) == "("
                && let token = self.tokens[dot + 1]
                && !known.contains(&token.start)
            {
                facts.refs.push(Ref {
                    kind: RefKind::Call,
                    name: self.at(dot + 1).into(),
                    qualifier: Some(self.at(at - 1).into()),
                    scope: scopes.at(token.start as usize),
                    line: token.line,
                    byte: token.start,
                    arity: self.arity(dot + 2),
                });
            }
        }
        let mut lines = String::new();
        for reference in &mut facts.refs {
            if reference.kind != RefKind::Call {
                continue;
            }
            // `check!(1).open()`
            if let Some(qualifier) = reference.qualifier.as_deref()
                && qualifier.contains("!(")
            {
                reference.qualifier = Some(qualifier.replace("!(", "(").into());
            }
            if let Some(qualifier) = reference.qualifier.as_deref()
                && qualifier.contains('<')
                && let Some(plain) = without_types(qualifier)
            {
                reference.qualifier = Some(plain.into());
            }
            let name = self
                .tokens
                .binary_search_by_key(&reference.byte, |token| token.start);
            let Ok(name) = name else { continue };
            if self.at(name + 1) == "<"
                && let Some(end) = self.behind_types(name + 1)
                && self.at(end) == "("
            {
                let (first, last) = (&self.tokens[name + 1], &self.tokens[end - 1]);
                let written = &self.text[first.end as usize..last.start as usize];
                let types = crate::domain::type_text::list(written);
                let types: Vec<String> = types
                    .iter()
                    .map(|written| written.split_whitespace().collect())
                    .collect();
                lines.push_str(&format!(
                    "{}\t<{} {}>\n",
                    reference.byte,
                    types.len(),
                    types.join(" ")
                ));
            }
        }
        if !lines.is_empty() {
            let identity = facts::SourceIdentity {
                kind: facts::SourceIdentityKind::CallArguments,
                index: 0,
                identity: lines,
            };
            super::push_identity(facts, identity);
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
                "return" | "await" | "yield" | "throw" => break,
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

/// The whole `typedef Done = void Function(int row, Store store)` of one over several lines, whose
/// first line says nothing.
fn whole_aliases(source: &str, spans: &Spans, facts: &mut Facts) {
    const LONGEST: usize = 160;
    for (symbol, &(start, end)) in facts.symbols.iter_mut().zip(spans) {
        if symbol.kind() != SymKind::Alias || !symbol.signature.ends_with(['(', '=', '<']) {
            continue;
        }
        let Some(text) = source.get(start..end) else {
            continue;
        };
        let text = super::engine::without_comments(text);
        let text = facts::normalize_space(&text);
        let text = super::engine::tidy_brackets(text.trim_end_matches([';', ' ']));
        symbol.signature = facts::clip(&text, LONGEST).into();
    }
}

/// `Rows.of(1)` of `Rows<Row>.of(1)`; nothing for a comparison.
fn without_types(qualifier: &str) -> Option<String> {
    let mut plain = String::new();
    let mut rest = qualifier;
    while let Some(open) = rest.find('<') {
        let close = crate::domain::type_text::closing(rest, open)?;
        let behind = &rest[close + 1..];
        if !behind.starts_with(['.', '(']) {
            return None;
        }
        plain.push_str(&rest[..open]);
        rest = behind;
    }
    plain.push_str(rest);
    Some(plain)
}

/// The element of the collection that a path ends with.
/// Adds a field that the class does not have yet.
fn push_field(facts: &mut Facts, owner: u32, name: &str, written: String) {
    let group = match facts.fields.iter().position(|group| group.owner == owner) {
        Some(place) => &mut facts.fields[place],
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
            (
                "List<Row> rows; for (final a in x.rows) {}",
                &["a typeof:x.rows.#item"],
            ),
            ("List<Row> rows; final a = rows.first;", &["a Row"]),
            ("Set<Row> get rows => b; rows.map((a) => a.b);", &["a Row"]),
            (
                "Map<String, Row> rows; for (final a in rows) {}",
                &["a typeof:rows.#item"],
            ),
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
