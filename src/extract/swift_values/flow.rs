//! What `crate::resolve::flow` follows in a Swift file: types with arguments (`rows: [Row]`), the
//! values of names (`let row = rows.first`), what closures give and on which call another one is
//! made. The bindings of the readers keep the head of a type alone or the element type that a
//! name has somewhere in the file; the lines here say what is written at the place.

use super::{Binding, Facts, FastMap, FastSet, RefKind, Scopes, Words, facts};
use crate::domain::facts::{SourceIdentity, SourceIdentityKind};

/// Characters of a type or value that is kept, tokens of one.
const LONGEST_KEPT: usize = 200;
const LONGEST: usize = 256;

#[derive(Default)]
pub(super) struct Lines {
    /// Names with a type that no other reader binds: `rows: inout [Row]`.
    pub bindings: Vec<Binding>,
    pub locals: String,
    fields: String,
    chains: String,
}

impl Lines {
    /// What a name holds that a binding of another reader gives only roughly.
    pub fn local(&mut self, byte: u32, name: &str, value: &str) {
        self.locals.push_str(&format!("{byte}\t{name}\t{value}\n"));
    }

    pub fn store(self, facts: &mut Facts) {
        let kinds = [
            (SourceIdentityKind::WrittenLocals, self.locals),
            (SourceIdentityKind::WrittenFields, self.fields),
            (SourceIdentityKind::CallChains, self.chains),
        ];
        let mut identities = facts
            .source_identities
            .take()
            .unwrap_or_default()
            .into_vec();
        for (kind, identity) in kinds {
            if !identity.is_empty() {
                identities.push(SourceIdentity {
                    kind,
                    index: 0,
                    identity,
                });
            }
        }
        identities.sort_by_key(|identity| (identity.kind, identity.index));
        facts.source_identities = (!identities.is_empty()).then(|| identities.into_boxed_slice());
    }
}

