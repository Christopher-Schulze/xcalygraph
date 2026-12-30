//! What the calls of a Ruby file hand over (`SourceIdentityKind::HandedArguments`): the parameter
//! `setting` of `def build(setting)` has no type, but `build(Setting.new)` tells one. The resolver
//! joins both sides over all files (`crate::resolve::handed`).

use super::super::handed::Handed;
use super::made_classes::MadeFields;
use super::{
    Binding, Facts, FastMap, FastSet, LONGEST_CALL, NO_BYTE, OPEN, RefKind, Scopes, Words, facts,
    type_of,
};

/// Locals that lead from one to the next: `a = b; b = c`.
const MOST_LOCALS: usize = 4;
/// Arguments of one call that are read.
const MOST_ARGUMENTS: usize = 16;

/// The parameters of the methods of a file that nothing else binds.
pub(super) type Parameters<'t> = FastSet<(u32, &'t str)>;

/// What the names of a file hold, by name, in the order of their places.
type Held<'f> = FastMap<&'f str, Vec<&'f Binding>>;

/// A place of the source and the symbol around it.
#[derive(Clone, Copy)]
struct Place {
    scope: Option<u32>,
    byte: u32,
}

impl<'t> Words<'t> {
    /// The parameters of each method by their key: the place among the arguments, `name:` for a
    /// keyword. None that the method binds again.
    pub(super) fn parameters(
        &self,
        scopes: &Scopes<'_>,
    ) -> (Vec<(u32, String, &'t str)>, Parameters<'t>) {
        let mut listed: Vec<(u32, String, &'t str)> = Vec::new();
        for def in 0..self.tokens.len() {
            if self.at(def) != "def" || !self.is_keyword(def) {
                continue;
            }
            let Some(method) = scopes.at(self.tokens[def].start as usize) else {
                continue;
            };
            let open = def + if self.at(def + 2) == "." { 4 } else { 2 };
            if self.at(open) != "(" {
                continue;
            }
            let Some(close) = self.behind(open).map(|behind| behind - 1) else {
                continue;
            };
            let (mut at, mut place, mut open_end) = (open + 1, 0, false);
            while at < close && at < open + LONGEST_CALL {
                while self.at(at) == "\n" {
                    at += 1;
                }
                let name = self.at(at);
                if self.is_word(at) && self.at(at + 1) == ":" && self.joined(at) {
                    listed.push((method, format!("{name}:"), name));
                } else if self.is_word(at) && !open_end {
                    listed.push((method, place.to_string(), name));
                } else if self.at(at) == "*" {
                    // The places behind `*rest` depend on the call.
                    open_end = true;
                }
                place += 1;
                at = self.item_end(at, close) + 1;
            }
        }
        // `(row, page = nil)` looks like `row, page = nil`: one place counts once.
        let mut bound: FastMap<(Option<u32>, &str), Option<usize>> = FastMap::default();
        self.each_local(|at, _| {
            let scope = scopes.at(self.tokens[at].start as usize);
            let place = bound.entry((scope, self.at(at))).or_insert(Some(at));
            if *place != Some(at) {
                *place = None;
            }
        });
        listed.sort_by_key(|&(method, ..)| method);
        listed.retain(|(method, _, name)| {
            bound
                .get(&(Some(*method), name))
                .is_some_and(Option::is_some)
        });
        let names = listed.iter().map(|&(method, _, name)| (method, name));
        let names = names.collect();
        (listed, names)
    }

    /// The comma or the end behind an item of a list.
    fn item_end(&self, start: usize, end: usize) -> usize {
        let mut at = start;
        while at < end && self.at(at) != "," {
            at = match self.at(at) {
                "(" | "[" | "{" => self.behind(at).unwrap_or(end),
                _ => at + 1,
            };
        }
        at.min(end)
    }

    /// Writes down what the methods take and what the calls hand over.
    pub(super) fn handed(&self, scopes: &Scopes<'_>, made: &MadeFields<'_>, facts: &mut Facts) {
        let (listed, parameters) = self.parameters(scopes);
        let mut held: Held<'_> = FastMap::default();
        for binding in &facts.bindings {
            if !binding.name.is_empty() && binding.value_byte != NO_BYTE {
                held.entry(binding.name.as_str()).or_default().push(binding);
            }
        }
        for bindings in held.values_mut() {
            bindings.sort_by_key(|binding| binding.value_byte);
        }
        let locals = self.locals(scopes);
        let closed = |path: &str, place: Place| {
            self.closed(path, place, &held, &locals, &parameters, MOST_LOCALS)
        };
        let mut used: FastSet<(u32, &str)> = FastSet::default();
        for at in 0..self.tokens.len() {
            // Only a parameter that something is done with.
            if self.is_word(at)
                && !matches!(self.at(at + 1), ":" | "=")
                && (at == 0 || !matches!(self.at(at - 1), "." | "("))
                && let Some(scope) = scopes.at(self.tokens[at].start as usize)
                && parameters.contains(&(scope, self.at(at)))
            {
                used.insert((scope, self.at(at)));
            } else if at > 1
                && self.at(at - 1) == "("
                && self.is_word(at)
                && self.at(at - 2) != "def"
                && let Some(scope) = scopes.at(self.tokens[at].start as usize)
            {
                used.insert((scope, self.at(at)));
            }
        }
        let mut handed = Handed::default();
        // `super` alone hands on what the method got.
        for at in 0..self.tokens.len() {
            if self.at(at) != "super"
                || at > 0 && matches!(self.at(at - 1), "." | ":")
                || self.at(at + 1) == "(" && self.joined(at)
                || self.takes_arguments(at + 1)
            {
                continue;
            }
            let Some(scope) = scopes.at(self.tokens[at].start as usize) else {
                continue;
            };
            let first = listed.partition_point(|&(method, ..)| method < scope);
            let own = listed[first..]
                .iter()
                .take_while(|&&(method, ..)| method == scope);
            let given: Vec<(String, String)> = own
                .map(|(_, key, name)| {
                    used.insert((scope, name));
                    let value = format!("{}{scope}:{name}", facts::HANDED_PREFIX);
                    (key.clone(), value)
                })
                .collect();
            let method = facts.symbols[scope as usize].name.as_str();
            handed.gives(Some(scope), "super", method, &given);
        }
        for (method, key, name) in &listed {
            if used.contains(&(*method, *name)) {
                handed.takes(*method, key, name);
            }
        }
        for (class, fields) in made {
            for (place, name) in fields.iter().enumerate() {
                handed.takes(*class, &place.to_string(), name);
                handed.takes(*class, &format!("{name}:"), name);
            }
        }
        for reference in &facts.refs {
            if reference.kind != RefKind::Call || reference.byte == NO_BYTE || reference.arity == 0
            {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            let place = Place {
                scope: reference.scope,
                byte: reference.byte,
            };
            // `Row.new(1)` is a call of `Row`.
            let made = self.at(at) != reference.name.as_str() || self.at(at) == "super";
            let new = self.at(at + 1) == "."
                && self.at(at + 2) == "new"
                && reference
                    .name
                    .starts_with(|ch: char| ch.is_ascii_uppercase());
            if made && !new && self.at(at) != "super" {
                continue;
            }
            let qualifier = reference.qualifier.as_deref();
            let receiver = if new {
                Some(match qualifier {
                    Some(space) => format!("{space}::{}", reference.name),
                    None => reference.name.to_string(),
                })
            } else {
                match qualifier {
                    None | Some("self") => Some(String::new()),
                    Some("super") => Some("super".to_owned()),
                    Some(block) if facts::ruby_block(block).is_some() => {
                        (facts::ruby_block(block).map(|(made, _)| made) == Some(0))
                            .then(String::new)
                    }
                    Some(_) if at > 1 && self.at(at - 1) == "." => self
                        .receiver_path(at - 1)
                        .and_then(|path| closed(&path, place)),
                    Some(_) => None,
                }
            };
            let Some(receiver) = receiver else { continue };
            let arguments = self.arguments(at + if new { 3 } else { 1 }, |value, end| {
                let (written, behind) = self
                    .new_class(value)
                    .or_else(|| self.path(value).map(|(path, end)| (type_of(&path), end)))
                    .filter(|&(_, behind)| behind == end)
                    .or_else(|| self.chosen(value))?;
                (behind == end).then(|| closed(&written_path(&written)?, place))?
            });
            let name = if new { "new" } else { reference.name.as_str() };
            handed.gives(reference.scope, &receiver, name, &arguments);
        }
        handed.finish(facts);
    }

    /// The arguments of the call whose list starts at `start` that `read` knows, by their key.
    fn arguments(
        &self,
        start: usize,
        read: impl Fn(usize, usize) -> Option<String>,
    ) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let brackets = self.at(start) == "(" && self.joined(start - 1);
        let (mut at, close) = if brackets {
            match self.behind(start) {
                Some(behind) => (start + 1, behind - 1),
                None => return found,
            }
        } else if self.takes_arguments(start) {
            match self.ends.arguments[start] {
                OPEN => return found,
                end => (start, end as usize),
            }
        } else {
            return found;
        };
        let close = close.min(start + LONGEST_CALL);
        for place in 0..MOST_ARGUMENTS {
            while at < close && self.at(at) == "\n" {
                at += 1;
            }
            if at >= close || matches!(self.at(at), "*" | "&") {
                break;
            }
            let end = self.item_end(at, close);
            let mut last = end;
            while last > at && self.at(last - 1) == "\n" {
                last -= 1;
            }
            let keyword = self.is_word(at)
                && self.at(at + 1) == ":"
                && self.at(at + 2) != ":"
                && self.joined(at);
            let (key, value) = match keyword {
                // `build(setting:)`
                true if at + 2 >= last => (format!("{}:", self.at(at)), at),
                true => (format!("{}:", self.at(at)), at + 2),
                false => (place.to_string(), at),
            };
            let last = if value == at && keyword { at + 1 } else { last };
            if let Some(written) = read(value, last) {
                found.push((key, written));
            }
            at = end + 1;
        }
        found
    }

    /// `stack.first()` in front of the dot at `dot`.
    fn receiver_path(&self, dot: usize) -> Option<String> {
        let mut at = self.receiver_start(dot)?;
        let mut path = String::new();
        while at < dot {
            match self.at(at) {
                "(" => {
                    path.push_str("()");
                    at = self.behind(at)?;
                    continue;
                }
                "." => {
                    if path.ends_with(".new") {
                        path.push_str("()");
                    }
                    path.push('.');
                }
                ":" => path.push(':'),
                "&" if self.at(at + 1) == "." => {}
                _ if self.is_word(at) => path.push_str(self.at(at)),
                _ => return None,
            }
            at += 1;
        }
        if path.ends_with(".new") {
            path.push_str("()");
        }
        Some(path)
    }

    /// `path` as the whole file reads it: a local by what it holds, a parameter by its method.
    fn closed(
        &self,
        path: &str,
        place: Place,
        held: &Held<'_>,
        locals: &FastSet<(Option<u32>, &str)>,
        parameters: &Parameters<'_>,
        steps: usize,
    ) -> Option<String> {
        let head = path.split(['.', '(']).next().unwrap_or_default();
        let rest = &path[head.len()..];
        if head.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            return Some(type_of(path));
        }
        if head.is_empty() || head == "self" || rest.starts_with('(') {
            return place
                .scope
                .filter(|_| !head.is_empty())
                .map(|_| match head {
                    "self" => path.to_owned(),
                    _ => type_of(path),
                });
        }
        let seen = |binding: &&&Binding| match &binding.visibility {
            Some(range) => range.contains(&place.byte),
            // `body = Proxy.new(body)` hands over what it was before.
            None => {
                let name = self
                    .tokens
                    .partition_point(|token| token.start < binding.value_byte);
                let end = match self.ends.arguments.get(name) {
                    Some(&end) if end != OPEN => self.tokens.get(end as usize),
                    _ => None,
                };
                end.is_some_and(|end| end.start <= place.byte)
            }
        };
        let near = |scope: Option<u32>| {
            let bindings = held.get(head).into_iter().flatten().rev();
            bindings
                .filter(|binding| binding.scope == scope)
                .find(seen)
                .copied()
        };
        let binding = near(place.scope).or_else(|| {
            let outside = place.scope.is_some();
            outside.then(|| near(None)).flatten()
        });
        let own = place
            .scope
            .filter(|&scope| parameters.contains(&(scope, head)));
        match binding {
            Some(binding) if binding.type_name.as_str() != facts::HIDING_BINDING => {
                let before = written_path(&binding.type_name)?;
                if let Some((path, stated)) = before.split_once(facts::HANDED_MARK) {
                    return Some(format!("{path}{rest}{}{stated}", facts::HANDED_MARK));
                }
                if before.starts_with(facts::HANDED_PREFIX) {
                    return Some(before + rest);
                }
                let whole = before + rest;
                if whole.starts_with(|ch: char| ch.is_ascii_uppercase()) {
                    return Some(type_of(&whole));
                }
                let earlier = Place {
                    byte: binding.value_byte.saturating_sub(1),
                    ..place
                };
                let steps = steps.checked_sub(1)?;
                self.closed(&whole, earlier, held, locals, parameters, steps)
            }
            Some(_) if own.is_none() => None,
            _ => match own {
                Some(scope) => Some(format!("{}{scope}:{path}", facts::HANDED_PREFIX)),
                None if locals.contains(&(place.scope, head)) => None,
                // A method or a variable of the class around it.
                None => place.scope.map(|_| type_of(path)),
            },
        }
    }
}

/// The path that a binding stands for: `Row.new()` for `Row`.
fn written_path(written: &str) -> Option<String> {
    if let Some(path) = written.strip_prefix(facts::TYPEOF_PREFIX) {
        return Some(path.to_owned());
    }
    // What a method hands to its block is no path.
    if written.starts_with(facts::YIELD_PREFIX) {
        return None;
    }
    if written.ends_with("()") || written.starts_with(facts::HANDED_PREFIX) {
        return Some(written.to_owned());
    }
    super::is_constant(written).then(|| format!("{written}.new()"))
}

/// Whether a value starts with a parameter: `app`, `config.app()`.
pub(super) fn from_parameter(
    written: &str,
    scope: Option<u32>,
    parameters: &Parameters<'_>,
    documented: &FastMap<(Option<u32>, String), String>,
) -> Option<String> {
    let path = written
        .strip_prefix(facts::TYPEOF_PREFIX)
        .unwrap_or(written);
    let head = path.split(['.', '(']).next().unwrap_or_default();
    let scope = scope.filter(|&scope| parameters.contains(&(scope, head)))?;
    if path[head.len()..].starts_with('(') {
        return None;
    }
    let handed = format!("{}{scope}:{path}", facts::HANDED_PREFIX);
    Some(match documented.get(&(Some(scope), head.to_owned())) {
        Some(stated) => format!("{handed}{}{stated}", facts::HANDED_MARK),
        None => handed,
    })
}
