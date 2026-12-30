//! What a list or dictionary that starts empty gets later: `rows.append(row)`, `by[key] = row`.

use super::{Block, FastSet, Names, Origin, Pending, Places, Reader, UNKNOWN, grouped};
use crate::domain::python_values::Statement;
use std::ops::Range;

/// What is put into containers, and which of them start empty.
#[derive(Default)]
pub(super) struct Fills {
    /// Names and paths of functions and of the module.
    empty: FastSet<(Option<u32>, String)>,
    /// Fields of classes.
    empty_fields: FastSet<(u32, String)>,
    fields: Vec<(u32, String, Pending)>,
    /// What functions put into the variables of the module.
    variables: Vec<(String, Pending)>,
}

/// Whether a value is a container without a known item.
fn is_empty(value: &str) -> bool {
    let made = value.rsplit('.').next().unwrap_or(value);
    matches!(
        made,
        "[?]"
            | "{?:?}"
            | "list()"
            | "set()"
            | "dict()"
            | "deque()"
            | "OrderedDict()"
            | "Counter()"
            | "defaultdict(list)"
            | "defaultdict(set)"
            | "defaultdict(dict)"
            | "defaultdict(deque)"
            | "defaultdict()"
    )
}

impl Reader<'_, '_> {
    /// Notes that `path = value` starts empty.
    pub(super) fn begins(&mut self, block: &Block, path: &str, value: &str) {
        if !is_empty(value) {
            return;
        }
        if let Some(class) = block.class {
            self.fills.empty_fields.insert((class, path.to_owned()));
            return;
        }
        if let (Some(owner), Some(receiver)) = (block.owner, &block.receiver)
            && let Some(field) = path
                .strip_prefix(receiver.as_str())
                .and_then(|rest| rest.strip_prefix('.'))
        {
            self.fills.empty_fields.insert((owner, field.to_owned()));
        }
        self.fills.empty.insert((block.scope, path.to_owned()));
    }

    /// `rows.append(row)`, `rows.extend(more)`, `by.setdefault(key, []).append(row)`.
    pub(super) fn filled_by_call(&mut self, range: Range<usize>, block: &Block) {
        let close = range.end - 1;
        if self.word(close) != ")" || range.len() < 6 {
            return;
        }
        let open = self.mates[close];
        if open < range.start + 3 || self.word(open - 2) != "." {
            return;
        }
        let puts = matches!(
            self.word(open - 1),
            "append"
                | "add"
                | "appendleft"
                | "insert"
                | "extend"
                | "update"
                | "extendleft"
                | "setdefault"
        );
        if !puts || !self.can_fill(range.start..open - 2, block) {
            return;
        }
        let arguments = self.parts(open + 1..close, ",");
        let first = |reader: &Self| {
            let first = arguments.first()?;
            (reader.word(first.start) != "*").then(|| reader.value(first.clone()))
        };
        let value = match self.word(open - 1) {
            "append" | "add" | "appendleft" => first(self).map(|value| format!("[{value}]")),
            "insert" => arguments
                .get(1)
                .map(|second| format!("[{}]", self.value(second.clone()))),
            "extend" | "update" | "extendleft" => {
                first(self).map(|value| format!("[{}!i]", grouped(&value)))
            }
            "setdefault" => arguments
                .get(1)
                .map(|second| format!("{{?:{}}}", self.value(second.clone()))),
            _ => None,
        };
        let Some(value) = value.filter(|value| !value.contains(UNKNOWN) || value.contains(':'))
        else {
            return;
        };
        self.filled(
            range.start..open - 2,
            value,
            (range.start, range.end),
            block,
        );
    }

