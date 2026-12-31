//! What the calls of a JavaScript file hand over (`SourceIdentityKind::HandedArguments`), for the
//! parameters that no comment describes: `build(new Setting())`, `build({ setting })`.

use super::super::handed::Handed;
use super::{CONTROL, Function, LISTED, NO_VALUE, Names, Reader, Tok};
use crate::domain::facts::{self, Ref, RefKind};
use crate::domain::hash::{FastMap, FastSet};

/// Arguments of one call and members of one object that are read.
const MOST_ARGUMENTS: usize = 16;

/// A call and what it hands over by the key of the parameter: `0`, `0.setting` for a member.
pub(super) struct HandedCall {
    /// The token of the called name.
    name: usize,
    receiver: String,
    arguments: Vec<(String, String)>,
}

/// A name that a parameter list binds, by the key of what it takes.
pub(super) struct Taken<'s> {
    key: String,
    pub(super) name: &'s str,
    pub(super) at: usize,
}

/// Receiver of the line that hands a function its own default values: `=12` for the symbol 12.
pub(super) fn own_defaults(scope: u32) -> String {
    format!("{}{scope}", facts::HANDED_DEFAULT)
}

impl<'s> Reader<'s, '_> {
    /// The names in the parentheses of a function: `(store, { disk, lamp: light }, ...rest)`.
    pub(super) fn taken(&self, parameters: std::ops::Range<usize>) -> Vec<Taken<'s>> {
        let mut found = Vec::new();
        let (mut at, mut place) = (parameters.start, 0_usize);
        if at < parameters.end && self.is_comment(at) {
            at = self.after(at);
        }
        while at < parameters.end && place < MOST_ARGUMENTS {
            match self.text(at) {
                "." => break,
                "{" => {
                    let close = self.closing(at).unwrap_or(parameters.end);
                    let mut member = self.after(at);
                    while member < close {
                        let next = self.after(member);
                        let name = match self.text(next) {
                            ":" => self.after(next),
                            _ => member,
                        };
                        if self.is_name(member) && self.is_name(name) {
                            found.push(Taken {
                                key: format!("{place}.{}", self.text(member)),
                                name: self.text(name),
                                at: name,
                            });
                        }
                        member = self.behind_comma(member, close);
                    }
                }
                _ if self.is_name(at) => found.push(Taken {
                    key: place.to_string(),
                    name: self.text(at),
                    at,
                }),
                _ => {}
            }
            at = self.behind_comma(at, parameters.end);
            place += 1;
        }
        found
    }

    fn is_name(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
            && super::is_path(self.text(at))
    }

    /// The token behind the next comma of a list, `end` without one.
    pub(super) fn behind_comma(&self, start: usize, end: usize) -> usize {
        let mut at = start;
        while at < end {
            match self.text(at) {
                "," => return self.after(at),
                "(" | "[" | "{" => at = self.closing(at).unwrap_or(end),
                _ => {}
            }
            at = self.after(at);
        }
        end
    }

    /// The default values of parameters: a call without the argument hands them over.
    pub(super) fn defaults(
        &self,
        parameters: std::ops::Range<usize>,
        names: &Names<'s>,
    ) -> Vec<(String, String)> {
        let taken = self.taken(parameters).into_iter();
        let given = taken.filter_map(|it| {
            let sign = self.after(it.at);
            let first = self.after(sign);
            let default = self.text(sign) == "=" && !self.arrow(sign);
            let (value, last) = default.then(|| self.operand(first, names, 0))??;
            matches!(self.text(self.after(last)), "," | ")" | "}").then_some((it.key, value))
        });
        given.collect()
    }

    /// What the call with its bracket at `open` hands over.
    pub(super) fn handed_call(&self, open: usize, names: &Names<'s>) -> Option<HandedCall> {
        let name = self.before(open)?;
        let word = self.text(name);
        if !self.is_name(name) || CONTROL.contains(&word) || NO_VALUE.contains(&word) {
            return None;
        }
        // TypeScript states what objects are; which function a call hands over it does not.
        if self.typed && !self.names_function(open) {
            return None;
        }
        let close = self.closing(open)?;
        let before = self.before(name).map_or("", |at| self.text(at));
        // `function open(`, `open(path) {` in a class
        if self.after(open) == close
            || matches!(before, "function" | "*")
            || self.text(self.after(close)) == "{"
        {
            return None;
        }
        let mut arguments = Vec::new();
        let (mut at, mut place) = (self.after(open), 0_usize);
        while at < close && place < MOST_ARGUMENTS && self.text(at) != "." {
            if self.text(at) == "{" && !self.typed {
                if let Some(object) = self.object(at, names, 0) {
                    for (key, value) in members(&object).take(MOST_ARGUMENTS) {
                        arguments.push((format!("{place}.{key}"), value.to_owned()));
                    }
                }
            } else if let Some((value, last)) = self.operand(at, names, 0)
                && matches!(self.text(self.after(last)), "," | ")")
            {
                arguments.push((place.to_string(), value));
            }
            at = self.behind_comma(at, close);
            place += 1;
        }
        if self.typed {
            arguments.retain(|(_, value)| !value.contains(['(', '{']));
        }
        if arguments.is_empty() {
            return None;
        }
        let mut first = name;
        while let Some(dot) = self.before(first).filter(|&at| self.text(at) == ".") {
            first = self.primary_start(self.before(dot)?)?;
        }
        let made = self.before(first).is_some_and(|at| self.text(at) == "new");
        let receiver = if made {
            let (from, to) = (self.tokens[first].start, self.tokens[name].end);
            let class = self.source.get(from as usize..to as usize)?;
            let known = names.value(class.split('.').next()?)?;
            if !super::is_path(class) || !class.starts_with(known.as_str()) {
                return None;
            }
            format!("new {class}")
        } else if first == name {
            // A parameter or a local that holds a function is no name of the module.
            if names.value(word)? != word {
                return None;
            }
            String::new()
        } else {
            let object = Reader {
                tokens: &self.tokens[..self.before(name)?],
                ..*self
            };
            let (receiver, _) = object.operand(first, names, 0)?;
            if LISTED.contains(&receiver.as_str()) {
                return None;
            }
            receiver
        };
        Some(HandedCall {
            name,
            receiver,
            arguments,
        })
    }

    /// Whether some argument of the call at `open` is a name or a path of names alone.
    fn names_function(&self, open: usize) -> bool {
        const FURTHEST: usize = 48;
        let (mut depth, mut plain) = (0_usize, true);
        let end = (open + FURTHEST).min(self.tokens.len());
        let mut words = 0;
        for at in open + 1..end {
            match self.tokens[at].kind {
                Tok::Word => words += 1,
                Tok::Punct => match self.text(at) {
                    "(" | "[" | "{" => {
                        depth += 1;
                        plain = false;
                    }
                    ")" if depth == 0 => return plain && words > 0,
                    ")" | "]" | "}" => depth = depth.saturating_sub(1),
                    "," if depth == 0 => {
                        if plain && words > 0 {
                            return true;
                        }
                        (plain, words) = (true, 0);
                    }
                    "." => {}
                    _ if depth == 0 => plain = false,
                    _ => {}
                },
                _ if depth == 0 => plain = false,
                _ => {}
            }
        }
        false
    }

    /// The first token of the operand that ends at `last`: `rows` of `rows[0]`, `open` of `open()`.
    fn primary_start(&self, last: usize) -> Option<usize> {
        let mut at = last;
        while matches!(self.text(at), ")" | "]") {
            let open = self.opening(at)?;
            let before = self.before(open)?;
            if !self.is_name(before) && !matches!(self.text(before), ")" | "]") {
                return Some(open);
            }
            at = before;
        }
        self.is_name(at).then_some(at)
    }

    pub(super) fn opening(&self, close: usize) -> Option<usize> {
        const LONGEST: usize = 256;
        let mut depth = 0_usize;
        for at in (close.saturating_sub(LONGEST)..=close).rev() {
            match self.text(at) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The parameters of `function`, the symbol `scope`, that nothing in its body binds again and
    /// that something is done with.
    pub(super) fn hands(
        &self,
        function: &Function<'s>,
        scope: u32,
        bound: &FastSet<usize>,
        handed: &mut Handed,
        refs: &mut Vec<Ref>,
    ) {
        let taken = self.taken(function.parameters.clone());
        if taken.is_empty() {
            return;
        }
        // Whether a name is used, and whether it can be something else.
        let mut seen: FastMap<&str, (bool, bool)> =
            taken.iter().map(|it| (it.name, (false, false))).collect();
        let mut paths: FastSet<(&str, &str)> = FastSet::default();
        // `done(row)` of a parameter runs the function that a call hands over.
        let mut runs: Vec<usize> = Vec::new();
        let end = match function.end {
            0 => self.expression_end(function.parameters.end),
            end => self
                .tokens
                .partition_point(|token| (token.start as usize) < end),
        };
        // Most words of a body start with another letter than its parameters.
        let first = |word: &str| 1_u64 << (word.as_bytes().first().copied().unwrap_or(0) & 63);
        let letters = taken.iter().fold(0, |all, it| all | first(it.name));
        for at in function.parameters.end..end {
            if self.tokens[at].kind != Tok::Word {
                continue;
            }
            let word = self.text(at);
            if letters & first(word) == 0 {
                continue;
            }
            let Some((used, open)) = seen.get_mut(word) else {
                continue;
            };
            let before = self.before(at);
            let behind = before.map_or("", |at| self.text(at));
            // `row.store`, but not `...store`.
            if behind == "." && before.is_some_and(|at| at == 0 || self.text(at - 1) != ".") {
                continue;
            }
            let next = self.after(at);
            let assigned = self.text(next) == "=" && !matches!(self.text(next + 1), "=")
                || matches!(behind, "let" | "const" | "var" | "function" | "class");
            *open |= assigned || bound.contains(&at);
            *used = true;
            if self.text(next) == "(" {
                runs.push(at);
            }
            if self.text(next) == "." && self.is_name(self.after(next)) {
                paths.insert((word, self.text(self.after(next))));
            }
        }
        let mut paths: Vec<_> = paths.into_iter().collect();
        paths.sort_unstable();
        for it in &taken {
            let own = runs.iter().filter(|&&at| self.text(at) == it.name);
            if own.clone().next().is_some() {
                // `done = once(done)` most likely runs `done` as well.
                handed.takes(scope, &it.key, &format!("{}()", it.name));
            }
            refs.extend(own.map(|&at| {
                let token = self.tokens[at];
                Ref {
                    kind: RefKind::Call,
                    name: it.name.into(),
                    qualifier: Some(facts::HANDED_PREFIX.into()),
                    scope: Some(scope),
                    line: token.line,
                    byte: token.start,
                    arity: facts::NO_ARITY,
                }
            }));
            if self.typed || seen.get(it.name) != Some(&(true, false)) {
                continue;
            }
            handed.takes(scope, &it.key, it.name);
            // `options.store` of `build({ store: new Store() })`
            if !it.key.contains('.') {
                let from = paths.partition_point(|path| path.0 < it.name);
                let own = paths[from..].iter().take_while(|path| path.0 == it.name);
                for (name, member) in own.take(MOST_ARGUMENTS) {
                    let key = format!("{}.{member}", it.key);
                    handed.takes(scope, &key, &format!("{name}.{member}"));
                }
            }
        }
    }

    /// The token behind `=> value`.
    fn expression_end(&self, parameters: usize) -> usize {
        const LONGEST: usize = 512;
        let most = (parameters + LONGEST).min(self.tokens.len());
        let mut at = parameters;
        while at < most {
            match self.text(at) {
                "(" | "[" | "{" => at = self.closing(at).unwrap_or(most),
                ")" if at > parameters => return at,
                "]" | "}" | "," | ";" => return at,
                _ => {}
            }
            at += 1;
        }
        most
    }

    pub(super) fn gives(
        &self,
        call: &HandedCall,
        scope_of: &dyn Fn(usize) -> Option<u32>,
        handed: &mut Handed,
    ) {
        let scope = scope_of(self.tokens[call.name].start as usize);
        let name = if call.receiver.starts_with("new ") {
            "constructor"
        } else {
            self.text(call.name)
        };
        handed.gives(scope, &call.receiver, name, &call.arguments);
    }
}

/// The members of `{store:new Store();limit:open();}`.
fn members(object: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = object
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or_default();
    std::iter::from_fn(move || {
        let (key, behind) = rest.split_once(':')?;
        let mut depth = 0_usize;
        let end = behind.bytes().position(|byte| {
            match byte {
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && byte == b';'
        })?;
        let value = &behind[..end];
        rest = &behind[end + 1..];
        Some((key, value))
    })
}
