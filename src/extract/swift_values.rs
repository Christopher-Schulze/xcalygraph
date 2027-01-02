//! Swift values without a written type: `let row = store.first()`, `for row in rows`, the
//! parameters of a closure over a collection, and members named without their type
//! (`self = .long(name)`, `show(.short)`), recorded with the place that tells the type.

use super::code_tokens::{Reading, code_tokens};
use super::constant_reads::Scopes;
use super::engine::{self, Spans, without_type_arguments};
use super::fast::lexer::Tok;
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, Ref, RefKind, SourceIdentity,
    SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};

mod flow;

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

/// More arguments than any overload needs to be told apart.
const ARGUMENTS: u8 = 64;

struct Words<'t> {
    inner: TokenText<'t>,
    /// The bracket that belongs to each one, by token; `u32::MAX` for none and for other tokens.
    partners: Vec<u32>,
    /// What [`Words::opens_body`] found.
    bodies: std::cell::RefCell<FastMap<usize, bool>>,
}

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.inner
    }
}

/// Open brackets around an implicit member whose outer calls are read.
const DEEPEST: usize = 48;

/// An open bracket: the call it belongs to, or the value of a `switch`.
struct Open {
    callee: Option<String>,
    at: usize,
    argument: usize,
    subject: Option<String>,
    /// The bracket holds the parameters of a declaration.
    parameters: bool,
    /// The place that tells the type of the elements of a list.
    item: Option<String>,
    /// The `extension` whose body this is.
    extends: Option<Binding>,
    /// What tells the type that this body gives back: `result` of a function, `type:Row` of
    /// `var first: Row { .. }`.
    gives: Option<String>,
}

/// A block of code or, up to the end of its body, the statement that has it.
struct Block<'t> {
    /// Changes with every `case` of a `switch`, whose values end there.
    id: u32,
    /// `{` for a block, `case` for the body of a `switch`, else the word of the statement.
    word: &'t str,
    /// How many brackets are open around it.
    depth: usize,
    /// What the block behind the statement holds.
    values: Vec<&'t str>,
}

/// The local values that code can see while it is read from front to back.
#[derive(Default)]
struct Locals<'t> {
    blocks: Vec<Block<'t>>,
    /// For each name the block, its id and the token from which on the value has it.
    known: FastMap<&'t str, Vec<(usize, u32, usize)>>,
    last: u32,
}

impl<'t> Locals<'t> {
    fn open(&mut self, word: &'t str, depth: usize) {
        self.last += 1;
        self.blocks.push(Block {
            id: self.last,
            word,
            depth,
            values: Vec::new(),
        });
    }

    /// Whether the innermost block is a statement that still waits for its body.
    fn waits(&self, words: &[&str], depth: usize) -> bool {
        self.blocks
            .last()
            .is_some_and(|block| block.depth == depth && words.contains(&block.word))
    }

    /// Ends the values of the innermost block, which goes on as `word`.
    fn renew(&mut self, word: &'t str) {
        self.last += 1;
        if let Some(block) = self.blocks.last_mut() {
            block.id = self.last;
            block.word = word;
        }
    }

    fn hold(&mut self, name: &'t str, from: usize) {
        if let Some(block) = self.blocks.last() {
            let place = (self.blocks.len() - 1, block.id, from);
            self.known.entry(name).or_default().push(place);
        }
    }

    fn holds(&mut self, name: &str, at: usize) -> bool {
        let blocks = &self.blocks;
        let open = |&(block, id, _): &(usize, u32, usize)| {
            blocks.get(block).is_some_and(|block| block.id == id)
        };
        let Some(places) = self.known.get_mut(name) else {
            return false;
        };
        while places.last().is_some_and(|place| !open(place)) {
            places.pop();
        }
        // The value of `let row = row(1)` does not see the new name.
        places
            .iter()
            .rev()
            .find(|&&(_, _, from)| from <= at)
            .is_some_and(open)
    }
}

