//! Lua: the methods that a file makes under a computed name, `Date[c] = function(self) .. end`, as
//! far as the file states the names: in a loop over a list, or in a function that gets the list.

mod handed;

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Tok, Token};
use super::fast::lua::is_keyword;
use super::fast::lua_tokens;
use super::lang::lua::calls_method;
use super::token_text::TokenText;
use crate::domain::facts::{self, Facts, Import, RefKind, SourceIdentityKind, SymKind, Symbol};
use crate::domain::hash::{FastMap, FastSet};
use smallvec::SmallVec;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Steps of the evaluation in one file, so that no source makes it slow.
const STEPS: usize = 50_000;
const DEPTH: usize = 12;
/// Bytes between the brackets of `require(path .. ".rows")`.
const LONGEST_PATH: usize = 256;

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    mark_methods(source, facts);
    handed::add(source, spans, facts);
    modules_beside(source, facts);
    let computed = memchr::memmem::find_iter(source.as_bytes(), b"function").any(|at| {
        source[..at]
            .trim_end()
            .strip_suffix('=')
            .is_some_and(|left| left.trim_end().ends_with(']'))
    });
    let functions = |text: &[u8]| memchr::memmem::find(source.as_bytes(), text).is_some();
    let set = functions(b"rawset");
    let made: FastSet<String> = facts
        .source_identity(SourceIdentityKind::LuaTables, 0)
        .filter(|_| functions(b"= function") || functions(b"=function"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (table, rest) = line.split_once('\t')?;
            rest.starts_with("m\t").then(|| table.to_owned())
        })
        .collect();
    if computed || set || !made.is_empty() {
        let (values, scopes) = (Values::new(source), Scopes::new(spans));
        values.methods(&scopes, facts);
        if !made.is_empty() {
            values.class_functions(&made, &scopes, facts);
        }
    }
}

/// `require(path .. ".rows")` loads the file beside this one.
fn modules_beside(source: &str, facts: &mut Facts) {
    let known = facts.imports.len();
    for at in memchr::memmem::find_iter(source.as_bytes(), b"require") {
        let rest = &source[at + "require".len()..];
        let end = rest
            .bytes()
            .take(LONGEST_PATH)
            .position(|byte| byte == b')');
        let end = end.map_or(0, |end| end + 1);
        let whole = !source[..at].ends_with(|ch: char| ch.is_alphanumeric() || "_.:".contains(ch));
        if let Some(module) = super::lang::lua::beside(source, &rest[..end]).filter(|_| whole) {
            facts.imports.push(Import {
                spec: format!("~{module}").into(),
                line: source[..at].matches('\n').count() as u32 + 1,
                ..Import::default()
            });
        }
    }
    if facts.imports.len() > known {
        super::engine::sort_imports(&mut facts.imports);
    }
}

/// Tells `row:open()`, which hands over the object, from `rows.open()`.
fn mark_methods(source: &str, facts: &mut Facts) {
    for reference in &mut facts.refs {
        let Some(receiver) = reference
            .qualifier
            .filter(|_| reference.kind == RefKind::Call)
        else {
            continue;
        };
        if !calls_method(source.as_bytes(), reference.byte as usize) {
            continue;
        }
        let prefix = facts::LUA_LOCAL_PREFIX;
        let marked = match receiver.as_str().strip_prefix(prefix) {
            Some(value) => format!("{prefix}:{value}"),
            None => format!("{prefix}?{receiver}"),
        };
        reference.qualifier = Some(marked.into());
    }
}

struct Function<'t> {
    name: Option<&'t str>,
    /// Where the values behind its `return`s start.
    returned: Vec<usize>,
}

/// What a name holds; the numbers are tokens where an expression starts.
#[derive(Clone, Copy)]
enum Held {
    Value(usize),
    /// `for _, name in ipairs(list)`
    Element(usize),
    /// `for name in pairs(list)`
    Key(usize),
    /// A function and the position of the parameter.
    Parameter(usize, usize),
    Unknown,
}

/// A name between two tokens.
struct Bound {
    from: usize,
    end: usize,
    held: Held,
}

