//! What a Ruby file says about a value without `row = Row.new`: checks (`is_a?`, `case`,
//! `rescue Late => error`), defaults of parameters, several names at once and branches that all
//! make the same.

use super::{
    Binding, Facts, FastMap, FastSet, LONGEST_CALL, NO_BYTE, Scopes, Words, is_constant, type_of,
};

/// Tokens of one condition or value that are looked through.
const LONGEST_CHECK: usize = 64;
/// Classes that the branches of one value can make.
const MOST_CLASSES: usize = 4;

impl Words<'_> {
    /// Names whose class a check, a default or a list of values tells.
    pub(super) fn told(&self, scopes: &Scopes<'_>) -> Vec<Binding> {
        let clauses = self.clauses();
        let mut found = Vec::new();
        // `ROW = Row.new`
        for &at in self.constants.values() {
            if let Some((path, end)) = self.path(at + 2)
                && self.ends_statement(end)
                && type_of(&path) != path
                && is_constant(&type_of(&path))
                // These make a class.
                && !matches!(path.as_str(), "Struct.new()" | "Class.new()" | "Module.new()")
            {
                let mut constant = self.binding(scopes, at, type_of(&path), false, None);
                constant.value_byte = NO_BYTE;
                found.push(constant);
            }
        }
        found.sort_unstable_by_key(|constant: &Binding| constant.line);
        for at in 0..self.tokens.len() {
            match self.at(at) {
                "is_a?" | "kind_of?" | "instance_of?" => {
                    found.extend(self.checked(at, &clauses, scopes));
                }
                "case" if self.is_keyword(at) => self.cases(at, &clauses, scopes, &mut found),
                "rescue" if self.is_keyword(at) => {
                    // `rescue Late => error`
                    if let Some((class, end)) = self.class_name(at + 1)
                        && self.at(end) == "="
                        && self.at(end + 1) == ">"
                        && self.is_word(end + 2)
                        && self.ends_statement(end + 3)
                    {
                        found.push(self.binding(scopes, end + 2, class, false, None));
                    }
                }
                "def" if self.is_keyword(at) => self.defaults(at, scopes, &mut found),
                "," if at > 0 && self.is_word(at - 1) && self.starts_statement(at - 1) => {
                    self.several(at - 1, scopes, &mut found);
                }
                _ => {}
            }
        }
        found
    }

    /// `else`, `elsif`, `when` and `in` of each branch, in the order of the file.
    fn clauses(&self) -> FastMap<u32, Vec<usize>> {
        let mut clauses: FastMap<u32, Vec<usize>> = FastMap::default();
        for at in 0..self.tokens.len() {
            if matches!(
                self.at(at),
                "else" | "elsif" | "when" | "in" | "rescue" | "ensure"
            ) && self.is_keyword(at)
                && (self.starts_statement(at) || self.at(at) == "else")
                && let Some(Some(branch)) = self.branches.inside.get(at)
            {
                clauses.entry(*branch).or_default().push(at);
            }
        }
        clauses
    }

    /// Where the part of the branch around `at` ends: its next clause or its `end`.
    fn part_end(&self, at: usize, clauses: &FastMap<u32, Vec<usize>>) -> Option<usize> {
        let branch = (*self.branches.inside.get(at)?)?;
        let next = clauses.get(&branch).and_then(|clauses| {
            let next = clauses.partition_point(|&clause| clause <= at);
            clauses.get(next).copied()
        });
        let end = self.branches.ranges.get(branch as usize)?.1;
        Some(next.unwrap_or(end))
    }

    /// `Shop::Row` at `at` and the index behind it.
    fn class_name(&self, at: usize) -> Option<(String, usize)> {
        let (path, end) = self.path(at)?;
        is_constant(&path).then_some((path, end))
    }

    /// The value of `name` in the bytes between two tokens.
    fn holds(
        &self,
        scopes: &Scopes<'_>,
        name: usize,
        class: String,
        from: usize,
        to: usize,
    ) -> Option<Binding> {
        let start = self.tokens.get(from)?.start;
        let end = self.tokens.get(to).map_or(u32::MAX, |token| token.start);
        (start < end).then(|| self.binding(scopes, name, class, false, Some(start..end)))
    }

    /// `row.is_a?(Row)`: in `if` and behind `&&`, in front of a modifier, and behind
    /// `return unless ..`.
    fn checked(
        &self,
        at: usize,
        clauses: &FastMap<u32, Vec<usize>>,
        scopes: &Scopes<'_>,
    ) -> Option<Binding> {
        let name = at.checked_sub(2)?;
        let local = self.at(at - 1) == "."
            && self.is_word(name)
            && self
                .at(name)
                .starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
            && !matches!(self.at(name), "self" | "super");
        if !local || name > 0 && self.at(name - 1) == "." {
            return None;
        }
        let brackets = self.at(at + 1) == "(";
        let (class, end) = self.class_name(at + 1 + usize::from(brackets))?;
        if brackets && self.at(end) != ")" {
            return None;
        }
        let behind = end + usize::from(brackets);
        let line = self.line_end(at);
        // The word that the condition belongs to, with nothing but `&&` in between.
        let mut word = name;
        for _ in 0..LONGEST_CHECK {
            word = word.checked_sub(1)?;
            match self.at(word) {
                "if" | "elsif" | "unless" | "while" | "\n" | ";" => break,
                "|" | "or" | "!" | "not" | "?" | "{" | "(" | "=" => return None,
                _ => {}
            }
        }
        let rest = behind..line.min(behind + LONGEST_CHECK);
        let either = rest
            .clone()
            .any(|at| self.at(at) == "or" || self.at(at) == "|" && self.at(at + 1) == "|");
        if either {
            return None;
        }
        match self.at(word) {
            "if" | "elsif" | "while" if self.starts_value(word) || self.at(word) == "elsif" => {
                self.holds(scopes, name, class, behind, self.part_end(behind, clauses)?)
            }
            "if" => {
                // `row.sell if row.is_a?(Row)`
                let mut first = word;
                while first > 0 && !self.starts_statement(first) {
                    first -= 1;
                    if word - first > LONGEST_CHECK {
                        return None;
                    }
                }
                self.holds(scopes, name, class, first, word)
            }
            "unless" if !self.starts_value(word) && behind == line => {
                let mut first = word;
                while first > 0 && !self.starts_statement(first) {
                    first -= 1;
                    if word - first > LONGEST_CHECK {
                        return None;
                    }
                }
                if !matches!(self.at(first), "return" | "raise" | "next" | "break") {
                    return None;
                }
                let block = self.inside[at].map(|block| self.blocks[block as usize].close);
                let part = self.part_end(at, clauses);
                let end = block.unwrap_or(usize::MAX).min(part.unwrap_or(usize::MAX));
                self.holds(scopes, name, class, line, end)
            }
            "\n" | ";" if self.at(behind) == "&" && self.at(behind + 1) == "&" => {
                self.holds(scopes, name, class, behind, line)
            }
            _ => None,
        }
    }

    /// `case row when Row`, `in Row => row`, `in { row: Row => row }`.
    fn cases(
        &self,
        at: usize,
        clauses: &FastMap<u32, Vec<usize>>,
        scopes: &Scopes<'_>,
        found: &mut Vec<Binding>,
    ) {
        let name = at + 1;
        let local = self.is_word(name)
            && self.ends_statement(name + 1)
            && self
                .at(name)
                .starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_');
        let Some(Some(branch)) = self.branches.inside.get(name) else {
            return;
        };
        let Some(own) = clauses.get(branch) else {
            return;
        };
        for &clause in own.iter().take(LONGEST_CALL) {
            if !matches!(self.at(clause), "when" | "in") {
                continue;
            }
            if local
                && let Some((class, end)) = self.class_name(clause + 1)
                && (self.ends_statement(end)
                    || self.at(end) == "then"
                    || self.at(end) == "=" && self.at(end + 1) == ">")
                && let Some(part) = self.part_end(clause, clauses)
            {
                found.extend(self.holds(scopes, name, class, end, part));
            }
            if self.at(clause) == "in" {
                for sign in clause + 2..self.line_end(clause).min(clause + LONGEST_CHECK) {
                    if self.at(sign) == "="
                        && self.at(sign + 1) == ">"
                        && self.is_word(sign + 2)
                        && let Some(first) = self.receiver_start(sign)
                        && let Some((class, end)) = self.class_name(first)
                        && end == sign
                        && self.at(first - 1) != "|"
                    {
                        found.push(self.binding(scopes, sign + 2, class, false, None));
                    }
                }
            }
        }
    }

    /// `def sell(row = Row.new, page: Page.new)`: the caller can hand over something else.
    fn defaults(&self, def: usize, scopes: &Scopes<'_>, found: &mut Vec<Binding>) {
        let open = def + if self.at(def + 2) == "." { 4 } else { 2 };
        let Some(end) = self.behind(open).filter(|_| self.at(open) == "(") else {
            return;
        };
        for name in open + 1..end.min(open + LONGEST_CALL) {
            if matches!(self.at(name - 1), "(" | "," | "\n")
                && self.is_word(name)
                && matches!(self.at(name + 1), "=" | ":")
                && let Some((path, behind)) = self.path(name + 2)
                && matches!(self.at(behind), "," | ")" | "\n")
                && path.strip_suffix(".new()").is_some_and(is_constant)
            {
                found.push(self.binding(scopes, name, path, false, None));
            }
        }
    }

    /// `row, page = Row.new, Page.new`
    fn several(&self, first: usize, scopes: &Scopes<'_>, found: &mut Vec<Binding>) {
        let mut names = vec![first];
        let mut at = first + 1;
        while self.at(at) == "," && self.is_word(at + 1) && names.len() < LONGEST_CHECK {
            names.push(at + 1);
            at += 2;
        }
        if self.at(at) != "=" || matches!(self.at(at + 1), "=" | "~" | ">") {
            return;
        }
        let mut values = Vec::new();
        loop {
            let Some((path, end)) = self.path(at + 1) else {
                return;
            };
            values.push(path);
            at = end;
            if self.at(at) != "," {
                break;
            }
        }
        if values.len() != names.len() || !self.ends_statement(at) {
            return;
        }
        for (name, path) in names.into_iter().zip(values) {
            if !self.at(name).starts_with('@') {
                found.push(self.binding(scopes, name, type_of(&path), false, None));
            }
        }
    }

    /// What `if`, `case` and `begin` at `start` give when each branch gives the same, or
    /// `sold ? Row.new : nil`, with the index behind it.
    pub(super) fn chosen(&self, start: usize) -> Option<(String, usize)> {
        if !matches!(self.at(start), "if" | "unless" | "case" | "begin") {
            let mut at = start;
            while !self.ends_statement(at) && self.at(at) != "?" {
                if at > start + LONGEST_CHECK {
                    return None;
                }
                at = match self.at(at) {
                    "(" | "[" | "{" => self.behind(at)?,
                    // `sold? ? a : b`
                    _ if self.at(at + 1) == "?" && self.at(at + 2) == "?" => at + 2,
                    _ => at + 1,
                };
            }
            if self.at(at) != "?" {
                return None;
            }
            let (one, colon) = self.part(at + 1)?;
            if self.at(colon) != ":" {
                return None;
            }
            let (other, end) = self.part(colon + 1)?;
            return Some((same(one, other)?, end));
        }
        let ranges = &self.branches.ranges;
        let index = ranges.binary_search_by_key(&start, |range| range.0).ok()?;
        let (_, end) = ranges[index];
        if end <= start {
            return None;
        }
        let mut parts = Vec::new();
        let mut from = start;
        for at in start + 1..=end.min(start + LONGEST_CALL) {
            let own = self.branches.inside.get(at).copied().flatten() == Some(index as u32);
            if own
                && (at == end
                    || self.is_keyword(at)
                        && matches!(
                            self.at(at),
                            "else" | "elsif" | "when" | "in" | "rescue" | "ensure"
                        ))
            {
                parts.push((from, at));
                from = at;
            }
        }
        if from == start && parts.is_empty() || parts.last()?.1 != end {
            return None;
        }
        let mut found: Option<String> = None;
        for (from, to) in parts {
            match self.at(from) {
                "case" | "ensure" => continue,
                _ => {}
            }
            let mut last = to;
            while last > from && matches!(self.at(last - 1), "\n" | ";") {
                last -= 1;
            }
            let mut first = last;
            while first > from + 1 && !matches!(self.at(first - 1), "\n" | ";" | "then" | "else") {
                first -= 1;
                if matches!(self.at(first), ")" | "]" | "}") {
                    first = self.before(first)?;
                }
            }
            if matches!(self.at(first), "raise" | "return" | "next" | "break") {
                continue;
            }
            let (value, behind) = self.part(first)?;
            if behind != last {
                return None;
            }
            found = match (found, value) {
                (None, value) => value,
                (found, None) => found,
                (Some(found), Some(value)) if found == value => Some(value),
                // `if path then FileRows.new else TextRows.new end`
                (Some(found), Some(value)) => Some(either(&found, &value)?),
            };
        }
        Some((found?, end + 1))
    }

    /// The type of one branch, `None` for `nil`, and the index behind it.
    fn part(&self, at: usize) -> Option<(Option<String>, usize)> {
        if self.at(at) == "nil" {
            return Some((None, at + 1));
        }
        let (path, end) = self.path(at)?;
        Some((Some(type_of(&path)), end))
    }
}