/// The name of a written type; `Row.Cell` for `Row<Int>.Cell`.
fn type_name(text: &str) -> String {
    if text.contains(">.") {
        engine::type_name(&without_type_arguments(text))
    } else {
        engine::type_name(text)
    }
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let tokens = code_tokens(source.as_bytes(), Reading::Swift);
    let words = Words::new(TokenText::new(source, tokens));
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
        // `Row<Int>.make()` and `Row<Int>.Cell()` name the member of `Row`.
        if let Some(qualifier) = &reference.qualifier
            && qualifier.starts_with(char::is_uppercase)
            && qualifier.contains('<')
        {
            let plain = without_type_arguments(qualifier);
            if plain
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '(' | ')'))
            {
                reference.qualifier = Some(plain.into());
            }
        }
    }
    let identities = facts.source_identities.as_deref_mut();
    for known in identities.into_iter().flatten() {
        if known.identity.starts_with('`') {
            known.identity = known.identity.replacen('`', "", 2);
        }
    }
    // `Cell` of the written type `Row.Cell` says whose it is.
    for reference in &mut facts.refs {
        if reference.kind == RefKind::Type
            && reference.qualifier.is_none()
            && let Ok(at) = words
                .tokens
                .binary_search_by_key(&reference.byte, |token| token.start)
            && let Some(outer) = at.checked_sub(2).filter(|_| words.at(at - 1) == ".")
        {
            reference.qualifier = words.value_before(outer).map(Into::into);
        }
    }
    let scopes = Scopes::new(spans);
    let elements = words.elements();
    let mut bindings: Vec<Binding> = Vec::new();
    let mut members: Vec<Ref> = Vec::new();
    // Names whose type is read here in full and by the readers in part.
    let mut whole: FastSet<(crate::domain::name::Name, u32, Option<u32>)> = FastSet::default();
    let mut open: Vec<Open> = Vec::new();
    let mut lines = flow::Lines::default();
    let seconds: Vec<usize> = (0..words.tokens.len())
        .filter(|&at| words.at(at) == "$1")
        .collect();
    let mut subject = None;
    // The blocks behind `else`.
    let mut blocks: Vec<std::ops::Range<u32>> = Vec::new();
    let mut extends = None;
    let mut constraints = None;
    // How many brackets are open around the `func` or `init` whose body did not begin yet, and
    // the written result of each one that names a nested type.
    let mut function = None;
    let mut results: FastMap<u32, Option<String>> = FastMap::default();
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "(" | "[" => open.push(Open {
                at,
                callee: (words.at(at) == "(").then(|| words.callee(at)).flatten(),
                argument: 0,
                subject: None,
                parameters: words.at(at) == "(" && words.takes_parameters(at),
                item: (words.at(at) == "[")
                    .then(|| words.items(at, &open))
                    .flatten(),
                extends: None,
                gives: None,
            }),
            // `if a.load() {` opens a body, `rows.map() {` a closure.
            "{" => {
                let gives = match function == Some(open.len()) {
                    true => Some("result".to_owned()),
                    false => words
                        .property_before(at)
                        .map(|written| format!("type:{written}")),
                };
                function = function.filter(|&around| around != open.len());
                let mut chained = Vec::new();
                if !words.opens_body(at) {
                    chained = words.closure_parameters(at, &scopes, &open);
                    if let Some(first) = chained.first().filter(|first| *first.name == *"$0") {
                        chained.extend(words.more_names(at, &first.clone(), &seconds));
                    }
                }
                if let Some((from, element)) = words.closure_element(at, &elements) {
                    let body = words.closure(at);
                    // The element of any list of that name; the value flow follows this one.
                    let name = from.map_or("$0", |name| words.at(name));
                    chained.retain(|chained| {
                        let same = *chained.name == *name;
                        if same {
                            let value = format!("@{}", chained.type_name);
                            lines.local(chained.value_byte, name, &value);
                        }
                        !same
                    });
                    bindings.append(&mut chained);
                    match from {
                        Some(name) => {
                            bindings.push(words.binding(&scopes, name, element, false, Some(body)));
                        }
                        None => bindings.push(Binding {
                            name: "$0".into(),
                            ..words.binding(&scopes, at, element, false, Some(body))
                        }),
                    }
                } else {
                    bindings.append(&mut chained);
                }
                let constraints = constraints.take().filter(|_| extends.is_some());
                if let Some(start) = constraints {
                    let body = words.closure(at);
                    bindings.extend(words.constraints(start..at).map(|(name, path, written)| {
                        Binding {
                            name: format!("{}{path}", facts::SWIFT_WHERE).into(),
                            ..words.binding(&scopes, name, written, true, Some(body.clone()))
                        }
                    }));
                }
                open.push(Open {
                    at,
                    callee: None,
                    argument: 0,
                    subject: subject.take(),
                    parameters: false,
                    item: None,
                    extends: extends.take().map(|extended| Binding {
                        visibility: Some(words.closure(at)),
                        ..extended
                    }),
                    gives,
                });
            }
            ")" | "]" | "}" => {
                bindings.extend(open.pop().and_then(|open| open.extends));
            }
            "," => {
                if let Some(call) = open.last_mut() {
                    call.argument += 1;
                }
            }
            "switch" => {
                subject = words.path(at + 1).map(|(path, _)| path);
            }
            "var" | "let"
                if words.is_word(at + 1)
                    && let Some(extended) = open.last().and_then(|open| open.extends.as_ref()) =>
            {
                if let Some(written) = words.property_type(at) {
                    let name = words.at(at + 1).trim_matches('`');
                    let added = format!("{}{}.{name}", facts::SWIFT_PROPERTY, extended.type_name);
                    bindings.push(Binding {
                        name: added.into(),
                        scope: None,
                        ..words.binding(&scopes, at + 1, written, true, None)
                    });
                }
            }
            // `Self(1)` makes a value of the type around it; the readers leave the name out.
            "Self" if words.at(at + 1) == "(" && words.joined(at) => {
                let token = words.tokens[at];
                members.push(Ref {
                    kind: RefKind::Call,
                    name: "Self".into(),
                    qualifier: None,
                    scope: scopes.at(token.start as usize),
                    line: token.line,
                    byte: token.start,
                    arity: words.arity(at + 1),
                });
            }
            "else" if words.at(at + 1) == "{" => blocks.push(words.closure(at + 1)),
            "case" => bindings.extend(words.payloads(at, &scopes, &open)),
            "_exported" if at > 0 && words.at(at - 1) == "@" && words.at(at + 1) == "import" => {
                let line = words.tokens[at + 1].line;
                let lines = words.tokens[at].line..=line;
                let brought = facts.imports.iter_mut();
                for import in brought.filter(|import| lines.contains(&import.line)) {
                    import.reexport = true;
                }
            }
            "let" | "var" if words.is_word(at + 1) && words.assigns(at + 2) => {
                let made = words.made(at + 3).map(|made| (made, true));
                // The readers take `rows[1]` for a call of `rows`.
                let indexed = words
                    .path(at + 3)
                    .is_some_and(|(_, end)| words.at(end) == "[" && words.joined(end - 1));
                if let Some((type_name, declared)) = made.or_else(|| words.value(at + 3, &elements))
                {
                    let binding = words.binding(&scopes, at + 1, type_name, declared, None);
                    if indexed {
                        whole.insert((binding.name, binding.line, binding.scope));
                    }
                    bindings.push(binding);
                } else if words.at(at + 3) == "{"
                    && words.behind(at + 3).is_some_and(|end| words.at(end) != "(")
                    && scopes
                        .at(words.tokens[at].start as usize)
                        .is_some_and(|owner| facts.symbols[owner as usize].kind().is_type())
                {
                    // `let format = { (row: Row) in .. }` of a type is called like a method.
                    let held = facts::CLOSURE_TYPES.to_owned();
                    bindings.push(words.binding(&scopes, at + 1, held, true, None));
                } else {
                    bindings.extend(words.condition_value(at, &scopes));
                }
            }
            // `for (index, row) in rows.enumerated()`
            "for"
                if words.at(at + 1) == "("
                    && words.is_word(at + 2)
                    && words.at(at + 3) == ","
                    && words.is_word(at + 4)
                    && words.at(at + 5) == ")"
                    && words.at(at + 6) == "in" =>
            {
                if let Some((path, end)) = words.path(at + 7)
                    && words.at(end) == "{"
                    && let Some(list) = path.strip_suffix(".enumerated()")
                {
                    let first = format!("{}{list}.first", facts::TYPEOF_PREFIX);
                    let body = Some(words.closure(end));
                    bindings.push(words.binding(&scopes, at + 4, first, false, body));
                }
            }
            "for" => {
                let mut name = at + 1;
                while matches!(words.at(name), "try" | "await" | "var") {
                    name += 1;
                }
                // `for row: Row in rows {`
                if words.is_word(name)
                    && words.at(name + 1) == ":"
                    && let Some(written) = words.written_type(name + 2)
                    && let Some(within) = (name + 3..words.tokens.len().min(name + 32))
                        .find(|&at| matches!(words.at(at), "in" | "{" | ";"))
                    && words.at(within) == "in"
                    && let Some((_, end)) = words.path(within + 1)
                    && let Some(end) = words.loop_body(end)
                {
                    let body = Some(words.closure(end));
                    bindings.push(words.binding(&scopes, name, type_name(written), true, body));
                }
                if words.is_word(name)
                    && words.at(name + 1) == "in"
                    && let Some((path, end)) = words.path(name + 2)
                    && let Some(end) = words.loop_body(end)
                {
                    let item = format!("@{}{path}.{}", facts::TYPEOF_PREFIX, facts::STEP_ITEM);
                    lines.local(words.tokens[name].start, words.at(name), &item);
                    let last = path.rsplit('.').next().unwrap_or(&path);
                    if let Some(element) = element_of(&path, &elements) {
                        bindings.push(words.binding(&scopes, name, element, false, None));
                    } else if !elements.contains_key(last.trim_end_matches("()")) {
                        // `for row in store.rows().reversed()`
                        let first = format!("{}{path}.first", facts::TYPEOF_PREFIX);
                        let body = Some(words.closure(end));
                        bindings.push(words.binding(&scopes, name, first, false, body));
                    }
                }
            }
            "func" | "init" | "subscript" if at == 0 || words.at(at - 1) != "." => {
                function = Some(open.len());
            }
            "-" if function == Some(open.len()) && words.at(at + 1) == ">" => {
                // The readers name every part of `-> Row.Cell` alone.
                if let Some(owner) = scopes.at(words.tokens[at].start as usize) {
                    results.entry(owner).or_insert_with(|| {
                        words
                            .written_type(at + 2)
                            .filter(|written| written.contains('.'))
                            .map(type_name)
                    });
                }
            }
            // `_ body: (Int, Token) -> Void`
            ":" if at > 0 && words.is_word(at - 1) => {
                // No label of a call or of a function type.
                let declares = matches!(words.at(at.wrapping_sub(2)), "let" | "var")
                    || open.last().is_some_and(|open| open.parameters);
                let written = declares
                    .then(|| {
                        // `_ rows: [Row]`, `logger: Logger? = nil`
                        words
                            .closure_types(at + 1)
                            .map(|types| format!("{}{types}", facts::CLOSURE_TYPES))
                            .or_else(|| words.list_type(at + 1))
                            .or_else(|| words.optional_type(at + 1))
                    })
                    .flatten();
                if let Some(written) = written {
                    // `rows: ArraySlice<Row>` is more than the name of its type.
                    let full =
                        words.is_word(at + 1) && written.starts_with(facts::FULL_TYPE_PREFIX);
                    let binding = words.binding(&scopes, at - 1, written, true, None);
                    if full {
                        whole.insert((binding.name, binding.line, binding.scope));
                    }
                    bindings.push(binding);
                }
            }
            "where" if extends.is_some() => constraints = Some(at),
            "where" if function == Some(open.len()) => {
                let end = words.clause_end(at + 1);
                members.extend(words.equal_types(at..end, &scopes));
                // A cut signature lost the constraints; `surface_hash` covers declared bindings.
                let cut = scopes
                    .at(words.tokens[at].start as usize)
                    .is_some_and(|owner| facts.symbols[owner as usize].signature.ends_with('…'));
                let clause = words.constraints(at..end);
                // `where Self == Plain` says what the type is.
                let clause = clause.filter(|&(name, ..)| cut || words.at(name + 1) == "=");
                bindings.extend(clause.map(|(name, path, written)| Binding {
                    name: format!("{}{path}", facts::SWIFT_WHERE).into(),
                    ..words.binding(&scopes, name, written, true, None)
                }));
            }
            "associatedtype" if words.is_word(at + 1) => {
                let written = (words.at(at + 2) == ":").then(|| words.bounds(at + 3));
                bindings.push(Binding {
                    name: format!("{}{}", facts::SWIFT_ASSOCIATED, words.at(at + 1)).into(),
                    ..words.binding(&scopes, at + 1, written.unwrap_or_default(), true, None)
                });
            }
            "extension" => {
                constraints = None;
                // The next `{` opens its body.
                extends = words.written_type(at + 1).map(|written| Binding {
                    name: facts::SWIFT_EXTENSION.into(),
                    ..words.binding(&scopes, at, type_name(written), true, None)
                });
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
    bindings.extend(open.into_iter().filter_map(|open| open.extends));
    bindings.extend(words.held_calls(&scopes, facts));
    words.properties(&scopes, facts);
    facts.bindings.retain_mut(|binding| {
        let result = binding.name.is_empty().then_some(binding.scope).flatten();
        let Some(owner) = result else {
            return true;
        };
        let Some(Some(written)) = results.get_mut(&owner) else {
            return true;
        };
        // One binding keeps the whole path.
        let first = !written.is_empty();
        if first {
            binding.type_name = std::mem::take(written).into();
        }
        first
    });
    facts
        .bindings
        .retain(|binding| !whole.contains(&(binding.name, binding.line, binding.scope)));
    let place = |binding: &Binding| {
        (
            binding.name,
            binding.line,
            binding.scope,
            binding.visibility.clone(),
        )
    };
    let mut known: FastSet<_> = facts.bindings.iter().map(place).collect();
    bindings.retain(|binding| known.insert(place(binding)));
    facts.bindings.extend(bindings);
    // `guard let row = load() else { let row = make(); .. }` hides the outer `row` in its block.
    for binding in &mut facts.bindings {
        if binding.visibility.is_none() && !binding.declared && !blocks.is_empty() {
            let behind = blocks.partition_point(|block| block.start <= binding.value_byte);
            let block = behind.checked_sub(1).map(|at| &blocks[at]);
            binding.visibility = block
                .filter(|block| binding.value_byte < block.end)
                .cloned();
        }
    }
    // The resolver finds what a constant binds by its line.
    facts
        .bindings
        .sort_by_key(crate::extract::order::binding_line);
    let known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
    members.retain(|member| !known.contains(&member.byte));
    facts.refs.extend(members);
    words.arguments(facts);
    words.follow(&scopes, facts, &mut lines);
    facts.bindings.append(&mut lines.bindings);
    facts
        .bindings
        .sort_by_key(crate::extract::order::binding_line);
    lines.store(facts);
}

