//! What the calls of a Lua file hand over (`SourceIdentityKind::HandedArguments`): functions, which
//! the called one runs as `fun(row)`. Tables are followed by `lua_parameter_method` alone.

use super::super::handed::Handed;
use super::{Facts, FastMap, FastSet, RefKind, Scopes, Spans, Tok, Token, TokenText, facts};
use crate::domain::facts::{NO_BYTE, SourceIdentity, SourceIdentityKind};
use crate::extract::fast::lua_tokens;

/// Arguments of one call that are read.
const MOST_ARGUMENTS: usize = 8;

/// A name as a reference writes it: what it holds, or the table in front of it.
fn written(name: &str, qualifier: Option<&str>) -> String {
    match qualifier {
        Some(qualifier) => {
            let mark = facts::HANDED_MARK;
            match qualifier.strip_prefix(facts::LUA_LOCAL_PREFIX) {
                Some(held) => format!("{name}{mark}~{held}"),
                None => format!("{name}{mark}{qualifier}"),
            }
        }
        None => name.to_owned(),
    }
}

struct Reader<'t> {
    words: TokenText<'t>,
    /// The bracket that closes each open one.
    ends: FastMap<usize, usize>,
}

impl<'t> Reader<'t> {
    fn new(source: &'t str) -> Self {
        let tokens: Vec<Token> = lua_tokens::tokens(source.as_bytes())
            .into_iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .collect();
        let words = TokenText::new(source, tokens);
        let (mut open, mut ends) = (Vec::new(), FastMap::default());
        for at in 0..words.tokens.len() {
            match words.at(at) {
                "(" | "[" | "{" => open.push(at),
                ")" | "]" | "}" => {
                    if let Some(start) = open.pop() {
                        ends.insert(start, at);
                    }
                }
                _ => {}
            }
        }
        Self { words, ends }
    }

    fn is_name(&self, at: usize) -> bool {
        self.words
            .tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
            && !super::is_keyword(self.words.at(at))
    }

    /// Between the commas of the bracket at `open`.
    fn items(&self, open: usize) -> Vec<std::ops::Range<usize>> {
        let mut found = Vec::new();
        let Some(&close) = self.ends.get(&open) else {
            return found;
        };
        let (mut at, mut first) = (open + 1, open + 1);
        while at < close && found.len() < MOST_ARGUMENTS {
            match self.words.at(at) {
                "(" | "[" | "{" => at = self.ends.get(&at).map_or(close, |end| end + 1),
                // The commas of a function stand inside of its own brackets or statements.
                "function" => break,
                "," => {
                    found.push(first..at);
                    at += 1;
                    first = at;
                }
                _ => at += 1,
            }
        }
        if first < close && self.words.at(at) != "function" {
            found.push(first..close.min(at.max(first + 1)));
        }
        found
    }
}