/// Two classes, one of which the value has: `FileRows&TextRows`.
fn either(one: &str, other: &str) -> Option<String> {
    let several = one.split('&').count() >= MOST_CLASSES;
    let classes = one.split('&').all(is_constant) && is_constant(other);
    if several || !classes {
        return None;
    }
    Some(match one.split('&').any(|known| known == other) {
        true => one.to_owned(),
        false => format!("{one}&{other}"),
    })
}

fn same(one: Option<String>, other: Option<String>) -> Option<String> {
    match (one, other) {
        (Some(one), Some(other)) => (one == other).then_some(one),
        (one, other) => one.or(other),
    }
}

/// `Row.new` of `Row.new.dup.freeze`: these give the object itself or a copy.
pub(super) fn without_copies(receiver: &str) -> Option<String> {
    const COPIES: [&str; 5] = ["freeze", "dup", "clone", "itself", "tap"];
    let is_copy = |part: &str| COPIES.contains(&part.trim_end_matches("()"));
    let mut parts = receiver.split('.');
    let first = parts.next()?;
    if receiver.contains(' ') || !receiver.split('.').skip(1).any(is_copy) {
        return None;
    }
    let mut kept = first.to_owned();
    for part in parts.filter(|part| !is_copy(part)) {
        kept.push('.');
        kept.push_str(part);
    }
    Some(kept)
}

impl Words<'_> {
    /// `row.sell` of `attr_reader :row` is `@row.sell`, unless a local has the name.
    pub(super) fn read_fields(
        &self,
        typed: &FastSet<(u32, &str)>,
        scopes: &Scopes<'_>,
        facts: &mut Facts,
    ) {
        if typed.is_empty() {
            return;
        }
        let locals = self.locals(scopes);
        let mut renamed = Vec::new();
        for (index, reference) in facts.refs.iter().enumerate() {
            let Some(receiver) = reference.qualifier.as_deref() else {
                continue;
            };
            let head = receiver.split(['.', '(']).next().unwrap_or_default();
            if reference.byte == NO_BYTE || receiver[head.len()..].starts_with('(') {
                continue;
            }
            let Some(class) = self.class_at(scopes, reference.byte as usize, facts) else {
                continue;
            };
            if typed.contains(&(class, head)) && !locals.contains(&(reference.scope, head)) {
                renamed.push((index, format!("@{receiver}")));
            }
        }
        for (index, receiver) in renamed {
            facts.refs[index].qualifier = Some(receiver.into());
        }
    }
}