impl<'t> Words<'t> {
    fn new(inner: TokenText<'t>) -> Self {
        let mut partners = vec![u32::MAX; inner.tokens.len()];
        let mut open: Vec<usize> = Vec::new();
        for at in 0..inner.tokens.len() {
            match inner.at(at) {
                "(" | "[" | "{" => open.push(at),
                ")" | "]" | "}" => {
                    if let Some(start) = open.pop() {
                        partners[start] = u32::try_from(at).unwrap_or(u32::MAX);
                        partners[at] = u32::try_from(start).unwrap_or(u32::MAX);
                    }
                }
                _ => {}
            }
        }
        Words {
            inner,
            partners,
            bodies: std::cell::RefCell::default(),
        }
    }

    fn partner(&self, bracket: usize) -> Option<usize> {
        let partner = *self.partners.get(bracket)?;
        (partner != u32::MAX).then_some(partner as usize)
    }

    /// Index behind the bracket group that starts at `open`, without a scan of the group.
    fn behind(&self, open: usize) -> Option<usize> {
        let close = self.partner(open).filter(|&close| close > open)?;
        Some(close + 1)
    }

    /// Index of the bracket that `close` closes.
    fn before(&self, close: usize) -> Option<usize> {
        self.partner(close).filter(|&open| open < close)
    }

    /// Index of the `<` that the `>` at `close` closes.
    fn before_types(&self, close: usize) -> Option<usize> {
        (close.saturating_sub(64)..close)
            .rev()
            .find(|&start| self.at(start) == "<" && self.behind_types(start) == Some(close + 1))
    }

    /// Calls of a local value: `let format = maker(); format(1)` runs what the value holds, never
    /// the function `format`. Each is bound over its own place, so the value keeps its type.
    fn held_calls(&self, scopes: &Scopes<'_>, facts: &Facts) -> Vec<Binding> {
        const BODIES: &[&str] = &["if", "while", "for", "switch", "catch", "else"];
        let mut calls = Vec::new();
        let mut locals = Locals::default();
        let mut depth = 0_usize;
        for at in 0..self.tokens.len() {
            let word = self.at(at);
            let before = at.checked_sub(1).map_or("", |before| self.at(before));
            match word {
                "(" | "[" => depth += 1,
                ")" | "]" => depth = depth.saturating_sub(1),
                "{" if locals.waits(BODIES, depth) => {
                    let choice = locals.waits(&["switch"], depth);
                    // `for row in rows {` binds `row` in its body.
                    let values = if locals.waits(&["for"], depth) {
                        locals
                            .blocks
                            .last_mut()
                            .map(|block| std::mem::take(&mut block.values))
                    } else {
                        None
                    };
                    locals.open(if choice { "case" } else { "{" }, depth);
                    for name in values.into_iter().flatten() {
                        locals.hold(name, at);
                    }
                }
                "{" => {
                    locals.open("{", depth);
                    let (names, end) = self.closure_names(at);
                    if self.at(end) == "in" {
                        for name in names {
                            locals.hold(self.at(name), end);
                        }
                    }
                }
                "}" => {
                    while let Some(block) = locals.blocks.pop() {
                        if matches!(block.word, "{" | "case") {
                            break;
                        }
                    }
                    if locals.waits(BODIES, depth)
                        && let Some(statement) = locals.blocks.pop()
                        && statement.word == "else"
                    {
                        // `guard let row = load() else { .. }` binds `row` behind it.
                        for name in statement.values {
                            locals.hold(name, at);
                        }
                    }
                }
                "else" if locals.waits(&["guard"], depth) => locals.renew("else"),
                "case" | "default" if before != "." && locals.waits(&["case"], depth) => {
                    locals.renew("case");
                }
                "if" | "guard" | "while" | "for" | "switch" | "catch"
                    if !matches!(before, "." | "#") && self.at(at + 1) != ":" =>
                {
                    // `repeat { .. } while more` has no body behind it.
                    if word != "while" || before != "}" || self.ends_line(at - 1) {
                        locals.open(word, depth);
                    }
                    let mut name = at + 1;
                    while matches!(self.at(name), "try" | "await" | "var") {
                        name += 1;
                    }
                    if word == "for"
                        && self.at(name + 1) == "in"
                        && let Some(block) = locals.blocks.last_mut()
                    {
                        block.values.push(self.at(name));
                    }
                }
                "let" | "var" if before != "." && self.is_word(at + 1) => {
                    let name = self.at(at + 1).trim_matches('`');
                    let local = scopes
                        .at(self.tokens[at].start as usize)
                        .is_some_and(|owner| {
                            let owner = &facts.symbols[owner as usize];
                            // A constant of a type is the scope of its own declaration.
                            !owner.kind().is_type()
                                && !(matches!(owner.kind(), SymKind::Const | SymKind::Var)
                                    && *owner.name == *name)
                        });
                    if local {
                        let condition = locals.waits(&["if", "guard", "while", "catch"], depth);
                        locals.hold(name, self.value_end(at + 2, condition));
                        if let Some(block) = locals.blocks.last_mut()
                            && block.word == "guard"
                        {
                            block.values.push(name);
                        }
                    }
                }
                _ if self.is_word(at)
                    && self.at(at + 1) == "("
                    && self.joined(at)
                    && !matches!(before, "." | "@" | "#" | "func")
                    && locals.holds(word.trim_matches('`'), at) =>
                {
                    let token = self.tokens[at];
                    let place = Some(token.start..token.end);
                    let held = facts::CLOSURE_TYPES.to_owned();
                    calls.push(self.binding(scopes, at, held, true, place));
                }
                _ => {}
            }
        }
        calls
    }