impl Words<'_> {
    /// The lines of a whole file.
    pub(super) fn follow(&self, scopes: &Scopes<'_>, facts: &Facts, lines: &mut Lines) {
        let calls: FastSet<u32> = facts
            .refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| reference.byte)
            .collect();
        // Where the readers bind a name of a line.
        let mut bound: FastMap<(&str, u32), u32> = FastMap::default();
        for binding in &facts.bindings {
            if binding.declared || binding.visibility.is_none() {
                bound.insert((binding.name.as_str(), binding.line), binding.value_byte);
            }
        }
        let mut read: FastSet<&str> = FastSet::default();
        for reference in &facts.refs {
            if let Some(path) = reference.qualifier.as_deref() {
                read.extend(path.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')));
            }
        }
        for at in 0..self.tokens.len() {
            let start = self.tokens[at].start;
            if self.is_word(at) && calls.contains(&start) {
                self.chain(at, &calls, lines);
                self.key_path(at, lines);
            }
            match self.at(at) {
                "{" => self.gives(at, lines),
                ":" if at > 0 && self.is_word(at - 1) => {
                    self.typed(at - 1, scopes, facts, &bound, lines);
                }
                "=" if at > 1
                    && self.is_word(at - 1)
                    && matches!(self.at(at - 2), "let" | "var")
                    && read.contains(self.at(at - 1)) =>
                {
                    self.valued(at - 1, scopes, facts, &bound, lines);
                }
                _ => {}
            }
        }
    }

    /// Behind the arguments and the closures of the call whose name is at `name`.
    fn behind_call(&self, name: usize) -> Option<usize> {
        let mut at = name + 1;
        if self.at(at) == "<" {
            at = self
                .behind_types(at)
                .filter(|&end| self.at(end) == "(" || self.at(end) == "{")?;
        }
        let mut called = false;
        if self.at(at) == "(" && self.joined(at - 1) {
            at = self.behind(at)?;
            called = true;
        }
        if self.at(at) == "{" && !self.ends_line(at - 1) && !self.opens_body(at) {
            at = self.behind(at)?;
            called = true;
            // `last: { .. }`
            while self.is_word(at) && self.at(at + 1) == ":" && self.at(at + 2) == "{" {
                at = self.behind(at + 2)?;
            }
        }
        called.then_some(at)
    }

    /// `first` behind `rows.filter { $0.old }?.first()`.
    fn chain(&self, name: usize, calls: &FastSet<u32>, lines: &mut Lines) {
        let Some(mut at) = self.behind_call(name) else {
            return;
        };
        while matches!(self.at(at), "?" | "!") {
            at += 1;
        }
        if self.at(at) == "." && self.is_word(at + 1) {
            let next = self.tokens[at + 1].start;
            if calls.contains(&next) {
                lines
                    .chains
                    .push_str(&format!("{next}\t{}\n", self.tokens[name].start));
            }
        }
    }

    /// `rows.map(\.page)` gives the page of a row.
    fn key_path(&self, name: usize, lines: &mut Lines) {
        let open = name + 1;
        let first = open + 1;
        if self.at(open) != "(" || self.at(first) != "\\" || self.at(first + 1) != "." {
            return;
        }
        let mut last = first + 2;
        while self.is_word(last) && self.at(last + 1) == "." {
            last += 2;
        }
        let Some(path) = self
            .spelled(first + 2, last + 1)
            .filter(|_| self.is_word(last) && matches!(self.at(last + 1), ")" | ","))
        else {
            return;
        };
        let token = &self.tokens[first];
        lines.local(
            self.tokens[name].start,
            facts::LAMBDA_RESULT,
            &format!("{}:{}:\\{path}", token.start, token.line),
        );
    }

    /// The name of the call that takes the closure at `brace`.
    fn taker(&self, brace: usize) -> Option<usize> {
        let before = brace.checked_sub(1)?;
        let mut name = match self.at(before) {
            ")" => self.before(before)?.checked_sub(1)?,
            "(" => before.checked_sub(1)?,
            ":" => {
                // `first(where: { .. })`, `Dictionary(grouping: rows, by: { .. })`
                let mut at = before;
                for _ in 0..LONGEST {
                    at = at.checked_sub(1)?;
                    match self.at(at) {
                        ")" | "]" | "}" => at = self.before(at)?,
                        "(" => break,
                        "{" | "[" | ";" => return None,
                        _ => {}
                    }
                }
                (self.at(at) == "(").then_some(at)?.checked_sub(1)?
            }
            _ if self.is_word(before) && !self.ends_line(before) => before,
            _ => return None,
        };
        if self.at(name) == ">" {
            name = self.before_types(name)?.checked_sub(1)?;
        }
        self.is_word(name).then_some(name)
    }

    /// `{ row in row.page }` gives a page to the call that takes it.
    fn gives(&self, brace: usize, lines: &mut Lines) {
        if self.opens_body(brace) {
            return;
        }
        let (Some(taker), Some(end)) = (self.taker(brace), self.behind(brace)) else {
            return;
        };
        let (_, behind) = self.closure_names(brace);
        let mut first = brace + 1;
        if self.at(behind) == "in" {
            first = behind + 1;
        }
        if self.at(first) == "return" {
            first += 1;
        }
        let Some((value, last)) = self.held(first) else {
            return;
        };
        if last + 1 == end {
            let token = &self.tokens[first];
            lines.local(
                self.tokens[taker].start,
                facts::LAMBDA_RESULT,
                &format!("{}:{}:{value}", token.start, token.line),
            );
        }
    }

    /// A value as a path, `=[Row]` for one whose text states its type, and the index behind it.
    fn held(&self, first: usize) -> Option<(String, usize)> {
        if let Some((written, end)) = self.literal(first) {
            return Some((format!("={written}"), end));
        }
        let (path, end) = self.path(first)?;
        // `rows[1]`
        if self.at(end) == "["
            && self.joined(end - 1)
            && let Some(behind) = self.behind(end)
        {
            return Some((format!("{path}[]"), behind));
        }
        if self.at(end) == "as" {
            let from = end + 1 + usize::from(matches!(self.at(end + 1), "?" | "!"));
            let to = self.type_end(from)?;
            return Some((format!("={}", self.kept(from, to)?), to));
        }
        let plain = !matches!(path.as_str(), "nil" | "true" | "false")
            && path.starts_with(|ch: char| ch.is_alphabetic() || matches!(ch, '_' | '$'));
        plain.then_some((path, end))
    }

    /// The type that a literal or a call of a type with arguments states: `[Row]` of `[Row(1)]`,
    /// `[Row]()` and `Array<Row>()`.
    fn literal(&self, first: usize) -> Option<(String, usize)> {
        if self.at(first) == "[" {
            let end = self.behind(first)?;
            if self.at(end) == "(" && self.joined(end - 1) {
                let written = self.kept(first, end)?;
                let behind = self.behind(end)?;
                return (self.at(behind) != ".").then_some((written, behind));
            }
            // Each item makes the same type.
            let (mut item, mut key): (Option<&str>, bool) = (None, false);
            let mut at = first + 1;
            while at + 1 < end {
                if self.at(at + 1) == ":" {
                    key = true;
                    at += 2;
                }
                let class = self.at(at);
                let made = self.is_word(at)
                    && class.starts_with(char::is_uppercase)
                    && self.at(at + 1) == "(";
                let behind = made.then(|| self.behind(at + 1)).flatten()?;
                if item.is_some_and(|item| item != class) {
                    return None;
                }
                item = Some(class);
                at = behind + usize::from(self.at(behind) == ",");
                if behind + 1 < end && self.at(behind) != "," {
                    return None;
                }
            }
            let item = item.filter(|_| self.at(end) != ".")?;
            let written = if key {
                format!("[String: {item}]")
            } else {
                format!("[{item}]")
            };
            return Some((written, end));
        }
        // `(Cat(), Dog())`, `(cat: Cat(), dog: Dog())`
        if self.at(first) == "(" {
            let end = self.behind(first)?;
            let mut items = Vec::new();
            let mut at = first + 1;
            while at + 1 < end {
                let named = self.is_word(at) && self.at(at + 1) == ":";
                let class = at + 2 * usize::from(named);
                let made = self.is_word(class)
                    && self.at(class).starts_with(char::is_uppercase)
                    && self.at(class + 1) == "(";
                let behind = made.then(|| self.behind(class + 1)).flatten()?;
                items.push(match named {
                    true => format!("{}: {}", self.at(at), self.at(class)),
                    false => self.at(class).to_owned(),
                });
                if behind + 1 < end && self.at(behind) != "," {
                    return None;
                }
                at = behind + 1;
            }
            let whole = items.len() > 1 && self.at(end) != ".";
            return whole.then(|| (format!("({})", items.join(", ")), end));
        }
        // `Stack<Row>()`
        if self.is_word(first) && self.at(first + 1) == "<" {
            let end = self.behind_types(first + 1)?;
            if self.at(end) == "(" {
                let behind = self.behind(end)?;
                let whole = self.at(behind) != "." && self.at(behind) != "{";
                return whole
                    .then(|| self.kept(first, end))
                    .flatten()
                    .map(|it| (it, behind));
            }
        }
        None
    }

    /// The text between two tokens on one line, if it is short enough.
    fn kept(&self, first: usize, end: usize) -> Option<String> {
        let text = facts::normalize_space(self.spelled(first, end)?);
        (text.len() <= LONGEST_KEPT && !text.contains('\t')).then(|| text.to_string())
    }

    /// Behind the type that starts at a token.
    fn type_end(&self, start: usize) -> Option<usize> {
        let mut at = start;
        loop {
            while self.at(at) == "@" {
                at += 2;
            }
            while matches!(
                self.at(at),
                "any" | "some" | "inout" | "borrowing" | "consuming" | "sending" | "isolated"
            ) {
                at += 1;
            }
            let mut called = false;
            match self.at(at) {
                "(" => {
                    at = self.behind(at)?;
                    called = true;
                }
                "[" => at = self.behind(at)?,
                _ if self.is_word(at) => {
                    at += 1;
                    loop {
                        if self.at(at) == "<" {
                            at = self.behind_types(at)?;
                        }
                        if self.at(at) != "." || !self.is_word(at + 1) {
                            break;
                        }
                        at += 2;
                    }
                }
                _ => return None,
            }
            while matches!(self.at(at), "?" | "!") && self.joined(at - 1) {
                at += 1;
            }
            if called {
                while matches!(self.at(at), "async" | "throws" | "rethrows") {
                    at += 1;
                }
                if self.at(at) == "-" && self.at(at + 1) == ">" {
                    at += 2;
                    continue;
                }
            }
            return (at < start + LONGEST).then_some(at);
        }
    }

    /// `rows: [Row]`, `run: (Row) -> Page`: a type that is more than a name.
    fn typed(
        &self,
        name: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        bound: &FastMap<(&str, u32), u32>,
        lines: &mut Lines,
    ) {
        let Some(end) = self.type_end(name + 2) else {
            return;
        };
        let Some(written) = self
            .kept(name + 2, end)
            .filter(|written| written.contains(['<', '[', '(']))
        else {
            return;
        };
        let token = &self.tokens[name];
        let text = self.at(name);
        let before = self.at(name.wrapping_sub(1));
        match bound.get(&(text, token.line)) {
            Some(&byte) => lines.local(byte, text, &written),
            // A parameter or a local value; a label of a call has no type behind it.
            None if matches!(before, "let" | "var" | "_" | "(" | ",")
                || name > 0 && self.is_word(name - 1) =>
            {
                let scope = scopes.at(token.start as usize);
                let held = scope
                    .is_some_and(|scope| facts.symbols[scope as usize].kind().is_callable())
                    && self.is_declared(name);
                if held {
                    lines.local(token.start, text, &written);
                    let kept = format!("{}{written}", facts::FULL_TYPE_PREFIX);
                    lines
                        .bindings
                        .push(self.binding(scopes, name, kept, true, None));
                }
            }
            None => {}
        }
        self.field(name, &written, scopes, facts, lines);
    }

    /// Whether a name with a type is a local value or a parameter, no label of a call.
    fn is_declared(&self, name: usize) -> bool {
        if matches!(self.at(name.wrapping_sub(1)), "let" | "var") {
            return true;
        }
        let mut at = name;
        for _ in 0..LONGEST {
            let Some(before) = at.checked_sub(1) else {
                return false;
            };
            at = before;
            match self.at(at) {
                ")" | "]" | "}" => match self.before(at) {
                    Some(open) => at = open,
                    None => return false,
                },
                "(" => return self.takes_parameters(at),
                "{" | "[" | ";" => return false,
                _ => {}
            }
        }
        false
    }

    /// Keeps the type or `@value` of a property with its class.
    fn field(
        &self,
        name: usize,
        value: &str,
        scopes: &Scopes<'_>,
        facts: &Facts,
        lines: &mut Lines,
    ) {
        let declares = matches!(self.at(name.wrapping_sub(1)), "let" | "var");
        let class = scopes
            .at(self.tokens[name].start as usize)
            .filter(|&scope| declares && facts.symbols[scope as usize].kind().is_type());
        if let Some(class) = class {
            lines
                .fields
                .push_str(&format!("{class}\t{}\t{value}\n", self.at(name)));
        }
    }

    /// `let rows = [Row()]`, `let row = rows.first`.
    fn valued(
        &self,
        name: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        bound: &FastMap<(&str, u32), u32>,
        lines: &mut Lines,
    ) {
        let first = name + 2;
        let Some((value, end)) = self.held(first) else {
            return;
        };
        let ends = matches!(self.at(end), "" | "," | ";" | ")" | "}" | "else" | "{")
            || self.ends_line(end - 1)
            // `rows.first ?? Row()`
            || self.at(end) == "?" && self.at(end + 1) == "?";
        if !ends {
            return;
        }
        let token = &self.tokens[name];
        let text = self.at(name);
        let written = value.strip_prefix('=');
        let local = written.map_or_else(
            || format!("@{}{value}", facts::TYPEOF_PREFIX),
            str::to_owned,
        );
        // Without a binding the name hides what it was, from its own place on.
        let mut places = vec![token.start];
        places.extend(
            bound
                .get(&(text, token.line))
                .copied()
                .filter(|&byte| byte != token.start),
        );
        for byte in places {
            lines.local(byte, text, &local);
        }
        let place = &self.tokens[first];
        let kept = written.map_or_else(
            || format!("@{}:{}:{value}", place.start, place.line),
            str::to_owned,
        );
        self.field(name, &kept, scopes, facts, lines);
    }

    /// The names of a closure and `$1` that no other reader binds.
    pub(super) fn more_names(
        &self,
        brace: usize,
        first: &Binding,
        places: &[usize],
    ) -> Vec<Binding> {
        let Some(end) = self.behind(brace) else {
            return Vec::new();
        };
        let inside = |at: &&usize| **at < end;
        let from = places.partition_point(|&at| at < brace);
        let Some(&at) = places.get(from..).and_then(|rest| rest.iter().find(inside)) else {
            return Vec::new();
        };
        let Some(chain) = first.type_name.strip_suffix("x0") else {
            return Vec::new();
        };
        vec![Binding {
            name: self.at(at).into(),
            type_name: format!("{chain}x1").into(),
            ..first.clone()
        }]
    }
}
