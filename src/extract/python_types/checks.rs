//! What the code itself says about a value: `isinstance`, `type(row) is Row`, the patterns of a
//! `match`.

use super::{Block, LONGEST, Origin, Places, Reader, UNKNOWN, grouped};
use crate::extract::fast::lexer::Tok;
use std::ops::Range;

/// What a condition says of a path: that it has one of these classes, or none of them.
#[derive(Clone)]
pub(super) struct Check {
    path: String,
    classes: String,
    holds: bool,
}

/// A path whose value the branches before left with less: `row!-<Row>` for what is no `Row`, read
/// at the byte of the first check.
pub(super) struct Left {
    path: String,
    value: String,
    at: u32,
}

/// The value that a `match` takes apart.
pub(super) struct Subject {
    path: Option<String>,
    value: String,
    at: u32,
}

/// What two conditions say together of which one holds: `isinstance(x, Disk) or isinstance(x, Lamp)`.
fn either(one: Vec<Check>, other: &[Check]) -> Vec<Check> {
    one.into_iter()
        .filter(|check| check.holds)
        .filter_map(|check| {
            let more = other
                .iter()
                .find(|more| more.holds && more.path == check.path)?;
            let inner = |classes: &str| {
                let text = classes.strip_prefix('<')?.strip_suffix('>')?;
                Some(text.to_owned())
            };
            let classes = format!("<{}|{}>", inner(&check.classes)?, inner(&more.classes)?);
            (classes.len() <= LONGEST).then_some(Check { classes, ..check })
        })
        .collect()
}

impl Reader<'_, '_> {
    /// What a condition says when it holds and when it fails.
    pub(super) fn tests(&self, condition: Range<usize>) -> (Vec<Check>, Vec<Check>) {
        self.tested(condition, 0)
    }

    fn tested(&self, condition: Range<usize>, depth: usize) -> (Vec<Check>, Vec<Check>) {
        const DEEPEST: usize = 32;
        let mut range = condition;
        while self.word(range.start) == "("
            && self.mates[range.start] + 1 == range.end
            && range.len() > 2
        {
            range = range.start + 1..range.end - 1;
        }
        if depth > DEEPEST {
            return Default::default();
        }
        let choices = self.parts(range.clone(), "or");
        if choices.len() > 1 {
            let mut fails = Vec::new();
            let mut all: Option<Vec<Check>> = None;
            for choice in choices {
                let (holds, fail) = self.tested(choice, depth + 1);
                fails.extend(fail);
                all = Some(match all {
                    None => holds,
                    Some(before) => either(before, &holds),
                });
            }
            return (all.unwrap_or_default(), fails);
        }
        let parts = self.parts(range.clone(), "and");
        if parts.len() > 1 {
            let holds = parts
                .into_iter()
                .flat_map(|part| self.tested(part, depth + 1).0)
                .collect();
            return (holds, Vec::new());
        }
        if self.word(range.start) == "not" && range.len() > 1 {
            let (holds, fails) = self.tested(range.start + 1..range.end, depth + 1);
            return (fails, holds);
        }
        let Some(check) = self.test(range) else {
            return Default::default();
        };
        let fails = Check {
            holds: !check.holds,
            ..check.clone()
        };
        (vec![check], vec![fails])
    }

    fn test(&self, range: Range<usize>) -> Option<Check> {
        let mut holds = true;
        let kind = self.word(range.start);
        let open = range.start + 1;
        if self.own_check || self.word(open) != "(" {
            return None;
        }
        let close = self.mates[open];
        if kind == "type" {
            // `type(row) is Row`, `type(row) == Row`
            let mut class = close + 1;
            match (self.word(class), self.word(class + 1)) {
                ("is", "not") => {
                    holds = !holds;
                    class += 2;
                }
                ("is", _) => class += 1,
                ("=", "=") => class += 2,
                ("!", "=") => {
                    holds = !holds;
                    class += 2;
                }
                _ => return None,
            }
            if class >= range.end {
                return None;
            }
            let path = self.path(open + 1..close)?;
            let classes = self.classes(class..range.end);
            return (classes != UNKNOWN).then_some(Check {
                path,
                classes,
                holds,
            });
        }
        if !matches!(kind, "isinstance" | "issubclass") || close + 1 != range.end {
            return None;
        }
        let arguments = self.parts(open + 1..close, ",");
        let [subject, classes] = arguments.as_slice() else {
            return None;
        };
        let path = self.path(subject.clone())?;
        let mut classes = self.classes(classes.clone());
        if kind == "issubclass" {
            classes = format!("<type[{}]>", classes.trim_matches(['<', '>']));
        }
        (classes != UNKNOWN).then_some(Check {
            path,
            classes,
            holds,
        })
    }