/// An expression, and the call that gives the parameters of the function around it: the function
/// and the token that opens the arguments.
#[derive(Clone, Copy)]
struct Place {
    at: usize,
    call: Option<(usize, usize)>,
}

enum Value<'t> {
    Text(&'t str),
    Table(Place),
}

/// What stands in a table or between the brackets of a call: where the values without a key and
/// the keys start.
#[derive(Default)]
struct Items {
    values: Vec<usize>,
    keys: Vec<usize>,
}

struct Values<'t> {
    words: TokenText<'t>,
    /// The token that closes a bracket or a block, per opening one.
    ends: FastMap<usize, usize>,
    /// The token that opens a bracket, per closing one.
    opens: FastMap<usize, usize>,
    bounds: FastMap<&'t str, Vec<Bound>>,
    functions: Vec<Function<'t>>,
    named: FastMap<&'t str, Vec<usize>>,
    /// The tokens that open the arguments of the calls of a plain name.
    calls: FastMap<&'t str, Vec<usize>>,
    /// The names that get another value without `local`, and whether one is no function.
    assigned: FastMap<&'t str, bool>,
    /// Every table and call is read once.
    items: RefCell<FastMap<usize, Rc<Items>>>,
    steps: Cell<usize>,
}

impl<'t> Values<'t> {
    fn new(text: &'t str) -> Self {
        let tokens: Vec<Token> = lua_tokens::tokens(text.as_bytes())
            .into_iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect();
        let mut values = Values {
            words: TokenText::new(text, tokens),
            ends: FastMap::default(),
            opens: FastMap::default(),
            bounds: FastMap::default(),
            functions: Vec::new(),
            named: FastMap::default(),
            calls: FastMap::default(),
            assigned: FastMap::default(),
            items: RefCell::default(),
            steps: Cell::new(STEPS),
        };
        values.pair();
        values.bind();
        values
    }

    fn count(&self) -> usize {
        self.words.tokens.len()
    }

    fn is_name(&self, at: usize) -> bool {
        self.words.is_word(at) && !is_keyword(self.words.at(at))
    }