/// Lines `module, a, place, value` for `require "block"(shop)`: the tables that a module gets which
/// is a function.
fn given_to_modules(reader: &Reader<'_>, values: &FastMap<u32, usize>, facts: &Facts) -> String {
    let words = &reader.words;
    let mut lines = String::new();
    for at in 0..words.tokens.len() {
        if words.at(at) != "require" || at > 0 && matches!(words.at(at - 1), "." | ":") {
            continue;
        }
        let bracket = usize::from(words.at(at + 1) == "(");
        let text = at + 1 + bracket;
        let open = text + 1 + bracket;
        let is_text = words
            .tokens
            .get(text)
            .is_some_and(|token| matches!(token.kind, Tok::Str | Tok::RawStr));
        if !is_text || words.at(open) != "(" || bracket == 1 && words.at(open - 1) != ")" {
            continue;
        }
        let spec = words.at(text).trim_matches(['"', '\'']);
        for (place, item) in reader.items(open).into_iter().enumerate() {
            let held = values
                .get(&words.tokens[item.start].start)
                .filter(|_| item.len() == 1)
                .and_then(|&index| facts.refs[index].qualifier)
                .and_then(|it| it.as_str().strip_prefix(facts::LUA_LOCAL_PREFIX));
            if let Some(held) = held.filter(|held| held.starts_with('@') && held.ends_with('/')) {
                lines.push_str(&format!("{spec}\ta\t{place} {held}\n"));
            }
        }
    }
    lines
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let reader = Reader::new(source);
    let words = &reader.words;
    let scopes = Scopes::new(spans);
    let mut handed = Handed::default();
    // `local operator = require 'pl.operator'`, unless another local has the name.
    let mut modules: FastMap<&str, Option<&str>> = FastMap::default();
    let mut called: FastSet<(u32, &str)> = FastSet::default();
    for at in 0..words.tokens.len() {
        if words.at(at) == "local" && reader.is_name(at + 1) {
            let bracket = usize::from(words.at(at + 4) == "(");
            let spec = (words.at(at + 2) == "=" && words.at(at + 3) == "require")
                .then(|| words.at(at + 4 + bracket).trim_matches(['"', '\'']))
                .filter(|spec| !spec.is_empty());
            let known = modules.entry(words.at(at + 1)).or_insert(spec);
            if *known != spec {
                *known = None;
            }
        }
        if reader.is_name(at)
            && words.at(at + 1) == "("
            && (at == 0 || !matches!(words.at(at - 1), "." | ":" | "function"))
            && let Some(scope) = scopes.at(words.tokens[at].start as usize)
        {
            called.insert((scope, words.at(at)));
        }
    }
    let mut parameters: FastSet<(u32, &str)> = FastSet::default();
    for at in 0..words.tokens.len() {
        if words.at(at) != "function" {
            continue;
        }
        // `function M.map(`, `local function map(`, `map = function(`
        let mut open = at + 1;
        while open < words.tokens.len() && words.at(open) != "(" {
            open += 1;
            if open > at + 16 {
                break;
            }
        }
        let name = if open == at + 1 {
            at.checked_sub(2).filter(|_| words.at(at - 1) == "=")
        } else {
            Some(open - 1)
        };
        let (Some(name), "(") = (name, words.at(open)) else {
            continue;
        };
        let Some(function) = scopes.at(words.tokens[open].start as usize) else {
            continue;
        };
        let symbol = &facts.symbols[function as usize];
        if symbol.name.as_str() != words.at(name) || !symbol.kind().is_callable() {
            continue;
        }
        for (place, item) in reader.items(open).into_iter().enumerate() {
            let name = words.at(item.start);
            if item.len() == 1 && reader.is_name(item.start) && called.contains(&(function, name)) {
                handed.takes(function, &place.to_string(), name);
                parameters.insert((function, name));
            }
        }
    }
    // Functions handed over stand among the references as values.
    let mut values: FastMap<u32, usize> = FastMap::default();
    for (index, reference) in facts.refs.iter().enumerate() {
        if reference.kind == RefKind::Value && reference.byte != NO_BYTE {
            values.insert(reference.byte, index);
        }
    }
    let modules_given = given_to_modules(&reader, &values, facts);
    let functions: FastSet<&str> = facts
        .symbols
        .iter()
        .filter(|symbol| symbol.kind().is_callable())
        .map(|symbol| symbol.name.as_str())
        .collect();
    for reference in &facts.refs {
        if reference.kind != RefKind::Call || reference.byte == NO_BYTE || reference.arity == 0 {
            continue;
        }
        let at = words
            .tokens
            .partition_point(|token| token.start < reference.byte);
        if words.at(at + 1) != "(" {
            continue;
        }
        let mut arguments = Vec::new();
        for (place, item) in reader.items(at + 1).into_iter().enumerate() {
            let first = item.start;
            let name = words.at(first);
            if !reader.is_name(first) {
                continue;
            }
            let value = if item.len() == 1 {
                let known = values.get(&words.tokens[first].start);
                let held = known.map(|&index| &facts.refs[index]);
                match reference.scope {
                    Some(scope) if parameters.contains(&(scope, name)) => {
                        Some(format!("{}{scope}:{name}", facts::HANDED_PREFIX))
                    }
                    _ => held
                        .filter(|held| {
                            held.qualifier.is_none_or(|it| {
                                let known = it.as_str().strip_prefix(facts::LUA_LOCAL_PREFIX);
                                known.is_none_or(|it| !it.is_empty() && !it.starts_with("@%"))
                            })
                        })
                        .map(|held| written(name, held.qualifier.as_deref())),
                }
            } else if item.len() == 3 && words.at(first + 1) == "." && reader.is_name(first + 2) {
                // `operator.add`
                let member = words.at(first + 2);
                match modules.get(name) {
                    Some(Some(spec)) => {
                        let held = format!("{}@{spec}/{member}", facts::LUA_LOCAL_PREFIX);
                        Some(written(member, Some(&held)))
                    }
                    _ => functions
                        .contains(member)
                        .then(|| written(member, Some(name))),
                }
            } else {
                None
            };
            arguments.extend(value.map(|value| (place.to_string(), value)));
        }
        let receiver = written("", reference.qualifier.as_deref());
        handed.gives(reference.scope, &receiver, &reference.name, &arguments);
    }
    handed.finish(facts);
    if modules_given.is_empty() {
        return;
    }
    let mut known = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    let kind = SourceIdentityKind::LuaTables;
    match known.iter_mut().find(|identity| identity.kind == kind) {
        Some(tables) => tables.identity.push_str(&modules_given),
        None => known.push(SourceIdentity {
            kind,
            index: 0,
            identity: modules_given,
        }),
    }
    known.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(known.into_boxed_slice());
}