    /// `by[key] = row` and `rows += more`.
    pub(super) fn filled_by_value(
        &mut self,
        target: Range<usize>,
        source: Range<usize>,
        block: &Block,
    ) {
        if !self.can_fill(target.clone(), block) {
            return;
        }
        let whole = (target.start, source.end);
        if self.word(target.end - 1) == "]" {
            let open = self.mates[target.end - 1];
            if open <= target.start || self.find(open + 1..target.end - 1, ":").is_some() {
                return;
            }
            let key = self.value(open + 1..target.end - 1);
            let value = self.value(source);
            if value != UNKNOWN {
                self.filled(
                    target.start..open,
                    format!("{{{key}:{value}}}"),
                    whole,
                    block,
                );
            }
            return;
        }
        let value = self.value(source);
        if value != UNKNOWN {
            self.filled(target, format!("[{}!i]", grouped(&value)), whole, block);
        }
    }

    /// Whether what starts here is a container that started empty, or can be one that another
    /// function made.
    fn can_fill(&self, target: Range<usize>, block: &Block) -> bool {
        let first = self.word(target.start);
        let mut end = target.start + 1;
        while end + 1 < target.end && self.word(end) == "." && self.word(end + 2) != "(" {
            end += 2;
        }
        let of_receiver = block.owner.is_some()
            && block.receiver.as_deref() == Some(first)
            && end == target.start + 3;
        if of_receiver {
            return true;
        }
        let Some(path) = self.path(target.start..end) else {
            return false;
        };
        self.fills.empty.contains(&(None, path.clone()))
            || self.fills.empty.contains(&(block.scope, path))
    }

    fn filled(
        &mut self,
        target: Range<usize>,
        value: String,
        (first, last): (usize, usize),
        block: &Block,
    ) {
        let mut target = target;
        let mut value = value;
        // `by[key].append(row)` and `by.setdefault(key, []).append(row)` fill what `by` holds.
        while target.len() > 1 && matches!(self.word(target.end - 1), "]" | ")") {
            let close = target.end - 1;
            let open = self.mates[close];
            if open <= target.start {
                return;
            }
            target.end = if self.word(close) == "]" {
                open
            } else if self.word(open - 1) == "setdefault" && open > target.start + 2 {
                open - 2
            } else {
                return;
            };
            value = format!("{{?:{value}}}");
        }
        let Some(path) = self.path(target) else {
            return;
        };
        let (at, from) = (self.start(first), self.start(last));
        let pending = |value: String| Pending {
            scope: block.scope,
            at,
            value,
        };
        if self.fills.empty.contains(&(block.scope, path.clone())) {
            if block.scope.is_none() {
                Statement::Variable(&path, &value, false).write(&mut self.statements);
                return;
            }
            // The values before stay: what follows sees all of them.
            let mut places = Places::new();
            places.push((from, from));
            places.push((from, block.end));
            places.extend(block.behind.iter().copied());
            self.write_at(
                block,
                path.clone(),
                at,
                places,
                Origin::Assigned,
                value.clone(),
            );
        }
        if let (Some(owner), Some(receiver)) = (block.owner, &block.receiver)
            && let Some(field) = path
                .strip_prefix(receiver.as_str())
                .and_then(|rest| rest.strip_prefix('.'))
        {
            let field = field.to_owned();
            self.fills.fields.push((owner, field, pending(value)));
        } else if block.scope.is_some() && !path.contains('.') {
            self.fills.variables.push((path, pending(value)));
        }
    }

    /// Hands the items of fields and variables on, once every empty one is known.
    pub(super) fn fill(&mut self, locals: &Names) -> String {
        let fills = std::mem::take(&mut self.fills);
        for (class, field, value) in fills.fields {
            let key = (class, field);
            if fills.empty_fields.contains(&key) {
                self.fields.push((key.0, key.1, value, false));
            }
        }
        let mut statements = String::new();
        for (name, value) in fills.variables {
            let own = locals.locals.at(value.scope, &name, value.at).is_some();
            if !own && fills.empty.contains(&(None, name.clone())) {
                let value = self.closed(locals, &value, None, 0);
                Statement::Variable(&name, &value, false).write(&mut statements);
            }
        }
        statements
    }
}