    /// Index behind the value of a declaration, from the token behind its name on. In a condition
    /// a `{` opens the body.
    fn value_end(&self, start: usize, condition: bool) -> usize {
        let operator = |index: usize| {
            matches!(
                self.at(index),
                "." | "?" | ":" | "+" | "-" | "*" | "/" | "&" | "|" | "=" | "<" | ">" | "as" | "is"
            )
        };
        let mut end = start;
        loop {
            match self.at(end) {
                "" | "," | ";" | "}" | ")" | "]" | "let" | "var" => return end,
                "{" | "else" if condition => return end,
                "(" | "[" | "{" => match self.behind(end) {
                    Some(behind) => end = behind,
                    None => return self.tokens.len(),
                },
                _ => end += 1,
            }
            // `a\n  .b`, `a\n  + b`, `a +\n  b`; `-b` on a new line begins a statement.
            let goes_on = operator(end)
                && (matches!(self.at(end), "." | "?") || !self.joined(end) || operator(end + 1))
                || end > start && operator(end - 1) && !self.joined(end - 2);
            if self.ends_line(end - 1) && !goes_on {
                return end;
            }
        }
    }

    /// The names of `case .pair(let row, at: let place)` and `case let .pair(row, _)` with what
    /// the case holds: in the branch of a `switch`, in the body of `if case .. = value {` and
    /// behind `guard case .. = value`.
    fn payloads(&self, at: usize, scopes: &Scopes<'_>, open: &[Open]) -> Vec<Binding> {
        let named = |at: usize| matches!(self.at(at), "let" | "var");
        let all = named(at + 1);
        let mut dot = at + 1 + usize::from(all);
        while self.is_word(dot) && self.at(dot + 1) == "." {
            dot += 1;
            if self.is_word(dot + 1) && self.at(dot + 2) == "." {
                dot += 1;
            }
        }
        let list = dot + 2;
        if self.at(dot) != "." || !self.is_word(dot + 1) || self.at(list) != "(" {
            return Vec::new();
        }
        let Some(end) = self.behind(list) else {
            return Vec::new();
        };
        let around = open.last();
        let block = around.and_then(|open| self.partner(open.at));
        let last = block.unwrap_or(self.tokens.len() - 1);
        let before = at.checked_sub(1).map_or("", |before| self.at(before));
        let (subject, until) = if matches!(before, "if" | "guard" | "while" | ",") {
            let value = (self.at(end) == "=").then(|| self.path(end + 1)).flatten();
            let Some((path, mut behind)) = value else {
                return Vec::new();
            };
            for _ in 0..16 {
                behind = self.value_end(behind, true);
                if !matches!(self.at(behind), "," | "let" | "var") {
                    break;
                }
                behind += 1;
            }
            let body = (self.at(behind) == "{").then(|| self.partner(behind));
            (path, body.flatten().unwrap_or(last))
        } else {
            let Some(path) = around.and_then(|open| open.subject.clone()) else {
                return Vec::new();
            };
            let mut index = end;
            while index < last {
                let next = match self.at(index) {
                    "(" | "[" | "{" => self.behind(index),
                    "default" if self.at(index + 1) == ":" => break,
                    "case"
                        if !matches!(self.at(index - 1), "if" | "guard" | "while" | "," | ".") =>
                    {
                        break;
                    }
                    _ => None,
                };
                index = next.unwrap_or(index + 1);
            }
            (path, index)
        };
        let range = self.tokens[end - 1].start..self.tokens[until.min(self.tokens.len() - 1)].start;
        let mut found = Vec::new();
        let (mut from, mut index, mut number) = (list + 1, list + 1, 0_usize);
        while index < end {
            match self.at(index) {
                "(" | "[" | "{" => {
                    index = self.behind(index).unwrap_or(end);
                    continue;
                }
                "," | ")" => {
                    let labeled = self.is_word(from) && self.at(from + 1) == ":";
                    let start = from + if labeled { 2 } else { 0 };
                    let name = start + usize::from(named(start));
                    if (all || name > start)
                        && name + 1 == index
                        && self.is_word(name)
                        && self.at(name) != "_"
                    {
                        let label = if labeled {
                            self.at(from).to_owned()
                        } else {
                            number.to_string()
                        };
                        let written = format!(
                            "{}{},{}case.{}.{label}x0",
                            facts::CHAIN_QUALIFIER_PREFIX,
                            subject.replace('.', ","),
                            facts::STEP_CLOSURE_PARAMETER,
                            self.at(dot + 1),
                        );
                        let range = Some(range.clone());
                        found.push(self.binding(scopes, name, written, false, range));
                    }
                    from = index + 1;
                    number += 1;
                }
                _ => {}
            }
            index += 1;
        }
        found
    }

    /// `guard let row = load(1) else`, `if let row = Row(1) {`: a plain call in a condition, which
    /// the readers leave out.
    fn condition_value(&self, at: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        let before = at.checked_sub(1)?;
        if !matches!(self.at(before), "if" | "guard" | "while" | ",") {
            return None;
        }
        let (path, end) = self.path(at + 3)?;
        let callee = path.strip_suffix("()").filter(|name| !name.contains('.'))?;
        if !matches!(self.at(end), "," | "{" | "else") && !self.ends_line(end - 1) {
            return None;
        }
        // The body of an `if` ends the name.
        let mut behind = end;
        for _ in 0..16 {
            behind = self.value_end(behind, true);
            if !matches!(self.at(behind), "," | "let" | "var") {
                break;
            }
            behind += 1;
        }
        let body =
            (self.at(behind) == "{").then(|| self.tokens[at + 1].start..self.closure(behind).end);
        let class = callee.starts_with(char::is_uppercase);
        let written = if class {
            callee.to_owned()
        } else {
            path.clone()
        };
        Some(self.binding(scopes, at + 1, written, class, body))
    }

    /// Index behind the `where` clause that begins at `start`.
    fn clause_end(&self, start: usize) -> usize {
        (start..self.tokens.len())
            .find(|&at| {
                matches!(self.at(at), "{" | "}" | ";")
                    || self.ends_line(at - 1)
                        && !matches!(self.at(at - 1), "," | ":" | "=" | "&" | "where")
                        && !matches!(self.at(at), "," | ":" | "=" | "&")
            })
            .unwrap_or(self.tokens.len())
    }

    /// The types in front of `==` in a clause, which no reader reports: `Element` of
    /// `where Element == S.Element`.
    fn equal_types(&self, clause: std::ops::Range<usize>, scopes: &Scopes<'_>) -> Vec<Ref> {
        clause
            .filter(|&at| {
                matches!(self.at(at), "where" | ",")
                    && self.is_word(at + 1)
                    && self.at(at + 2) == "="
                    && self.at(at + 3) == "="
            })
            .map(|at| {
                let token = self.tokens[at + 1];
                Ref {
                    kind: RefKind::Type,
                    name: self.at(at + 1).into(),
                    qualifier: None,
                    scope: scopes.at(token.start as usize),
                    line: token.line,
                    byte: token.start,
                    arity: NO_ARITY,
                }
            })
            .collect()
    }

    /// Adds one file-level identity with a line `byte<TAB>label:form,label:form` per call with a
    /// telling argument. Labels: `_` for none, `#` for the closure behind the brackets. Forms:
    /// `=Range` for a known type, `@row.name()` for a path of names and calls, `nil`, `->` for a
    /// closure, `"` and `1` for literals, `.name` and `.name()` for a member without its type,
    /// `[form]` for a list by its first element, `[:]` for a dictionary, `?` for anything else.
    /// `await` in front of them for a call that waits.
    /// The resolver tells overloads apart by them (`crate::resolve::swift_overloads`).
    fn arguments(&self, facts: &mut Facts) {
        let mut lines = String::new();
        let mut last_unawaited = 0;
        for reference in &facts.refs {
            if reference.kind != RefKind::Call || reference.arity > ARGUMENTS {
                continue;
            }
            let name = self
                .tokens
                .binary_search_by_key(&reference.byte, |token| token.start);
            let Ok(name) = name else { continue };
            let forms = (reference.arity > 0)
                .then(|| self.forms(name, usize::from(reference.arity)))
                .flatten();
            let forms = if self.is_awaited(name, last_unawaited) {
                Some(format!("await,{}", forms.unwrap_or_default()))
            } else {
                last_unawaited = name;
                forms
            };
            if let Some(forms) = forms {
                lines.push_str(&format!("{}\t{forms}\n", reference.byte));
            }
        }
        if !lines.is_empty() {
            let identity = SourceIdentity {
                kind: SourceIdentityKind::CallArguments,
                index: 0,
                identity: lines,
            };
            super::push_identity(facts, identity);
        }
    }

