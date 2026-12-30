//! What the calls of a Python file hand over (`SourceIdentityKind::HandedArguments`), for the
//! parameters that no annotation describes.

use super::super::handed::Handed;
use super::{Names, Pending, Reader, Ref, RefKind, Tok, UNKNOWN, grouped};
use crate::domain::facts::{Import, NO_BYTE};
use crate::domain::hash::FastSet;
use std::ops::Range;

/// Arguments of one call that are read.
const MOST_ARGUMENTS: usize = 16;
/// Tokens of one value: in `f(f(f(..)))` each call would read all calls inside of it.
const LONGEST_ARGUMENT: usize = 64;

impl Reader<'_, '_> {
    pub(super) fn hand_over(
        &self,
        refs: &[Ref],
        imports: &[Import],
        locals: &Names,
        handed: &mut Handed,
    ) {
        // `len(rows)`, `isinstance(row, Row)`: what the file neither imports nor defines.
        let open = imports
            .iter()
            .any(|import| import.names.iter().any(|name| *name == *"*"));
        let known: FastSet<&str> = imports
            .iter()
            .flat_map(|import| {
                let names = import.names.iter().map(|name| name.as_str());
                names.chain(import.alias.as_deref())
            })
            .chain(self.symbols.iter().map(|symbol| symbol.name.as_str()))
            .chain(locals.runs.keys().map(|(_, path)| *path))
            .collect();
        for reference in refs {
            if reference.qualifier.is_none() && !open && !known.contains(reference.name.as_str()) {
                continue;
            }
            if reference.kind != RefKind::Call || reference.byte == NO_BYTE || reference.arity == 0
            {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            if at >= self.tokens.len()
                || self.word(at) != reference.name.as_str()
                || self.word(at + 1) != "("
            {
                continue;
            }
            let place = Pending {
                scope: reference.scope,
                at: reference.byte,
                value: String::new(),
            };
            // Most values are one name or a path of names, which need no reading.
            let closed = |range: Range<usize>| -> String {
                if range.len() > LONGEST_ARGUMENT {
                    return UNKNOWN.to_owned();
                }
                let word = self.word(range.start);
                if matches!(self.tokens[range.start].kind, Tok::Number | Tok::Str)
                    || matches!(word, "None" | "True" | "False")
                {
                    if range.len() == 1 {
                        return UNKNOWN.to_owned();
                    }
                } else if self.is_path(&range) {
                    let end = self.tokens[range.start].end as usize;
                    let rest = &self.text[end..self.tokens[range.end - 1].end as usize];
                    let head = self.closed_name(locals, word, &place, None, 0);
                    return match head {
                        Some(head) if head == UNKNOWN => head,
                        Some(head) => grouped(&head) + rest,
                        None => format!("{word}{rest}"),
                    };
                }
                let value = Pending {
                    value: self.value(range),
                    ..place
                };
                if !tells(&value.value) {
                    return UNKNOWN.to_owned();
                }
                self.closed(locals, &value, None, 0)
            };
            let mut arguments = Vec::new();
            for (place, part) in self
                .parts(at + 2..self.mates[at + 1], ",")
                .into_iter()
                .take(MOST_ARGUMENTS)
                .enumerate()
            {
                if self.word(part.start) == "*" {
                    break;
                }
                let keyword = self.is_name(part.start) && self.assigns(part.start + 1);
                let (key, value) = if keyword {
                    let key = format!("{}:", self.word(part.start));
                    (key, part.start + 2..part.end)
                } else {
                    (place.to_string(), part)
                };
                if value.is_empty() {
                    continue;
                }
                let value = closed(value);
                if tells(&value) {
                    arguments.push((key, value));
                }
            }
            if arguments.is_empty() {
                continue;
            }
            let callee = closed(self.primary_start(at)..at + 1);
            if callee != UNKNOWN {
                handed.gives(reference.scope, &callee, "", &arguments);
            }
        }
    }

    /// Whether a range is `row` or `self.row.page`, written without spaces.
    fn is_path(&self, range: &Range<usize>) -> bool {
        range.len() % 2 == 1
            && range.clone().all(|at| {
                if (at - range.start).is_multiple_of(2) {
                    self.is_name(at)
                } else {
                    self.word(at) == "."
                        && self.tokens[at].start == self.tokens[at - 1].end
                        && self.tokens[at].end == self.tokens[at + 1].start
                }
            })
    }

    /// The first token of the expression whose last name is at `at`: `shop` of `shop.rows[0].sell`.
    fn primary_start(&self, at: usize) -> usize {
        let mut first = at;
        while first > 1 && self.word(first - 1) == "." {
            let mut before = first - 2;
            while before > 0 && matches!(self.word(before), ")" | "]" | "}") {
                let open = self.mates[before];
                if open == 0 || !self.is_name(open - 1) && !matches!(self.word(open - 1), ")" | "]")
                {
                    return open;
                }
                before = open - 1;
            }
            if !self.is_name(before) {
                return first;
            }
            first = before;
        }
        first
    }
}

/// Whether a value can name a class: no number, no text, nothing unknown.
fn tells(value: &str) -> bool {
    !matches!(
        value,
        UNKNOWN | "None" | "<str>" | "<bytes>" | "<int>" | "<bool>"
    ) && value.contains(|ch: char| ch.is_alphabetic())
}