    /// The content of a plain text.
    fn text(&self, at: usize) -> Option<&'t str> {
        let token = self.words.tokens.get(at)?;
        let text = self.words.at(at);
        let plain = matches!(token.kind, Tok::Str | Tok::RawStr) && !text.starts_with(['`', '}']);
        plain.then(|| lua_tokens::content(text))
    }

    fn end(&self, open: usize) -> usize {
        self.ends.get(&open).copied().unwrap_or(self.count())
    }

    /// Finds the end of every bracket and block, and the names that are assigned.
    fn pair(&mut self) {
        let mut brackets: Vec<usize> = Vec::new();
        let mut blocks: Vec<usize> = Vec::new();
        for at in 0..self.count() {
            let closed = match self.words.at(at) {
                "(" | "[" | "{" => {
                    brackets.push(at);
                    None
                }
                ")" | "]" | "}" => {
                    let open = brackets.pop();
                    if let Some(open) = open {
                        self.opens.insert(at, open);
                    }
                    open
                }
                "=" | "+=" | "-=" | "*=" | "/=" | "//=" | "%=" | "^=" | "..=" => {
                    // `{ name = value }` assigns nothing, a function in a table can.
                    let table = brackets.last().filter(|&&open| {
                        self.words.at(open) == "{"
                            && blocks.last().is_none_or(|&block| block < open)
                    });
                    if table.is_none() {
                        self.assignment(at);
                    }
                    None
                }
                "function" | "if" | "do" | "repeat" => {
                    blocks.push(at);
                    None
                }
                "else" | "elseif" => next_block(&mut blocks, at),
                "end" | "until" => blocks.pop(),
                _ => None,
            };
            if let Some(open) = closed {
                self.ends.insert(open, at);
            }
        }
    }

    /// The first token of `name`, `row.name` or `rows[1]` that ends at `last`.
    fn target(&self, last: usize) -> Option<usize> {
        let mut at = last;
        loop {
            if let Some(&open) = self.opens.get(&at) {
                let before = open.checked_sub(1)?;
                if !self.is_name(before) && !self.opens.contains_key(&before) {
                    // `(row).name`
                    return Some(open);
                }
                at = before;
            } else if !self.is_name(at) {
                return None;
            } else {
                match at.checked_sub(1) {
                    Some(sign) if matches!(self.words.at(sign), "." | ":") => {
                        at = sign.checked_sub(1)?;
                    }
                    _ => return Some(at),
                }
            }
        }
    }

    /// Notes the names in front of the sign at `sign`, except those of `local a, b =`.
    fn assignment(&mut self, sign: usize) {
        let function = self.words.at(sign + 1) == "function";
        let mut names: SmallVec<[usize; 4]> = SmallVec::new();
        let mut end = sign;
        let first = loop {
            let Some(mut last) = end.checked_sub(1) else {
                return;
            };
            // `limit <const>`
            if self.words.at(last) == ">" && last > 2 && self.words.at(last - 2) == "<" {
                last -= 3;
            }
            let Some(first) = self.target(last) else {
                break end;
            };
            if first == last {
                names.push(first);
            } else if first + 1 == self.opens.get(&last).copied().unwrap_or(0)
                && self.words.at(first + 2) != "#"
            {
                // `names[1] = "b"` changes the list, `names[#names + 1] = "b"` adds to it.
                names.push(first);
            }
            match first.checked_sub(1) {
                Some(comma) if self.words.at(comma) == "," => end = comma,
                _ => break first,
            }
        };
        let before = first
            .checked_sub(1)
            .map_or("", |before| self.words.at(before));
        if matches!(before, "local" | "for") {
            return;
        }
        for name in names {
            *self.assigned.entry(self.words.at(name)).or_default() |= !function;
        }
    }

    /// Notes the functions, their calls and what each name holds.
    fn bind(&mut self) {
        let mut blocks: Vec<usize> = Vec::new();
        let mut inside: Vec<usize> = Vec::new();
        for at in 0..self.count() {
            match self.words.at(at) {
                "function" => {
                    inside.push(self.functions.len());
                    blocks.push(at);
                    self.function(at);
                }
                "if" | "do" | "repeat" => blocks.push(at),
                "else" | "elseif" => {
                    next_block(&mut blocks, at);
                }
                "end" | "until" => {
                    if blocks
                        .pop()
                        .is_some_and(|open| self.words.at(open) == "function")
                    {
                        inside.pop();
                    }
                }
                "return" => {
                    if let Some(&function) = inside.last() {
                        self.functions[function].returned.push(at + 1);
                    }
                }
                "local" => {
                    let end = blocks.last().map_or(self.count(), |&open| self.end(open));
                    self.local(at, end);
                }
                "for" => self.looped(at),
                word if self.is_name(at) && self.opens_arguments(at + 1) => {
                    let before = at.checked_sub(1).map_or("", |before| self.words.at(before));
                    if !matches!(before, "function" | "." | ":") {
                        self.calls.entry(word).or_default().push(at + 1);
                    }
                }
                _ => {}
            }
        }
    }

    fn hold(&mut self, name: usize, from: usize, end: usize, held: Held) {
        let bound = Bound { from, end, held };
        self.bounds
            .entry(self.words.at(name))
            .or_default()
            .push(bound);
    }

    /// `function open(a, b)`, `open = function(a, b)`
    fn function(&mut self, at: usize) {
        let mut open = at + 1;
        while self.is_name(open) || matches!(self.words.at(open), "." | ":") {
            open += 1;
        }
        let assigned = at.checked_sub(2).filter(|&name| {
            let member = name
                .checked_sub(1)
                .is_some_and(|before| matches!(self.words.at(before), "." | ":"));
            open == at + 1 && self.words.at(at - 1) == "=" && self.is_name(name) && !member
        });
        let name = (open == at + 2)
            .then_some(at + 1)
            .or(assigned)
            .map(|name| self.words.at(name));
        // `function open()` gives the name another value.
        if open == at + 2
            && at
                .checked_sub(1)
                .is_none_or(|before| self.words.at(before) != "local")
        {
            self.assigned.entry(self.words.at(at + 1)).or_default();
        }
        let index = self.functions.len();
        if let Some(name) = name {
            self.named.entry(name).or_default().push(index);
        }
        self.functions.push(Function {
            name,
            returned: Vec::new(),
        });
        if self.words.at(open) != "(" {
            return;
        }
        let (close, end) = (self.end(open), self.end(at));
        let mut position = 0;
        let mut parameter = open + 1;
        while parameter < close && !begins(self.words.at(parameter)) {
            if self.is_name(parameter) && matches!(self.words.at(parameter - 1), "(" | ",") {
                self.hold(parameter, close, end, Held::Parameter(index, position));
                position += 1;
            }
            parameter = self.step(parameter);
        }
    }

    /// The names of `local a <const>, b` or `for a, b`, and the token behind them.
    fn names(&self, first: usize) -> (Vec<usize>, usize) {
        let (mut names, mut at) = (Vec::new(), first);
        while self.is_name(at) {
            names.push(at);
            at += 1;
            if self.words.at(at) == "<" {
                at += 3;
            }
            if self.words.at(at) != "," {
                break;
            }
            at += 1;
        }
        (names, at)
    }

    fn local(&mut self, at: usize, end: usize) {
        let (names, sign) = self.names(at + 1);
        let mut start = (self.words.at(sign) == "=").then_some(sign + 1);
        let mut held = Vec::with_capacity(names.len());
        let mut from = sign;
        for _ in &names {
            held.push(start.map_or(Held::Unknown, Held::Value));
            start = start.and_then(|value| {
                from = self.behind(value);
                (self.words.at(from) == ",").then_some(from + 1)
            });
        }
        for (name, held) in names.into_iter().zip(held) {
            self.hold(name, from, end, held);
        }
    }

    fn looped(&mut self, at: usize) {
        let (names, sign) = self.names(at + 1);
        let list = sign + 1;
        let mut start = list;
        while start < self.count() && self.words.at(start) != "do" {
            // A head without `do`: whatever stands behind it is no part of this loop.
            if begins(self.words.at(start)) && self.words.at(start) != "function" {
                break;
            }
            start = self.step(start);
        }
        // `ipairs(list)` or `ipairs{ .. }` and nothing else.
        let open = list + 1;
        let whole = self.words.at(sign) == "in"
            && self.words.at(start) == "do"
            && self.end(open) + 1 == start;
        let given = match self.words.at(open) {
            "(" if whole => Some(open + 1),
            "{" if whole => Some(open),
            _ => None,
        };
        let end = self.end(start);
        for (position, name) in names.into_iter().enumerate() {
            let held = match (self.words.at(list), position, given) {
                ("ipairs", 1, Some(given)) => Held::Element(given),
                ("pairs", 0, Some(given)) => Held::Key(given),
                _ => Held::Unknown,
            };
            self.hold(name, start, end, held);
        }
    }

    /// The token behind this one or behind the brackets or function that it opens.
    fn step(&self, at: usize) -> usize {
        match self.words.at(at) {
            "(" | "[" | "{" | "function" => self.end(at) + 1,
            _ => at + 1,
        }
    }

    /// The token goes on with the value in front of it.
    fn goes_on(&self, at: usize) -> bool {
        self.words
            .tokens
            .get(at)
            .is_some_and(|token| matches!(token.kind, Tok::Str | Tok::RawStr))
            || matches!(
                self.words.at(at),
                "(" | "["
                    | "{"
                    | "."
                    | ":"
                    | ".."
                    | "+"
                    | "-"
                    | "*"
                    | "/"
                    | "//"
                    | "%"
                    | "^"
                    | "=="
                    | "~="
                    | "<"
                    | ">"
                    | "<="
                    | ">="
                    | "&"
                    | "|"
                    | "~"
                    | "and"
                    | "or"
            )
    }

    /// The token behind the expression that starts at `at`.
    fn behind(&self, at: usize) -> usize {
        let mut next = self.step(at);
        while next < self.count() {
            let last = next - 1;
            let operand = self.is_name(last)
                || matches!(
                    self.words.at(last),
                    ")" | "]" | "}" | "end" | "..." | "nil" | "true" | "false"
                )
                || self.words.tokens.get(last).is_some_and(|token| {
                    matches!(token.kind, Tok::Str | Tok::RawStr | Tok::Number)
                });
            if operand && !self.goes_on(next) {
                break;
            }
            next = self.step(next);
        }
        next
    }

    fn opens_arguments(&self, at: usize) -> bool {
        matches!(self.words.at(at), "(" | "{") || self.text(at).is_some()
    }

    /// The start of an argument of the call whose arguments open at `open`.
    fn argument(&self, open: usize, position: usize) -> Option<usize> {
        if self.words.at(open) != "(" {
            return (position == 0).then_some(open);
        }
        self.items(open).values.get(position).copied()
    }

    fn items(&self, open: usize) -> Rc<Items> {
        if let Some(known) = self.items.borrow().get(&open) {
            return Rc::clone(known);
        }
        let close = self.end(open);
        let (mut items, mut at) = (Items::default(), open + 1);
        while at < close {
            let value = if self.is_name(at) && self.words.at(at + 1) == "=" {
                items.keys.push(at);
                at + 2
            } else if self.words.at(at) == "[" {
                items.keys.push(at + 1);
                self.end(at) + 2
            } else {
                items.values.push(at);
                at
            };
            at = self.behind(value);
            if !matches!(self.words.at(at), "," | ";") {
                break;
            }
            at += 1;
        }
        let items = Rc::new(items);
        self.items.borrow_mut().insert(open, Rc::clone(&items));
        items
    }

    fn spend(&self) -> bool {
        let left = self.steps.get();
        self.steps.set(left.saturating_sub(1));
        left > 0
    }

    /// The texts and tables that an expression can be, as far as the file states them.
    fn values(&self, place: Place, depth: usize, found: &mut Vec<Value<'t>>) {
        let at = place.at;
        if depth == 0 || !self.spend() {
            return;
        }
        if let Some(text) = self.text(at) {
            if !self.goes_on(at + 1) {
                found.push(Value::Text(text));
            }
            return;
        }
        if self.words.at(at) == "{" {
            if !self.goes_on(self.end(at) + 1) {
                found.push(Value::Table(place));
            }
            return;
        }
        if !self.is_name(at) {
            return;
        }
        let name = self.words.at(at);
        let next = at + 1;
        if self.words.at(next) == "[" {
            // `property[1]`
            let index = self.words.at(next + 1).parse::<usize>().ok();
            if self.end(next) != next + 2 || self.goes_on(next + 3) {
                return;
            }
            let Some(index) = index.and_then(|index| index.checked_sub(1)) else {
                return;
            };
            let mut tables = Vec::new();
            self.held(name, place, depth - 1, &mut tables);
            for table in tables {
                let Value::Table(table) = table else {
                    continue;
                };
                if let Some(&at) = self.items(table.at).values.get(index) {
                    let place = Place {
                        at,
                        call: table.call,
                    };
                    self.values(place, depth - 1, found);
                }
            }
        } else if self.opens_arguments(next) {
            // `checked("size", "number")`
            if self.goes_on(self.step(next)) || self.assigned.get(name) == Some(&true) {
                return;
            }
            for &function in self.named.get(name).into_iter().flatten() {
                for &returned in &self.functions[function].returned {
                    if self.steps.get() == 0 {
                        return;
                    }
                    let place = Place {
                        at: returned,
                        call: Some((function, next)),
                    };
                    self.values(place, depth - 1, found);
                }
            }
        } else if !self.goes_on(next) {
            self.held(name, place, depth - 1, found);
        }
    }

    /// What a name holds where it is read.
    fn held(&self, name: &str, place: Place, depth: usize, found: &mut Vec<Value<'t>>) {
        // `key = "b"` can run before or behind the place that reads the name.
        if self.assigned.contains_key(name) {
            return;
        }
        let bounds = self.bounds.get(name).into_iter().flatten().rev();
        let mut visible = bounds.take_while(|_| self.spend());
        let Some(bound) = visible.find(|bound| bound.from <= place.at && place.at < bound.end)
        else {
            return;
        };
        let at = |at: usize| Place {
            at,
            call: place.call,
        };
        match bound.held {
            Held::Value(value) => self.values(at(value), depth, found),
            Held::Element(list) | Held::Key(list) => {
                let mut tables = Vec::new();
                self.values(at(list), depth, &mut tables);
                for table in tables {
                    let Value::Table(table) = table else {
                        continue;
                    };
                    let items = self.items(table.at);
                    if matches!(bound.held, Held::Key(_)) {
                        for &key in &items.keys {
                            if !self.spend() {
                                return;
                            }
                            let written = self.words.at(key - 1) != "[";
                            let key = self
                                .text(key)
                                .or_else(|| written.then(|| self.words.at(key)));
                            found.extend(key.map(Value::Text));
                        }
                        continue;
                    }
                    for &at in &items.values {
                        if self.steps.get() == 0 {
                            return;
                        }
                        let place = Place {
                            at,
                            call: table.call,
                        };
                        self.values(place, depth.saturating_sub(1), found);
                    }
                }
            }
            Held::Parameter(function, position) => {
                let known = place.call.filter(|call| call.0 == function);
                let opens: &[usize] = match (&known, self.functions[function].name) {
                    (Some(call), _) => std::slice::from_ref(&call.1),
                    (None, Some(name)) => {
                        self.calls.get(name).map(Vec::as_slice).unwrap_or_default()
                    }
                    (None, None) => &[],
                };
                for &open in opens {
                    if self.steps.get() == 0 {
                        return;
                    }
                    if let Some(at) = self.argument(open, position) {
                        self.values(Place { at, call: None }, depth, found);
                    }
                }
            }
            Held::Unknown => {}
        }
    }

    /// Adds a method per name of `Date[c] = function(self) .. end` and
    /// `rawset(Date, c, function(self) .. end)`.
    fn methods(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let count = self.count();
        // The table that the file gives to others: `return Date`.
        let closed = self.words.at(count.saturating_sub(1)) == ";";
        let last = count.saturating_sub(1 + usize::from(closed));
        let returned = last
            .checked_sub(1)
            .filter(|&word| self.words.at(word) == "return" && self.is_name(last))
            .map(|_| self.words.at(last));
        for at in 0..count {
            let Some((table, key, function)) = self.computed(at) else {
                continue;
            };
            let mut found = Vec::new();
            self.values(
                Place {
                    at: key,
                    call: None,
                },
                DEPTH,
                &mut found,
            );
            let owner = self.words.at(table);
            let mut known: FastSet<&str> = FastSet::default();
            for value in found {
                let Value::Text(name) = value else {
                    continue;
                };
                if is_identifier(name) && known.insert(name) {
                    let mut symbol = self.declared(owner, name, table, function, scopes);
                    if returned != Some(owner) {
                        symbol.flags = facts::FLAG_LUA_OTHER_TABLE;
                    }
                    facts.symbols.push(symbol);
                }
            }
        }
    }

    /// Table, key and function of the assignment whose `function` or `rawset` stands here.
    fn computed(&self, at: usize) -> Option<(usize, usize, usize)> {
        let plain = |name: usize| {
            let member = name
                .checked_sub(1)
                .is_some_and(|before| matches!(self.words.at(before), "." | ":"));
            self.is_name(name) && !member
        };
        match self.words.at(at) {
            "function" if at > 4 && self.words.at(at - 1) == "=" => {
                let open = *self.opens.get(&(at - 2))?;
                let table = open.checked_sub(1).filter(|&table| plain(table))?;
                (self.words.at(open) == "[").then_some((table, open + 1, at))
            }
            "rawset" if self.words.at(at + 1) == "(" => {
                let items = self.items(at + 1);
                let &[table, key, function] = items.values.as_slice() else {
                    return None;
                };
                let stated = plain(table)
                    && self.words.at(table + 1) == ","
                    && self.words.at(function) == "function";
                stated.then_some((table, key, function))
            }
            _ => None,
        }
    }

    /// The function `owner.name` that starts at the token `function`; the declaration at `first`.
    fn declared(
        &self,
        owner: &str,
        name: &str,
        first: usize,
        function: usize,
        scopes: &Scopes<'_>,
    ) -> Symbol {
        let start = self.words.tokens[first];
        let from = self.words.tokens[function].start as usize;
        let ended = |at: usize| self.words.tokens.get(at).copied().unwrap_or(start);
        let to = (ended(self.end(function + 1)).end as usize).max(from);
        let head = facts::clip_space(&self.words.text[from..to], 160);
        let kind = if self.words.at(function + 2) == "self" {
            SymKind::Method
        } else {
            SymKind::Fn
        };
        Symbol {
            kind: Some(kind),
            name: name.into(),
            parent: scopes.at(start.start as usize),
            line: start.line,
            end_line: ended(self.end(function)).line,
            signature: facts::clip_space(&format!("{owner}.{name} = {head}"), 160).into(),
            exported: true,
            ..Symbol::default()
        }
    }

    /// Adds the functions of `Row = class{ open = function(self) .. end }` and
    /// `class.Row{ open = function(self) .. end }` for the tables that calls make.
    fn class_functions(&self, made: &FastSet<String>, scopes: &Scopes<'_>, facts: &mut Facts) {
        for open in 2..self.count() {
            if self.words.at(open) != "{" {
                continue;
            }
            let callee = open - 1 - usize::from(self.words.at(open - 1) == "(");
            let Some(first) = Some(callee)
                .filter(|&callee| self.is_name(callee))
                .and_then(|callee| self.target(callee))
            else {
                continue;
            };
            let before = first.checked_sub(1);
            let owner = match before.map(|before| self.words.at(before)) {
                Some("=") => first.checked_sub(2),
                // A statement: `class.Row{ .. }`
                None | Some(";" | "do" | "then" | "end") => Some(callee),
                _ if before.is_some_and(|before| {
                    self.words.tokens[before].line < self.words.tokens[first].line
                }) =>
                {
                    Some(callee)
                }
                _ => None,
            };
            let Some(owner) = owner
                .filter(|&owner| self.is_name(owner))
                .map(|owner| self.words.at(owner))
                .filter(|owner| made.contains(*owner))
            else {
                continue;
            };
            for &key in &self.items(open).keys {
                if self.words.at(key - 1) != "[" && self.words.at(key + 2) == "function" {
                    let mut symbol = self.declared(owner, self.words.at(key), key, key + 2, scopes);
                    symbol.flags = facts::FLAG_LUA_OTHER_TABLE;
                    facts.symbols.push(symbol);
                }
            }
        }
    }
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|ch: char| ch.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !is_keyword(name)
}