    /// Whether `await` stands in front of the call, or `async let row =`.
    fn is_awaited(&self, name: usize, last_unawaited: usize) -> bool {
        const LONGEST: usize = 128;
        // A later call's lookback starts no earlier. Its overlap with a negative
        // search cannot add an await. References can also arrive out of order.
        let mut start = name.saturating_sub(LONGEST);
        if last_unawaited <= name {
            start = start.max(last_unawaited);
        }
        for at in (start..name).rev() {
            match self.at(at) {
                "await" => return true,
                "{" | "}" | ";" => return false,
                "=" => return at > 2 && self.at(at - 2) == "let" && self.at(at - 3) == "async",
                _ => {}
            }
            // A chain goes on behind the end of a line.
            if self.ends_line(at) && self.at(at + 1) != "." && !matches!(self.at(at), "(" | ",") {
                return false;
            }
        }
        false
    }

    /// The forms of the arguments of the call whose name is the token at `name`.
    fn forms(&self, name: usize, arity: usize) -> Option<String> {
        let mut at = name + 1;
        if self.at(at) == "<" {
            at = self.behind_types(at)?;
        }
        let mut forms: Vec<String> = Vec::with_capacity(arity);
        if self.at(at) == "(" && self.joined(at - 1) {
            let end = self.behind(at)?;
            // `Disposables.create(with:)` names a function by its labels. Reject ordinary
            // calls before walking their contents, which can include deeply nested calls.
            if self.at(end - 2) == ":" {
                let labels = (at + 1..end - 1).step_by(2);
                let label = |at| self.is_word(at) && self.at(at + 1) == ":";
                if labels.clone().all(label) {
                    let mut named = String::new();
                    for at in labels {
                        if !named.is_empty() {
                            named.push(',');
                        }
                        named.push_str(self.at(at).trim_matches('`'));
                        named.push_str(":?");
                    }
                    return Some(named);
                }
            }
            let (mut from, mut index) = (at + 1, at + 1);
            while index < end {
                match self.at(index) {
                    "(" | "[" | "{" => {
                        index = self.behind(index)?;
                        continue;
                    }
                    "," | ")" => {
                        if index > from {
                            forms.push(self.labeled(from, index));
                        }
                        from = index + 1;
                    }
                    _ => {}
                }
                index += 1;
            }
            at = end;
        }
        // `rows.each(1) { .. } last: { .. }`
        while forms.len() < arity {
            let label = if self.at(at) == "{" {
                "#"
            } else if self.is_word(at) && self.at(at + 1) == ":" && self.at(at + 2) == "{" {
                at += 2;
                self.at(at - 2)
            } else {
                return None;
            };
            forms.push(format!("{label}:->"));
            at = self.behind(at)?;
        }
        let telling = forms.iter().any(|form| form != "_:?");
        (forms.len() == arity && telling).then(|| forms.join(","))
    }

    /// `at:form` of `at: value`.
    fn labeled(&self, from: usize, to: usize) -> String {
        if self.is_word(from) && self.at(from + 1) == ":" {
            let label = self.at(from).trim_matches('`');
            return format!("{label}:{}", self.form(from + 2, to));
        }
        format!("_:{}", self.form(from, to))
    }

    fn form(&self, from: usize, to: usize) -> String {
        self.known_form(from, to).unwrap_or_else(|| "?".to_owned())
    }

    /// What the text alone tells about the value between two tokens.
    fn known_form(&self, from: usize, to: usize) -> Option<String> {
        let from = from + usize::from(self.at(from) == "&");
        let last = to.checked_sub(1).filter(|&last| last >= from)?;
        let first = self.at(from);
        if first == "{" {
            return (self.behind(from) == Some(to)).then(|| "->".to_owned());
        }
        if first == "[" && self.behind(from) == Some(to) {
            return self.list_form(from + 1, last);
        }
        let text = |index: usize| matches!(self.tokens[index].kind, Tok::Str | Tok::RawStr);
        // A string with values in it has a token on both sides of each.
        if text(from) && text(last) {
            return Some("\"".to_owned());
        }
        if from == last {
            match first {
                "nil" => return Some("nil".to_owned()),
                "true" | "false" => return Some("=Bool".to_owned()),
                _ if self.tokens[from].kind == Tok::Number => {
                    let whole = !first.contains('.');
                    return Some(if whole { "1" } else { "1.5" }.to_owned());
                }
                _ => {}
            }
        }
        let Some(operator) = self.operator_form(from, to) else {
            return self.first_form(from, to);
        };
        if let Some(form) = operator {
            return Some(form.to_owned());
        }
        if first == "." && self.is_word(from + 1) {
            let name = self.at(from + 1).trim_matches('`');
            if from + 2 == to {
                return Some(format!(".{name}"));
            }
            let called = matches!(self.at(from + 2), "(" | "{");
            return (called && self.behind(from + 2) == Some(to)).then(|| format!(".{name}()"));
        }
        let (path, end) = self.path(from)?;
        if end == to {
            return Some(format!("@{path}"));
        }
        // `rows[1 ..< 3]`; one element has no form of its own.
        let slice = self.at(end) == "["
            && self.behind(end) == Some(to)
            && self.operator_form(end + 1, last).flatten() == Some("=Range");
        slice.then(|| "=ArraySlice".to_owned())
    }

    /// The form of `first + second` and of `test ? first : second`: a sum of lists or texts has
    /// the type of its first part (`+` behind a path), a choice that of its first value.
    fn first_form(&self, from: usize, to: usize) -> Option<String> {
        let (mut index, mut start, mut sum, mut mixed) = (from, from, None, false);
        while index < to {
            match self.at(index) {
                "(" | "[" | "{" => {
                    index = self.behind(index)?;
                    continue;
                }
                "?" if index > from && !self.joined(index - 1) => {
                    if start > from || self.at(index + 1) == "?" {
                        return None;
                    }
                    start = index + 1;
                }
                ":" if start > from => {
                    let form = self.known_form(start, index)?;
                    return form.starts_with(['[', '"', '@', '=', '.']).then_some(form);
                }
                "+" if !self.joined(index) => sum = sum.or(Some(index)),
                "as" | "-" | "*" | "/" | "<" | ">" | "=" | "&" | "|" => mixed = true,
                "." if self.at(index + 1) == "." => mixed = true,
                _ => {}
            }
            index += 1;
        }
        let form = self.known_form(from, sum.filter(|_| start == from && !mixed)?)?;
        match form.as_bytes().first()? {
            b'[' | b'"' | b'=' => Some(form),
            b'@' => Some(format!("{form}+")),
            _ => None,
        }
    }

    /// The form of a list by its first element.
    fn list_form(&self, from: usize, end: usize) -> Option<String> {
        let (mut index, mut first) = (from, end);
        while index < end {
            match self.at(index) {
                "(" | "[" | "{" => {
                    index = self.behind(index)?;
                    continue;
                }
                // `[a ? b : c]`
                "?" if !self.joined(index - 1) => return None,
                ":" => return Some("[:]".to_owned()),
                "," => {
                    first = index;
                    break;
                }
                _ => {}
            }
            index += 1;
        }
        if first == from {
            return Some("[]".to_owned());
        }
        // A list of lists tells enough; deep nesting would cost the stack.
        if self.at(from) == "[" {
            return Some("[?]".to_owned());
        }
        Some(format!("[{}]", self.form(from, first)))
    }