    /// `<Disk|Lamp>` for `Disk`, `(Disk, Lamp)` and `Disk | Lamp`.
    pub(super) fn classes(&self, range: Range<usize>) -> String {
        let mut range = range;
        if self.word(range.start) == "(" && self.mates[range.start] + 1 == range.end {
            range = range.start + 1..range.end - 1;
        }
        let names: Option<Vec<String>> = self
            .parts(range, ",")
            .into_iter()
            .map(|part| self.annotated(part))
            .collect();
        match names {
            Some(names) if !names.is_empty() => format!("<{}>", names.join("|")),
            _ => UNKNOWN.to_owned(),
        }
    }

    /// Writes what a check says for the places from `from`; `at` is where the value is read.
    pub(super) fn apply(
        &mut self,
        block: &Block,
        check: &Check,
        left: &[Left],
        at: u32,
        places: (u32, u32),
    ) {
        let before = left.iter().find(|left| left.path == check.path);
        let (value, at) = before.map_or((check.path.as_str(), at), |left| {
            (left.value.as_str(), left.at)
        });
        let sign = if check.holds { '+' } else { '-' };
        let value = format!("{value}!{sign}{}", check.classes);
        self.checked_value(block, check.path.clone(), at, places, value);
    }

    fn checked_value(
        &mut self,
        block: &Block,
        path: String,
        at: u32,
        places: (u32, u32),
        value: String,
    ) {
        if value.len() > LONGEST {
            return;
        }
        let mut seen = Places::new();
        seen.push(places);
        self.write_at(block, path, at, seen, Origin::Narrowed, value);
    }

    /// Adds what failed checks leave to what the ones before them left.
    pub(super) fn leave(left: &mut Vec<Left>, fails: Vec<Check>, at: u32) {
        for check in fails {
            let sign = if check.holds { '+' } else { '-' };
            match left.iter_mut().find(|left| left.path == check.path) {
                Some(left) if left.value.len() < LONGEST => {
                    left.value.push('!');
                    left.value.push(sign);
                    left.value.push_str(&check.classes);
                }
                Some(_) => {}
                None => left.push(Left {
                    value: format!("{}!{sign}{}", check.path, check.classes),
                    path: check.path,
                    at,
                }),
            }
        }
    }

    pub(super) fn remains(&mut self, block: &Block, left: &[Left], from: u32) {
        for left in left {
            let places = (from, block.end);
            self.checked_value(
                block,
                left.path.clone(),
                left.at,
                places,
                left.value.clone(),
            );
        }
    }

    pub(super) fn subject(&self, range: Range<usize>) -> Subject {
        let value = if self.find(range.clone(), ",").is_some() {
            self.listed(range.clone())
        } else {
            self.value(range.clone())
        };
        Subject {
            path: self.path(range.clone()),
            at: self.start(range.start),
            value: grouped(&value),
        }
    }

    /// `case Disk() as disk:` and `case Disk(twin=twin):`. What no later case sees is taken from
    /// the subject.
    pub(super) fn case(
        &mut self,
        head: Range<usize>,
        subject: &mut Subject,
        inner: &Block,
        inside: u32,
    ) {
        let guard = self.find(head.clone(), "if");
        let pattern = head.start..guard.unwrap_or(head.end);
        let classes = self.pattern_classes(pattern.clone());
        let mut value = subject.value.clone();
        if let Some(classes) = &classes {
            value = format!("{value}!+{classes}");
        }
        if let Some(path) = &subject.path
            && value != *path
        {
            let places = (inside.min(self.start(pattern.end)), inner.end);
            self.checked_value(inner, path.clone(), subject.at, places, value);
        }
        let read = (subject.at, inside.min(self.start(pattern.end)));
        self.pattern(pattern.clone(), subject.value.clone(), read, inner, 0);
        // `case Row(id=1)` leaves other rows behind it.
        let whole = guard.is_none()
            && !self
                .outer(pattern.clone())
                .any(|at| self.word(at) == "(" && self.mates[at] != at + 1);
        if let Some(classes) = classes.filter(|_| whole)
            && subject.value.len() < LONGEST
        {
            subject.value = format!("{}!-{classes}", subject.value);
        }
    }