/// A word that starts or ends a statement, so nothing in front of it goes on behind it.
fn begins(word: &str) -> bool {
    matches!(
        word,
        "break"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "for"
            | "function"
            | "goto"
            | "if"
            | "local"
            | "repeat"
            | "return"
            | "then"
            | "until"
            | "while"
    )
}

/// Closes the last block and opens the next arm.
fn next_block(blocks: &mut Vec<usize>, at: usize) -> Option<usize> {
    let last = blocks.pop();
    blocks.push(at);
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;
    use std::time::{Duration, Instant};

    fn methods(source: &str) -> usize {
        let mut facts = Facts::default();
        add(source, &Spans::default(), &mut facts);
        facts.symbols.len()
    }

    /// Each head and each table is read once: both sources took more than 20 seconds before.
    #[test]
    fn long_sources_take_linear_time() -> std::fmt::Result {
        let mut table = "local t = {".to_owned();
        for index in 0..20_000 {
            write!(table, "'name{index}', ")?;
        }
        table.push_str("}\n");
        for index in 1..=5_000 {
            writeln!(table, "M[t[{index}]] = function() end")?;
        }
        let started = Instant::now();
        assert_eq!(methods(&table), 5_000);
        let heads = format!("x[1] = function() end\n{}", "for ".repeat(20_000));
        assert_eq!(methods(&heads), 0);
        let taken = started.elapsed();
        assert!(taken < Duration::from_secs(10), "{taken:?}");
        Ok(())
    }
}