    /// The type that an operator outside of brackets gives; the outer `None` for a value whose
    /// type two sides decide.
    fn operator_form(&self, from: usize, to: usize) -> Option<Option<&'static str>> {
        let mut found = (self.at(from) == "!").then_some("=Bool");
        let mut index = from;
        while index < to {
            match self.at(index) {
                "(" | "[" | "{" => {
                    index = self.behind(index)?;
                    continue;
                }
                // `a ?? b`, `a ? b : c`; `a?.b` has no space.
                "?" if index > from && !self.joined(index - 1) => return None,
                "as" => return None,
                "." if self.at(index + 1) == "." && self.joined(index) => {
                    let half = self.at(index + 2) == "<";
                    found = Some(if half { "=Range" } else { "=ClosedRange" });
                    index += 2;
                }
                "=" | "!" if self.at(index + 1) == "=" && self.joined(index) => {
                    found = Some("=Bool");
                    index += 1;
                }
                "&" | "|" if self.at(index + 1) == self.at(index) => found = Some("=Bool"),
                "<" | ">" if index > from && !self.joined(index - 1) => found = Some("=Bool"),
                "+" | "-" | "*" | "/" if found.is_none() && !self.joined(index) => {
                    let number = |index: usize| {
                        let token = self.tokens.get(index);
                        token.is_some_and(|token| token.kind == Tok::Number)
                    };
                    // `index + 1`
                    if number(index + 1) && !self.at(index + 1).contains('.') {
                        found = Some("1");
                    } else {
                        return None;
                    }
                }
                _ => {}
            }
            index += 1;
        }
        Some(found)
    }

    /// The type of the property whose `var` or `let` is at `at`, written or created.
    fn property_type(&self, at: usize) -> Option<String> {
        let list = (self.at(at + 2) == ":")
            .then(|| self.list_type(at + 3))
            .flatten();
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
        list.or_else(|| written.map(type_name))
            .filter(|name| !name.is_empty())
    }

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
            let Some(written) = self.property_type(at) else {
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
            let known = group
                .names
                .iter()
                .position(|known| known.text() == Some(name));
            match known {
                // The readers keep `ArraySlice` of `ArraySlice<Row>`.
                Some(at) if written.starts_with(facts::FULL_TYPE_PREFIX) => {
                    group.types[at] = written;
                }
                Some(_) => {}
                None => {
                    group.names.push(FieldName::Text(name.to_owned()));
                    group.types.push(written);
                }
            }
        }
    }

    /// Whether the `(` at `open` begins the parameters of a `func` or an `init`.
    fn takes_parameters(&self, open: usize) -> bool {
        let mut name = open.wrapping_sub(1);
        if self.at(name) == ">"
            && let Some(start) = self.before_types(name)
        {
            name = start.wrapping_sub(1);
        }
        if matches!(self.at(name), "?" | "!") {
            name = name.wrapping_sub(1);
        }
        let before = self.at(name.wrapping_sub(1));
        before == "func" || self.at(name) == "init" && before != "."
    }

    /// `type:[Row]` for the list or dictionary type at `start`.
    fn list_type(&self, start: usize) -> Option<String> {
        if matches!(
            self.at(start),
            "Array" | "ArraySlice" | "ContiguousArray" | "Set"
        ) && self.at(start + 1) == "<"
        {
            let end = self.behind_types(start + 1)?;
            let item = self.spelled(start + 2, end - 1)?;
            let plain = self.at(end) != "." && !item.contains('\n');
            // A slice and a set are no `[Row]`: overloads tell them apart.
            let written = match self.at(start) {
                kind @ ("ArraySlice" | "Set") => format!("{kind}<{item}>"),
                _ => format!("[{item}]"),
            };
            return plain.then(|| format!("{}{written}", facts::FULL_TYPE_PREFIX));
        }
        if self.at(start) != "[" {
            return None;
        }
        let written = self.spelled(start, self.behind(start)?)?;
        (!written.contains('\n')).then(|| format!("{}{written}", facts::FULL_TYPE_PREFIX))
    }

    /// `Row` for the type `Row?` at `start`; the readers bind a plain type themselves.
    fn optional_type(&self, start: usize) -> Option<String> {
        let start = start + usize::from(matches!(self.at(start), "any" | "some"));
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
        (matches!(self.at(end), "?" | "!") && self.joined(end - 1))
            .then(|| self.spelled(start, end))
            .flatten()
            .map(type_name)
    }

    /// The type that the text of a value states: `[Row]()`, `1 ... 3`, `"text"`.
    fn made(&self, start: usize) -> Option<String> {
        if let Some(list) = self.list_type(start)
            && self.behind(start).is_some_and(|end| self.at(end) == "(")
        {
            return Some(list);
        }
        let mut end = start;
        loop {
            match self.at(end) {
                "" | "," | ";" | "{" | "}" | ")" | "]" | "else" | "let" | "var" => break,
                "(" | "[" => end = self.behind(end)?,
                _ => end += 1,
            }
            if self.ends_line(end - 1) && !matches!(self.at(end - 1), "." | "<" | "=") {
                break;
            }
        }
        let form = self.known_form(start, end)?;
        match form.as_str() {
            "\"" => Some("String".to_owned()),
            "1" if end == start + 1 => Some("Int".to_owned()),
            list if list.starts_with('[') && list != "[:]" => Some("Array".to_owned()),
            _ => form.strip_prefix('=').map(str::to_owned),
        }
    }

    /// The names of `where Value: Flagged, Rows.Item: Row & Cell, Self == Page` with what each
    /// has to be, behind the place of the name.
    fn constraints(
        &self,
        clause: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (usize, String, String)> {
        clause
            .filter(|&at| matches!(self.at(at), "where" | ",") && self.is_word(at + 1))
            .filter_map(|at| {
                // `Item` or `Rows.Item`
                let mut end = at + 2;
                while self.at(end) == "." && self.is_word(end + 1) {
                    end += 2;
                }
                let written = match (self.at(end), self.at(end + 1)) {
                    (":", _) => end + 1,
                    ("=", "=") => end + 2,
                    _ => return None,
                };
                let name = self.spelled(at + 1, end)?;
                Some((at + 1, name.to_owned(), self.bounds(written)))
            })
    }

    /// `Row&Cell` of the constraint `Row & Cell` at `start`.
    fn bounds(&self, start: usize) -> String {
        let (mut names, mut at) = (Vec::new(), start);
        while let Some(written) = self.written_type(at) {
            names.push(type_name(written));
            while self.is_word(at) || self.at(at) == "." {
                at += 1;
                if self.at(at) == "<" {
                    at = self.behind_types(at).unwrap_or(at + 1);
                }
            }
            if self.at(at) != "&" {
                break;
            }
            at += 1;
        }
        names.join("&")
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

    /// The dot of `.named(` whose bracket is at `open`, where no value stands in front.
    fn implicit_call(&self, open: usize) -> Option<usize> {
        let dot = open.checked_sub(2)?;
        let value = |at: usize| self.is_word(at) || matches!(self.at(at), ")" | "]" | "?" | "!");
        let alone = dot
            .checked_sub(1)
            .is_none_or(|before| !value(before) || !self.joined(before));
        (self.at(dot) == "." && self.is_word(dot + 1) && alone).then_some(dot)
    }

    /// `type:Row`, `of:self.name`, `argument:show#label`, `within:named#0;result` for an argument
    /// of `.named(..)` that stands at another place, or `result`.
    fn place(&self, dot: usize, open: &[Open]) -> String {
        let before = self.choice(dot - 1).unwrap_or(dot - 1);
        let last = open.last();
        if matches!(self.at(before), "[" | ",")
            && let Some(item) = last.and_then(|open| open.item.as_ref())
        {
            return item.clone();
        }
        let of = |path: String| format!("of:{path}");
        // `row.name ?? .none`
        if self.at(before) == "?" && before > 1 && self.at(before - 1) == "?" {
            return self.value_before(before - 2).map_or_else(String::new, of);
        }
        match self.at(before) {
            "case" => {
                return last
                    .and_then(|open| open.subject.as_ref())
                    .map_or_else(String::new, |subject| format!("of:{subject}"));
            }
            "return" | "{" => {
                let gives = open.iter().rev().find_map(|open| open.gives.clone());
                return gives.unwrap_or_else(|| "result".to_owned());
            }
            "in" => return "result".to_owned(),
            "=" => {
                // `a == .b`, `a != .b`
                let compared = before > 0
                    && matches!(self.at(before - 1), "=" | "!")
                    && self.joined(before - 1);
                let Some(left) = before.checked_sub(if compared { 2 } else { 1 }) else {
                    return String::new();
                };
                let place = if compared {
                    String::new()
                } else {
                    self.left(left)
                };
                if !place.is_empty() {
                    return place;
                }
                return self.value_before(left).map_or_else(String::new, of);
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
        if let Some(outer) = last.and_then(|last| self.implicit_call(last.at))
            && open.len() > 1
            && open.len() < DEEPEST
        {
            let argument = last.map_or(0, |last| last.argument);
            let label = if self.at(before) == ":" && before > 0 && self.is_word(before - 1) {
                self.at(before - 1).to_owned()
            } else {
                argument.to_string()
            };
            let around = self.place(outer, &open[..open.len() - 1]);
            if !around.is_empty() {
                return format!("within:{}#{label};{around}", self.at(outer + 1));
            }
        }
        if self.at(before) == ","
            && let Some(subject) = last.and_then(|open| open.subject.as_ref())
        {
            return format!("of:{subject}");
        }
        String::new()
    }

    /// The type of `var first: Row {`, whose body starts at `open`.
    fn property_before(&self, open: usize) -> Option<String> {
        /// Longer than a type that anybody writes for a property.
        const LONGEST: usize = 24;
        let from = open.saturating_sub(LONGEST);
        let mut colon = (from..open).rev().take_while(|&at| {
            self.is_word(at) || matches!(self.at(at), "." | "<" | ">" | "[" | "]" | "?" | ":" | ",")
        });
        // The nearest one: `var above: Row?` can stand in front.
        let colon = colon.find(|&at| self.at(at) == ":" && at > 1 && self.at(at - 2) == "var")?;
        let written = self.written_type(colon + 1)?;
        Some(type_name(written))
    }

    /// What stands in front of `wide ? .long : .short` where one of its marks is at `mark`: the
    /// `return`, `=`, bracket, comma or label.
    fn choice(&self, mark: usize) -> Option<usize> {
        let asks = |at: usize| self.at(at) == "?" && at > 0 && !self.joined(at - 1);
        let labels = |at: usize| {
            self.at(at) == ":"
                && at > 1
                && self.is_word(at - 1)
                && matches!(self.at(at - 2), "(" | "," | "[")
        };
        let nothing = asks(mark) && self.at(mark - 1) == "?";
        if nothing || !asks(mark) && (self.at(mark) != ":" || labels(mark)) {
            return None;
        }
        /// Longer than a condition that anybody writes; a chain of thousands is read once each.
        const FARTHEST: usize = 256;
        let mut asked = asks(mark);
        let mut at = mark;
        for _ in 0..FARTHEST {
            at = at.checked_sub(1)?;
            let compares = |at: usize| {
                self.at(at + 1) == "=" && self.joined(at)
                    || at > 0
                        && matches!(self.at(at - 1), "=" | "!" | "<" | ">")
                        && self.joined(at - 1)
            };
            match self.at(at) {
                ")" | "]" | "}" => at = self.before(at)?,
                "=" if compares(at) => {}
                "return" | "=" | "{" | "in" | "(" | "[" | "," => return asked.then_some(at),
                ":" if labels(at) => return asked.then_some(at),
                "?" => asked |= asks(at),
                "case" | "default" | ";" => return None,
                _ => {}
            }
        }
        None
    }

    /// The place that tells the type of the elements of the list literal at `open`; nothing for
    /// an index.
    fn items(&self, open: usize, around: &[Open]) -> Option<String> {
        let before = open.checked_sub(1);
        if before.is_some_and(|before| {
            let value = self.is_word(before) || matches!(self.at(before), ")" | "]" | "?" | "!");
            value && self.joined(before)
        }) {
            return None;
        }
        // `[.short, .long].contains(name)`
        let behind = self.behind(open)?;
        if self.at(behind) == "." && self.at(behind + 1) == "contains" && self.at(behind + 2) == "("
        {
            let (path, end) = self.path(behind + 3)?;
            if self.at(end) == ")" {
                return Some(format!("of:{path}"));
            }
            let indexed =
                self.at(end) == "[" && self.behind(end).is_some_and(|end| self.at(end) == ")");
            return indexed.then(|| format!("of:{path}[]"));
        }
        // `let names: [Name] = [.short]`
        let before = before?;
        if self.at(before) == "="
            && let Some(last) = before.checked_sub(1)
            && self.at(last) == "]"
            && let Some(start) = self.before(last)
            && self.at(start.wrapping_sub(1)) == ":"
        {
            return Some(format!("item:type:{}", self.spelled(start, last + 1)?));
        }
        let place = self.place(open, around);
        (!place.is_empty()).then(|| format!("item:{place}"))
    }

    /// The value that ends at `end`: `a.b()[]` of `a.b(1)[2]`, `a[..]` of a part of a list.
    fn value_before(&self, end: usize) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut at = end;
        loop {
            let mut marks = String::new();
            loop {
                match self.at(at) {
                    "?" | "!" => {}
                    ")" => {
                        marks.insert_str(0, "()");
                        at = self.before(at)?;
                    }
                    "]" => {
                        let open = self.before(at)?;
                        let index = self.operator_form(open + 1, at).flatten();
                        let part = index.is_some_and(|form| form.ends_with("Range"));
                        marks.insert_str(0, if part { "[..]" } else { "[]" });
                        at = open;
                    }
                    ">" => at = self.before_types(at)?,
                    _ => break,
                }
                at = at.checked_sub(1)?;
            }
            if !self.is_word(at) {
                return None;
            }
            parts.push(format!("{}{marks}", self.at(at).trim_matches('`')));
            match at.checked_sub(1) {
                Some(dot) if self.at(dot) == "." => at = dot.checked_sub(1)?,
                _ => break,
            }
        }
        parts.reverse();
        Some(parts.join("."))
    }

    /// What stands left of an `=`: a declared type, or a value.
    fn left(&self, end: usize) -> String {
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
        if start > 0 && self.at(start - 1) == ":" {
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
        let mut count = 1_u8;
        let mut index = open + 1;
        while index < end - 1 {
            match self.at(index) {
                "(" | "[" | "{" => {
                    index = self.behind(index).unwrap_or(index + 1);
                    continue;
                }
                "," => count = count.saturating_add(1),
                _ => {}
            }
            index += 1;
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
                && matches!(self.at(end), "(" | ".")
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
            // `rows[1].name`; `rows[1...].first` of a part, which `prefix` gives as well.
            if self.at(index) == "["
                && self.joined(index - 1)
                && let Some(behind) = self.behind(index)
                && self.at(behind) == "."
                && self.is_word(behind + 1)
            {
                let range = self.operator_form(index + 1, behind - 1).flatten();
                let part = range.is_some_and(|form| form.ends_with("Range"));
                path.push_str(if part { ".prefix()" } else { "[]" });
                index = behind;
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
        let ends = |end: usize| {
            matches!(self.at(end), "" | "," | ";" | ")" | "}" | "else" | "{")
                || self.ends_line(end - 1)
        };
        // `let row = store.rows[1]`
        if self.at(end) == "["
            && let Some(behind) = self.behind(end).filter(|&behind| ends(behind))
        {
            let range = self.operator_form(end + 1, behind - 1).flatten();
            // A part of a list is an `ArraySlice`, as `prefix` gives one.
            if range.is_some_and(|form| form.ends_with("Range")) {
                return Some((format!("{}{path}.prefix()", facts::TYPEOF_PREFIX), false));
            }
            return Some((format!("{}{path}[]", facts::TYPEOF_PREFIX), false));
        }
        // `let all = rows + [last]` is a list like the first one.
        if self.at(end) == "+" && self.at(end + 1) == "[" && self.behind(end + 1).is_some_and(ends)
        {
            return Some((format!("{}{path}", facts::TYPEOF_PREFIX), false));
        }
        // `let row = first`, no `let row = row`
        if ends(end)
            && end == start + 1
            && self.at(start) != "nil"
            && self.at(start.wrapping_sub(2)) != self.at(start)
        {
            return Some((format!("{}{path}", facts::TYPEOF_PREFIX), false));
        }
        let done = ends(end);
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
        Some(types.join(","))
    }

    /// Whether the `{` at `brace` begins the body of a statement or declaration: a word of one
    /// stands in front of it on its line.
    fn opens_body(&self, brace: usize) -> bool {
        if let Some(&known) = self.bodies.borrow().get(&brace) {
            return known;
        }
        let found = self.find_body(brace);
        self.bodies.borrow_mut().insert(brace, found);
        found
    }

    fn find_body(&self, brace: usize) -> bool {
        /// Tokens and brackets of one line that are looked through.
        const LONGEST: usize = 1024;
        let line = self.tokens[brace].line;
        let (mut depth, mut assigned) = (0_i32, false);
        let mut index = brace;
        for _ in 0..LONGEST {
            if index == 0 {
                break;
            }
            index -= 1;
            // A closed bracket is passed at once.
            if let Some(open) = self.before(index).filter(|&open| open < index) {
                index = open;
                if self.tokens[index].line < line {
                    return false;
                }
                continue;
            }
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
                    // `rows.find(if: {` takes a closure under a label.
                    if depth == 0 && self.at(index + 1) != ":" =>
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
        let (names, end) = self.closure_names(brace);
        // `$0` needs no names.
        let implicit = self.at(end) != "in";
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
            // `rows.each { row in`, `Rule { row in`
            _ if self.is_word(before)
                && before > 0
                && (self.at(before - 1) == "."
                    || self.is_called(before)
                    || !implicit
                        && self
                            .at(before)
                            .starts_with(|ch: char| ch.is_ascii_uppercase()))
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

    /// The `{` of a loop whose list ends at a token: `for row in rows where row.old {`.
    fn loop_body(&self, end: usize) -> Option<usize> {
        const LONGEST: usize = 64;
        match self.at(end) {
            "{" => Some(end),
            "where" => (end..end + LONGEST).find(|&at| self.at(at) == "{"),
            _ => None,
        }
    }

    /// Whether a word in front of a closure is a function of its own: `each { row in`.
    fn is_called(&self, name: usize) -> bool {
        !matches!(
            self.at(name),
            "async"
                | "await"
                | "case"
                | "catch"
                | "default"
                | "defer"
                | "didSet"
                | "do"
                | "else"
                | "get"
                | "in"
                | "is"
                | "as"
                | "nil"
                | "repeat"
                | "return"
                | "self"
                | "set"
                | "super"
                | "throws"
                | "try"
                | "where"
                | "willSet"
        ) && self.at(name).starts_with(char::is_lowercase)
    }

    /// The names behind the `{` of a closure and the index behind them, where `in` follows if they
    /// are its parameters. `{ [weak self] row in` stays unread.
    fn closure_names(&self, brace: usize) -> (Vec<usize>, usize) {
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
        (names, at)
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
    /// Of a long chain the last names stand behind `?`: the call in front of each one is kept
    /// on its own.
    fn callee(&self, open: usize) -> Option<String> {
        const LONGEST: usize = 24;
        let mut parts: Vec<String> = Vec::new();
        let mut end = open;
        loop {
            let mut name = end.checked_sub(1)?;
            let mut call = false;
            while end != open && matches!(self.at(name), "?" | "!") {
                name = name.checked_sub(1)?;
            }
            let mut index = "";
            if end != open && self.at(name) == "]" {
                name = self.before(name)?.checked_sub(1)?;
                index = "[]";
            }
            // `rows.map { $0.page }.filter {`
            if end != open && self.at(name) == "}" {
                name = self.before(name)?.checked_sub(1)?;
                call = true;
            }
            if end != open && self.at(name) == ")" {
                name = self.before(name)?.checked_sub(1)?;
                call = true;
            }
            if self.at(name) == ">" {
                name = self.before_types(name)?.checked_sub(1)?;
            }
            if !self.is_word(name)
                || matches!(
                    self.at(name),
                    "if" | "while" | "for" | "switch" | "return" | "guard" | "case" | "in" | "func"
                )
            {
                return None;
            }
            parts.push(format!(
                "{}{}{index}",
                self.at(name),
                if call { "()" } else { "" }
            ));
            if parts.len() == LONGEST {
                parts.truncate(1);
                parts.push("?".to_owned());
                break;
            }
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
            (
                "rows.find(if: { $0.a })",
                &["$0 silphscope:chain:rows,find,#argifx0"],
            ),
            (
                "rows.suffix(1, while: { a in a.b })",
                &["a silphscope:chain:rows,suffix,#argwhilex0"],
            ),
            (
                "func f(a: () -> Void, b: ((_ c: (Row) -> Void) -> Void)?) {}",
                &["a silphscope:closure:?", "b silphscope:closure:?"],
            ),
            (
                "protocol P { associatedtype A: Row & b.Cell<Int>\n  associatedtype B }",
                &["associatedtype A Row&b.Cell", "associatedtype B "],
            ),
            (
                "extension Box where Value: Row & Cell, Key.Part: Row, Key: Hold { }",
                &[
                    "where Value Row&Cell",
                    "where Key.Part Row",
                    "where Key Hold",
                    "extension Box",
                ],
            ),
            ("guard let a = b.c as? Row else { }", &["a Row"]),
            (
                "guard let a = load(1), let b = Row(2) else { }",
                &["a load()", "b Row"],
            ),
            (
                "let a = [b(1)] + c\nlet d = e ? [f] : []\nlet g = h + [i]",
                &["a Array", "d Array", "g typeof:h"],
            ),
            ("for a in b.c(1).d() { }", &["a typeof:b.c().d().first"]),
            ("let a = b.c + 1", &[]),
            ("let a = load()", &[]),
            (
                "var rows: [Row]\nfor a in rows { }",
                &["rows type:[Row]", "a Row"],
            ),
            ("func rows() -> [Row]\nlet a = x.rows().first", &["a Row"]),
            (
                "var rows: [Row]\nrows.map { a in a.b }",
                &["rows type:[Row]", "a Row"],
            ),
            (
                "var rows: Set<Row>\nx.rows.first(where: { $0.b })",
                &["rows type:Set<Row>", "$0 Row"],
            ),
            (
                "var rows: [String: Row]\nfor a in rows { }",
                &["rows type:[String: Row]"],
            ),
            (
                "var rows: [Row]\nvar rows: [Cell]\nfor a in rows { }",
                &["rows type:[Row]", "rows type:[Cell]"],
            ),
            (
                "let a = b.c[1]\nlet d = 1 ... 3\nlet e = [Row]()",
                &["a typeof:b.c[]", "d ClosedRange", "e type:[Row]"],
            ),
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
            ("if a.b[1] == .none { }", &["Value none of:a.b[]"]),
            (
                "if a.last(1)?.b != .none { }",
                &["Value none of:a.last().b"],
            ),
            ("a ?? .none", &["Value none of:a"]),
            (
                "a = [.b(1), .c]",
                &["Call b item:of:a", "Value c item:of:a"],
            ),
            ("let a: [Name] = [.b]", &["Value b item:type:[Name]"]),
            ("return [.b]", &["Value b item:result"]),
            (
                "[.b, .c].contains(a.d)",
                &["Value b of:a.d", "Value c of:a.d"],
            ),
            (
                "a.b[1].contains(.c)",
                &["Value c argument:a.b[].contains#0"],
            ),
            ("a?.b; a.b; 1.5; x\n  .c()", &[]),
        ] {
            assert_eq!(read(code).1, expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let proof = crate::extract::proven::Proof::for_gate_stress();
        if proof.holds() {
            return;
        }
        // Damaged text costs time in proportion to its length and no stack.
        for piece in [
            "extension a ",
            "extension a {",
            "a(",
            "[",
            "f([",
            "let a = ",
        ] {
            assert_eq!(
                read(&piece.repeat(20_000)).1,
                Vec::<String>::new(),
                "{piece}"
            );
        }
        let started = std::time::Instant::now();
        for piece in [
            "a.map { b in ",
            "a.map { $0.b }.",
            "a.b { $0 + $1 }",
            "a.map(\\.b).",
            "let a = [B(), ",
            "let a = (B(), ",
            "a: [",
            "a: (B) -> ",
            "for a in b { ",
            "for (a, b) in c { ",
            "a { b in ",
            "case .a(let b): ",
        ] {
            read(&piece.repeat(20_000));
        }
        assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
        let code = "func f(a: Name = .b) -> [Row] { switch try? a?.b(<c>) { case .d(let e), .f: rows.map({ (x) in .init(y: .z) }) } guard let g = h.i as? J<K> else { } }";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
        proof.keep();
    }
}