    /// `<Disk|Lamp>` for the pattern `Disk() | Lamp(size=1) as found`.
    fn pattern_classes(&self, pattern: Range<usize>) -> Option<String> {
        let end = self.find(pattern.clone(), "as").unwrap_or(pattern.end);
        let mut names = Vec::new();
        for part in self.parts(pattern.start..end, "|") {
            if self.word(part.start) == "None" && part.len() == 1 {
                names.push("None".to_owned());
                continue;
            }
            let open = self
                .find(part.clone(), "(")
                .filter(|&open| open > part.start && self.mates[open] + 1 == part.end)?;
            names.push(self.annotated(part.start..open)?);
        }
        (!names.is_empty()).then(|| format!("<{}>", names.join("|")))
    }

    /// Binds the names of a pattern to their parts of `value`, which is read at the first byte of
    /// `read` and holds from the second.
    fn pattern(
        &mut self,
        range: Range<usize>,
        value: String,
        read: (u32, u32),
        inner: &Block,
        depth: usize,
    ) {
        let mut range = range;
        if range.is_empty() || depth > 16 || value.len() > LONGEST {
            return;
        }
        if let Some(target) = self.find(range.clone(), "as") {
            let checked = match self.pattern_classes(range.start..target) {
                Some(classes) => format!("{value}!+{classes}"),
                None => value.clone(),
            };
            self.captured(target + 1, checked, read, inner);
            range.end = target;
        }
        let choices = self.parts(range.clone(), "|");
        if choices.len() > 1 {
            for choice in choices {
                self.pattern(choice, value.clone(), read, inner, depth + 1);
            }
            return;
        }
        let first = self.word(range.start);
        if matches!(first, "(" | "[") && self.mates[range.start] + 1 == range.end {
            let inside = range.start + 1..range.end - 1;
            if first == "(" && self.find(inside.clone(), ",").is_none() {
                return self.pattern(inside, value, read, inner, depth + 1);
            }
            return self.sequence(inside, &value, read, inner, depth);
        }
        if self.find(range.clone(), ",").is_some() {
            return self.sequence(range, &value, read, inner, depth);
        }
        if first == "{" && self.mates[range.start] + 1 == range.end {
            for part in self.parts(range.start + 1..range.end - 1, ",") {
                let Some(colon) = self.find(part.clone(), ":") else {
                    continue;
                };
                let key = self.key(part.start..colon).unwrap_or_default();
                let item = format!("{}[{key}]", grouped(&value));
                self.pattern(colon + 1..part.end, item, read, inner, depth + 1);
            }
            return;
        }
        if let Some(open) = self.find(range.clone(), "(")
            && self.mates[open] + 1 == range.end
        {
            let Some(class) = self.annotated(range.start..open) else {
                return;
            };
            let whole = matches!(
                class.as_str(),
                "str" | "int" | "float" | "bool" | "bytes" | "list" | "dict" | "tuple" | "set"
            );
            let checked = format!("{}!+<{class}>", grouped(&value));
            let parts = self.parts(open + 1..range.end - 1, ",");
            for (place, part) in parts.into_iter().enumerate() {
                let equal = self.outer(part.clone()).find(|&at| self.assigns(at));
                let (from, item) = match equal {
                    Some(equal) => (equal + 1, format!("{checked}.{}", self.word(part.start))),
                    None if whole => (part.start, checked.clone()),
                    None => (part.start, format!("{checked}!m{place}")),
                };
                self.pattern(from..part.end, item, read, inner, depth + 1);
            }
            return;
        }
        if range.len() == 1 {
            self.captured(range.start, value, read, inner);
        }
    }

    fn sequence(
        &mut self,
        range: Range<usize>,
        value: &str,
        read: (u32, u32),
        inner: &Block,
        depth: usize,
    ) {
        let parts = self.parts(range, ",");
        let rest = parts.iter().position(|part| self.word(part.start) == "*");
        for (place, part) in parts.into_iter().enumerate() {
            let value = grouped(value);
            let (from, item) = match rest {
                Some(rest) if rest == place => (part.start + 1, format!("[{value}!i]")),
                Some(rest) if place > rest => (part.start, format!("{value}!i")),
                _ => (part.start, format!("{value}!{place}")),
            };
            self.pattern(from..part.end, item, read, inner, depth + 1);
        }
    }

    fn captured(&mut self, at: usize, value: String, read: (u32, u32), inner: &Block) {
        let word = self.word(at);
        if !self.is_name(at)
            || matches!(word, "None" | "True" | "False")
            || self.tokens[at].kind != Tok::Word
        {
            return;
        }
        self.binding.push(at);
        if word != "_" {
            let name = word.to_owned();
            self.write(inner, name, read.0, read.1, Origin::Assigned, value);
        }
    }
}
