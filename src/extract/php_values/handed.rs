//! What the calls of a PHP file hand over (`SourceIdentityKind::HandedArguments`), for the
//! parameters without a type, native or documented: `build(new Setting())`.

use super::super::handed::Handed;
use super::{
    Binding, Facts, FastMap, FastSet, NO_BYTE, RefKind, Scopes, Words, facts, set_field, type_of,
};

/// Locals that lead from one to the next: `$a = $b; $b = $c`.
const MOST_LOCALS: usize = 4;
/// Arguments of one call that are read.
const MOST_ARGUMENTS: usize = 16;

/// A parameter without a type: its function, its place, its name with `$` and its token.
pub(super) struct Untyped {
    function: u32,
    place: usize,
    name: String,
    at: usize,
}

impl Untyped {
    /// What the parameter holds: whatever the calls of its function hand over.
    fn written(&self) -> String {
        format!("{}{}:{}", facts::HANDED_PREFIX, self.function, self.name)
    }

    fn is(&self, function: u32, name: &str) -> bool {
        self.function == function && self.name[1..] == *name
    }
}

/// What the names of a file hold, by name, in the order of their places.
type Held<'f> = FastMap<&'f str, Vec<&'f Binding>>;

impl Words<'_> {
    /// The parameters that neither the code nor a comment gives a type.
    pub(super) fn untyped(
        &self,
        scopes: &Scopes<'_>,
        facts: &mut Facts,
        documented: &[Binding],
    ) -> Vec<Untyped> {
        let known: FastSet<(Option<u32>, &str)> = facts
            .bindings
            .iter()
            .chain(documented)
            .map(|binding| (binding.scope, binding.name.as_str()))
            .collect();
        let mut found = Vec::new();
        let mut promoted = Vec::new();
        for at in 0..self.tokens.len() {
            if self.at(at) != "function" || at > 0 && matches!(self.at(at - 1), ">" | ":") {
                continue;
            }
            let name = at + 1 + usize::from(self.at(at + 1) == "&");
            if !self.is_word(name) || self.at(name + 1) != "(" {
                continue;
            }
            let Some(function) = scopes.at(self.tokens[at].start as usize) else {
                continue;
            };
            let own = &facts.symbols[function as usize];
            let Some(behind) = self.behind(name + 1) else {
                continue;
            };
            if own.name.as_str() != self.at(name) || !own.kind().is_callable() {
                continue;
            }
            for (place, range) in self.items(name + 2, behind - 1).into_iter().enumerate() {
                let Some(dollar) = range.clone().find(|&at| self.at(at) == "$") else {
                    continue;
                };
                let field = dollar > range.start
                    && matches!(self.at(dollar - 1), "private" | "protected" | "public");
                if dollar != range.start && !field {
                    continue;
                }
                let name = format!("${}", self.at(dollar + 1));
                if known.contains(&(Some(function), name.as_str())) {
                    continue;
                }
                let parameter = Untyped {
                    function,
                    place,
                    name,
                    at: dollar,
                };
                if let Some(class) = own.parent.filter(|_| field) {
                    promoted.push((class, self.at(dollar + 1), parameter.written()));
                }
                found.push(parameter);
            }
        }
        for (class, name, written) in promoted {
            set_field(facts, class, name, written);
        }
        found
    }

    /// The items of a list between two tokens.
    fn items(&self, start: usize, end: usize) -> Vec<std::ops::Range<usize>> {
        let mut found = Vec::new();
        let (mut at, mut first) = (start, start);
        while at < end && found.len() < MOST_ARGUMENTS {
            match self.at(at) {
                "(" | "[" | "{" => at = self.behind(at).unwrap_or(end),
                "," => {
                    found.push(first..at);
                    at += 1;
                    first = at;
                }
                _ => at += 1,
            }
        }
        if first < end {
            found.push(first..end);
        }
        found
    }

    /// `$this->row = $row` of such a parameter.
    pub(super) fn handed_property(
        &self,
        untyped: &[Untyped],
        method: u32,
        name: &str,
    ) -> Option<String> {
        let parameter = untyped.iter().find(|it| it.is(method, name))?;
        Some(parameter.written())
    }

    /// Binds these parameters: what the code does with the names counts as for any other.
    pub(super) fn bind_untyped(
        &self,
        untyped: &[Untyped],
        scopes: &Scopes<'_>,
        found: &mut Vec<Binding>,
    ) {
        found.extend(
            untyped
                .iter()
                .map(|it| self.named(scopes, it.at, it.written(), false)),
        );
    }

    /// Writes down what the functions take and what the calls hand over.
    pub(super) fn hand_over(&self, untyped: &[Untyped], facts: &mut Facts) {
        let mut handed = Handed::default();
        for it in untyped {
            handed.takes(it.function, &it.place.to_string(), &it.name);
            handed.takes(it.function, &format!("{}:", &it.name[1..]), &it.name);
        }
        let mut held: Held<'_> = FastMap::default();
        for binding in &facts.bindings {
            if binding.name.starts_with('$') && binding.value_byte != NO_BYTE {
                held.entry(binding.name.as_str()).or_default().push(binding);
            }
        }
        for bindings in held.values_mut() {
            bindings.sort_by_key(|binding| binding.value_byte);
        }
        for reference in &facts.refs {
            if reference.kind != RefKind::Call || reference.byte == NO_BYTE || reference.arity == 0
            {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            // `new \App\Row(` names its last part.
            let mut open = at;
            while self.is_word(open) || self.at(open) == "\\" {
                open += 1;
            }
            let Some(behind) = self.behind(open).filter(|_| self.at(open) == "(") else {
                continue;
            };
            let place = (reference.scope, reference.byte);
            let mut arguments = Vec::new();
            for (index, range) in self.items(open + 1, behind - 1).into_iter().enumerate() {
                if self.at(range.start) == "." {
                    break;
                }
                let keyword = self.is_word(range.start)
                    && self.at(range.start + 1) == ":"
                    && self.at(range.start + 2) != ":";
                let (key, value) = if keyword {
                    (format!("{}:", self.at(range.start)), range.start + 2)
                } else {
                    (index.to_string(), range.start)
                };
                let written = if self.at(value) == "$"
                    && self.at(value + 1) == "this"
                    && value + 2 == range.end
                {
                    Some("$this".to_owned())
                } else {
                    self.path(value)
                        .filter(|(_, end)| *end == range.end)
                        .and_then(|(path, _)| {
                            let made = self.at(value) == "new";
                            self.closed(&path, made, place, &held, MOST_LOCALS)
                        })
                };
                arguments.extend(written.map(|written| (key, written)));
            }
            if arguments.is_empty() {
                continue;
            }
            let mut first = at;
            while first > 0 && (self.at(first - 1) == "\\" || self.at(first) == "\\") {
                first -= 1;
            }
            let made = first > 0 && self.at(first - 1) == "new";
            let name = reference.name.as_str();
            if made {
                let class = self.written_type(first).map(|(class, _)| class);
                let Some(class) = class else { continue };
                handed.gives(
                    reference.scope,
                    &format!("new {class}"),
                    "__construct",
                    &arguments,
                );
                continue;
            }
            let receiver = match reference.qualifier.as_deref() {
                None => Some(String::new()),
                Some(own @ ("self" | "static" | "parent")) => Some(own.to_owned()),
                Some(class)
                    if class.starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '\\') =>
                {
                    Some(class.to_owned())
                }
                Some("$this") => Some("$this".to_owned()),
                Some(_) => at
                    .checked_sub(2)
                    .filter(|&arrow| self.at(arrow) == "-" && self.at(arrow + 1) == ">")
                    .map(|arrow| arrow - usize::from(arrow > 0 && self.at(arrow - 1) == "?"))
                    .and_then(|end| {
                        let start = self.receiver_start(end)?;
                        self.path_to(start, end)
                    })
                    .and_then(|path| self.closed(&path, false, place, &held, MOST_LOCALS)),
            };
            if let Some(receiver) = receiver {
                handed.gives(reference.scope, &receiver, name, &arguments);
            }
        }
        handed.finish(facts);
    }

    /// `$this.rows()` in front of the arrow at `end`.
    fn path_to(&self, start: usize, end: usize) -> Option<String> {
        let mut path = String::new();
        let mut at = start;
        while at < end {
            match self.at(at) {
                "(" => {
                    path.push_str("()");
                    at = self.behind(at)?;
                    continue;
                }
                "-" | ":" => {
                    path.push('.');
                    at += 2;
                    continue;
                }
                "?" => {}
                "$" => path.push('$'),
                _ if self.is_word(at) => path.push_str(self.at(at)),
                _ => return None,
            }
            at += 1;
        }
        Some(path)
    }

    /// `path` as the whole file reads it: a local by what it holds, a parameter by its function.
    fn closed(
        &self,
        path: &str,
        made: bool,
        (scope, byte): (Option<u32>, u32),
        held: &Held<'_>,
        steps: usize,
    ) -> Option<String> {
        if made && !path.contains('.') {
            return Some(path.to_owned());
        }
        if !path.starts_with('$') || path == "$this" || path.starts_with("$this.") {
            return if path == "$this" {
                Some(path.to_owned())
            } else {
                type_of(path)
            };
        }
        let head = path.split('.').next().unwrap_or_default();
        let rest = &path[head.len()..];
        let named = held.get(head)?;
        let earlier = named.partition_point(|binding| binding.value_byte <= byte);
        let binding = named[..earlier].iter().rev().find(|binding| {
            let within = binding
                .visibility
                .as_ref()
                .is_none_or(|range| range.contains(&byte));
            binding.scope == scope && within && self.is_over(binding.value_byte, byte)
        })?;
        let written = binding.type_name.as_str();
        if written.starts_with(facts::HANDED_PREFIX) {
            return Some(format!("{written}{rest}"));
        }
        let before = written
            .strip_prefix(facts::TYPEOF_PREFIX)
            .unwrap_or(written);
        if before.starts_with('$') {
            let earlier = (scope, binding.value_byte.saturating_sub(1));
            return self.closed(
                &format!("{before}{rest}"),
                false,
                earlier,
                held,
                steps.checked_sub(1)?,
            );
        }
        // A check, a list or nothing known.
        if before.is_empty() || before.contains(['|', '!', '#', ':', ' ', '[']) {
            return None;
        }
        if rest.is_empty() {
            Some(written.to_owned())
        } else {
            type_of(&format!("{before}{rest}"))
        }
    }

    /// Whether the statement that starts at the name at `from` is over at `byte`:
    /// `$row = wrap($row)` hands over what the name was before.
    fn is_over(&self, from: u32, byte: u32) -> bool {
        let name = self.tokens.partition_point(|token| token.start < from);
        let end = self.expression_end(name);
        from <= byte && self.start(end) <= byte
    }
}
